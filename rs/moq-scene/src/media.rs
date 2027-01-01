//! Each play demuxes into its own short-lived local broadcast. Replays
//! share the open file and MP4 index, never a cursor or compressed packets.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
#[cfg(test)]
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use bytes::Bytes;
use hang::catalog::{AudioConfig, PRIORITY, Reference, VideoConfig};
use kio::clock::Instant;
use moq_mux::catalog::hang::Wire;
use moq_mux::container::{Frame, mp4};
use moq_mux::import::ContainerFormat;

use crate::AssetPath;
use crate::Error;

/// Read one audio group ahead of the next, as in moq-mux's MP4 import.
const AUDIO_GROUP: Duration = Duration::from_secs(1);
const AHEAD: Duration = AUDIO_GROUP.saturating_mul(2);
/// The default capacity of std::io::BufReader. Read at most this much
/// between checks for cancellation, or through one full indexed sample.
const BATCH: usize = 8192;
/// moq-mux's streaming MP4 importer accepts a single sample up to 32 MiB
/// and stages up to 64 MiB before the index (container/fmp4/mod.rs).
/// Apply the same sample limit and use the staging budget for the local
/// packet cache. A live group's own rolling tail is 32 MiB in moq-net
/// (model/group.rs, MAX_CACHE_BYTES), even for an endless GOP.
const SAMPLE: u32 = 32 * 1024 * 1024;
const CACHE: u64 = 64 * 1024 * 1024;
/// The shortest moq-net's pool has. [`Stream::reclaim`] decides when it sweeps,
/// so this only keeps two sweeps from counting as one.
const EXPIRY: Duration = Duration::from_millis(100);

/// A seekable file. Only blocking pool jobs take these locks. A cancelled
/// read can finish after a cue, so every read supplies its own position.
#[derive(Clone)]
pub(crate) enum Input {
	Indexed(Arc<Mutex<mp4::Reader<File>>>),
	Stream(Arc<Mutex<File>>, ContainerFormat),
}

/// One play from the start, including the first window for file inspection.
pub(crate) struct Clip {
	pub input: Input,
	pub video: Option<(String, VideoConfig)>,
	pub audio: Option<(String, AudioConfig)>,
	/// How far playback has read each. The cache keeps what it has not, up to
	/// its budget.
	pub video_read: Progress,
	pub audio_read: Progress,
	pub stream: Box<Stream>,
}

/// How far into the file a track's decoder has come, in nanoseconds.
#[derive(Clone, Default)]
pub(crate) struct Progress(Arc<AtomicU64>);

impl Progress {
	/// The track has decoded to `at`, so it has read every packet before.
	pub fn reached(&self, at: Duration) {
		let nanos = u64::try_from(at.as_nanos()).unwrap_or(u64::MAX);
		self.0.store(nanos, Ordering::Relaxed);
	}

	/// The track has decoded to its end.
	pub fn finished(&self) {
		self.reached(Duration::MAX);
	}

	fn get(&self) -> Duration {
		Duration::from_nanos(self.0.load(Ordering::Relaxed))
	}
}

pub(crate) struct Stream {
	broadcast: moq_net::broadcast::Producer,
	catalog: moq_mux::catalog::Producer,
	import: Import,
	keep: Vec<(moq_net::track::Consumer, u64)>,
	latest: Duration,
	/// How far each played track has been read.
	reads: Vec<Progress>,
	/// The `latest` the cache was last swept at.
	swept: Duration,
}

enum Import {
	Indexed {
		reader: Arc<Mutex<mp4::Reader<File>>>,
		outputs: Vec<Output>,
		done: Vec<Done>,
	},
	Stream {
		file: Arc<Mutex<File>>,
		offset: u64,
		demuxer: moq_mux::import::Demuxer,
		headers: Vec<Headers>,
	},
	// Keep the tracks readable until both decoders have drained.
	Finished {
		_tracks: moq_mux::import::container::Finished,
	},
}

#[expect(dead_code, reason = "holding the producers keeps the tracks readable")]
enum Done {
	Video(moq_mux::container::Finished<Wire, VideoConfig>),
	Audio(moq_mux::container::Finished<Wire, AudioConfig>),
}

impl Clip {
	#[cfg(test)]
	pub fn open(path: &Path) -> Result<Self, Error> {
		let file = File::open(path).map_err(|err| Error::Media(format!("{}: {err}", path.display())))?;
		Self::inspect(file, &path.display().to_string(), || false)
	}

	fn inspect(mut file: File, asset: &str, cancelled: impl Fn() -> bool) -> Result<Self, Error> {
		let failed = |err: String| Error::Media(format!("{asset}: {err}"));
		let metadata = file.metadata().map_err(|err| failed(err.to_string()))?;
		if !metadata.is_file() {
			return Err(failed("not a regular file".into()));
		}
		let format = container(&mut file).map_err(failed)?;
		let input = match format {
			ContainerFormat::Mp4 => {
				let reader = mp4::Reader::new(file).map_err(|err| failed(err.to_string()))?;
				validate(&reader, metadata.len()).map_err(failed)?;
				Input::Indexed(Arc::new(Mutex::new(reader)))
			}
			format => Input::Stream(Arc::new(Mutex::new(file)), format),
		};
		input.start(cancelled).map_err(|err| failed(err.to_string()))
	}

	pub async fn load(file: File, asset: AssetPath) -> Result<Self, Error> {
		let asset = asset.to_string();
		let (loading, _interest) = tokio::sync::oneshot::channel::<()>();
		blocking(move || Self::inspect(file, &asset, || loading.is_closed())).await
	}

	pub fn consume(&self) -> moq_net::broadcast::Consumer {
		self.stream.broadcast.consume()
	}
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
	tokio::task::spawn_blocking(work)
		.await
		.map_err(|err| Error::Media(err.to_string()))?
}

impl Input {
	pub async fn replay(&self) -> Result<Clip, Error> {
		let input = self.clone();
		let (loading, _interest) = tokio::sync::oneshot::channel::<()>();
		blocking(move || input.start(|| loading.is_closed())).await
	}

	fn start(self, cancelled: impl Fn() -> bool) -> Result<Clip, Error> {
		let mut info = moq_net::broadcast::Info::new();
		// Apply byte pressure only between writes, when the groups
		// playback still needs can be pinned against eviction.
		info.pool = moq_net::cache::Pool::new(moq_net::cache::Config::default().with_expiry(EXPIRY));
		let mut broadcast = info.produce();
		// Track freshness is independent of cache eviction. A file has no
		// live edge to catch up to. A slow decoder open must never skip the
		// first packets, even if it takes longer than hang's default max age.
		let config = moq_mux::catalog::Config::default().with_max_age(None);
		let catalog = moq_mux::catalog::Producer::new(&mut broadcast, config)?;
		let import = match &self {
			Self::Indexed(reader) => {
				let outputs = reader
					.lock()
					.unwrap()
					.tracks()
					.iter()
					.enumerate()
					// Empty tracks have no first sample to prime a decoder.
					.filter(|(_, track)| !track.samples.is_empty())
					.map(|(index, track)| Output::new(&broadcast, &catalog, index, track))
					.collect::<Result<_, _>>()?;
				Import::Indexed {
					reader: reader.clone(),
					outputs,
					done: Vec::new(),
				}
			}
			Self::Stream(file, format) => {
				let init = moq_mux::import::ContainerInit::new(*format, Bytes::new());
				Import::Stream {
					file: file.clone(),
					offset: 0,
					demuxer: moq_mux::import::Demuxer::new(broadcast.clone(), catalog.reserve(), &init)?,
					headers: Vec::new(),
				}
			}
		};
		let mut stream = Box::new(Stream {
			broadcast,
			catalog,
			import,
			keep: Vec::new(),
			latest: Duration::ZERO,
			reads: Vec::new(),
			swept: Duration::ZERO,
		});
		// Wait for the importer's initial reservation to resolve. A TS
		// recording can have several seconds of sound before the first SPS
		// configures its video. A snapshot alone may still be incomplete.
		let mut announced = stream.broadcast.consume().track(hang::Catalog::DEFAULT_NAME)?;
		while matches!(stream.import, Import::Stream { .. })
			&& !matches!(announced.poll_largest(&kio::Waiter::noop()), Poll::Ready(Some(_)))
		{
			stream.check_startup()?;
			// A blocking job can outlive its caller. Stop scanning even if
			// the file has endless padding and no timestamp to pace by.
			if cancelled() {
				return Err(Error::Media("playback cancelled".into()));
			}
			stream = stream.advance()?;
		}
		stream.check_startup()?;
		let listed = stream.catalog.snapshot();
		let video = crate::source::pick(listed.video.enabled())?;
		let audio = crate::source::pick(listed.audio.enabled())?;
		if video.is_none() && audio.is_none() {
			return Err(Error::Media("it holds no video or audio the studio plays".into()));
		}
		let (video_read, audio_read) = (Progress::default(), Progress::default());
		let mut keep = |name: &str, read: &Progress| -> Result<(), Error> {
			stream.keep.push((stream.broadcast.consume().track(name)?, 0));
			stream.reads.push(read.clone());
			Ok(())
		};
		if let Some((id, config)) = &video {
			keep(Reference::track(config, id), &video_read)?;
		}
		if let Some((id, config)) = &audio {
			keep(Reference::track(config, id), &audio_read)?;
		}
		Ok(Clip {
			input: self,
			video,
			audio,
			video_read,
			audio_read,
			stream,
		})
	}
}

impl Stream {
	fn finished(&self) -> bool {
		match &self.import {
			Import::Indexed { outputs, .. } => outputs.is_empty(),
			Import::Stream { .. } => false,
			Import::Finished { .. } => true,
		}
	}

	// Before the first handoff no group is safe to evict. Charge all the
	// input, including packets the pool would already have reclaimed.
	fn check_startup(&self) -> Result<(), Error> {
		if self.broadcast.info().pool.charged() > CACHE {
			return Err(Error::Media("more than 64 MiB before playback can start".into()));
		}
		Ok(())
	}

	/// During startup, drive only reads that wait for local packets. Stop
	/// between access units while the codec worker decodes. A slow first
	/// picture cannot race a cached file to the startup budget, and a
	/// decoder that reorders can request as many units as it needs.
	pub async fn prime<T, E: Into<Error>>(
		mut self: Box<Self>,
		read: impl Future<Output = Result<T, E>>,
	) -> Result<(Box<Self>, T), Error> {
		let mut read = std::pin::pin!(read);
		while !self.finished() {
			if let Poll::Ready(result) = kio::Waiter::noop().poll_future(read.as_mut()) {
				return Ok((self, result.map_err(Into::into)?));
			}
			self = blocking(move || self.advance()).await?;
			self.check_startup()?;
		}
		Ok((self, read.await.map_err(Into::into)?))
	}

	pub async fn pump(self: Box<Self>, begin: Instant, first: Duration) -> Result<Box<Self>, Error> {
		self.read_ahead(begin, first, CACHE).await
	}

	async fn read_ahead(mut self: Box<Self>, begin: Instant, first: Duration, budget: u64) -> Result<Box<Self>, Error> {
		let mut window = Window::default();
		while !self.finished() {
			let charged = self.broadcast.info().pool.charged();
			let (through, rotate) = window.through(self.latest, charged, budget);
			kio::clock::sleep_until(begin.saturating_add(through.saturating_sub(first))).await;
			self.reclaim(rotate.then_some(budget));
			self = blocking(move || self.advance()).await?;
		}
		// The tracks must live until both decoders have drained.
		Ok(self)
	}

	fn reclaim(&mut self, budget: Option<u64>) {
		let pool = &self.broadcast.info().pool;
		// A sweep expires only what an earlier one saw, which goes no later
		// than `latest` then. Wait for every decoder to have read past that,
		// however far behind the clock, as even a pin would not keep a group it
		// has yet to read. One can stamp its output a little off its packets,
		// so leave it some room.
		let read = self.reads.iter().map(Progress::get).min().unwrap_or_default();
		if read > self.swept.saturating_add(AUDIO_GROUP) {
			pool.poll(kio::clock::now(), &kio::Waiter::noop());
			self.swept = self.latest;
		}
		let Some(budget) = budget else { return };
		// The preceding half has played. Keep its last (possibly still
		// open) group and everything since. Recency alone would favor
		// recently decoded groups over unread ones.
		if pool.used() > budget {
			let pins: Option<Vec<_>> = self.keep.iter().map(|(track, from)| track.pin(*from..)).collect();
			if let Some(_pins) = pins {
				pool.resize(budget);
				pool.resize(None);
			}
		}
		for (track, from) in &mut self.keep {
			if let Poll::Ready(Some(at)) = track.poll_largest(&kio::Waiter::noop()) {
				*from = at.group;
			}
		}
	}

	/// One bounded batch. Even a file full of padding or identical stamps
	/// yields to cancellation between reads.
	fn advance(mut self: Box<Self>) -> Result<Box<Self>, Error> {
		self.import = self.import.read(&self.broadcast, &self.catalog, &mut self.latest)?;
		Ok(self)
	}
}

/// Read the local track and submit to the same codec worker used by
/// moq-video's network consumer. Keeping the two waits separate lets
/// startup distinguish a missing packet from a busy decoder.
pub(crate) struct Pictures {
	track: moq_mux::container::Consumer<Wire>,
	decoder: moq_video::decode::Sink,
	ended: bool,
	recover: bool,
	floor: Option<moq_net::Timestamp>,
}

impl Pictures {
	pub async fn new(
		broadcast: &moq_net::broadcast::Consumer,
		id: &str,
		config: &VideoConfig,
		output: moq_video::Output,
	) -> Result<Self, Error> {
		let mut options = moq_video::decode::Config::default();
		options.output = output;
		let decoder = moq_video::decode::Sink::open(config, &options).await?;
		let subscription = moq_net::track::Subscription::default().with_ranges([moq_net::track::Start::Oldest.into()]);
		let subscriber = broadcast
			.track(Reference::track(config, id))?
			.subscribe(subscription)
			.await?;
		Ok(Self {
			track: moq_mux::container::Consumer::new(subscriber, Wire::try_from(config)?),
			decoder,
			ended: false,
			recover: true,
			floor: None,
		})
	}

	pub async fn first(&mut self, mut stream: Box<Stream>) -> Result<(Box<Stream>, Option<moq_video::Frame>), Error> {
		loop {
			let (next, packet) = stream.prime(self.track.read()).await?;
			stream = next;
			self.submit(packet).await?;
			let picture = self.decoder.receive()?;
			if picture.is_some() || self.ended {
				return Ok((stream, picture));
			}
		}
	}

	pub async fn next(&mut self) -> Result<Option<moq_video::Frame>, Error> {
		loop {
			let picture = self.decoder.receive()?;
			if picture.is_some() || self.ended {
				return Ok(picture);
			}
			let packet = self.track.read().await?;
			self.submit(packet).await?;
		}
	}

	async fn submit(&mut self, packet: Option<moq_mux::container::Read>) -> Result<(), Error> {
		use moq_mux::container::Read;
		match packet {
			Some(Read::Frame { frame, .. }) => {
				// As in moq-video, skip leading pictures that reference
				// frames from before the initial or recovery keyframe.
				if frame.keyframe {
					self.floor = self.recover.then_some(frame.timestamp);
					self.recover = false;
				}
				if self.floor.is_none_or(|floor| frame.timestamp >= floor) {
					self.decoder
						.decode(frame.payload, frame.timestamp, frame.keyframe)
						.await?;
				}
			}
			Some(Read::Gap { .. }) => {
				self.decoder.flush().await?;
				self.recover = true;
			}
			Some(Read::End { .. }) => self.decoder.flush().await?,
			Some(_) => {}
			None => {
				self.decoder.flush().await?;
				self.ended = true;
			}
		}
		Ok(())
	}
}

/// Bound the reader by time and by bytes. Let it fill one half of a
/// group's live tail while the other plays. At each half-window boundary
/// wait until playback has taken the preceding half before reading again.
/// Cumulative charges include metadata, even after cache eviction.
#[derive(Default)]
struct Window {
	charged: u64,
	previous: Duration,
}

impl Window {
	fn through(&mut self, latest: Duration, charged: u64, budget: u64) -> (Duration, bool) {
		let through = latest.saturating_sub(AHEAD);
		// Half the 32 MiB live tail, one quarter of the 64 MiB budget.
		if charged - self.charged < budget / 4 {
			return (through, false);
		}
		self.charged = charged;
		let previous = std::mem::replace(&mut self.previous, latest);
		(through.max(previous), true)
	}
}

impl Import {
	fn read(
		mut self,
		broadcast: &moq_net::broadcast::Producer,
		catalog: &moq_mux::catalog::Producer,
		latest: &mut Duration,
	) -> Result<Self, Error> {
		match &mut self {
			Import::Stream {
				file,
				offset,
				demuxer,
				headers,
			} => {
				let mut buffer = [0; BATCH];
				let read = {
					let mut file = file.lock().unwrap();
					file.seek(SeekFrom::Start(*offset)).map_err(io)?;
					fill(&mut *file, &mut buffer).map_err(io)?
				};
				*offset += read as u64;
				demuxer.decode(&buffer[..read])?;
				if headers.len() < 2 {
					let listed = catalog.snapshot();
					let mut watch = |name: &str| -> Result<(), Error> {
						if !headers.iter().any(|h| h.track.name() == name) {
							headers.push(Headers::new(&broadcast.consume(), name)?);
						}
						Ok(())
					};
					if let Some((id, config)) = listed.video.enabled().next() {
						watch(Reference::track(config, id))?;
					}
					if let Some((id, config)) = listed.audio.enabled().next() {
						watch(Reference::track(config, id))?;
					}
				}
				for header in headers {
					header.scan(latest)?;
				}
				if read < buffer.len() {
					let Self::Stream { demuxer, .. } = self else {
						unreachable!()
					};
					return Ok(Self::Finished {
						_tracks: demuxer.finish()?,
					});
				}
			}
			Import::Indexed { reader, outputs, done } => {
				let mut reader = reader.lock().unwrap();
				// Keep decode order within a track, interleave tracks by
				// their next timestamp even when stored separately on disk.
				let mut bytes = 0;
				loop {
					let next = outputs
						.iter()
						.enumerate()
						.map(|(index, output)| {
							let track = &reader.tracks()[output.index];
							(index, track.samples[output.next], track.timescale, track.samples.len())
						})
						.min_by_key(|(_, sample, scale, _)| {
							i128::from(sample.dts) * 1_000_000_000 / i128::from(scale.as_u64())
						});
					let Some((index, sample, scale, count)) = next else {
						break;
					};
					let at = sample.timestamp(scale).map_err(moq_video::Error::from)?;
					*latest = (*latest).max(Duration::try_from(at).map_err(moq_video::Error::from)?);
					let mut frame = Frame::new(at, reader.read(&sample)?);
					if sample.duration > 0 {
						frame.duration = Some(
							moq_net::Timestamp::new(sample.duration.into(), scale).map_err(moq_video::Error::from)?,
						);
					}
					outputs[index].write(frame, sample, scale)?;
					if outputs[index].next == count {
						// The shorter decoder can drain immediately, even
						// if the other track still has minutes to play.
						done.push(outputs.swap_remove(index).finish()?);
					}
					bytes += sample.size;
					if bytes >= BATCH as u32 {
						break;
					}
				}
			}
			Import::Finished { .. } => unreachable!("already finished"),
		}
		Ok(self)
	}
}

fn io(err: std::io::Error) -> Error {
	Error::Media(err.to_string())
}

/// Read only headers to pace the incremental importers even on variable
/// bitrate input. A partially written frame is readable by its header.
struct Headers {
	track: moq_net::meta::Ordered,
	group: Option<moq_net::meta::Group>,
}

impl Headers {
	fn new(broadcast: &moq_net::broadcast::Consumer, name: &str) -> Result<Self, Error> {
		let subscription = moq_net::track::Subscription::default().with_ranges([moq_net::track::Start::Oldest.into()]);
		let Poll::Ready(track) = broadcast
			.meta(name)?
			.subscribe(subscription)
			.poll_ok(&kio::Waiter::noop())
		else {
			return Err(Error::Media(format!("no local track for {name}")));
		};
		Ok(Self {
			track: track?.ordered(),
			group: None,
		})
	}

	fn scan(&mut self, latest: &mut Duration) -> Result<(), Error> {
		let now = kio::Waiter::noop();
		loop {
			if self.group.is_none() {
				let Poll::Ready(Some(group)) = self.track.poll_next_group(&now)? else {
					return Ok(());
				};
				self.group = Some(group);
			}
			let group = self.group.as_mut().unwrap();
			match group.poll_next_header(&now)? {
				Poll::Ready(Some(frame)) => {
					*latest = (*latest).max(Duration::try_from(frame.timestamp).map_err(moq_video::Error::from)?)
				}
				Poll::Ready(None) => self.group = None,
				Poll::Pending => return Ok(()),
			}
		}
	}
}

/// Validate the seekable index before publishing any part of the file.
fn validate(reader: &mp4::Reader<File>, len: u64) -> Result<(), String> {
	let tracks = reader.tracks();
	// A file's extra thumbnail track may be skipped, but not its only video.
	let video = tracks.iter().any(|track| matches!(track.config, mp4::Config::Video(_)));
	let audio = tracks.iter().any(|track| matches!(track.config, mp4::Config::Audio(_)));
	for (handler, kind, played) in [(b"vide", "video", video), (b"soun", "sound", audio)] {
		if !played && let Some(skipped) = reader.skipped().iter().find(|skipped| skipped.handler == *handler) {
			return Err(format!("its {kind} is not read: {}", skipped.error));
		}
	}
	// Samples may overlap, so a small file could otherwise list far more than
	// it holds, and each is copied.
	let listed: u64 = tracks
		.iter()
		.flat_map(|track| &track.samples)
		.map(|sample| u64::from(sample.size))
		.sum();
	if listed > len {
		return Err("its samples overlap".into());
	}

	if tracks.iter().flat_map(|t| &t.samples).any(|s| s.size > SAMPLE) {
		return Err("a sample exceeds 32 MiB".into());
	}
	Ok(())
}

struct Output {
	index: usize,
	next: usize,
	track: Track,
}

enum Track {
	Video(moq_mux::container::Producer<Wire, VideoConfig>),
	Audio(moq_mux::container::Producer<Wire, AudioConfig>, Option<u64>),
}

impl Output {
	fn new(
		broadcast: &moq_net::broadcast::Producer,
		catalog: &moq_mux::catalog::Producer,
		index: usize,
		track: &mp4::Track,
	) -> Result<Self, Error> {
		let track = match &track.config {
			mp4::Config::Video(config) => {
				let output = broadcast.unique_track(".mp4-v", catalog.track_info(PRIORITY.video));
				Track::Video(catalog.video(output, Wire::try_from(config)?, config.clone())?)
			}
			mp4::Config::Audio(config) => {
				let output = broadcast.unique_track(".mp4-a", catalog.track_info(PRIORITY.audio));
				Track::Audio(catalog.audio(output, Wire::try_from(config)?, config.clone())?, None)
			}
			_ => return Err(Error::Media("it holds a track the studio does not know".into())),
		};
		Ok(Self { index, next: 0, track })
	}

	fn finish(self) -> Result<Done, Error> {
		Ok(match self.track {
			Track::Video(track) => Done::Video(track.finish()?),
			Track::Audio(track, _) => Done::Audio(track.finish()?),
		})
	}

	fn write(&mut self, frame: Frame, sample: mp4::Sample, scale: moq_net::Timescale) -> Result<(), Error> {
		match &mut self.track {
			Track::Video(output) => output.write(frame.with_keyframe(sample.keyframe))?,
			Track::Audio(output, group) => {
				let span = AUDIO_GROUP.as_secs() * scale.as_u64();
				let opens = group.is_none_or(|start| sample.pts.saturating_sub(start) >= span);
				if opens {
					*group = Some(sample.pts);
				}
				output.write(frame.with_keyframe(opens))?;
			}
		};
		self.next += 1;
		Ok(())
	}
}

/// The containers a media file may be in, as moq-mux reads them.
const READ: &str = "MP4, MKV or WebM, MPEG-TS, or FLV";

/// Which container `file` is in, by its first bytes, reading nothing else.
pub(crate) fn container(file: &mut impl Read) -> Result<ContainerFormat, String> {
	const TS_PACKET: usize = 188;
	let mut head = [0; TS_PACKET + 1];
	let read = fill(file, &mut head).map_err(|err| err.to_string())?;
	let bytes = &head[..read];
	if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
		return Ok(ContainerFormat::Mkv);
	}
	if bytes.starts_with(b"FLV") {
		return Ok(ContainerFormat::Flv);
	}
	if bytes.first() == Some(&0x47) && bytes.get(TS_PACKET) == Some(&0x47) {
		return Ok(ContainerFormat::Ts);
	}
	if bytes.get(4..8) == Some(b"ftyp") {
		// Only inspect brands inside the file type box. Skip its minor
		// version, and account for an extended box length.
		let short = || "incomplete file type box".to_string();
		let (header, size) = match u32::from_be_bytes(bytes[..4].try_into().unwrap()) {
			0 => (8, bytes.len()),
			1 => {
				let size = u64::from_be_bytes(bytes.get(8..16).ok_or_else(short)?.try_into().unwrap());
				(16, size.min(bytes.len() as u64) as usize)
			}
			size => (8, (size as usize).min(bytes.len())),
		};
		let brands = bytes
			.get(header..size)
			.filter(|data| data.len() >= 8)
			.ok_or_else(short)?;
		let (brands, _) = brands.as_chunks::<4>();
		for brand in std::iter::once(&brands[0]).chain(&brands[2..]) {
			let image = match brand {
				b"avif" | b"avis" => "AVIF",
				b"heic" | b"heix" => "HEIC",
				b"mif1" | b"msf1" => "HEIF",
				_ => continue,
			};
			return Err(format!(
				"unsupported {image} image. The studio shows PNG or JPEG stills"
			));
		}
		// Regular or fragmented, or both at once, as one whose `moov` lists its
		// first samples is.
		return Ok(ContainerFormat::Mp4);
	}
	Err(format!(
		"not a container the studio reads. Use PNG or JPEG for stills and {READ} for video or sound"
	))
}

/// Read into `buf` until it is full or the file ends; how much was read.
pub(crate) fn fill(file: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
	let mut read = 0;
	while read < buf.len() {
		match file.read(&mut buf[read..]) {
			Ok(0) => break,
			Ok(more) => read += more,
			Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
			Err(err) => return Err(err),
		}
	}
	Ok(read)
}

#[cfg(test)]
pub(crate) mod tests {
	use super::*;

	/// One second of 64x64 H.264 at 10 fps with a keyframe every half second,
	/// and stereo Opus, in MKV:
	///
	/// ```sh
	/// ffmpeg -f lavfi -i testsrc2=size=64x64:rate=10:duration=1 \
	///   -f lavfi -i sine=frequency=440:sample_rate=48000:duration=1 \
	///   -c:v libx264 -profile:v baseline -g 5 -bf 0 -c:a libopus -b:a 24k -ac 2 clip.mkv
	/// ```
	pub(crate) const CLIP: &[u8] = include_bytes!("test_data/clip.mkv");

	/// The same second, remuxed with `-c copy -movflags frag_keyframe+empty_moov`.
	pub(crate) const FRAGMENTED: &[u8] = include_bytes!("test_data/clip.mp4");

	/// [`CLIP`]'s command, writing a regular MP4 instead: its samples are
	/// indexed at its end, as most recorders leave them.
	pub(crate) const REGULAR: &[u8] = include_bytes!("test_data/regular.mp4");

	/// [`REGULAR`], remuxed with `-c copy -movflags +faststart`: its samples are
	/// indexed at its start.
	pub(crate) const FASTSTART: &[u8] = include_bytes!("test_data/faststart.mp4");

	/// Half a second of stereo Opus alone, in WebM.
	pub(crate) const TONE: &[u8] = include_bytes!("test_data/tone.webm");

	/// The first half second of [`CLIP`]'s pictures alone.
	pub(crate) const SILENT: &[u8] = include_bytes!("test_data/silent.mkv");

	fn container(mut bytes: &[u8]) -> Result<ContainerFormat, String> {
		super::container(&mut bytes)
	}

	#[test]
	fn reads_by_the_first_bytes() {
		assert_eq!(container(CLIP), Ok(ContainerFormat::Mkv));
		for mp4 in [FRAGMENTED, REGULAR, FASTSTART] {
			assert_eq!(container(mp4), Ok(ContainerFormat::Mp4));
		}
		assert_eq!(container(b"FLV\x01"), Ok(ContainerFormat::Flv));
		let mut ts = vec![0; 2 * 188];
		(ts[0], ts[188]) = (0x47, 0x47);
		assert_eq!(container(&ts), Ok(ContainerFormat::Ts));
		ts[188] = 0;
		assert!(container(&ts).is_err(), "one sync byte is not a stream");
		for short in [&b"G"[..], b"Good evening", &ts[..188]] {
			assert!(container(short).is_err(), "too short to hold two packets");
		}
		assert!(container(b"\x89PNG\r\n\x1a\n").unwrap_err().contains(READ));
	}

	#[test]
	fn image_brands_are_not_movies() {
		for brand in [b"avif", b"avis", b"heic", b"heix", b"mif1", b"msf1"] {
			for offset in [8, 16] {
				let mut bytes = *b"\0\0\0\x14ftypisom\0\0\0\0iso2";
				bytes[offset..offset + 4].copy_from_slice(brand);
				assert!(container(&bytes).unwrap_err().contains("image"));
			}
		}
		let mut extended = b"\0\0\0\x01ftyp".to_vec();
		extended.extend_from_slice(&24u64.to_be_bytes());
		extended.extend_from_slice(b"heic\0\0\0\0");
		assert!(container(&extended).unwrap_err().contains("HEIC"));
		assert!(container(b"\0\0\0\x10ftyp").is_err());
		assert_eq!(container(b"\0\0\0\x10ftypisomheicheix"), Ok(ContainerFormat::Mp4));
	}

	#[tokio::test(start_paused = true)]
	async fn opens_both_renditions() {
		let dir = tempfile::tempdir().unwrap();
		for (name, bytes) in [
			("clip.mkv", CLIP),
			("fragmented.mp4", FRAGMENTED),
			("regular.mp4", REGULAR),
			("faststart.mp4", FASTSTART),
		] {
			let path = dir.path().join(name);
			std::fs::write(&path, bytes).unwrap();
			let clip = Clip::open(&path).unwrap();
			assert!(clip.video.is_some(), "{name} has no video");
			assert!(clip.audio.is_some(), "{name} has no audio");
		}

		let missing = dir.path().join("missing.mkv");
		let err = Clip::open(&missing).err().unwrap().to_string();
		assert!(err.contains("missing.mkv"), "{err}");
	}

	/// `mp4`, [`REGULAR`] or an edit of it, with `edit` made at the body of
	/// each box of `kind`, which it has one of for each track, the video's first.
	fn edited(mp4: &[u8], kind: &[u8; 4], mut edit: impl FnMut(usize, &mut [u8])) -> Vec<u8> {
		let mut mp4 = mp4.to_vec();
		let boxes: Vec<_> = (0..mp4.len() - 4).filter(|at| &mp4[*at..at + 4] == kind).collect();
		assert_eq!(boxes.len(), 2);
		for (track, at) in boxes.into_iter().enumerate() {
			edit(track, &mut mp4[at + 4..]);
		}
		mp4
	}

	fn open(bytes: &[u8]) -> Result<Clip, String> {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("intro.mp4");
		std::fs::write(&path, bytes).unwrap();
		Clip::open(&path).map_err(|err| err.to_string())
	}

	/// An MP4 that lies about its samples, or is cut short, is refused rather
	/// than played in part.
	#[test]
	fn a_broken_mp4_is_refused() {
		let refused = |bytes: &[u8]| open(bytes).err().expect("refused");
		// Without its last byte, the index or a sample is short.
		for bytes in [REGULAR, FASTSTART] {
			refused(&bytes[..bytes.len() - 1]);
		}
		// Set each entry of a table counting them after `skip` bytes.
		let fill = |body: &mut [u8], skip: usize, value: u32| {
			let count = u32::from_be_bytes(body[skip..skip + 4].try_into().unwrap()) as usize;
			for entry in body[skip + 4..][..count * 4].chunks_mut(4) {
				entry.copy_from_slice(&value.to_be_bytes());
			}
		};
		// Every sample 4 GiB large, past the end of the file.
		let err = refused(&edited(REGULAR, b"stsz", |_, body| fill(body, 8, u32::MAX)));
		assert!(err.contains("sample"), "{err}");
		// Every chunk of both starting at the media's first byte, with samples
		// that sum past the file.
		let overlapping = edited(REGULAR, b"stco", |_, body| fill(body, 4, 48));
		let overlapping = edited(&overlapping, b"stsz", |_, body| fill(body, 8, 1_000));
		let err = refused(&overlapping);
		assert!(err.contains("overlap"), "{err}");
	}

	/// Video or sound the studio cannot read is said, not left out.
	#[test]
	fn an_mp4_with_an_unread_track_is_refused() {
		for (track, codec, kind) in [(0, b"avc1", "video"), (1, b"Opus", "sound")] {
			let mp4 = edited(REGULAR, b"stsd", |index, body| {
				if index == track {
					// Past the version, the entry count, and the entry's size.
					assert_eq!(&body[12..16], codec);
					body[12..16].copy_from_slice(b"zzzz");
				}
			});
			let err = open(&mp4).err().expect("refused");
			assert!(
				err.contains(&format!("its {kind} is not read")) && err.contains("zzzz"),
				"{err}"
			);
		}
	}

	/// A recorder's index comes after all its media, however much that is, past
	/// the 64 MiB moq-mux's streaming import holds.
	#[tokio::test(start_paused = true)]
	async fn a_large_mp4_with_its_index_last_opens() {
		let moov = (0..REGULAR.len())
			.find(|at| REGULAR[*at..].starts_with(b"moov"))
			.unwrap() - 4;
		let more = 64 * 1024 * 1024u32;
		use std::io::Write;
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("sparse.mp4");
		let mut mp4 = File::create(&path).unwrap();
		mp4.write_all(&REGULAR[..moov]).unwrap();
		mp4.write_all(&more.to_be_bytes()).unwrap();
		mp4.write_all(b"mdat").unwrap();
		mp4.seek(SeekFrom::Start(moov as u64 + u64::from(more))).unwrap();
		mp4.write_all(&REGULAR[moov..]).unwrap();
		drop(mp4);
		let clip = Clip::open(&path).unwrap();
		assert!(clip.video.is_some() && clip.audio.is_some());
	}
}

#[cfg(test)]
pub(crate) mod test;

#[cfg(test)]
mod property;
