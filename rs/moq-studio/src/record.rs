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
use moq_mux::catalog::{CatalogFormat, Stream};
use moq_mux::container::mp4;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

use crate::recording_name::{self, Show};

const MAX_DELAY: Duration = Duration::from_secs(2);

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
		let (stem, segment, path, raw) = create(&dir, &show, &stamp)?;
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
			stop: stop.clone(),
			close: close.clone(),
			dir,
			stem,
			segment: Mutex::new(segment),
			files: files.clone(),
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
			files,
		});
		Ok(())
	}
	pub fn stop(&self) {
		if let Some(session) = self.session.lock().unwrap().as_ref() {
			session.stop.send_replace(true);
		}
	}

	#[cfg(test)]
	pub async fn finish(&self) {
		self.stop();
		self.done().await;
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

fn create(dir: &Path, show: &Show<'_>, stamp: &str) -> anyhow::Result<(String, u32, PathBuf, std::fs::File)> {
	let stem = show.program(stamp, recording_name::token());
	for number in 1..=u32::MAX {
		let path = dir.join(recording_name::segment(&stem, number));
		match std::fs::File::create_new(&path) {
			Ok(file) => return Ok((stem, number, path, file)),
			Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
			Err(err) => return Err(err).with_context(|| format!("cannot create {}", path.display())),
		}
	}
	anyhow::bail!("every recording name is taken")
}

struct Run {
	program: moq_mux::Source,
	stop: watch::Sender<bool>,
	close: watch::Sender<bool>,
	dir: PathBuf,
	stem: String,
	segment: Mutex<u32>,
	files: Arc<Mutex<Vec<Arc<File>>>>,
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
		let mut segment = self.segment.lock().unwrap();
		if let Err(err) = std::fs::create_dir_all(&self.dir) {
			let path = self.dir.join(recording_name::segment(&self.stem, *segment + 1));
			let err = anyhow::Error::from(err).context(format!("cannot create {}", self.dir.display()));
			let failed = Arc::new(File {
				path,
				finished: Mutex::new(Some(Finished::Failed(format!("{err:#}")))),
			});
			self.files.lock().unwrap().push(failed);
			return Err(err);
		}
		let (path, raw) = loop {
			*segment = (*segment)
				.checked_add(1)
				.context("every further segment number is taken")?;
			let path = self.dir.join(recording_name::segment(&self.stem, *segment));
			match std::fs::File::create_new(&path) {
				Ok(raw) => break (path, raw),
				Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
				Err(err) => {
					let err = anyhow::Error::from(err).context(format!("cannot create {}", path.display()));
					let failed = Arc::new(File {
						path,
						finished: Mutex::new(Some(Finished::Failed(format!("{err:#}")))),
					});
					self.files.lock().unwrap().push(failed);
					return Err(err);
				}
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
		};
		let mut export = mp4::Export::new(self.program.clone(), listing).with_delay(
			moq_mux::container::Delay::default()
				.with_min(if continued { MAX_DELAY } else { Duration::ZERO })
				.with_max(MAX_DELAY),
		);
		let mut wrote = false;
		let mut read = Ok(());
		let mut write_failed = false;
		let mut stopping = false;
		loop {
			if !stopping && *stop.borrow() {
				stopping = true;
				export.stop();
			}
			let next = tokio::select! {
				next = export.next() => next,
				() = stopped(&mut stop), if !stopping => continue,
				() = changed_to_true(&mut close), if !stopping && !*close.borrow() => continue,
			};
			match next {
				Ok(Some(bytes)) => {
					wrote = true;
					if let Err(err) = file.write_all(&bytes).await {
						read = Err(anyhow::Error::from(err).context("writing the recording"));
						write_failed = true;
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
		let finish = if !write_failed {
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
}

impl Stream for Listing {
	type Ext = ();

	fn poll_next(&mut self, waiter: &kio::Waiter) -> Poll<moq_mux::Result<Option<moq_json::Timed<hang::Catalog>>>> {
		if *self.replaced.borrow() {
			return Poll::Ready(Ok(None));
		}
		let closing = *self.closing.borrow();
		loop {
			let snapshot =
				match self.catalog.poll_next(waiter) {
					Poll::Ready(snapshot) => snapshot?,
					Poll::Pending => {
						if closing
							&& self.last.as_ref().is_some_and(|last| {
								last.video.renditions.is_empty() && last.audio.renditions.is_empty()
							}) {
							return Poll::Ready(Ok(None));
						}
						return Poll::Pending;
					}
				};
			let Some(moq_json::Timed { value: snapshot, at }) = snapshot else {
				return Poll::Ready(Ok(None));
			};
			let listing = largest_video(snapshot);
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
				let video = replaced(&last.video.renditions, &listing.video.renditions);
				let audio = replaced(&last.audio.renditions, &listing.audio.renditions);
				let mut tail = last.clone();
				if !video {
					tail.video.renditions.clear();
				}
				if !audio {
					tail.audio.renditions.clear();
				}
				self.replaced.send_replace(true);
				return Poll::Ready(Ok(Some(moq_json::Timed::new(tail, at))));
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

/// Keep the largest video rendition at the highest preference. If a bandwidth
/// grant disables it for viewers, the recording keeps the same track so its
/// pictures can resume there.
fn largest_video(mut media: hang::Catalog) -> hang::Catalog {
	let pixels = |config: &hang::catalog::VideoConfig| {
		u64::from(config.coded_width.unwrap_or(0)) * u64::from(config.coded_height.unwrap_or(0))
	};
	let largest = media
		.video
		.renditions
		.iter()
		.max_by_key(|(_, config)| (config.preference, pixels(config)))
		.map(|(name, _)| name.clone());
	media.video.renditions.retain(|name, _| Some(name) == largest.as_ref());
	for config in media.video.renditions.values_mut() {
		config.enabled = true;
	}
	media
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
	let _ = stop.wait_for(|stop| *stop).await;
}

async fn changed_to_true(close: &mut watch::Receiver<bool>) {
	let _ = close.wait_for(|close| *close).await;
}

#[cfg(test)]
mod tests {
	use bytes::Bytes;
	use mp4_atom::DecodeMaybe;

	use super::*;

	const RATE: u32 = 48_000;
	const PERIOD: Duration = Duration::from_millis(10);

	struct Tone {
		audio: moq_audio::encode::Producer,
	}

	impl Tone {
		fn new(broadcast: &mut moq_net::broadcast::Producer, catalog: moq_mux::catalog::Producer) -> Self {
			let mut input = moq_audio::encode::Input::new(RATE, moq_audio::Layout::Stereo);
			input.format = moq_audio::Format::F32;
			let mut options = moq_audio::encode::Options::default();
			options.config = moq_audio::encode::Config::from_input(moq_audio::encode::Codec::Opus, &input);
			let audio = moq_audio::encode::Producer::new(broadcast, catalog, input, &options).unwrap();
			Self { audio }
		}

		fn finish(self) {
			drop(self.audio.finish().unwrap());
		}

		fn write(&mut self, at: Duration) {
			let frames = (u128::from(RATE) * PERIOD.as_nanos() / 1_000_000_000) as usize;
			let start = at.as_secs_f32();
			let data: Vec<u8> = (0..frames)
				.map(|frame| (start + frame as f32 / RATE as f32) * 440.0 * std::f32::consts::TAU)
				.flat_map(|phase| [phase.sin() * 0.5; 2])
				.flat_map(f32::to_le_bytes)
				.collect();
			let timestamp = moq_net::Timestamp::try_from(at).unwrap();
			self.audio
				.write(&moq_audio::Frame::new(timestamp, Bytes::from(data)))
				.unwrap();
		}
	}

	struct Studio {
		origin: moq_net::origin::Producer,
		publication: moq_net::origin::Route,
		catalog: moq_mux::catalog::Producer,
		program: Option<Tone>,
		played: Duration,
	}

	impl Studio {
		fn new() -> Self {
			let origin = moq_tokio::origin::spawn();
			let publication = origin.route("studio", moq_net::origin::RouteOptions::hidden()).unwrap();
			let mut broadcast = publication.broadcast().clone();
			let config = moq_mux::catalog::Config::default().with_catalog(Default::default());
			let catalog = moq_mux::catalog::Producer::new(&mut broadcast, config).unwrap();
			let program = Some(Tone::new(&mut broadcast, catalog.clone()));
			publication.announce().unwrap();
			Self {
				origin,
				publication,
				catalog,
				program,
				played: Duration::ZERO,
			}
		}

		fn recorder(&self, dir: &Path) -> Recorder {
			let program = moq_mux::Source::new(self.origin.consume(), self.publication.broadcast().consume());
			Recorder::new(Inputs { program }, dir, Path::new("show.toml")).unwrap()
		}

		fn replace_program(&mut self) {
			let mut broadcast = self.publication.broadcast().clone();
			let old = self.catalog.snapshot().audio.renditions;
			let tone = Tone::new(&mut broadcast, self.catalog.clone());
			self.program.replace(tone).unwrap().finish();
			self.catalog
				.mutate(
					|root| root.audio.renditions.retain(|track, _| !old.contains_key(track)),
					None,
				)
				.unwrap();
		}

		fn end_program(&mut self) {
			let old = self.catalog.snapshot().audio.renditions;
			self.program.take().unwrap().finish();
			self.catalog
				.mutate(
					|root| root.audio.renditions.retain(|track, _| !old.contains_key(track)),
					None,
				)
				.unwrap();
		}

		async fn play(&mut self, duration: Duration) {
			let end = self.played + duration;
			while self.played < end {
				self.write();
				kio::clock::sleep(PERIOD).await;
			}
		}

		fn burst(&mut self, duration: Duration) {
			let end = self.played + duration;
			while self.played < end {
				self.write();
			}
		}

		fn write(&mut self) {
			if let Some(program) = &mut self.program {
				program.write(self.played);
			}
			self.played += PERIOD;
		}
	}

	fn tracks(path: &Path) -> Vec<(String, Duration)> {
		let data = std::fs::read(path).unwrap();
		let mut cursor = std::io::Cursor::new(data.as_slice());
		let mut tracks = Vec::new();
		while let Some(atom) = mp4_atom::Any::decode_maybe(&mut cursor).unwrap() {
			if let mp4_atom::Any::Moov(moov) = atom {
				for trak in moov.trak {
					let mdhd = trak.mdia.mdhd;
					let duration = Duration::from_secs_f64(mdhd.duration as f64 / f64::from(mdhd.timescale));
					tracks.push((trak.mdia.hdlr.handler.to_string(), duration));
				}
			}
		}
		tracks
	}

	fn about(duration: Duration, expected: Duration) -> bool {
		duration.abs_diff(expected) <= Duration::from_millis(100)
	}

	#[tokio::test(start_paused = true)]
	async fn records_a_program_until_stopped() {
		let dir = tempfile::tempdir().unwrap();
		let mut studio = Studio::new();
		let recorder = studio.recorder(dir.path());
		recorder.start().unwrap();
		studio.play(Duration::from_secs(1)).await;
		recorder.finish().await;

		let status = recorder.status().unwrap();
		assert!(status.stopping && status.done);
		let [file] = status.files.as_slice() else {
			panic!("{} files", status.files.len())
		};
		assert_eq!(file.finished, Some(Finished::Saved));
		let [(handler, duration)] = tracks(&file.path).try_into().unwrap();
		assert_eq!(handler, "soun");
		assert!(about(duration, Duration::from_secs(1)), "{duration:?}");
	}

	#[tokio::test(start_paused = true)]
	async fn a_replaced_program_goes_on_in_another_file() {
		let dir = tempfile::tempdir().unwrap();
		let mut studio = Studio::new();
		let recorder = studio.recorder(dir.path());
		recorder.start().unwrap();
		studio.play(Duration::from_secs(1)).await;
		studio.replace_program();
		studio.play(Duration::from_secs(2)).await;
		recorder.finish().await;

		let status = recorder.status().unwrap();
		assert_eq!(status.files.len(), 2);
		for (file, expected) in status.files.iter().zip([1, 2]) {
			assert_eq!(file.finished, Some(Finished::Saved), "{}", file.path.display());
			let [(handler, duration)] = tracks(&file.path).try_into().unwrap();
			assert_eq!(handler, "soun");
			assert!(about(duration, Duration::from_secs(expected)), "{duration:?}");
		}
	}

	#[tokio::test(start_paused = true)]
	async fn a_continued_file_keeps_media_published_during_rollover() {
		let dir = tempfile::tempdir().unwrap();
		let mut studio = Studio::new();
		let recorder = studio.recorder(dir.path());
		recorder.start().unwrap();
		studio.play(Duration::from_secs(1)).await;
		studio.replace_program();
		studio.burst(Duration::from_secs(1));
		studio.play(Duration::from_secs(1)).await;
		recorder.finish().await;

		let status = recorder.status().unwrap();
		let [first, second] = status.files.as_slice() else {
			panic!("{} files", status.files.len())
		};
		let [(_, first)] = tracks(&first.path).try_into().unwrap();
		let [(_, second)] = tracks(&second.path).try_into().unwrap();
		assert!(about(first, Duration::from_secs(1)), "{first:?}");
		assert!(about(second, Duration::from_secs(2)), "{second:?}");
	}

	#[tokio::test(start_paused = true)]
	async fn a_closed_empty_program_finishes() {
		let dir = tempfile::tempdir().unwrap();
		let mut studio = Studio::new();
		studio.end_program();
		let recorder = studio.recorder(dir.path());
		recorder.start().unwrap();
		recorder.close();
		kio::clock::timeout(Duration::from_secs(5), recorder.done())
			.await
			.expect("closing wakes the recording");
		let status = recorder.status().unwrap();
		let [file] = status.files.as_slice() else {
			panic!("wrong file count")
		};
		assert_eq!(file.finished, Some(Finished::Empty));
	}

	#[tokio::test(start_paused = true)]
	async fn a_closed_recorder_starts_nothing() {
		let dir = tempfile::tempdir().unwrap();
		let studio = Studio::new();
		let recorder = studio.recorder(dir.path());
		recorder.close();
		assert_eq!(recorder.start().unwrap_err().to_string(), "the studio is closing");
		assert!(recorder.status().is_none());
	}

	#[tokio::test(start_paused = true)]
	async fn an_empty_recording_is_removed() {
		let dir = tempfile::tempdir().unwrap();
		let studio = Studio::new();
		let recorder = studio.recorder(dir.path());
		recorder.start().unwrap();
		recorder.finish().await;
		let status = recorder.status().unwrap();
		let [file] = status.files.as_slice() else {
			panic!("wrong file count")
		};
		assert_eq!(file.finished, Some(Finished::Empty));
		assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
	}

	#[test]
	fn the_program_recording_keeps_the_largest_enabled_rendition() {
		let video = |width: u32, height: u32, enabled: bool| {
			let mut config =
				hang::catalog::VideoConfig::new("avc3.42c01f".parse::<hang::catalog::VideoCodec>().unwrap());
			config.coded_width = Some(width);
			config.coded_height = Some(height);
			config.enabled = enabled;
			config
		};
		let mut media: hang::Catalog = Default::default();
		media.video.renditions.insert("0.avc3".into(), video(960, 540, true));
		media.video.renditions.insert("1.avc3".into(), video(1920, 1080, false));
		let mut tall = video(1080, 1920, true);
		tall.preference = -1;
		media.video.renditions.insert("0a.avc3".into(), tall);
		media.audio.renditions.insert(
			"audio".into(),
			hang::catalog::AudioConfig::new(hang::catalog::AudioCodec::Opus, 48_000, 2),
		);
		let recorded = largest_video(media);
		assert_eq!(
			recorded.video.renditions.keys().collect::<Vec<_>>(),
			&[&"1.avc3".to_string()]
		);
		assert!(recorded.video.renditions["1.avc3"].enabled);
		assert_eq!(recorded.audio.renditions.len(), 1);
	}

	#[test]
	fn a_rendition_pointed_at_another_track_is_replaced() {
		let audio = |track: Option<&str>, bitrate: Option<u64>| {
			let mut config = hang::catalog::AudioConfig::new(hang::catalog::AudioCodec::Opus, 48_000, 2);
			config.track = track.map(str::to_string);
			config.bitrate = bitrate;
			std::collections::BTreeMap::from([("audio".to_string(), config)])
		};
		assert!(!replaced(&audio(None, None), &audio(None, Some(64_000))));
		assert!(!replaced(&audio(None, None), &audio(Some("audio"), None)));
		assert!(replaced(&audio(Some("first"), None), &audio(Some("second"), None)));
		assert!(replaced(&audio(None, None), &std::collections::BTreeMap::new()));
		assert!(!replaced(&std::collections::BTreeMap::new(), &audio(None, None)));
	}
}
