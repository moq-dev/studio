//! Crash-safe local recording of the program.
//!
//! A recording subscribes to the program broadcast and appends the fragmented
//! MP4 bytes directly to one file. The fragmented header and every completed
//! fragment are playable while the file grows, so an interrupted writer leaves
//! the already-written recording in place. Clean shutdown keeps the same fMP4
//! rather than running a repair pass or touching a sidecar.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use kio::clock::Instant;
use moq_mux::catalog::CatalogFormat;
use moq_mux::container::mp4;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

use crate::recording_name::{self, Show};

/// The program broadcast the recorder subscribes to.
pub struct Inputs {
	pub program: moq_mux::Source,
}

/// Records the program into one file at a time.
pub struct Recorder {
	program: moq_mux::Source,
	dir: Mutex<PathBuf>,
	name: String,
	runtime: tokio::runtime::Handle,
	session: Mutex<Option<Session>>,
	/// Whether `dir` is being moved. Set and read under `session`.
	moving: AtomicBool,
	/// Whether the studio is closing, so no recording starts afterward.
	closed: AtomicBool,
}

struct Session {
	started: Instant,
	stop: watch::Sender<bool>,
	close: watch::Sender<bool>,
	done: watch::Receiver<bool>,
	file: Arc<File>,
}

struct File {
	path: PathBuf,
	finished: Mutex<Option<Finished>>,
}

/// How a recording ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Finished {
	/// The fMP4 file contains all bytes written before the writer ended.
	Saved,
	/// No bytes reached the file, so the newly-created empty file was removed.
	Empty,
	/// Writing or reading failed. The partial file remains playable and visible.
	Failed(String),
}

/// A recording, for the record button and Health.
pub struct Status {
	pub started: Instant,
	pub stopping: bool,
	pub done: bool,
	pub files: Vec<FileStatus>,
}

pub struct FileStatus {
	pub path: PathBuf,
	pub finished: Option<Finished>,
}

/// A move of the recordings directory under way.
pub struct Moving<'a> {
	recorder: &'a Recorder,
	dir: PathBuf,
}

impl Moving<'_> {
	/// Save the next recording into the directory moved to.
	pub fn finish(self) {
		*self.recorder.dir.lock().unwrap() = self.dir.clone();
	}
}

impl Drop for Moving<'_> {
	fn drop(&mut self) {
		let _session = self.recorder.session.lock().unwrap();
		self.recorder.moving.store(false, Ordering::Relaxed);
	}
}

impl Recorder {
	/// Create a recorder. Existing recordings and old `.unfinished` sidecars
	/// are left untouched.
	pub fn new(inputs: Inputs, dir: &Path, scenes: &Path) -> anyhow::Result<Self> {
		let name = scenes
			.file_stem()
			.context("the scene file has no name")?
			.to_string_lossy()
			.into_owned();
		let runtime = tokio::runtime::Handle::try_current().context("not inside a tokio runtime")?;
		Ok(Self {
			program: inputs.program,
			dir: Mutex::new(std::path::absolute(dir)?),
			name,
			runtime,
			session: Mutex::new(None),
			moving: AtomicBool::new(false),
			closed: AtomicBool::new(false),
		})
	}

	#[cfg(test)]
	pub fn idle(dir: &Path) -> Self {
		let origin = moq_tokio::origin::spawn();
		let source = moq_mux::Source::new(origin.consume(), moq_net::broadcast::Info::new().produce().consume());
		Self::new(Inputs { program: source }, dir, Path::new("show.toml")).expect("an idle recorder")
	}

	pub fn dir(&self) -> PathBuf {
		self.dir.lock().unwrap().clone()
	}

	/// Start moving the directory after the current recording has finished.
	pub fn moving(&self, dir: &Path) -> anyhow::Result<Moving<'_>> {
		let dir = std::path::absolute(dir)?;
		let session = self.session.lock().unwrap();
		anyhow::ensure!(
			!self.moving.load(Ordering::Relaxed),
			"the recordings folder is already being moved"
		);
		anyhow::ensure!(
			self.dir() == dir || session.as_ref().is_none_or(|session| *session.done.borrow()),
			"a recording is under way: stop it before moving the folder"
		);
		self.moving.store(true, Ordering::Relaxed);
		Ok(Moving { recorder: self, dir })
	}

	/// Start a program recording. The argument was the old per-source toggle
	/// and is intentionally gone from the public operation.
	pub fn start(&self) -> anyhow::Result<()> {
		let mut session = self.session.lock().unwrap();
		anyhow::ensure!(!self.closed.load(Ordering::Relaxed), "the studio is closing");
		anyhow::ensure!(
			session.as_ref().is_none_or(|session| *session.done.borrow()),
			"already recording"
		);
		anyhow::ensure!(
			!self.moving.load(Ordering::Relaxed),
			"the recordings folder is being moved; try again in a moment"
		);

		let dir = self.dir();
		std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
		let show = Show::new(&self.name);
		let stamp = recording_name::stamp(kio::clock::wall());
		let (path, raw) = create(&dir, &show, &stamp)?;
		let file = Arc::new(File {
			path,
			finished: Mutex::new(None),
		});
		let stop = watch::channel(false).0;
		let close = watch::channel(false).0;
		let (finished, done) = watch::channel(false);
		let run = Run {
			program: self.program.clone(),
			stop: stop.clone(),
			close: close.clone(),
		};
		let output = tokio::fs::File::from_std(raw);
		let entry = file.clone();
		self.runtime.spawn(async move {
			run.record(entry, output).await;
			finished.send_replace(true);
		});
		*session = Some(Session {
			started: kio::clock::now(),
			stop,
			close,
			done,
			file,
		});
		Ok(())
	}

	pub fn stop(&self) {
		if let Some(session) = self.session.lock().unwrap().as_ref() {
			session.stop.send_replace(true);
		}
	}

	/// Let the program end naturally. `Engine::stop` closes its catalog after
	/// this call, allowing the recorder to append the encoder tails.
	pub fn close(&self) {
		let session = self.session.lock().unwrap();
		self.closed.store(true, Ordering::Relaxed);
		if let Some(session) = session.as_ref() {
			session.close.send_replace(true);
		}
	}

	pub async fn done(&self) {
		let Some(mut done) = self
			.session
			.lock()
			.unwrap()
			.as_ref()
			.map(|session| session.done.clone())
		else {
			return;
		};
		let _ = done.wait_for(|done| *done).await;
	}

	pub fn status(&self) -> Option<Status> {
		let session = self.session.lock().unwrap();
		let session = session.as_ref()?;
		Some(Status {
			started: session.started,
			stopping: *session.stop.borrow() || *session.close.borrow(),
			done: *session.done.borrow(),
			files: vec![FileStatus {
				path: session.file.path.clone(),
				finished: session.file.finished.lock().unwrap().clone(),
			}],
		})
	}
}

fn create(dir: &Path, show: &Show<'_>, stamp: &str) -> anyhow::Result<(PathBuf, std::fs::File)> {
	for number in 1..=u32::MAX {
		let path = dir.join(show.file(stamp, number));
		match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
			Ok(file) => return Ok((path, file)),
			Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
			Err(err) => return Err(err).with_context(|| format!("cannot create {}", path.display())),
		}
	}
	anyhow::bail!("every recording name is taken")
}

#[derive(Clone)]
struct Run {
	program: moq_mux::Source,
	stop: watch::Sender<bool>,
	close: watch::Sender<bool>,
}

impl Run {
	async fn record(self, entry: Arc<File>, mut file: tokio::fs::File) {
		let mut stop = self.stop.subscribe();
		let mut close = self.close.subscribe();
		let catalog = tokio::select! {
			catalog = self.program.catalog::<()>(CatalogFormat::Hang) => catalog,
			() = stopped(&mut stop) => return self.finish(entry, file, false, Ok(())).await,
		};
		let catalog = match catalog {
			Ok(catalog) => catalog,
			Err(err) => {
				self.finish(
					entry,
					file,
					false,
					Err(anyhow::Error::from(err).context("reading the program catalog")),
				)
				.await;
				return;
			}
		};
		let mut export = mp4::Export::new(self.program.clone(), catalog);
		let mut wrote = false;
		let mut read = Ok(());
		let mut stopping = false;
		loop {
			if !stopping && *stop.borrow() && !*close.borrow() {
				stopping = true;
				export.stop();
			}
			let next = tokio::select! {
				next = export.next() => next,
				() = stopped(&mut stop), if !stopping && !*close.borrow() => continue,
				() = changed_to_true(&mut close), if !*close.borrow() => continue,
			};
			match next {
				Ok(Some(bytes)) => {
					wrote = true;
					if let Err(err) = file.write_all(&bytes).await {
						read = Err(anyhow::Error::from(err).context("writing the recording"));
						break;
					}
				}
				Ok(None) => break,
				Err(err) => {
					read = Err(anyhow::Error::from(err).context("reading the program"));
					break;
				}
			}
		}
		self.finish(entry, file, wrote, read).await;
	}

	async fn finish(&self, entry: Arc<File>, mut file: tokio::fs::File, wrote: bool, read: anyhow::Result<()>) {
		let result = async {
			file.flush().await.context("flushing the recording")?;
			file.sync_all().await.context("syncing the recording")?;
			if !wrote {
				drop(file);
				tokio::fs::remove_file(&entry.path)
					.await
					.context("removing the empty recording")?;
				return Ok(Finished::Empty);
			}
			Ok(Finished::Saved)
		}
		.await;
		let result = match (result, read) {
			(Ok(finished), Ok(())) => finished,
			(Err(err), _) | (Ok(_), Err(err)) => {
				tracing::error!(path = %entry.path.display(), error = format!("{err:#}"), "recording failed");
				Finished::Failed(format!("{err:#}"))
			}
		};
		*entry.finished.lock().unwrap() = Some(result);
	}
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
	let _ = stop.wait_for(|stop| *stop).await;
}

async fn changed_to_true(close: &mut watch::Receiver<bool>) {
	let _ = close.wait_for(|close| *close).await;
}
