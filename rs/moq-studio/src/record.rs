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
use std::task::Poll;
use std::time::Duration;

use anyhow::Context;
use kio::clock::Instant;
use moq_mux::catalog::hang;
use moq_mux::catalog::{CatalogFormat, Stream};
use moq_mux::container::mp4;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

use crate::recording_name::{self, Show};

const MAX_DELAY: Duration = Duration::from_secs(2);

/// The program broadcast the recorder subscribes to.
pub struct Inputs {
	pub program: moq_mux::Source,
	pub video_failed: kio::Consumer<bool>,
}

/// Records the program into one file at a time.
pub struct Recorder {
	program: moq_mux::Source,
	video_failed: kio::Consumer<bool>,
	dir: Mutex<PathBuf>,
	name: String,
	runtime: tokio::runtime::Handle,
	session: Mutex<Option<Session>>,
	/// Whether `dir` is being moved. Set and read under `session`.
	moving: AtomicBool,
	/// Whether the studio is closing, so no recording starts afterward.
	closed: AtomicBool,
	active: Arc<AtomicBool>,
}

struct Session {
	started: Instant,
	stop: watch::Sender<bool>,
	close: watch::Sender<bool>,
	done: watch::Receiver<bool>,
	files: Arc<Mutex<Vec<Arc<File>>>>,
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
			video_failed: inputs.video_failed,
			dir: Mutex::new(std::path::absolute(dir)?),
			name,
			runtime,
			session: Mutex::new(None),
			moving: AtomicBool::new(false),
			closed: AtomicBool::new(false),
			active: Arc::new(AtomicBool::new(false)),
		})
	}

	#[cfg(test)]
	pub fn idle(dir: &Path) -> Self {
		let origin = moq_tokio::origin::spawn();
		let source = moq_mux::Source::new(origin.consume(), moq_net::broadcast::Info::new().produce().consume());
		Self::new(
			Inputs {
				program: source,
				video_failed: kio::Producer::default().consume(),
			},
			dir,
			Path::new("show.toml"),
		)
		.expect("an idle recorder")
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
		let files = Arc::new(Mutex::new(vec![file.clone()]));
		let stop = watch::channel(false).0;
		let close = watch::channel(false).0;
		let (finished, done) = watch::channel(false);
		let run = Run {
			program: self.program.clone(),
			video_failed: self.video_failed.clone(),
			stop: stop.clone(),
			close: close.clone(),
			dir,
			name: self.name.clone(),
			stamp,
			files: files.clone(),
			active: self.active.clone(),
		};
		let output = tokio::fs::File::from_std(raw);
		let entry = file.clone();
		let active = run.active.clone();
		self.active.store(true, Ordering::Release);
		self.runtime.spawn(async move {
			run.record(entry, output).await;
			active.store(false, Ordering::Release);
			finished.send_replace(true);
		});
		*session = Some(Session {
			started: kio::clock::now(),
			stop,
			close,
			done,
			files,
		});
		Ok(())
	}

	/// Whether a recording is currently writing or draining its final groups.
	pub fn is_active(&self) -> bool {
		self.active.load(Ordering::Acquire)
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
			files: session
				.files
				.lock()
				.unwrap()
				.iter()
				.map(|file| FileStatus {
					path: file.path.clone(),
					finished: file.finished.lock().unwrap().clone(),
				})
				.collect(),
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
	video_failed: kio::Consumer<bool>,
	stop: watch::Sender<bool>,
	close: watch::Sender<bool>,
	dir: PathBuf,
	name: String,
	stamp: String,
	files: Arc<Mutex<Vec<Arc<File>>>>,
	active: Arc<AtomicBool>,
}

impl Run {
	async fn record(self, entry: Arc<File>, file: tokio::fs::File) {
		let mut entry = entry;
		let mut recorded = self.record_file(file, false).await;
		loop {
			let (next, wrote, replaced, read, finish) = recorded;
			let stopped = *self.stop.borrow();
			let closing = *self.close.borrow();
			if !replaced || stopped || closing {
				finish_file(entry, next, read, wrote, finish).await;
				break;
			}

			// Open and subscribe to the next segment before syncing the old file.
			// The continued export reaches back by MAX_DELAY, so media published
			// while the old file is finalized is present in one of the two files.
			let (next_entry, next_file) = match self.next_file() {
				Ok(next) => next,
				Err(err) => {
					tracing::error!(error = format!("{err:#}"), "cannot create the next recording segment");
					finish_file(entry, next, read, wrote, finish).await;
					self.stop.send_replace(true);
					break;
				}
			};
			let next_record = self.record_file(next_file, true);
			let finishing = finish_file(entry, next, read, wrote, finish);
			let (_, next_recorded) = tokio::join!(finishing, next_record);
			entry = next_entry;
			recorded = next_recorded;
		}
	}

	fn next_file(&self) -> anyhow::Result<(Arc<File>, tokio::fs::File)> {
		let show = Show::new(&self.name);
		if let Err(err) = std::fs::create_dir_all(&self.dir) {
			let path = self.dir.join(show.file(&self.stamp, 1));
			let err = anyhow::Error::from(err).context(format!("cannot create {}", self.dir.display()));
			let failed = Arc::new(File {
				path,
				finished: Mutex::new(Some(Finished::Failed(format!("{err:#}")))),
			});
			self.files.lock().unwrap().push(failed);
			return Err(err);
		}
		let (path, raw) = match create(&self.dir, &show, &self.stamp) {
			Ok(file) => file,
			Err(err) => {
				let path = self.dir.join(show.file(&self.stamp, 1));
				let failed = Arc::new(File {
					path,
					finished: Mutex::new(Some(Finished::Failed(format!("{err:#}")))),
				});
				self.files.lock().unwrap().push(failed);
				return Err(err);
			}
		};
		let file = Arc::new(File {
			path,
			finished: Mutex::new(None),
		});
		self.files.lock().unwrap().push(file.clone());
		Ok((file, tokio::fs::File::from_std(raw)))
	}

	#[allow(
		deprecated,
		reason = "finish writes the in-place fMP4 trailer required for playable recordings"
	)]
	async fn record_file(
		&self,
		mut file: tokio::fs::File,
		continued: bool,
	) -> (tokio::fs::File, bool, bool, anyhow::Result<()>, Option<mp4::Finish>) {
		let mut stop = self.stop.subscribe();
		let mut close = self.close.subscribe();
		let catalog = tokio::select! {
			catalog = self.program.catalog::<()>(CatalogFormat::Hang) => catalog,
			() = stopped(&mut stop) => return (file, false, false, Ok(()), None),
		};
		let catalog = match catalog {
			Ok(catalog) => catalog,
			Err(err) => {
				return (
					file,
					false,
					false,
					Err(anyhow::Error::from(err).context("reading the program catalog")),
					None,
				);
			}
		};
		let replaced = watch::channel(false).0;
		let listing = Listing {
			catalog,
			last: None,
			replaced: replaced.clone(),
			closing: close.clone(),
			video_failed: self.video_failed.clone().into(),
			pending: None,
		};
		let mut replaced_signal = replaced.subscribe();
		let mut export = mp4::Export::new(self.program.clone(), listing).with_delay(
			moq_mux::container::Delay::default()
				.with_min(if continued { MAX_DELAY } else { Duration::ZERO })
				.with_max(MAX_DELAY),
		);
		let mut wrote = false;
		let mut read = Ok(());
		let mut stopping = false;
		loop {
			if !stopping && *stop.borrow() && !*self.close.borrow() {
				stopping = true;
				export.stop();
			}
			let next = tokio::select! {
				next = export.next() => next,
				() = stopped(&mut stop), if !stopping && !*self.close.borrow() => continue,
				() = changed_to_true(&mut close), if !stopping && !*close.borrow() => continue,
				() = changed_to_true(&mut replaced_signal), if !stopping => {
					stopping = true;
					export.stop();
					continue;
				},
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
		let finish = if read.is_ok() {
			match export.finish(&[]) {
				Ok(finish) => finish,
				Err(err) => {
					read = Err(anyhow::Error::from(err).context("finishing the recording"));
					None
				}
			}
		} else {
			None
		};
		(file, wrote, *replaced.borrow(), read, finish)
	}
}

async fn finish_file(
	entry: Arc<File>,
	mut file: tokio::fs::File,
	read: anyhow::Result<()>,
	wrote: bool,
	finish: Option<mp4::Finish>,
) {
	let result = async {
		file.flush().await.context("flushing the recording")?;
		if !wrote {
			drop(file);
			tokio::fs::remove_file(&entry.path)
				.await
				.context("removing the empty recording")?;
			return Ok(Finished::Empty);
		}
		if let Some(finish) = finish {
			let mut file = file.into_std().await;
			tokio::task::spawn_blocking(move || finish.write(&mut file))
				.await
				.context("finishing the recording task")?
				.context("writing the recording index")?;
		} else {
			file.sync_all().await.context("syncing the recording")?;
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

/// The program tracks selected for one file. A replacement ends this listing
/// after the old tracks have drained, so the next file starts with a fresh MP4
/// header that describes the new canvas.
struct Listing {
	catalog: moq_mux::catalog::Consumer<()>,
	last: Option<hang::Catalog>,
	replaced: watch::Sender<bool>,
	closing: watch::Receiver<bool>,
	video_failed: kio::Watch<bool>,
	pending: Option<moq_json::Timed<hang::Catalog>>,
}

impl Stream for Listing {
	type Ext = ();

	fn poll_next(&mut self, waiter: &kio::Waiter) -> Poll<moq_mux::Result<Option<moq_json::Timed<hang::Catalog>>>> {
		if *self.replaced.borrow() {
			return Poll::Ready(Ok(None));
		}
		let closing = *self.closing.borrow();
		loop {
			let mut allow_audio = false;
			let snapshot = if self.pending.is_some() {
				match self.catalog.poll_next(waiter) {
					Poll::Ready(snapshot) => match snapshot? {
						Some(snapshot) => Some(snapshot),
						None => {
							allow_audio = true;
							self.pending.take()
						}
					},
					Poll::Pending => {
						let failed = self
							.video_failed
							.poll(waiter, |failed| if **failed { Poll::Ready(()) } else { Poll::Pending });
						if closing || matches!(failed, Poll::Ready(Ok(())) | Poll::Ready(Err(_))) {
							allow_audio = true;
							self.pending.take()
						} else {
							return Poll::Pending;
						}
					}
				}
			} else {
				match self.catalog.poll_next(waiter) {
					Poll::Ready(snapshot) => match snapshot? {
						Some(snapshot) => Some(snapshot),
						None => return Poll::Ready(Ok(None)),
					},
					Poll::Pending => {
						if closing
							&& self.last.as_ref().is_some_and(|last| {
								last.video.renditions.is_empty() && last.audio.renditions.is_empty()
							}) {
							return Poll::Ready(Ok(None));
						}
						return Poll::Pending;
					}
				}
			};
			let Some(moq_json::Timed { value: listing, at }) = snapshot else {
				return Poll::Ready(Ok(None));
			};
			if !listing.video.renditions.is_empty() {
				self.pending = None;
			}
			// Wait through a completely empty rollover catalog. If video remains
			// unavailable after the old segment, an audio-only file is still a
			// useful recording and keeps the written media visible.
			if self.last.is_none()
				&& !closing && listing.video.renditions.is_empty()
				&& listing.audio.renditions.is_empty()
			{
				continue;
			}
			if self.last.is_none() && !closing && !allow_audio && listing.video.renditions.is_empty() {
				// A replacement catalog is normally audio-only for the short
				// interval while the new video probe runs. Keep waiting so a
				// crash cannot make the continued file permanently audio-only.
				// Accept audio alone only after the probe has reported failure.
				if matches!(
					self.video_failed
						.poll(waiter, |failed| if **failed { Poll::Ready(()) } else { Poll::Pending }),
					Poll::Pending
				) {
					self.pending = Some(moq_json::Timed::new(listing, at));
					continue;
				}
			}
			if closing {
				let Some(last) = &self.last else {
					if listing.video.renditions.is_empty() && listing.audio.renditions.is_empty() {
						return Poll::Ready(Ok(None));
					}
					self.last = Some(listing.clone());
					return Poll::Ready(Ok(Some(moq_json::Timed::new(listing, at))));
				};
				let listed = |track: &String| {
					listing.video.renditions.contains_key(track) || listing.audio.renditions.contains_key(track)
				};
				if !last
					.video
					.renditions
					.keys()
					.chain(last.audio.renditions.keys())
					.any(listed)
				{
					return Poll::Ready(Ok(None));
				}
				continue;
			}
			if let Some(last) = &self.last
				&& (replaced(&last.video.renditions, &listing.video.renditions)
					|| replaced(&last.audio.renditions, &listing.audio.renditions))
			{
				self.replaced.send_replace(true);
				return Poll::Ready(Ok(Some(moq_json::Timed::new(last.clone(), at))));
			}
			self.last = Some(listing.clone());
			return Poll::Ready(Ok(Some(moq_json::Timed::new(listing, at))));
		}
	}
}

fn replaced<T: ::hang::catalog::Reference>(
	last: &std::collections::BTreeMap<String, T>,
	now: &std::collections::BTreeMap<String, T>,
) -> bool {
	let tracks = |renditions: &std::collections::BTreeMap<String, T>| {
		renditions
			.iter()
			.map(|(name, config)| {
				(
					name.clone(),
					config.track(name).to_string(),
					config.broadcast().cloned(),
				)
			})
			.collect::<Vec<_>>()
	};
	!last.is_empty() && tracks(last) != tracks(now)
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
	let _ = stop.wait_for(|stop| *stop).await;
}

async fn changed_to_true(close: &mut watch::Receiver<bool>) {
	let _ = close.wait_for(|close| *close).await;
}
