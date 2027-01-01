//! Live sources: what each [`Source`] of a collection shows and plays right now.
//!
//! [`Sources::sync`] keeps one [`Feed`] per source and hands back a [`Driver`]
//! for each that needs one. Colors and text are ready immediately. The caller
//! schedules the drivers. Removing or
//! editing a source drops its feed and stops its driver.
//!

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hang::catalog::Reference;
use kio::clock::Instant;
use moq_audio::bus::{Bus, Mix, Strip};
use moq_audio::playout::{self, Sink as _};
use moq_mux::catalog::Stream;
pub use moq_mux::container::DELAY_MAX as MAX_DELAY;
use moq_mux::sync;
use tokio::sync::{Notify, watch};

use crate::Error;
use crate::collection::{Collection, Source};
use crate::media::{Clip, Pictures};
use crate::playout::{WRITE_LEAD, Writer};

/// A source's newest picture, waiting for the compositor to draw it.
pub(crate) enum Picture {
	/// A decoded video frame.
	Frame(Arc<moq_video::Frame>),
	/// Tightly packed RGBA with straight alpha, such as a still image.
	Rgba { size: moq_video::Size, pixels: Vec<u8> },
}

impl Picture {
	/// The source picture's dimensions without consuming its mailbox entry.
	pub(crate) fn size(&self) -> (u32, u32) {
		match self {
			Self::Frame(frame) => {
				let size = frame.size();
				(size.width, size.height)
			}
			Self::Rgba { size, .. } => (size.width, size.height),
		}
	}
}

/// The one picture a source holds for the compositor, and whether it cleared
/// its picture since the compositor last took one. A newer picture replaces an
/// undrawn one, so a slow canvas skips pictures instead of queuing them, but
/// not the clear before it.
#[derive(Default)]
pub(crate) struct Slot {
	picture: Option<Picture>,
	cleared: bool,
}

impl Slot {
	/// Hold `picture` for the compositor, replacing one not yet drawn.
	pub fn show(&mut self, picture: Picture) {
		self.picture = Some(picture);
	}

	/// Show nothing, ending what the source showed before, such as a play
	/// stopped or a source ended.
	pub fn clear(&mut self) {
		self.picture = None;
		self.cleared = true;
	}

	fn take(&mut self) -> Option<Taken> {
		let Self { picture, cleared } = std::mem::take(self);
		(picture.is_some() || cleared).then_some(Taken { picture, cleared })
	}
}

pub(crate) type Mailbox = Arc<Mutex<Slot>>;

/// What the compositor takes from a source: a picture, a clear, or both.
pub(crate) struct Taken {
	/// The newest picture, or `None` if the source shows nothing since it
	/// cleared.
	pub picture: Option<Picture>,
	/// Whether the source cleared its picture since the last one taken, even
	/// if `picture` came after the clear: nothing from before it may show.
	pub cleared: bool,
}

/// When a source last delivered a picture. `None` before its first.
type Delivered = Arc<Mutex<Option<Instant>>>;

/// A media source's latest play: which it is, and when it began and
/// ended on the program clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Run {
	/// Which play it is: 0 for the one the source opens with, and one more
	/// for each [`Feed::play`] since.
	pub play: u64,
	/// When it begins, or `None` until a media file's first picture or sound
	/// is decoded. Set a little ahead: the bus sounds a write 50 ms later, so
	/// a play begins that long after it is decoded.
	pub begun: Option<Instant>,
	/// When its last picture or sound finishes, a looping one's first pass
	/// does, or [`Feed::stop`] stopped it, or `None`
	/// until known. A looping one's is known 50 ms ahead. A play cut off by
	/// the next never ends.
	pub ended: Option<Instant>,
}

/// What a media source's driver is asked to do, which the feed sends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Cue {
	/// The play, as [`Run::play`] counts them.
	play: u64,
	/// Whether it is stopped, blank and silent until the next play.
	stopped: bool,
}

/// A media source's latest [`Run`], which the feed starts and only the driver
/// playing that one writes, and whether the feed stopped it.
#[derive(Default)]
struct Latest {
	run: Run,
	stopped: bool,
}

/// The feed changes it, and blanks the picture, under its lock, which the
/// driver takes to show a picture, so a play cut off never shows over that.
type Runs = Arc<Mutex<Latest>>;

/// How long a broadcast may go without
/// delivering before it reads as stalled. Each delivers several pictures or
/// buffers a second while it works, so a second without one is a freeze a
/// viewer sees or a silence they hear.
pub const STALL: Duration = Duration::from_secs(1);

/// The directory from which local image and media assets may be opened.
///
/// Both the root and every resolved asset are canonicalized. This makes a
/// lexical `..` or a symlink unable to move a source outside the configured
/// directory. Private paths are retained as canonical exclusions so a scene
/// cannot probe credentials that happen to share that directory.
#[derive(Clone, Debug)]
pub struct MediaRoot {
	root: PathBuf,
	excluded: Vec<PathBuf>,
}

impl MediaRoot {
	/// Open and canonicalize a media root and its private exclusions.
	pub fn new(root: impl AsRef<Path>, excluded: impl IntoIterator<Item = PathBuf>) -> Result<Self, Error> {
		let root = root.as_ref();
		let root = root
			.canonicalize()
			.map_err(|err| Error::Unsupported(format!("media root {}: {err}", root.display())))?;
		if !root.is_dir() {
			return Err(Error::Unsupported(format!(
				"media root {} is not a directory",
				root.display()
			)));
		}
		let mut exclusions = Vec::new();
		for path in excluded {
			let candidates = if path.is_absolute() {
				vec![path]
			} else {
				// CLI paths are relative to the process directory, while callers
				// constructing a root directly often mean a path below that root.
				vec![path.clone(), root.join(path)]
			};
			for path in candidates {
				exclusions.push(canonicalize_missing(&path));
			}
		}
		Ok(Self {
			root,
			excluded: exclusions,
		})
	}

	/// Resolve an asset and require a regular file inside the root.
	pub fn resolve(&self, path: &crate::AssetPath) -> Result<PathBuf, Error> {
		if path.as_path().is_absolute() {
			return Err(Error::Invalid(format!("media asset {} must be relative", path)));
		}
		let candidate = self.root.join(path.as_path());
		let canonical = candidate
			.canonicalize()
			.map_err(|err| Error::Unsupported(format!("cannot open media asset {}: {err}", path)))?;
		if !canonical.starts_with(&self.root) {
			return Err(Error::Invalid(format!("media asset {} escapes the media root", path)));
		}
		if self.excluded.iter().any(|private| canonical.starts_with(private)) {
			return Err(Error::Invalid(format!("media asset {} names a private file", path)));
		}
		let metadata = std::fs::metadata(&canonical)
			.map_err(|err| Error::Unsupported(format!("cannot inspect media asset {}: {err}", path)))?;
		if !metadata.is_file() {
			return Err(Error::Unsupported(format!(
				"media asset {} is not a regular file",
				path
			)));
		}
		Ok(canonical)
	}

	/// Open an asset after applying the same confinement checks as [`Self::resolve`].
	/// The returned descriptor is the one that will be inspected and decoded.
	pub fn open(&self, path: &crate::AssetPath) -> Result<std::fs::File, Error> {
		let canonical = self.resolve(path)?;
		let file = std::fs::File::open(&canonical)
			.map_err(|err| Error::Unsupported(format!("cannot open media asset {path}: {err}")))?;
		let metadata = file
			.metadata()
			.map_err(|err| Error::Unsupported(format!("cannot inspect media asset {path}: {err}")))?;
		if !metadata.is_file() {
			return Err(Error::Unsupported(format!("media asset {path} is not a regular file")));
		}
		Ok(file)
	}
}

/// Resolve `path` as the filesystem would, whether or not it exists: each
/// symlink, dangling or not, is followed before a `..` after it applies, so a
/// `..` is only ever taken from a real or missing directory. A relative path
/// starts at the process directory. A symlink loop is returned as given.
pub fn canonicalize_missing(path: &Path) -> PathBuf {
	let mut resolved = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
	// What is left to resolve, the next component last.
	let mut pending = Vec::new();
	let push = |pending: &mut Vec<PathBuf>, path: &Path| {
		pending.extend(path.components().rev().map(|part| PathBuf::from(part.as_os_str())));
	};
	push(&mut pending, path);
	let mut links = 0;
	while let Some(part) = pending.pop() {
		match part.components().next() {
			None | Some(Component::CurDir) => {}
			Some(Component::ParentDir) => {
				resolved.pop();
			}
			// Replaces `resolved`, as joining an absolute path does.
			Some(Component::RootDir | Component::Prefix(_)) => resolved.push(part),
			Some(Component::Normal(_)) => {
				let next = resolved.join(part);
				let Ok(target) = std::fs::read_link(&next) else {
					// Not a symlink, or missing.
					resolved = next;
					continue;
				};
				links += 1;
				if links > 40 {
					return path.to_path_buf();
				}
				push(&mut pending, &target);
			}
		}
	}
	// Spell what exists as the filesystem does, such as its case.
	for existing in resolved.ancestors() {
		if let Ok(canonical) = existing.canonicalize() {
			let missing = resolved.strip_prefix(existing).expect("an ancestor");
			// Joining nothing would leave a trailing separator.
			return match missing.as_os_str().is_empty() {
				true => canonical,
				false => canonical.join(missing),
			};
		}
	}
	resolved
}

/// What a live broadcast stopped delivering, and for how long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stall {
	/// A broadcast without a new picture repeats its last one.
	Picture(Duration),
}

impl Stall {
	/// How long the source has gone without delivering.
	pub fn since(&self) -> Duration {
		match self {
			Self::Picture(since) => *since,
		}
	}
}

/// One instance of a broadcast being decoded.
type Playing<'a> = Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>>;

/// How far a broadcast without audio plays behind its arrivals. With audio,
/// the clock takes the larger of the two tracks' playout targets.
const VIDEO_DELAY: Duration = Duration::from_millis(100);

/// Catalog encoder delays only grow within a rendition. As in moq-watch,
/// ignore stale snapshots and let a replacement start with its own delay.
fn encoder_delay(held: &watch::Sender<Option<Duration>>, next: Option<Duration>, replaced: bool) {
	let next = next.map(|delay| delay.min(MAX_DELAY));
	held.send_if_modified(|current| {
		if !replaced && next <= *current {
			return false;
		}
		*current = next;
		true
	});
}

/// Decoded pictures a broadcast source holds until they are due. The rest wait
/// undecoded in the subscription, as in `moq play`, so a deep playout target
/// holds no more decoder output than this.
const QUEUED: usize = 3;

/// What a running source is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Status {
	/// Opening its file or subscription.
	Starting,
	/// Producing pictures or sound.
	Live,
	/// Waiting for its broadcast to be announced.
	Offline,
	/// Stopped, with the reason. A broadcast source keeps waiting for the
	/// broadcast to come back; every other source stays stopped until edited.
	Failed(String),
	/// Played to its end: a media file that does not loop, holding its last
	/// picture, silent, until [played](Feed::play) again.
	Ended,
}

/// What every source shares.
#[derive(Clone)]
pub struct Context {
	/// Where media and broadcasts place their sound on the program clock.
	pub audio: AudioBus,
	/// Where broadcast sources are announced by the relay connection.
	pub origin: moq_net::origin::Consumer,
	/// The confined root for local image and media assets, if local reads are
	/// enabled for this launch.
	pub media_root: Option<MediaRoot>,
	/// What broadcast frames decode as on the compositor's device.
	pub output: moq_video::Output,
}

/// The most a [`Mixer`] mixes at once as it catches up: how often the program's
/// audio clock advances it.
const BLOCK: Duration = Duration::from_millis(10);

/// Advances a bus sample-exact on the clock from its start, as the clock's
/// owner moves it, telling the sources how far it has mixed.
pub struct Mixer {
	driver: moq_audio::bus::Driver,
	position: watch::Sender<u64>,
	sample_rate: u32,
	start: Instant,
}

/// A stereo program bus and the clock of the [`Mixer`] that advances it.
#[derive(Clone)]
pub struct AudioBus {
	bus: Bus,
	mixed: Mixed,
}

impl AudioBus {
	/// Open a stereo bus with position zero at `start`. Source strips require
	/// stereo for panning. The bus also rejects a zero sample rate.
	pub fn new(config: moq_audio::bus::Config, start: Instant) -> Result<(Mixer, Self), Error> {
		if config.layout != moq_audio::Layout::Stereo {
			return Err(Error::Unsupported(format!(
				"scene audio requires stereo, got {:?}",
				config.layout
			)));
		}
		let (bus, driver) = Bus::new(config)?;
		let (position, follow) = watch::channel(driver.position());
		let mixer = Mixer {
			driver,
			position,
			sample_rate: bus.config().sample_rate,
			start,
		};
		let mixed = Mixed {
			start,
			position: follow,
		};
		Ok((mixer, Self { bus, mixed }))
	}

	/// Where sources write sound and the program renders its mixes.
	pub fn bus(&self) -> &Bus {
		&self.bus
	}

	/// The clock of this bus, shared by media and broadcast sources.
	pub fn mixed(&self) -> &Mixed {
		&self.mixed
	}

	/// The format shared by all mixes.
	pub fn config(&self) -> &moq_audio::bus::Config {
		self.bus.config()
	}
}

impl Mixer {
	/// Mix the next `frames` of every mix, as the clock moves by that much.
	pub fn advance(&mut self, frames: usize) {
		self.update(|driver| driver.advance(frames));
	}

	/// Mix up to `now` on the bus clock at its configured sample rate.
	/// Counting from the start never accumulates rounding.
	///
	/// A clock that stalled first mixes [`bus::REACH`](moq_audio::bus::REACH),
	/// the furthest ahead a sound is handed over, so what was handed over before
	/// the stall still sounds at its moment. That is also as much as a
	/// [`Reader`](moq_audio::bus::Reader) keeps, so one that kept up until then
	/// reads it all. The rest of the stall, such as while the host slept, is
	/// jumped without publishing blocks, which bounds the work.
	pub fn advance_to(&mut self, now: Instant) {
		let elapsed = now.saturating_duration_since(self.start);
		let rate = self.sample_rate;
		let samples = |time: Duration| {
			u64::try_from(time.as_nanos() * u128::from(rate) / 1_000_000_000)
				.expect("audio clock exceeds the bus position")
		};
		let behind = samples(elapsed).saturating_sub(self.position());
		let mut queued = behind.min(samples(moq_audio::bus::REACH));
		let gap = behind - queued;
		let block = samples(BLOCK).max(1);
		while queued > 0 {
			let step = queued.min(block);
			self.advance(step as usize);
			queued -= step;
		}
		if gap > 0 {
			self.update(|driver| driver.skip(gap));
			tracing::warn!(
				stalled_ms = u128::from(behind) * 1_000 / u128::from(rate),
				skipped_ms = u128::from(gap) * 1_000 / u128::from(rate),
				"skipped audio after the audio clock stalled"
			);
		}
	}

	// Hold the position's lock so no source writes between reading it and
	// the bus moving past it, including across a discontinuity.
	fn update(&mut self, move_bus: impl FnOnce(&mut moq_audio::bus::Driver)) {
		self.position.send_modify(|position| {
			move_bus(&mut self.driver);
			*position = self.driver.position();
		});
	}

	/// The position of the next frame the bus will mix.
	pub fn position(&self) -> u64 {
		*self.position.borrow()
	}
}

/// How far a [`Mixer`] has mixed its bus, and when it mixes position 0.
#[derive(Clone)]
pub struct Mixed {
	pub(crate) start: Instant,
	/// The bus position of the next frame mixed, which cannot move while borrowed.
	pub(crate) position: watch::Receiver<u64>,
}

impl Mixed {
	/// When the bus mixes its position 0, so a sound due at `t` plays at bus
	/// position `(t - start) * rate`.
	pub fn start(&self) -> Instant {
		self.start
	}
}

/// The running sources of a collection, and their program mix.
pub struct Sources {
	context: Context,
	feeds: BTreeMap<String, Feed>,
	/// The program mix, containing every source with `heard && !muted` audio.
	program: Mix,
	/// The sources on program, as last set.
	on_program: BTreeSet<String>,
}

impl Sources {
	/// No sources or mixes yet; [`sync`](Self::sync) starts them.
	pub fn new(context: Context) -> Self {
		Self {
			program: context.audio.bus().mix(),
			context,
			feeds: BTreeMap::new(),
			on_program: BTreeSet::new(),
		}
	}

	/// Note the sources on program now, by name, such as those a scene on air
	/// shows. A media source set to restart plays from its start as it goes on
	/// program.
	pub fn set_on_program(&mut self, on_program: &BTreeSet<String>) {
		if *on_program == self.on_program {
			return;
		}
		for name in on_program.difference(&self.on_program) {
			let Some(feed) = self.feeds.get(name) else { continue };
			if matches!(feed.source, Source::Media { restart: true, .. })
				&& let Err(err) = feed.play()
			{
				tracing::warn!(source = %name, %err, "cannot restart the source");
			}
		}
		self.on_program.clone_from(on_program);
	}

	/// What every source shares.
	pub fn context(&self) -> &Context {
		&self.context
	}

	/// Run exactly the sources `collection` has: start new and edited
	/// sources and stop removed and edited ones. Returns a driver for each
	/// source that needs one. Colors and text show immediately.
	///
	/// Also applies the collection's gain, mute, pan, and delay to every audio
	/// strip and routes heard sources into the program mix. A removed or
	/// edited source leaves every mix at once, so its replacement never plays
	/// over it.
	#[must_use = "run or fail each returned source driver"]
	pub fn sync(&mut self, collection: &Collection) -> Vec<Driver> {
		self.sync_routed(collection, &BTreeSet::new())
	}

	/// Like [`Self::sync`], also route these sources for this run without
	/// changing their saved audio settings. Mute still applies.
	#[must_use = "run or fail each returned source driver"]
	pub fn sync_routed(&mut self, collection: &Collection, heard: &BTreeSet<String>) -> Vec<Driver> {
		self.feeds.retain(|name, feed| {
			let keep = collection.sources().get(name) == Some(&feed.source);
			if !keep {
				leave(&[&self.program], feed);
			}
			keep
		});

		let mut drivers = Vec::new();
		for (name, source) in collection.sources().iter().filter(|(_, source)| source.opens()) {
			if !self.feeds.contains_key(name) {
				let (feed, driver) = open(name, source, &self.context, &self.program);
				self.feeds.insert(name.clone(), feed);
				match source {
					Source::Color { color } => {
						driver.show(Picture::Rgba {
							size: moq_video::Size::new(1, 1),
							pixels: color.0.to_vec(),
						});
					}
					Source::Text(_) => {}
					_ => drivers.push(driver),
				}
			}
			if let Some(strip) = self.feeds[name].strip() {
				let audio = collection.audio().get(name).cloned().unwrap_or_default();
				strip.set_gain(audio.gain);
				strip.set_muted(audio.muted);
				// The bus is stereo, the one layout that refuses no pan.
				if let Err(err) = strip.set_pan(audio.pan) {
					tracing::warn!(source = %name, %err, "invalid source pan");
				}
				strip.set_delay(audio.delay);
				// Keep a heard strip routed while muting so the bus can ramp it
				// down across a block without a click.
				route(&self.program, strip, audio.heard || heard.contains(name));
			}
			// A media source that turns out silent unroutes its strip itself,
			// which may come just before it was routed here.
			let feed = &self.feeds[name];
			if feed.silent.load(Ordering::Relaxed) {
				leave(&[&self.program], feed);
			}
		}
		drivers
	}

	/// Stop every source, as removing it would: each [`Driver`] returns. The
	/// mixes stay, and the next [`sync`](Self::sync) starts the sources again.
	pub fn stop(&mut self) {
		for feed in std::mem::take(&mut self.feeds).into_values() {
			leave(&[&self.program], &feed);
		}
	}

	/// The running source called `name`.
	pub fn get(&self, name: &str) -> Option<&Feed> {
		self.feeds.get(name)
	}

	/// The program mix as of the last sync.
	pub fn mix(&self) -> &Mix {
		&self.program
	}

	/// Whether the program mix plays the source called `name`.
	pub fn plays(&self, name: &str) -> bool {
		let strip = self.feeds.get(name).and_then(Feed::strip);
		strip.is_some_and(|strip| !strip.muted() && self.program.routes(strip))
	}

	/// Every running source, by name.
	pub fn iter(&self) -> impl Iterator<Item = (&str, &Feed)> {
		self.feeds.iter().map(|(name, feed)| (name.as_str(), feed))
	}
}

/// Take a stopping `feed` out of every one of `mixes`, so it leaves nothing
/// behind in them, nor plays over a replacement.
fn leave(mixes: &[&Mix], feed: &Feed) {
	let Some(strip) = &feed.strip else { return };
	for mix in mixes {
		mix.unroute(strip);
	}
}

/// Route `strip` into `mix` or out of it.
fn route(mix: &Mix, strip: &Strip, routed: bool) {
	if mix.routes(strip) == routed {
		return;
	}
	if routed {
		mix.route(strip);
	} else {
		mix.unroute(strip);
	}
}

/// One running source. Dropping it stops its [`Driver`].
pub struct Feed {
	/// Stable for this source's lifetime, even when the feed moves in the
	/// collection's map. A replacement source gets a fresh identity.
	id: u64,
	source: Source,
	picture: Mailbox,
	delivered: Delivered,
	strip: Option<Strip>,
	status: kio::Consumer<Status>,
	/// A broadcast showing a still never stalls while the picture is unchanged.
	still: Arc<AtomicBool>,
	/// Sent each play or stop a media source is asked for.
	cues: Option<watch::Sender<Cue>>,
	/// A media source's latest play.
	runs: Runs,
	/// Set once a media source's file turns out to hold no sound.
	silent: Arc<AtomicBool>,
	/// A broadcast source's playout clock.
	clock: Option<sync::Consumer>,
}

impl Feed {
	/// The identity of this running source instance.
	pub fn identity(&self) -> u64 {
		self.id
	}

	/// Play a media source from its start, now, cutting off wherever it is.
	/// One that ended or stopped plays again, and one that loops loops from
	/// there.
	///
	/// Refused by any other kind of source, and by a media source whose driver
	/// is gone, such as after it failed.
	pub fn play(&self) -> Result<(), Error> {
		let Some(cues) = &self.cues else {
			return Err(Error::Unsupported("only a media source plays from its start".into()));
		};
		if cues.is_closed() {
			return Err(self.stopped());
		}
		// Counted before the driver hears of it, so whatever the play before
		// still reports is not taken for this one's.
		let mut latest = self.runs.lock().unwrap();
		*latest = Latest {
			run: Run {
				play: latest.run.play + 1,
				..Run::default()
			},
			stopped: false,
		};
		// Cleared before the driver hears of it, so the next frame drawn, such
		// as the first of a scene going on program, shows nothing rather than
		// where the last play was, and the new first picture replaces it.
		self.picture.lock().unwrap().clear();
		let cue = Cue {
			play: latest.run.play,
			stopped: false,
		};
		cues.send(cue).map_err(|_| self.stopped())
	}

	/// Stop a media source now: blank and silent, dropping any sound it has
	/// queued, until the next [`play`](Self::play). The play under way ends
	/// now.
	///
	/// Refused by any other kind of source.
	pub fn stop(&self) -> Result<(), Error> {
		let Some(cues) = &self.cues else {
			return Err(Error::Unsupported("only a media source stops".into()));
		};
		let mut latest = self.runs.lock().unwrap();
		latest.run.ended.get_or_insert_with(kio::clock::now);
		latest.stopped = true;
		self.picture.lock().unwrap().clear();
		// Kept even with the driver gone, which plays nothing anyway.
		cues.send_replace(Cue {
			play: latest.run.play,
			stopped: true,
		});
		Ok(())
	}

	/// A media source's latest play, from its start or the latest
	/// [`play`](Self::play). Never begins for any other source.
	pub fn run(&self) -> Run {
		self.runs.lock().unwrap().run
	}

	/// Whether the current media run was explicitly stopped and is blank until
	/// the next play. Looping media can have an `ended` timestamp for each pass
	/// while continuing to run.
	pub fn is_stopped(&self) -> bool {
		self.runs.lock().unwrap().stopped
	}

	/// Why the driver is gone, from the reason it left in the status.
	fn stopped(&self) -> Error {
		Error::Stopped(match self.status() {
			Status::Failed(reason) => reason,
			status => format!("{status:?}"),
		})
	}

	/// What this feed was opened for.
	pub fn source(&self) -> &Source {
		&self.source
	}

	/// What the source is doing.
	pub fn status(&self) -> Status {
		self.status.read().clone()
	}

	/// What a live broadcast has gone
	/// without delivering, once that is at least [`STALL`] at `now`.
	///
	/// A broadcast showing a still is never stalled because it sends a picture
	/// only when it changes. Neither are sources that have not delivered yet,
	/// such as an audio-only broadcast. A broadcast stalls by its picture alone.
	pub fn stalled(&self, now: Instant) -> Option<Stall> {
		if !matches!(self.source, Source::Broadcast { .. })
			|| self.status() != Status::Live
			|| self.still.load(Ordering::Relaxed)
		{
			return None;
		}
		let delivered = (*self.delivered.lock().unwrap())?;
		let since = now.saturating_duration_since(delivered);
		(since >= STALL).then_some(Stall::Picture(since))
	}

	/// How far a live broadcast plays behind its arrivals. The tracks share
	/// the larger target or, without audio, video's own short delay. `None`
	/// for any other source.
	pub fn delay(&self) -> Option<Duration> {
		let clock = self.clock.as_ref()?;
		(self.status() == Status::Live).then(|| clock.delay())
	}

	/// The source's gain, mute, delay, and meter in every mix, if it has sound.
	/// A media file without any has none once it opens.
	pub fn strip(&self) -> Option<&Strip> {
		self.strip.as_ref().filter(|_| !self.silent.load(Ordering::Relaxed))
	}

	/// The newest picture not yet drawn.
	pub(crate) fn take(&self) -> Option<Taken> {
		self.picture.lock().unwrap().take()
	}

	/// The dimensions of the newest queued picture, without consuming it.
	pub fn picture_size(&self) -> Option<(u32, u32)> {
		self.picture.lock().unwrap().picture.as_ref().map(Picture::size)
	}

	/// The newest picture not yet drawn, without whether it follows a clear.
	#[cfg(test)]
	pub(crate) fn next_picture(&self) -> Option<Picture> {
		self.take()?.picture
	}
}

/// The work behind one [`Feed`]: opening the source and delivering what it
/// produces. Built by [`Sources::sync`]. Dropping it while the feed is still
/// starting marks the feed as failed.
#[must_use = "run or fail the source driver"]
pub struct Driver {
	name: String,
	source: Source,
	context: Context,
	picture: Mailbox,
	delivered: Delivered,
	strip: Option<Strip>,
	status: kio::Producer<Status>,
	still: Arc<AtomicBool>,
	cues: Option<watch::Receiver<Cue>>,
	runs: Runs,
	silent: Arc<AtomicBool>,
	/// The mix a media source leaves once it turns out silent.
	program: Mix,
	clock: Option<sync::Producer>,
}

impl Drop for Driver {
	fn drop(&mut self) {
		if self.status.wanted() && *self.status.read() == Status::Starting {
			self.stop("source driver dropped before starting".into());
		}
	}
}

impl Driver {
	/// The source's name in the collection.
	pub fn name(&self) -> &str {
		&self.name
	}

	/// Run until the source fails, its feed leaves, or its image has loaded.
	pub async fn run(self) {
		let status = self.status.clone();
		let result = tokio::select! {
			biased;
			_ = status.wanted_changed(true) => return,
			result = self.produce() => result,
		};
		if let Err(err) = result {
			self.stop(err.to_string());
		}
	}

	/// Fail the source without running it, such as when its thread cannot
	/// start, so its [`Feed`] says why rather than starting forever.
	pub fn fail(self, err: impl std::fmt::Display) {
		self.stop(err.to_string());
	}

	fn stop(&self, reason: String) {
		let status = Status::Failed(reason);
		tracing::warn!(source = %self.name, ?status, "source stopped");
		set(&self.status, status);
	}

	async fn produce(&self) -> Result<(), Error> {
		match &self.source {
			Source::Image { path } => {
				let media_root = self
					.context
					.media_root
					.as_ref()
					.ok_or_else(|| Error::Unsupported("local image sources require --media-dir or --scene".into()))?
					.clone();
				let asset = path.clone();
				let file = tokio::task::spawn_blocking(move || media_root.open(&asset))
					.await
					.map_err(|err| Error::Image(err.to_string()))??;
				let picture_asset = path.clone();
				let picture = tokio::task::spawn_blocking(move || image(file, &picture_asset))
					.await
					.map_err(|err| Error::Image(err.to_string()))??;
				self.show(picture);
				Ok(())
			}
			Source::Media { path, .. } => {
				let cues = self.cues.clone().expect("a media source has cues");
				let media_root = self
					.context
					.media_root
					.as_ref()
					.ok_or_else(|| Error::Unsupported("local media sources require --media-dir or --scene".into()))?
					.clone();
				let asset = path.clone();
				let file = tokio::task::spawn_blocking(move || media_root.open(&asset))
					.await
					.map_err(|err| Error::Media(err.to_string()))??;
				self.media(file, path.clone(), cues).await
			}
			Source::Broadcast { path } => self.broadcast(path.as_ref()).await,
			_ => unreachable!("only streaming tasks produce"),
		}
	}

	fn show(&self, picture: Picture) {
		self.picture.lock().unwrap().show(picture);
		*self.delivered.lock().unwrap() = Some(kio::clock::now());
		set(&self.status, Status::Live);
	}

	/// Show nothing, having delivered nothing to stall since.
	fn blank(&self) {
		self.picture.lock().unwrap().clear();
		*self.delivered.lock().unwrap() = None;
	}

	/// Follow the broadcast at `path` for as long as the feed lives, playing
	/// each instance of it that comes online.
	async fn broadcast(&self, path: &str) -> Result<(), Error> {
		let mut clock = self.clock.clone().expect("a broadcast source has a clock");
		let mut instances = self.context.origin.follow(path, None)?;
		set(&self.status, Status::Offline);

		let mut playing: Option<Playing<'_>> = None;
		loop {
			tokio::select! {
				event = instances.available() => match event {
					Ok(Some(broadcast)) => {
						// The last stream's picture is not this one's, and it
						// stops before the clear, so it shows nothing after.
						if playing.take().is_some() {
							self.blank();
						}
						set(&self.status, Status::Live);
						self.still.store(false, Ordering::Relaxed);
						// Each instance's timestamps are its own.
						clock = clock.reset(VIDEO_DELAY);
						playing = Some(Box::pin(self.play(broadcast, path, clock.clone())));
					}
					Ok(None) => {
						if playing.take().is_some() {
							self.blank();
						}
						set(&self.status, Status::Offline);
					}
					Err(err) => return Err(err.into()),
				},
				result = async { playing.as_mut().expect("guarded").await }, if playing.is_some() => {
					playing = None;
					self.blank();
					set(&self.status, match result {
						Ok(()) => Status::Offline,
						Err(err) => Status::Failed(err.to_string()),
					});
				}
			}
		}
	}

	/// Show the newest picture of the track `name`, a PNG or JPEG file per
	/// group, whenever it arrives. A still has no moment.
	async fn follow_still(&self, broadcast: &moq_net::broadcast::Consumer, name: String) -> Result<(), Error> {
		let mut subscription = moq_net::track::Subscription::default();
		for range in &mut subscription.ranges {
			range.priority = hang::catalog::PRIORITY.video;
		}
		let mut track = broadcast.track(&name)?.subscribe(subscription).await?;
		while let Some(mut group) = track.recv_group().await? {
			if let Some(frame) = group.read_frame().await? {
				self.show(decode(&frame.payload).map_err(|err| Error::Image(format!("{name}: {err}")))?);
			}
		}
		Ok(())
	}

	/// Decode one instance of a broadcast: the first video and audio renditions
	/// each catalog offers, switching when a catalog update changes them, until
	/// the catalog ends. Both play on `clock`.
	async fn play(
		&self,
		broadcast: moq_net::broadcast::Consumer,
		path: &str,
		clock: sync::Producer,
	) -> Result<(), Error> {
		let format = moq_mux::catalog::CatalogFormat::detect(path).unwrap_or_default();
		let mut catalogs = moq_mux::catalog::Consumer::<()>::new(&broadcast, format).await?;

		// A track name always means the same content, so only a new track
		// restarts a decoder. That is the track an entry resolves to, not its
		// catalog ID: a publisher may keep the ID and point it at a replacement
		// track, as the JS publisher does on a codec change. A metadata-only
		// update, such as a jitter estimate, leaves playback alone. Video also
		// restarts when audio comes or goes, which changes how long it waits.
		let mut video: Option<(String, bool)> = None;
		let mut audio: Option<String> = None;
		// A publisher can measure its encoder delay after the track starts.
		let audio_delay = watch::Sender::new(None);
		let video_delay = watch::Sender::new(None);
		let mut video_playing: Playing<'_> = Box::pin(std::future::pending());
		let mut audio_playing: Playing<'_> = Box::pin(std::future::pending());

		loop {
			tokio::select! {
				catalog = catalogs.next() => {
					let Some(catalog) = catalog?.map(|timed| timed.value) else {
						return Ok(());
					};
					let next_video = pick(catalog.video.enabled())?;
					let next_audio = pick(catalog.audio.enabled())?;
					let paired = next_audio.is_some();
					// A broadcast without video can still carry an image.
					let still = still(&catalog.binary);
					let track = match &next_video {
						Some((id, config)) => Some((Reference::track(config, id).to_string(), paired)),
						None => still.clone().map(|still| (still, false)),
					};
					let replaced = track.as_ref().map(|(name, _)| name) != video.as_ref().map(|(name, _)| name);
					encoder_delay(&video_delay, next_video.as_ref().and_then(|(_, config)| config.delay), replaced);
					if track != video {
						video = track;
						let shows_still = next_video.is_none() && still.is_some();
						if !shows_still && self.still.load(Ordering::Relaxed) {
							// A still may be long unchanged, which is no stall
							// of the video after it.
							*self.delivered.lock().unwrap() = None;
						}
						self.still.store(shows_still, Ordering::Relaxed);
						video_playing = match (next_video, still) {
							(Some((id, config)), _) => Box::pin(self.play_video(
								&broadcast, id, config, &clock, paired, video_delay.subscribe(),
							)),
							(None, Some(still)) => Box::pin(self.follow_still(&broadcast, still)),
							(None, None) => {
								self.blank();
								Box::pin(std::future::pending())
							}
						};
					}
					let track = next_audio.as_ref().map(|(id, config)| Reference::track(config, id).to_string());
					encoder_delay(&audio_delay, next_audio.as_ref().and_then(|(_, config)| config.delay), track != audio);
					if track != audio {
						audio = track;
						audio_playing = match next_audio {
							Some((id, config)) => Box::pin(self.play_audio(&broadcast, id, config, &clock, audio_delay.subscribe())),
							None => Box::pin(std::future::pending()),
						};
					}
				}
				// A rendition that ends waits for a catalog update to replace it.
				result = &mut video_playing => {
					result?;
					video_playing = Box::pin(std::future::pending());
				}
				result = &mut audio_playing => {
					result?;
					audio_playing = Box::pin(std::future::pending());
				}
			}
		}
	}

	/// Show each picture once `clock` says it is due, the newest due one when
	/// several are, holding a few decoded ones for their moments. The canvas
	/// keeps showing the last picture meanwhile.
	async fn play_video(
		&self,
		broadcast: &moq_net::broadcast::Consumer,
		name: String,
		config: hang::catalog::VideoConfig,
		clock: &sync::Producer,
		paired: bool,
		mut delay: watch::Receiver<Option<Duration>>,
	) -> Result<(), Error> {
		let schedule = clock.consume();
		let mut options = moq_video::decode::Options::new();
		options.start = moq_video::decode::Start::Latest;
		options.decoder.output = self.context.output;
		options.delay.max = Some(schedule.delay());
		let mut consumer = moq_video::decode::Consumer::new(broadcast, &config, name, options).await?;
		// A replacement's timestamps can start a new timeline.
		let track = clock.track(moq_mux::container::Kind::Video);
		let mut queue = VecDeque::<moq_video::Frame>::new();
		let mut ended = false;
		loop {
			let now = kio::clock::now();
			if paired {
				let target = sync::Delay {
					network: consumer.delay(),
					extra: delay.borrow_and_update().unwrap_or_default(),
				};
				track.set_estimated_delay(target, Duration::ZERO, now);
			}
			// A blocked group is worth waiting for only as long as the
			// current schedule needs, even when the clock can grow much deeper.
			let seen = schedule.video();
			let shared = schedule.delay();
			if consumer.options().delay.max != Some(shared) {
				consumer.set_max_delay(shared);
			}
			if let Some(index) = schedule.present_video(queue.iter().map(|frame| frame.timestamp), now) {
				let frame = queue.drain(..=index).next_back().expect("an index into the queue");
				self.show(Picture::Frame(Arc::new(frame)));
			}
			if ended && queue.is_empty() {
				return Ok(());
			}
			let due = queue
				.front()
				.and_then(|frame| seen.due(frame.timestamp))
				.filter(|due| *due > now);
			tokio::select! {
				read = consumer.read(), if !ended && queue.len() < QUEUED => match read? {
					Some(moq_video::decode::Read::Frame(frame)) => {
						track.received(frame.timestamp, consumer.arrival().unwrap_or_else(kio::clock::now));
						queue.push_back(frame);
					}
					Some(moq_video::decode::Read::Gap { .. } | moq_video::decode::Read::End { .. }) => track.reset(),
					Some(_) => {}
					None => ended = true,
				},
				() = kio::clock::sleep_until(due.unwrap_or(now)), if due.is_some() => {}
				_ = schedule.video_changed(seen) => {}
				_ = delay.changed(), if paired => {}
			}
		}
	}

	/// Play the broadcast through its strip on the same clock as its pictures.
	async fn play_audio(
		&self,
		broadcast: &moq_net::broadcast::Consumer,
		name: String,
		config: hang::catalog::AudioConfig,
		clock: &sync::Producer,
		mut delay: watch::Receiver<Option<Duration>>,
	) -> Result<(), Error> {
		let Some(strip) = self.strip.clone() else {
			return Ok(());
		};
		let mut options = self.sounds();
		options.start = moq_audio::decode::Start::Latest;
		// MoQ's audio-jitter spec observes arrivals up to 2 s late. Playout
		// adds the shared delay and separately limits how long playback waits.
		options.delay.max = Some(Duration::from_secs(2));
		let consumer = moq_audio::decode::Consumer::new(broadcast, &config, name, options).await?;
		let output = playout::Mix::new(
			self.context.audio.bus().clone(),
			strip,
			self.context.audio.mixed().start(),
		);
		let playout = playout::Playout::new(consumer, clock.clone(), output, playout::Config::default())?;
		let control = playout.control();
		let mut playing = std::pin::pin!(playout.run());
		let tail = loop {
			control.set_delay(*delay.borrow_and_update());
			tokio::select! {
				result = &mut playing => break result?,
				Ok(()) = delay.changed() => {}
			}
		};
		// Keep the audio delay on the clock while the bus mixes the last samples.
		tail.sink.finish().await;
		Ok(())
	}

	/// Play the media file at `path` as `cues` asks: from its start for each
	/// play, cutting off the play under way, and blank and silent while
	/// stopped. At its end it starts over when `looping`, or holds its last
	/// picture, silent, until the next.
	///
	/// Pictures and sound are routed to the shared scene bus and compositor.
	async fn media(
		&self,
		file: std::fs::File,
		asset: crate::AssetPath,
		cues: watch::Receiver<Cue>,
	) -> Result<(), Error> {
		let clip = Clip::load(file, asset).await?;
		// Without sound it has no strip to mix or meter.
		if clip.audio.is_none() {
			self.silent.store(true, Ordering::Relaxed);
			if let Some(strip) = &self.strip {
				self.program.unroute(strip);
			}
		}
		let input = clip.input.clone();
		self.play_passes(cues, clip, input).await
	}

	/// Schedule the passes of a clip. Decoding one pass yields its time
	/// interval and the preloaded next pass, if any.
	async fn play_passes<P: Playback>(
		&self,
		mut cues: watch::Receiver<Cue>,
		clip: P::Clip,
		input: P,
	) -> Result<(), Error> {
		let mut writer = None;
		let mut prepared = Some(clip);
		let shows = Shows::default();
		// Show each picture handed over whose moment has come.
		let show_due = || {
			let now = kio::clock::now();
			while shows.queue.lock().unwrap().front().is_some_and(|(due, ..)| *due <= now) {
				let (_, play, frame) = shows.queue.lock().unwrap().pop_front().expect("peeked");
				self.show_play(play, Picture::Frame(frame));
			}
		};
		// The last channel on a strip to close drops what it has not played
		// yet, so a loop keeps its channel, sounding on, while a new cue drops
		// it, cutting off what the play before still had queued, pictures
		// included. The next play takes a new channel.
		let plays = async {
			let mut cue = *cues.borrow_and_update();
			// Where a loop's next play starts: where the last one ended, so
			// loops keep exact time while the decoders open within the lead.
			let mut next = None;
			loop {
				// Whether a loop holds its one moment, live until the next cue.
				let mut held = false;
				// Whether to rest until the next cue, rather than take it at once.
				let rest = if cue.stopped {
					prepared = None;
					true
				} else {
					if writer.is_none() && !self.silent.load(Ordering::Relaxed) {
						let strip = self.strip.clone().expect("media has a strip");
						writer = Some(Writer::new(&self.context.audio, strip)?);
					}
					let play = async {
						let (begin, end, following) = input
							.decode(self, prepared.take(), writer.as_mut(), &shows, next, cue.play)
							.await?;
						// A loop's next play hands its first over now, its
						// lead ahead, as this one did. One that lasts no time,
						// such as a single picture, would loop forever at one
						// moment, so it holds instead.
						held = following.is_some() && end <= begin;
						prepared = following.filter(|_| !held);
						if prepared.is_none() {
							kio::clock::sleep_until(end).await;
						}
						Ok::<_, Error>(end)
					};
					let played = tokio::select! {
						result = play => Some(result?),
						changed = cues.changed() => {
							// The feed is gone, which stops this driver anyway.
							if changed.is_err() {
								return std::future::pending().await;
							}
							None
						}
					};
					if let Some(end) = played {
						self.ran(cue.play, |run| {
							run.ended.get_or_insert(end);
						});
						next = Some(end);
						if prepared.is_some() {
							continue;
						}
					}
					played.is_some()
				};
				if rest {
					// A picture handed over late, past its moment, may still
					// wait to show when the play's end comes; shown after it,
					// it would read the ended source as live again.
					show_due();
					if !held {
						set(&self.status, Status::Ended);
					}
					self.ended(&mut cues).await;
				}
				writer = None;
				shows.queue.lock().unwrap().clear();
				cue = *cues.borrow_and_update();
				next = None;
			}
		};
		// Shows each picture handed over at its moment, across plays, so a
		// loop's next play can hand its first over before this one's last
		// has shown.
		let present = async {
			loop {
				show_due();
				let due = shows.queue.lock().unwrap().front().map(|(due, ..)| *due);
				match due {
					Some(due) => tokio::select! {
						() = kio::clock::sleep_until(due) => {}
						() = shows.handed.notified() => {}
					},
					None => shows.handed.notified().await,
				}
			}
		};
		tokio::select! {
			result = plays => result,
			() = present => unreachable!("pictures show for as long as the source plays"),
		}
	}

	/// Note how a media source's `play` runs, unless the feed has
	/// asked for another since or stopped it.
	fn ran(&self, play: u64, note: impl FnOnce(&mut Run)) {
		let mut latest = self.runs.lock().unwrap();
		if latest.run.play == play && latest.run.ended.is_none() {
			note(&mut latest.run);
		}
	}

	/// Show a picture of a media source's `play`, unless the feed
	/// has asked for another or stopped it since.
	fn show_play(&self, play: u64, picture: Picture) {
		let latest = self.runs.lock().unwrap();
		if latest.run.play == play && !latest.stopped {
			self.show(picture);
		}
	}

	/// Wait out a media source that ended or stopped until `cues` changes.
	async fn ended(&self, cues: &mut watch::Receiver<Cue>) {
		if cues.changed().await.is_err() {
			std::future::pending::<()>().await;
		}
	}

	/// Play `clip` once, each picture and sound at its moment, as part of the
	/// feed's `play`. The first is at `begin`, or as soon as the bus can sound it
	/// without one or once that has passed.
	///
	/// Each sound is handed to the bus [`WRITE_LEAD`] ahead of its moment, and
	/// each picture to `shows` then too, to show at the same moment.
	///
	/// Returns where it begins and ends, once all is handed over and the lead before the
	/// end has come, so a loop's next play hands its own first over
	/// in time. A sound lasts for its samples, and the last picture as long as
	/// the one before it. A clip that decodes to nothing fails.
	async fn play_clip(
		&self,
		clip: Clip,
		mut writer: Option<&mut Writer>,
		shows: &Shows,
		begin: Option<Instant>,
		play: u64,
	) -> Result<(Instant, Instant, Option<Clip>), Error> {
		set(&self.status, Status::Live);
		let broadcast = clip.consume();
		let mut video = match &clip.video {
			Some((name, config)) => {
				let consumer = Pictures::new(&broadcast, name, config, self.context.output).await?;
				Some(consumer)
			}
			None => None,
		};
		let mut audio = match (&clip.audio, &writer) {
			(Some((name, config)), Some(_)) => {
				Some(moq_audio::decode::Consumer::new(&broadcast, config, name.clone(), self.sounds()).await?)
			}
			_ => None,
		};

		// Decode the first of each before the clock starts. The video
		// worker requests packets one by one. The audio decoder runs
		// synchronously and only waits on its packet reader.
		let (stream, mut picture) = match &mut video {
			Some(consumer) => consumer.first(clip.stream).await?,
			None => (clip.stream, None),
		};
		let (stream, mut samples) = match &mut audio {
			Some(consumer) => stream.prime(next_samples(consumer)).await?,
			None => (stream, None),
		};
		let first = [
			picture.as_ref().map(|frame| elapsed(frame.timestamp)).transpose()?,
			samples.as_ref().map(|frame| elapsed(frame.timestamp)).transpose()?,
		];
		let Some(start) = first.into_iter().flatten().min() else {
			// Its tracks hold no frame that decodes, which a loop would only
			// play again at once, forever.
			return Err(Error::Media("the file decodes to no picture or sound".into()));
		};
		// Queue the first sound before announcing a start, so a clock stall
		// cannot leave the sound behind the pictures. Loops keep their start.
		let soonest = || kio::clock::now().saturating_add(WRITE_LEAD);
		// A loop that fell behind the clock starts afresh, rather than with its
		// first sound cut. The bus mixes a block at a time, so one within that is
		// on time.
		let begin = begin.filter(|begin| kio::clock::now() <= begin.saturating_add(BLOCK));
		let (begin, queued) = match (begin, &samples, &mut writer) {
			(Some(begin), ..) => (begin, 0),
			(None, Some(frame), Some(writer)) => {
				let after = elapsed(frame.timestamp)?.saturating_sub(start);
				writer.begin(soonest, after, &frame.data).await?
			}
			(None, ..) => (soonest(), 0),
		};
		self.ran(play, |run| {
			run.begun.get_or_insert(begin);
		});
		let playback = async {
			let at = |timestamp: moq_net::Timestamp| -> Result<Instant, Error> {
				Ok(begin.saturating_add(elapsed(timestamp)?.saturating_sub(start)))
			};

			let pictures = async {
				let Some(consumer) = &mut video else {
					return Ok(begin);
				};
				let mut end = begin;
				let mut previous = None;
				while let Some(frame) = picture.take() {
					clip.video_read.reached(elapsed(frame.timestamp)?);
					let frame = Arc::new(frame);
					let due = at(frame.timestamp)?;
					ahead(due, WRITE_LEAD).await;
					end = end.max(due.saturating_add(previous.map_or(Duration::ZERO, |previous| due - previous)));
					previous = Some(due);
					shows.queue.lock().unwrap().push_back((due, play, frame));
					shows.handed.notify_one();
					picture = consumer.next().await?;
				}
				clip.video_read.finished();
				Ok::<_, Error>(end)
			};
			let sounds = async {
				let (Some(consumer), Some(writer)) = (&mut audio, writer) else {
					return Ok(begin);
				};
				let bus = self.context.audio.config();
				let bytes = size_of::<f32>() * bus.layout.channels() as usize;
				let length = |data: &[u8]| {
					let frames = (data.len() / bytes) as u64;
					Duration::from_nanos(frames * 1_000_000_000 / u64::from(bus.sample_rate))
				};
				let mut end = begin;
				let mut queued = queued;
				while let Some(frame) = samples.take() {
					clip.audio_read.reached(elapsed(frame.timestamp)?);
					let due = at(frame.timestamp)?;
					ahead(due, moq_audio::bus::REACH).await;
					end = end.max(due.saturating_add(length(&frame.data)));
					let (before, rest) = frame.data.split_at(std::mem::take(&mut queued));
					writer.write(due.saturating_add(length(before)), rest).await?;
					samples = next_samples(consumer).await?;
				}
				clip.audio_read.finished();
				Ok::<_, Error>(end)
			};
			let (picture_end, sound_end) = tokio::try_join!(pictures, sounds)?;
			let end = picture_end.max(sound_end);
			ahead(end, WRITE_LEAD).await;
			Ok(end)
		};
		// Once the last packet is in, use the rest of this play to read
		// the next loop's header. A cue cancels both plays together.
		let read = async {
			let current = stream.pump(begin, start).await?;
			let following = if matches!(self.source, Source::Media { looping: true, .. }) {
				Some(clip.input.replay().await)
			} else {
				None
			};
			Ok::<_, Error>((current, following))
		};
		let (end, (_stream, following)) = tokio::try_join!(playback, read)?;
		Ok((begin, end, following.transpose()?))
	}

	/// Decode to the bus format, from the first group for a media file.
	fn sounds(&self) -> moq_audio::decode::Options {
		let bus = self.context.audio.config();
		let mut options = moq_audio::decode::Options::new();
		options.delay.max = None;
		options.output.format = moq_audio::Format::F32;
		options.output.sample_rate = Some(bus.sample_rate);
		options.output.layout = Some(bus.layout);
		options
	}
}

/// Decode one pass and optionally preload its successor.
trait Playback {
	type Clip;
	async fn decode(
		&self,
		driver: &Driver,
		prepared: Option<Self::Clip>,
		writer: Option<&mut Writer>,
		shows: &Shows,
		next: Option<Instant>,
		play: u64,
	) -> Result<(Instant, Instant, Option<Self::Clip>), Error>;
}

impl Playback for crate::media::Input {
	type Clip = Clip;
	async fn decode(
		&self,
		driver: &Driver,
		prepared: Option<Self::Clip>,
		writer: Option<&mut Writer>,
		shows: &Shows,
		next: Option<Instant>,
		play: u64,
	) -> Result<(Instant, Instant, Option<Self::Clip>), Error> {
		let clip = match prepared {
			Some(clip) => clip,
			None => self.replay().await?,
		};
		driver.play_clip(clip, writer, shows, next, play).await
	}
}

/// A media source's pictures, handed over [`WRITE_LEAD`] ahead of their moments
/// with their plays, and woken whenever one is.
#[derive(Default)]
struct Shows {
	queue: Mutex<VecDeque<(Instant, u64, Arc<moq_video::Frame>)>>,
	handed: Notify,
}

/// Wait to hand over what is due at `due`, `lead` ahead. One due within it is
/// handed over without a timer, which the timer wheel would round up to its next
/// millisecond, a moment too late.
async fn ahead(due: Instant, lead: Duration) {
	let at = due.saturating_sub(lead);
	if at > kio::clock::now() {
		kio::clock::sleep_until(at).await;
	}
}

/// A decoded frame's time since its track's zero.
fn elapsed(timestamp: moq_net::Timestamp) -> Result<Duration, Error> {
	Ok(Duration::try_from(timestamp).map_err(moq_video::Error::from)?)
}

/// The next sound `consumer` decodes, passing over gaps, or `None` at the end
/// of its track.
async fn next_samples(consumer: &mut moq_audio::decode::Consumer) -> Result<Option<moq_audio::Frame>, Error> {
	while let Some(read) = consumer.read().await? {
		if let moq_audio::decode::Read::Frame(frame) = read {
			return Ok(Some(frame));
		}
	}
	Ok(None)
}

/// The best enabled rendition the broadcast serves itself, of `renditions`
/// ranked best first.
///
/// One served from another broadcast would need that broadcast's own
/// subscription, which a source does not open, so a catalog offering only
/// those is refused rather than shown as black or played as silence.
pub(crate) fn pick<'a, C: Reference + Clone + 'a>(
	renditions: impl Iterator<Item = (&'a String, &'a C)>,
) -> Result<Option<(String, C)>, Error> {
	let mut foreign = None;
	for (id, config) in renditions {
		if config.broadcast().is_none() {
			return Ok(Some((id.clone(), config.clone())));
		}
		foreign.get_or_insert(id);
	}
	match foreign {
		Some(id) => Err(Error::Unsupported(format!(
			"rendition {id} is served from another broadcast"
		))),
		None => Ok(None),
	}
}

/// Start the feed for `source` and the driver that fills it.
fn open(name: &str, source: &Source, context: &Context, program: &Mix) -> (Feed, Driver) {
	let picture = Mailbox::default();
	let delivered = Delivered::default();
	let strip = source.has_audio().then(Strip::default);
	let status = kio::Producer::new(Status::Starting);

	let still = Arc::<AtomicBool>::default();
	let clock = matches!(source, Source::Broadcast { .. })
		.then(|| sync::Producer::new(VIDEO_DELAY).with_bounds(None, Some(MAX_DELAY)));
	let (cues, cued) = match source {
		Source::Media { .. } => {
			let (cues, cued) = watch::channel(Cue {
				play: 0,
				stopped: false,
			});
			(Some(cues), Some(cued))
		}
		_ => (None, None),
	};
	let silent = Arc::<AtomicBool>::default();
	let runs = Runs::new(Mutex::new(Latest {
		run: Run::default(),
		stopped: false,
	}));

	let feed = Feed {
		id: crate::collection::Id::fresh().as_u64(),
		source: source.clone(),
		picture: picture.clone(),
		delivered: delivered.clone(),
		strip: strip.clone(),
		status: status.consume(),
		still: still.clone(),
		cues,
		runs: runs.clone(),
		silent: silent.clone(),
		clock: clock.as_ref().map(sync::Producer::consume),
	};
	let driver = Driver {
		name: name.to_string(),
		source: source.clone(),
		context: context.clone(),
		picture,
		delivered,
		strip,
		status,
		still,
		cues: cued,
		runs,
		silent,
		program: program.clone(),
		clock,
	};
	// Drawn here rather than by its driver, so an edit's picture shows on the
	// frame that resizes its layers, with none blank between.
	if let Source::Text(text) = source {
		match text.draw() {
			Ok((size, pixels)) => driver.show(Picture::Rgba { size, pixels }),
			Err(err) => driver.stop(err.to_string()),
		}
	}
	(feed, driver)
}

/// The image track a broadcast without video shows as a still.
fn still(binary: &hang::catalog::Binary) -> Option<String> {
	binary
		.tracks
		.iter()
		.find(|(_, config)| {
			config.broadcast.is_none() && config.mime.as_deref().is_some_and(|mime| mime.starts_with("image/"))
		})
		.map(|(id, config)| Reference::track(config, id).to_string())
}

fn set(status: &kio::Producer<Status>, value: Status) {
	if let Ok(mut status) = status.write() {
		*status = value;
	}
}

/// Read a still image, decoded to straight-alpha RGBA, and the file it came from.
const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_IMAGE_ALLOC: u64 = 256 * 1024 * 1024;

fn image(file: std::fs::File, asset: &crate::AssetPath) -> Result<Picture, Error> {
	let metadata = file.metadata().map_err(|err| Error::Image(format!("{asset}: {err}")))?;
	if !metadata.is_file() {
		return Err(Error::Image(format!("{asset}: not a regular file")));
	}
	if metadata.len() > MAX_IMAGE_BYTES {
		return Err(Error::Image(format!("{asset}: image exceeds 32 MiB")));
	}
	let mut bytes = Vec::with_capacity(metadata.len().try_into().unwrap_or(usize::MAX));
	file.take(MAX_IMAGE_BYTES + 1)
		.read_to_end(&mut bytes)
		.map_err(|err| Error::Image(format!("{asset}: {err}")))?;
	if bytes.len() as u64 > MAX_IMAGE_BYTES {
		return Err(Error::Image(format!("{asset}: image exceeds 32 MiB")));
	}
	let picture = decode(&bytes).map_err(|err| Error::Image(format!("{asset}: {err}")))?;
	Ok(picture)
}

/// A PNG or JPEG file's picture, with a bounded decoder allocation.
fn decode(bytes: &[u8]) -> Result<Picture, image::ImageError> {
	let mut probe = image::ImageReader::new(Cursor::new(bytes));
	let mut limits = image::Limits::default();
	limits.max_alloc = Some(MAX_IMAGE_ALLOC);
	probe.limits(limits.clone());
	let (width, height) = probe.with_guessed_format()?.into_dimensions()?;
	let rgba_bytes = u64::from(width)
		.checked_mul(u64::from(height))
		.and_then(|pixels| pixels.checked_mul(4))
		.unwrap_or(u64::MAX);
	if rgba_bytes > MAX_IMAGE_ALLOC {
		return Err(image::ImageError::Limits(image::error::LimitError::from_kind(
			image::error::LimitErrorKind::InsufficientMemory,
		)));
	}
	let mut reader = image::ImageReader::new(Cursor::new(bytes));
	reader.limits(limits);
	let image = reader.with_guessed_format()?.decode()?.into_rgba8();
	Ok(Picture::Rgba {
		size: moq_video::Size::new(image.width(), image.height()),
		pixels: image.into_raw(),
	})
}

/// Helpers for tests across the crate.
#[cfg(test)]
pub(crate) mod test {
	use super::*;

	/// Replace a test feed's mailbox with a decoded frame. Production drivers
	/// use the same mailbox, so this exercises the compositor's normal take path
	/// without a capture or decoder dependency.
	pub(crate) fn show_frame(feed: &Feed, frame: moq_video::Frame) {
		feed.picture.lock().unwrap().show(Picture::Frame(Arc::new(frame)));
	}

	/// End what a test feed shows, as a driver whose source ended does.
	pub(crate) fn clear(feed: &Feed) {
		feed.picture.lock().unwrap().clear();
	}

	/// A context with no relay or device behind it, so broadcasts stay offline
	/// while the returned origin lives, whose bus starts now. Call from a
	/// [`tokio::task::LocalSet`].
	pub(crate) fn context(dir: &Path) -> (Context, moq_net::origin::Producer) {
		let (context, origin, _) = mixing_context(dir);
		(context, origin)
	}

	pub(crate) fn mixing_context(dir: &Path) -> (Context, moq_net::origin::Producer, Mixer) {
		let (origin, driver) = moq_net::origin::Producer::new(Default::default());
		tokio::task::spawn_local(moq_net::clock::run(driver));
		let (mixer, audio) = AudioBus::new(Default::default(), kio::clock::now()).unwrap();
		let context = Context {
			audio,
			origin: origin.consume(),
			media_root: Some(MediaRoot::new(dir, std::iter::empty()).unwrap()),
			output: moq_video::Output::Cpu,
		};
		(context, origin, mixer)
	}

	/// Run `drivers` on the local task set, and wait until every source in
	/// `sources` has left [`Status::Starting`].
	pub(crate) async fn start(sources: &Sources, drivers: Vec<Driver>) {
		for driver in drivers {
			tokio::task::spawn_local(driver.run());
		}
		for (_, feed) in sources.iter() {
			feed.status
				.wait(|status| match **status {
					Status::Starting => std::task::Poll::Pending,
					_ => std::task::Poll::Ready(()),
				})
				.await
				.expect("driver exited before starting");
		}
	}

	/// Wait until `f` returns something, without letting a paused clock move.
	///
	/// Decoding and probing an encoder run on moq-video's own threads off Apple
	/// platforms, which tokio cannot see: a runtime left idle while one works
	/// advances a paused clock to its earliest timer, which may lie past whatever
	/// the test was waiting for. Keeping a timer due now holds the clock where it
	/// is, but only on a whole millisecond: the timer wheel rounds a deadline up
	/// to one, so from between two a zero sleep is due at the next, and the idle
	/// runtime moves the clock a millisecond per loop. Move it with
	/// [`until_time`], which lands on one, never `tokio::time::advance`, which
	/// may not. A wait that never ends is a hang nextest kills.
	pub(crate) async fn until<T>(mut f: impl FnMut() -> Option<T>) -> T {
		loop {
			if let Some(value) = f() {
				return value;
			}
			// Through the timer driver, so due timers fire, but
			// due now, so a paused clock has nowhere later to jump to.
			#[expect(clippy::disallowed_methods, reason = "a zero sleep that holds the paused clock")]
			tokio::time::sleep(Duration::ZERO).await;
		}
	}

	/// Move a paused clock to `at`, rounded up to its millisecond, and no
	/// further: the timer due then is the earliest pending while the runtime
	/// waits for it. See [`until`].
	pub(crate) async fn until_time(at: Instant) {
		kio::clock::sleep_until(at).await;
	}

	/// Mix `mixer` along with the clock from `at` to `until`, 10 ms at a time,
	/// each block once the clock has passed it, returning the loudest `mix`
	/// got. A bus started at `at` mixes on the clock as the program's does.
	pub(crate) async fn listen(mixer: &mut Mixer, mix: &Mix, at: &mut Instant, until: Instant) -> f32 {
		const STEP: Duration = Duration::from_millis(10);
		let frames =
			(STEP.as_nanos() * u128::from(moq_audio::bus::Config::default().sample_rate) / 1_000_000_000) as usize;
		mix.level();
		let mut loudest = 0.0f32;
		while *at < until {
			*at = at.saturating_add(STEP);
			until_time(*at).await;
			mixer.advance(frames);
			loudest = loudest.max(mix.level().peak());
		}
		loudest
	}

	/// Run `f` on a local task set, as drivers need.
	pub(crate) async fn local<F: Future>(f: F) -> F::Output {
		tokio::task::LocalSet::new().run_until(f).await
	}

	/// A broadcast at `path` of a one-pixel PNG still.
	pub(crate) struct Still {
		_publication: moq_net::origin::Route,
		_catalog: moq_mux::catalog::Producer,
		_track: moq_net::track::Producer,
	}

	impl Still {
		pub(crate) fn new(origin: &moq_net::origin::Producer, path: &str, rgba: [u8; 4]) -> Self {
			let publication = origin.route(path, moq_net::origin::RouteOptions::hidden()).unwrap();
			let mut broadcast = publication.broadcast().clone();
			let mut catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
			let track = broadcast.create_track("still.png", None).unwrap();
			let pixel = image::RgbaImage::from_raw(1, 1, rgba.to_vec()).unwrap();
			let mut png = std::io::Cursor::new(Vec::new());
			pixel.write_to(&mut png, image::ImageFormat::Png).unwrap();
			track
				.append_group(moq_net::frame::Frame::new(
					moq_net::Timestamp::unscaled(0),
					bytes::Bytes::from(png.into_inner()),
				))
				.unwrap()
				.finish_at(1)
				.unwrap();
			let mut still = hang::catalog::BinaryConfig::new(hang::catalog::Mode::Snapshot);
			still.mime = Some("image/png".into());
			catalog
				.mutate(
					|root| {
						root.binary.tracks.insert("still.png".into(), still);
					},
					None,
				)
				.unwrap();
			publication.announce().unwrap();
			Self {
				_publication: publication,
				_catalog: catalog,
				_track: track,
			}
		}
	}
}

#[cfg(test)]
mod tests {
	mod broadcast_audio;
	mod mixer;
	use super::test::{Still, context, local, start, until, until_time};
	use super::*;
	use crate::collection::{Audio, Rgba};

	fn collection() -> Collection {
		let mut collection = Collection::new();
		let mut draft = collection.draft("Set up test");
		draft
			.set_source(
				"red",
				Some(Source::Color {
					color: Rgba([255, 0, 0, 255]),
				}),
			)
			.unwrap();
		draft
			.set_source(
				"guest",
				Some(Source::Broadcast {
					path: "room/guest".parse().unwrap(),
				}),
			)
			.unwrap();
		draft
			.set_audio(
				"guest",
				Some(Audio {
					heard: true,
					..Audio::default()
				}),
			)
			.unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		collection
	}

	/// A picture that replaces a clear before the compositor takes it still
	/// says the source cleared, once, and a clear alone holds no picture.
	#[test]
	fn a_clear_outlives_the_picture_after_it() {
		let picture = || Picture::Rgba {
			size: moq_video::Size::new(2, 1),
			pixels: vec![255; 8],
		};
		let mut slot = Slot::default();
		slot.show(picture());
		assert!(!slot.take().unwrap().cleared);
		slot.show(picture());
		slot.clear();
		let taken = slot.take().unwrap();
		assert!(taken.cleared && taken.picture.is_none());
		assert!(slot.take().is_none(), "cleared once");
		slot.clear();
		slot.show(picture());
		let taken = slot.take().unwrap();
		assert!(taken.cleared);
		assert!(matches!(taken.picture, Some(Picture::Rgba { size, .. }) if size == moq_video::Size::new(2, 1)));
		assert!(slot.take().is_none());
		slot.show(picture());
		assert!(!slot.take().unwrap().cleared);
	}

	#[tokio::test]
	async fn a_color_shows_one_pixel() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			assert_eq!(drivers.len(), 1);
			assert_eq!(sources.get("red").unwrap().status(), Status::Live);
			start(&sources, drivers).await;

			let red = sources.get("red").unwrap();
			assert_eq!(red.status(), Status::Live);
			assert!(red.strip().is_none(), "a color is silent");
			let Some(Picture::Rgba { size, pixels }) = red.next_picture() else {
				panic!("a color shows a picture");
			};
			assert_eq!(size, moq_video::Size::new(1, 1));
			assert_eq!(pixels, [255, 0, 0, 255]);
			assert!(red.next_picture().is_none(), "taken once");

			let guest = sources.get("guest").unwrap();
			assert_eq!(guest.status(), Status::Offline, "nothing is announced");
			assert!(guest.strip().is_some(), "a broadcast feeds the bus");
		})
		.await;
	}

	/// A broadcast source follows catalog updates: when a better rendition
	/// appears, it switches to it without the broadcast restarting.
	#[tokio::test(start_paused = true)]
	async fn a_broadcast_follows_its_catalog() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let publication = origin
				.route("room/guest", moq_net::origin::RouteOptions::hidden())
				.unwrap();
			let mut broadcast = publication.broadcast().clone();
			let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
			// A known bitrate ranks a rendition above one without.
			let audio = |name: &str, bitrate: Option<u64>| {
				let track = broadcast
					.create_track(name, catalog.track_info(hang::catalog::PRIORITY.audio))
					.unwrap();
				let mut config = hang::catalog::AudioConfig::new(hang::catalog::AudioCodec::Opus, 48_000, 2);
				config.bitrate = bitrate;
				catalog
					.audio(
						track,
						moq_mux::catalog::hang::Wire::legacy(moq_mux::container::Kind::Audio),
						config,
					)
					.unwrap()
			};
			let first = audio("first", None);
			publication.announce().unwrap();

			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			start(&sources, drivers).await;

			let mut first = first.demand();
			while !first.wanted_changed().await.unwrap() {}

			let second = audio("second", Some(128_000));
			let mut second = second.demand();
			while !second.wanted_changed().await.unwrap() {}
			while first.wanted_changed().await.unwrap() {}
			assert_eq!(sources.get("guest").unwrap().status(), Status::Live);
		})
		.await;
	}

	/// A rendition that keeps its catalog ID but points at a replacement track,
	/// as the JS publisher does on a codec change, moves playback to that track.
	#[tokio::test(start_paused = true)]
	async fn a_broadcast_follows_a_renditions_track() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let publication = origin
				.route("room/guest", moq_net::origin::RouteOptions::hidden())
				.unwrap();
			let mut broadcast = publication.broadcast().clone();
			let mut catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
			let info = catalog.track_info(hang::catalog::PRIORITY.audio);
			let first = broadcast.create_track("first", info.clone()).unwrap();
			let second = broadcast.create_track("second", info).unwrap();
			let point = |catalog: &mut moq_mux::catalog::Producer, track: &str| {
				let mut config = hang::catalog::AudioConfig::new(hang::catalog::AudioCodec::Opus, 48_000, 2);
				config.track = Some(track.into());
				catalog
					.mutate(
						|catalog| {
							catalog.audio.renditions.insert("audio".into(), config);
						},
						None,
					)
					.unwrap();
			};
			point(&mut catalog, "first");
			publication.announce().unwrap();

			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			start(&sources, drivers).await;

			let mut first = first.demand();
			while !first.wanted_changed().await.unwrap() {}

			point(&mut catalog, "second");
			let mut second = second.demand();
			while !second.wanted_changed().await.unwrap() {}
			while first.wanted_changed().await.unwrap() {}
			assert_eq!(sources.get("guest").unwrap().status(), Status::Live);
		})
		.await;
	}

	/// A catalog whose only rendition lives in another broadcast fails the
	/// source rather than leaving it live and silent.
	#[tokio::test(start_paused = true)]
	async fn a_foreign_rendition_is_refused() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let publication = origin
				.route("room/guest", moq_net::origin::RouteOptions::hidden())
				.unwrap();
			let mut broadcast = publication.broadcast().clone();
			let mut catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
			let mut config = hang::catalog::AudioConfig::new(hang::catalog::AudioCodec::Opus, 48_000, 2);
			config.broadcast = Some(moq_net::path::Relative::new("../other").unwrap());
			catalog
				.mutate(
					|catalog| {
						catalog.audio.renditions.insert("audio".into(), config);
					},
					None,
				)
				.unwrap();
			publication.announce().unwrap();

			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			start(&sources, drivers).await;

			let guest = sources.get("guest").unwrap();
			for _ in 0..1000 {
				if let Status::Failed(reason) = guest.status() {
					assert!(reason.contains("another broadcast"), "{reason}");
					return;
				}
				tokio::task::yield_now().await;
			}
			panic!("the source never failed: {:?}", guest.status());
		})
		.await;
	}

	/// A live broadcast, writing nothing until the test does.
	struct Live {
		_publication: moq_net::origin::Route,
		broadcast: moq_net::broadcast::Producer,
		catalog: moq_mux::catalog::Producer,
		video_track: moq_net::track::Producer,
		video: moq_video::encode::Publisher,
		encoder: moq_video::encode::Encoder,
		audio: Option<moq_audio::encode::Producer>,
	}

	/// A video track listed in `catalog`, writing its timestamps verbatim.
	async fn rendition<E: moq_mux::catalog::hang::CatalogExt>(
		broadcast: &moq_net::broadcast::Producer,
		catalog: &moq_mux::catalog::Producer<E>,
	) -> (
		moq_video::encode::Publisher,
		moq_video::encode::Encoder,
		moq_net::track::Producer,
	) {
		let mut config = moq_video::encode::Config::new(64, 64, moq_video::FrameRate::new(30, 1).unwrap());
		config.backend = moq_video::encode::Backend::Software;
		let rendition = config.probe().await.unwrap();
		let reserved = catalog.reserve().with_interval(config.effective_join());
		let track = broadcast.unique_track(".avc3", reserved.track_info(hang::catalog::PRIORITY.video));
		let video = moq_video::encode::Publisher::new(track.clone(), reserved, rendition).unwrap();
		(video, moq_video::encode::Encoder::new(&config).unwrap(), track)
	}

	/// A broadcast with a video track, and an audio one with `audio`.
	async fn live(origin: &moq_net::origin::Producer, audio: bool) -> Live {
		let path = "room/guest";
		let publication = origin.route(path, moq_net::origin::RouteOptions::hidden()).unwrap();
		let mut broadcast = publication.broadcast().clone();
		let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
		let (video, encoder, video_track) = rendition(&broadcast, &catalog).await;
		let audio = audio.then(|| {
			let input = moq_audio::encode::Input::default();
			let mut options = moq_audio::encode::Options::default();
			options.config = moq_audio::encode::Config::from_input(moq_audio::encode::Codec::Pcm, &input);
			moq_audio::encode::Producer::new(&broadcast, catalog.clone(), input, &options).unwrap()
		});
		publication.announce().unwrap();
		Live {
			_publication: publication,
			broadcast,
			catalog,
			video_track,
			video,
			encoder,
			audio,
		}
	}

	/// Encode and publish one gray picture stamped `at`.
	fn picture(producer: &mut moq_video::encode::Publisher, encoder: &mut moq_video::encode::Encoder, at: u64) {
		let gray = vec![0x80; 64 * 64 * 4];
		let surface = moq_video::Surface::rgba(&gray, moq_video::Size::new(64, 64)).unwrap();
		let frame = moq_video::Frame::new(moq_net::Timestamp::from_millis(at).unwrap(), surface);
		encoder.encode(&frame).unwrap();
		while let Some(encoded) = encoder.receive().unwrap() {
			producer.publish(&encoded).unwrap();
		}
	}

	/// The picture a feed shows next, once it shows one.
	async fn shown(feed: &Feed) -> Duration {
		until(|| match feed.next_picture() {
			Some(Picture::Frame(frame)) => Some(Duration::try_from(frame.timestamp).unwrap()),
			Some(_) => panic!("a broadcast shows only frames"),
			None => None,
		})
		.await
	}

	/// Without audio to follow, a broadcast's picture shows [`VIDEO_DELAY`]
	/// after it arrives, not on arrival.
	#[tokio::test(start_paused = true)]
	async fn a_picture_waits_for_its_moment() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let mut live = live(&origin, false).await;
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			start(&sources, drivers).await;
			let feed = sources.get("guest").unwrap();
			let clock = feed.clock.clone().unwrap();

			until_time(kio::clock::now()).await;
			let arrived = kio::clock::now();
			picture(&mut live.video, &mut live.encoder, 1_000);
			let stamp = moq_net::Timestamp::from_millis(1_000).unwrap();
			let due = until(|| clock.due(stamp)).await;
			assert_eq!(due, arrived.saturating_add(VIDEO_DELAY));
			assert!(feed.next_picture().is_none(), "shown on arrival");
			until_time(due).await;
			assert_eq!(shown(feed).await, Duration::try_from(stamp).unwrap());
			assert_eq!(feed.delay(), Some(VIDEO_DELAY));
		})
		.await;
	}

	/// A broadcast without video shows its still, which never stalls.
	#[tokio::test(start_paused = true)]
	async fn a_broadcast_shows_a_still() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let _still = Still::new(&origin, "room/guest", [255, 0, 0, 255]);
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			start(&sources, drivers).await;
			let feed = sources.get("guest").unwrap();
			let pixels = until(|| match feed.next_picture() {
				Some(Picture::Rgba { pixels, .. }) => Some(pixels),
				_ => None,
			})
			.await;
			assert_eq!(pixels, [255, 0, 0, 255]);
			// It sends nothing until it changes, which is no stall.
			assert_eq!(feed.stalled(kio::clock::now().saturating_add(STALL * 3)), None);
		})
		.await;
	}

	/// A live broadcast that stops delivering new pictures reports a stall
	/// once the stall window elapses.
	#[tokio::test]
	async fn a_live_source_without_new_deliveries_stalls() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let start = kio::clock::now();
			let (broadcast, driver) = open(
				"source",
				&Source::Broadcast {
					path: "camera".parse().unwrap(),
				},
				&context,
				&context.audio.bus().mix(),
			);
			set(&driver.status, Status::Live);

			assert_eq!(broadcast.stalled(start.saturating_add(STALL)), None, "no picture yet");
			*driver.delivered.lock().unwrap() = Some(start);
			assert_eq!(broadcast.stalled(start.saturating_add(STALL / 2)), None);
			assert_eq!(
				broadcast.stalled(start.saturating_add(STALL * 3)),
				Some(Stall::Picture(STALL * 3))
			);
		})
		.await;
	}

	/// A broadcast that comes back, or drops its video, has delivered nothing it
	/// could have stalled since.
	#[tokio::test(start_paused = true)]
	async fn a_reconnect_or_dropped_video_is_no_stall() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let mut first = live(&origin, false).await;
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			start(&sources, drivers).await;
			let feed = sources.get("guest").unwrap();
			let clock = feed.clock.clone().unwrap();
			let deliver = async |live: &mut Live| {
				picture(&mut live.video, &mut live.encoder, 1_000);
				let stamp = moq_net::Timestamp::from_millis(1_000).unwrap();
				until_time(until(|| clock.due(stamp)).await).await;
				shown(feed).await;
				let stalled = kio::clock::now().saturating_add(STALL * 5);
				assert!(feed.stalled(stalled).is_some(), "a frozen picture stalls");
			};
			deliver(&mut first).await;
			drop(first);
			until(|| (feed.status() == Status::Offline).then_some(())).await;
			until_time(kio::clock::now().saturating_add(STALL * 5)).await;

			let mut again = live(&origin, true).await;
			until(|| (feed.status() == Status::Live).then_some(())).await;
			assert_eq!(feed.stalled(kio::clock::now()), None, "it only just came back");

			feed.take();
			deliver(&mut again).await;
			let Live { video, .. } = again;
			drop(video.finish().unwrap());
			until(|| feed.take().filter(|taken| taken.cleared)).await;
			assert_eq!(feed.status(), Status::Live);
			assert_eq!(feed.stalled(kio::clock::now().saturating_add(STALL * 5)), None);
		})
		.await;
	}

	/// A video track replaced by one stamped earlier starts its own delay over,
	/// rather than showing every picture on arrival against the old track's.
	#[tokio::test(start_paused = true)]
	async fn a_replacement_track_keeps_its_delay() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let mut live = live(&origin, false).await;
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			start(&sources, drivers).await;
			let feed = sources.get("guest").unwrap();
			let clock = feed.clock.clone().unwrap();
			picture(&mut live.video, &mut live.encoder, 1_000);
			let first = moq_net::Timestamp::from_millis(1_000).unwrap();
			let due = until(|| clock.due(first)).await;
			until_time(due).await;
			assert_eq!(shown(feed).await, Duration::try_from(first).unwrap());

			let (video, mut encoder, _) = rendition(&live.broadcast, &live.catalog).await;
			// Finished before it goes, as a publisher retires a rendition: one
			// dropped unfinished aborts its track, which fails the source if
			// that reaches it before the catalog naming the replacement does.
			let old = std::mem::replace(&mut live.video, video);
			drop(old.finish().unwrap());
			until_time(kio::clock::now()).await;
			let arrived = kio::clock::now();
			// Stamped half a second before the first track's last picture, which
			// that track's clock passed long ago.
			picture(&mut live.video, &mut encoder, 500);
			let moved = until(|| match feed.next_picture() {
				Some(Picture::Frame(frame)) => panic!("{:?} shown on arrival", frame.timestamp),
				_ => clock.due(first).filter(|at| *at != due),
			})
			.await;
			assert!(moved > due, "the replacement re-anchored behind the first track");
			until_time(
				arrived
					.saturating_add(VIDEO_DELAY)
					.saturating_sub(Duration::from_millis(1)),
			)
			.await;
			assert!(feed.next_picture().is_none(), "shown before its delay");
			until_time(arrived.saturating_add(VIDEO_DELAY)).await;
			assert!(
				shown(feed).await < Duration::try_from(first).unwrap(),
				"stamped before the first track"
			);
		})
		.await;
	}

	/// A picture shows with the sound stamped alike, on the audio target.
	/// Through a sound stall the pictures play on, each on its moment, and the
	/// sound's late backlog holds none back.
	#[tokio::test(start_paused = true)]
	async fn a_picture_plays_with_its_sound_and_through_its_stall() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let mut live = live(&origin, true).await;
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			start(&sources, drivers).await;
			let feed = sources.get("guest").unwrap();
			let clock = feed.clock.clone().unwrap();
			let stamp = |millis: u64| moq_net::Timestamp::from_millis(millis).unwrap();
			// 20 ms of silence at the bus's 48 kHz stereo.
			let silence =
				|millis: u64| moq_audio::Frame::new(stamp(millis), vec![0u8; 960 * 2 * size_of::<f32>()].into());

			until_time(kio::clock::now()).await;
			let arrived = kio::clock::now();
			live.audio.as_mut().unwrap().write(&silence(1_000)).unwrap();
			let due = until(|| clock.due(stamp(1_000))).await;
			let delay = clock.delay();
			assert_eq!(delay, Duration::from_millis(60), "cold jitter target plus a PCM frame");
			assert_eq!(due, arrived.saturating_add(delay));
			picture(&mut live.video, &mut live.encoder, 1_000);
			until_time(due.saturating_sub(Duration::from_millis(1))).await;
			assert!(feed.next_picture().is_none(), "shown before its sound");
			until_time(due).await;
			assert_eq!(shown(feed).await, Duration::try_from(stamp(1_000)).unwrap());
			assert_eq!(feed.delay(), Some(delay));

			// The sound stalls; each picture still shows on its moment.
			for index in 1..=10 {
				let at = 1_000 + index * 100;
				until_time(arrived.saturating_add(Duration::from_millis(index * 100))).await;
				picture(&mut live.video, &mut live.encoder, at);
				let due = (arrived.saturating_add(Duration::from_millis(index * 100))).saturating_add(delay);
				until_time(due.saturating_sub(Duration::from_millis(1))).await;
				assert!(feed.next_picture().is_none(), "{at} shown before its moment");
				until_time(due).await;
				assert_eq!(
					shown(feed).await,
					Duration::try_from(stamp(at)).unwrap(),
					"held by the stalled sound"
				);
			}

			// The backlog lands at once, late, and the pictures play on.
			let audio = live.audio.as_mut().unwrap();
			for at in (1_020..=2_000).step_by(20) {
				audio.write(&silence(at)).unwrap();
			}
			let at = 1_000 + kio::clock::now().duration_since(arrived).as_millis() as u64;
			picture(&mut live.video, &mut live.encoder, at);
			let due = until(|| clock.due(stamp(at))).await;
			until_time(due).await;
			assert_eq!(shown(feed).await, Duration::try_from(stamp(at)).unwrap());
		})
		.await;
	}

	/// A sound that breaks off keeps the moments of the tail it queued until
	/// the media replacing it arrives, rather than dropping it unplayed.
	#[tokio::test(start_paused = true)]
	async fn a_broken_off_sound_keeps_its_tail() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let mut live = live(&origin, true).await;
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			start(&sources, drivers).await;
			let feed = sources.get("guest").unwrap();
			let clock = feed.clock.clone().unwrap();
			let stamp = |millis: u64| moq_net::Timestamp::from_millis(millis).unwrap();
			let silence =
				|millis: u64| moq_audio::Frame::new(stamp(millis), vec![0u8; 960 * 2 * size_of::<f32>()].into());

			until_time(kio::clock::now()).await;
			let audio = live.audio.as_mut().unwrap();
			for at in (1_000..1_100).step_by(20) {
				audio.write(&silence(at)).unwrap();
			}
			let due = until(|| clock.due(stamp(1_080))).await;
			audio.discontinuity().unwrap();
			until_time(kio::clock::now().saturating_add(Duration::from_millis(10))).await;
			assert_eq!(clock.due(stamp(1_080)), Some(due), "the tail lost its moment");
		})
		.await;
	}

	/// Dropping a feed stops its driver, which is what releases a device.
	#[tokio::test]
	async fn a_dropped_feed_stops_its_driver() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut drivers = sources.sync(&collection());
			let driver = drivers.pop().unwrap();
			let running = tokio::task::spawn_local(driver.run());
			tokio::task::yield_now().await;
			assert!(!running.is_finished());

			assert!(sources.sync(&Collection::new()).is_empty());
			running.await.unwrap();
		})
		.await;
	}

	#[tokio::test]
	async fn dropping_a_starting_driver_fails_its_feed() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			let guest = sources.get("guest").unwrap();
			assert_eq!(guest.status(), Status::Starting);
			drop(drivers);
			assert_eq!(
				guest.status(),
				Status::Failed("source driver dropped before starting".into())
			);
			assert!(guest.strip().is_some());
			assert_eq!(sources.get("red").unwrap().status(), Status::Live);
		})
		.await;
	}

	#[tokio::test]
	async fn a_driver_that_cannot_run_fails_its_feed() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			for driver in sources.sync(&collection()) {
				driver.fail("no thread");
			}
			assert_eq!(
				sources.get("guest").unwrap().status(),
				Status::Failed("no thread".into())
			);
			assert_eq!(sources.get("red").unwrap().status(), Status::Live);
		})
		.await;
	}

	#[tokio::test]
	async fn an_image_loads_relative_to_the_scene_file() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let mut png = image::RgbaImage::new(3, 2);
			png.put_pixel(2, 1, image::Rgba([1, 2, 3, 4]));
			png.save(dir.path().join("logo.png")).unwrap();

			let mut collection = Collection::new();
			let mut draft = collection.draft("Set up test");
			draft
				.set_source(
					"logo",
					Some(Source::Image {
						path: "logo.png".parse().unwrap(),
					}),
				)
				.unwrap();
			draft
				.set_source(
					"missing",
					Some(Source::Image {
						path: "missing.png".parse().unwrap(),
					}),
				)
				.unwrap();
			collection.apply(&draft.finish().unwrap()).unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;

			let Some(Picture::Rgba { size, pixels }) = sources.get("logo").unwrap().next_picture() else {
				panic!("an image shows a picture");
			};
			assert_eq!(size, moq_video::Size::new(3, 2));
			assert_eq!(pixels[pixels.len() - 4..], [1, 2, 3, 4]);

			let Status::Failed(reason) = sources.get("missing").unwrap().status() else {
				panic!("a missing image fails");
			};
			assert!(reason.contains("missing.png"), "{reason}");
		})
		.await;
	}

	#[tokio::test]
	async fn local_images_fail_without_a_media_root() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (mut context, _origin) = context(dir.path());
			context.media_root = None;
			let mut collection = Collection::new();
			collection.put_source(
				"logo",
				Source::Image {
					path: "logo.png".parse().unwrap(),
				},
			);
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			assert!(
				matches!(sources.get("logo").unwrap().status(), Status::Failed(reason) if reason.contains("media-dir"))
			);
		})
		.await;
	}

	#[test]
	fn media_root_confines_symlinks_and_private_files() {
		let root = tempfile::tempdir().unwrap();
		let outside = tempfile::tempdir().unwrap();
		std::fs::write(root.path().join("logo.png"), b"asset").unwrap();
		std::fs::write(root.path().join("room.jwk"), b"private").unwrap();
		std::fs::write(outside.path().join("outside.png"), b"outside").unwrap();
		#[cfg(unix)]
		std::os::unix::fs::symlink(outside.path().join("outside.png"), root.path().join("link.png")).unwrap();
		let media = MediaRoot::new(root.path(), vec![root.path().join("room.jwk")]).unwrap();
		let logo: crate::AssetPath = "logo.png".parse().unwrap();
		assert!(media.resolve(&logo).is_ok());
		let private: crate::AssetPath = "room.jwk".parse().unwrap();
		assert!(media.resolve(&private).is_err());
		#[cfg(unix)]
		{
			let link: crate::AssetPath = "link.png".parse().unwrap();
			assert!(media.resolve(&link).is_err());
		}
	}

	#[cfg(unix)]
	#[test]
	fn canonicalize_missing_resolves_multiple_missing_components_and_symlink_parents() {
		let root = tempfile::tempdir().unwrap();
		let real = root.path().join("real");
		std::fs::create_dir(&real).unwrap();
		std::os::unix::fs::symlink(&real, root.path().join("alias")).unwrap();
		let path = root.path().join("alias").join("one").join("two");
		let resolved = canonicalize_missing(&path);
		assert_eq!(resolved, real.canonicalize().unwrap().join("one").join("two"));
	}

	#[cfg(unix)]
	#[test]
	fn canonicalize_missing_resolves_dangling_symlink_targets() {
		let root = tempfile::tempdir().unwrap();
		let link = root.path().join("private.toml");
		std::os::unix::fs::symlink("missing/secrets.toml", &link).unwrap();
		let root = root.path().canonicalize().unwrap();
		assert_eq!(canonicalize_missing(&link), root.join("missing/secrets.toml"));
	}

	/// A `..` applies to where a symlink leads, not to where it is, as opening
	/// the path would, and folds only what is missing.
	#[cfg(unix)]
	#[test]
	fn canonicalize_missing_takes_a_parent_after_its_symlink() {
		use std::os::unix::fs::symlink;
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path().canonicalize().unwrap();
		std::fs::create_dir_all(root.join("private/v2")).unwrap();
		symlink("private/v2", root.join("current")).unwrap();
		symlink("current/../secrets.toml", root.join("link.toml")).unwrap();
		symlink("gone/../current/../new/./../secrets.toml", root.join("far.toml")).unwrap();
		symlink("loop.toml", root.join("loop.toml")).unwrap();
		let secrets = root.join("private/secrets.toml");
		for path in ["link.toml", "far.toml", "current/../secrets.toml"] {
			assert_eq!(canonicalize_missing(&root.join(path)), secrets, "{path}");
		}
		assert_eq!(canonicalize_missing(&root.join("loop.toml")), root.join("loop.toml"));

		// The private file is excluded even when it appears after the root opens.
		let media = MediaRoot::new(&root, ["link.toml".into()]).unwrap();
		std::fs::write(&secrets, b"private").unwrap();
		std::fs::write(root.join("secrets.toml"), b"public").unwrap();
		assert_eq!(
			canonicalize_missing(&root.join("link.toml")),
			secrets.canonicalize().unwrap()
		);
		assert!(media.resolve(&"private/secrets.toml".parse().unwrap()).is_err());
		assert!(media.resolve(&"secrets.toml".parse().unwrap()).is_ok());
	}

	#[test]
	fn image_rejects_oversized_and_non_regular_files() {
		let dir = tempfile::tempdir().unwrap();
		let oversized = dir.path().join("oversized.png");
		let file = std::fs::File::create(&oversized).unwrap();
		file.set_len(MAX_IMAGE_BYTES + 1).unwrap();
		let oversized_asset: crate::AssetPath = "oversized.png".parse().unwrap();
		assert!(image(std::fs::File::open(&oversized).unwrap(), &oversized_asset).is_err());
		let directory_asset: crate::AssetPath = "directory".parse().unwrap();
		assert!(image(std::fs::File::open(dir.path()).unwrap(), &directory_asset).is_err());
	}

	/// Text shows as soon as it is synced, so an edit never leaves a blank frame.
	#[tokio::test]
	async fn a_text_shows_as_it_opens() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = Collection::new();
			for words in ["Live", "Back soon"] {
				let text = crate::Text::new(words).unwrap();
				let bounds = text.bounds();
				collection.put_source("title", Source::Text(text));
				let drivers = sources.sync(&collection);
				let title = sources.get("title").unwrap();
				assert_eq!(title.status(), Status::Live);
				let Some(Picture::Rgba { size, .. }) = title.next_picture() else {
					panic!("{words} shows");
				};
				assert_eq!((size.width, size.height), (bounds.0.get(), bounds.1.get()));
				start(&sources, drivers).await;
				assert_eq!(sources.get("title").unwrap().status(), Status::Live);
				assert!(sources.sync(&collection).is_empty(), "it is drawn once");
			}
		})
		.await;
	}
}

#[cfg(test)]
mod media_tests {
	mod stall_test;
	mod stream_test;
	use super::test::{context, listen, local, mixing_context, start, until, until_time};
	use super::*;
	use crate::Audio;
	use crate::media::tests::{CLIP, FASTSTART, REGULAR, SILENT, TONE};

	/// A collection of media sources, each named for its file in `dir`, which
	/// is written with its bytes, and whether it loops and restarts.
	fn media(dir: &Path, files: &[(&str, &[u8], bool, bool)]) -> Collection {
		let mut collection = Collection::new();
		for (name, bytes, looping, restart) in files {
			std::fs::write(dir.join(name), bytes).unwrap();
			let source = Source::Media {
				path: (*name).parse().unwrap(),
				looping: *looping,
				restart: *restart,
			};
			let mut draft = collection.draft("Set up test");
			draft.set_source(name, Some(source)).unwrap();
			draft
				.set_audio(
					name,
					Some(Audio {
						heard: true,
						..Audio::default()
					}),
				)
				.unwrap();
			collection.apply(&draft.finish().unwrap()).unwrap();
		}
		collection
	}

	/// The next picture `feed` shows, and when it showed. The clock moves only to a play's beginning, which
	/// comes the write lead after its first picture decodes.
	async fn shown(feed: &Feed) -> (moq_net::Timestamp, Instant) {
		loop {
			let next = until(|| match feed.next_picture() {
				Some(Picture::Frame(frame)) => Some(Ok(frame.timestamp)),
				Some(_) => panic!("not a decoded picture"),
				None => feed.run().begun.filter(|begun| *begun > kio::clock::now()).map(Err),
			})
			.await;
			match next {
				Ok(timestamp) => return (timestamp, kio::clock::now()),
				Err(begun) => until_time(begun).await,
			}
		}
	}

	/// Check that the clip's pictures after `first`, which showed at `begin`,
	/// each show at its moment and not before, stepping the clock to one moment
	/// at a time. Each step waits for its picture: pictures decode on a thread
	/// tokio cannot see, so a clock moved past several moments at once runs on
	/// ahead of the ones not decoded yet, which then show late.
	async fn plays_on_time(feed: &Feed, first: moq_net::Timestamp, begin: Instant) {
		for index in 1..10u64 {
			let into = Duration::from_millis(index * 100);
			// Within the timer wheel's millisecond of when the test saw the first.
			until_time(begin.saturating_add(into).saturating_sub(Duration::from_millis(2))).await;
			assert!(feed.next_picture().is_none(), "picture {index} before its moment");
			until_time(begin.saturating_add(into)).await;
			let (timestamp, _) = shown(feed).await;
			assert_eq!(
				Duration::try_from(timestamp).unwrap() - Duration::try_from(first).unwrap(),
				into
			);
		}
	}

	/// Wait until `name` reads as `status`, without moving the clock.
	async fn until_status(sources: &Sources, name: &str, status: Status) {
		until(|| (sources.get(name).unwrap().status() == status).then_some(())).await;
	}

	/// A file shows each picture at its moment, the first at once. Past its
	/// end it holds the last picture, reads as ended, and plays again from
	/// its start when asked.
	#[tokio::test(start_paused = true)]
	async fn a_media_file_plays_once_and_holds_its_end() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let collection = media(dir.path(), &[("clip.mkv", CLIP, false, false)]);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let feed = sources.get("clip.mkv").unwrap();

			let (first, begin) = shown(feed).await;
			assert_eq!(feed.status(), Status::Live);
			plays_on_time(feed, first, begin).await;

			// The last picture lasts as long as the one before it, and the
			// sound runs a little past it.
			until_time(begin.saturating_add(Duration::from_millis(990))).await;
			assert_eq!(feed.status(), Status::Live);
			until_time(begin.saturating_add(Duration::from_millis(1_100))).await;
			until_status(&sources, "clip.mkv", Status::Ended).await;
			assert!(feed.next_picture().is_none(), "the last picture holds");

			feed.play().unwrap();
			assert_eq!(feed.picture_size(), None);
			let taken = feed.take().expect("the held picture is cleared at once");
			assert!(taken.cleared && taken.picture.is_none());
			let (again, _) = shown(feed).await;
			assert_eq!(again, first, "from the start");
			assert_eq!(feed.status(), Status::Live);
		})
		.await;
	}

	/// A playing file stopped goes blank and silent at once, sound it had
	/// queued included, ending its play there, and plays from its start
	/// again when asked. Only a media source stops.
	#[tokio::test(start_paused = true)]
	async fn a_stopped_media_file_goes_blank_and_silent() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin, mut mixer) = mixing_context(dir.path());
			let mut at = context.audio.mixed().start();
			let mut sources = Sources::new(context);
			let mut collection = media(dir.path(), &[("clip.mkv", CLIP, false, false)]);
			let red = Source::Color {
				color: crate::Rgba([255, 0, 0, 255]),
			};
			collection.put_source("red", red);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let feed = sources.get("clip.mkv").unwrap();
			let program = sources.mix().clone();

			let (first, begun) = shown(feed).await;
			let heard = listen(
				&mut mixer,
				&program,
				&mut at,
				begun.saturating_add(Duration::from_millis(300)),
			)
			.await;
			assert!(heard > 0.0, "the clip sounds before it stops");

			feed.stop().unwrap();
			let stopped = kio::clock::now();
			assert_eq!(feed.picture_size(), None);
			let taken = feed.take().expect("blank at once");
			assert!(taken.cleared && taken.picture.is_none());
			assert_eq!(feed.run().ended, Some(stopped));
			until_status(&sources, "clip.mkv", Status::Ended).await;
			let heard = listen(
				&mut mixer,
				&program,
				&mut at,
				stopped.saturating_add(Duration::from_millis(500)),
			)
			.await;
			assert_eq!(heard, 0.0, "nothing it queued plays");
			assert!(
				!matches!(feed.next_picture(), Some(Picture::Frame(_))),
				"no picture after the stop"
			);
			assert_eq!(feed.run().ended, Some(stopped), "the play stays ended there");

			feed.play().unwrap();
			let (again, _) = shown(feed).await;
			assert_eq!(again, first, "from the start");
			assert_eq!(feed.status(), Status::Live);
			let red = sources.get("red").unwrap();
			assert!(matches!(red.stop(), Err(Error::Unsupported(_))));
		})
		.await;
	}

	/// A looping file starts over at its end, never reading as ended.
	#[tokio::test(start_paused = true)]
	async fn a_looping_media_file_starts_over() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let collection = media(dir.path(), &[("clip.mkv", CLIP, true, false)]);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let feed = sources.get("clip.mkv").unwrap();

			let (first, begin) = shown(feed).await;
			plays_on_time(feed, first, begin).await;
			until_time(begin.saturating_add(Duration::from_millis(998))).await;
			assert!(feed.next_picture().is_none(), "the start again before the end");
			// The second play begins where the first ended, its sound a little
			// past its last picture; holding the clock there keeps the second
			// play's next picture from replacing its first.
			let end = until(|| feed.run().ended).await;
			until_time(end).await;
			let (again, _) = shown(feed).await;
			assert_eq!(again, first);
			assert_eq!(feed.status(), Status::Live);
		})
		.await;
	}

	/// A looping file that lasts no time holds its picture, live, rather than
	/// looping at one moment forever, and plays again when asked.
	#[tokio::test(start_paused = true)]
	async fn a_loop_of_one_moment_holds_its_picture() {
		for pictures in [1, 2] {
			local(async {
				let dir = tempfile::tempdir().unwrap();
				let (context, _origin) = context(dir.path());
				let mut sources = Sources::new(context);
				let bytes = crate::media::test::moment(pictures);
				let files = [("still.mkv", &*bytes, true, false), ("once.mkv", &*bytes, false, false)];
				let collection = media(dir.path(), &files);
				let drivers = sources.sync(&collection);
				start(&sources, drivers).await;
				let feed = sources.get("still.mkv").unwrap();
				let (first, _) = shown(feed).await;
				let ended = until(|| feed.run().ended).await;
				assert_eq!(Some(ended), feed.run().begun);
				// A paused clock does not wait for a decoder's thread, so give
				// another pass the time the same file takes to decode over and
				// over.
				let once = sources.get("once.mkv").unwrap();
				shown(once).await;
				// The same moment's second picture may have shown by now.
				feed.take();
				for _ in 0..10 {
					once.play().unwrap();
					shown(once).await;
				}
				assert!(feed.take().is_none(), "it started over");
				assert_eq!(feed.status(), Status::Live);
				feed.play().unwrap();
				assert_eq!(shown(feed).await.0, first);
			})
			.await;
		}
	}

	/// A loop that falls behind the clock, for less than it lasts or more, starts
	/// its next pass afresh, its opening sound heard with its first picture,
	/// rather than racing through what it missed.
	#[tokio::test(start_paused = true)]
	async fn a_loop_that_fell_behind_resyncs() {
		for late in [300, 9_300] {
			local(async {
				let dir = tempfile::tempdir().unwrap();
				let (context, _origin, mixer) = mixing_context(dir.path());
				let mut sources = Sources::new(context);
				let collection = media(dir.path(), &[("clip.mkv", CLIP, true, false)]);
				let drivers = sources.sync(&collection);
				let program = sources.mix().clone();
				let mut ear = Ear::new(mixer, &sources, &program);
				start(&sources, drivers).await;
				let feed = sources.get("clip.mkv").unwrap();
				let first = loop {
					if let Some(Picture::Frame(frame)) = feed.next_picture() {
						break frame.timestamp;
					}
					ear.step().await;
				};
				let begun = feed.run().begun.unwrap();
				while ear.at < begun.saturating_add(Duration::from_millis(500)) {
					ear.step().await;
				}
				// Everything stalls at once, as when the host sleeps.
				tokio::time::advance(Duration::from_millis(500 + late)).await;
				let resumed = kio::clock::now();
				ear.catch_up(resumed);
				// The first pass's late pictures, then the next pass's first.
				loop {
					match feed.next_picture() {
						Some(Picture::Frame(frame)) if frame.timestamp == first => break,
						_ => ear.step().await,
					}
				}
				let shown = ear.at;
				assert!(
					shown >= resumed.saturating_add(WRITE_LEAD),
					"{late} ms late, it starts in the past"
				);
				while ear.at < shown.saturating_add(Duration::from_millis(50)) {
					ear.step().await;
				}
				let silent = ear.peak(resumed, shown - resumed - BLOCK);
				let opening = ear.peak(shown, Duration::from_millis(50));
				assert!(
					silent < 0.01,
					"{late} ms late, sound comes before its picture: {silent}"
				);
				assert!(opening > 0.05, "{late} ms late, its opening is cut: {opening}");
			})
			.await;
		}
	}

	/// A file set to restart plays from its start as it goes on program, not
	/// again while it stays on, and one not set to restart never does.
	#[tokio::test(start_paused = true)]
	async fn a_media_file_restarts_going_on_program() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let collection = media(
				dir.path(),
				&[("intro.mkv", CLIP, false, true), ("still.mkv", CLIP, false, false)],
			);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let (first, begin) = shown(sources.get("intro.mkv").unwrap()).await;
			// Each clip begins the write lead after its first picture decodes,
			// on a thread tokio cannot see, so the still clip may begin after
			// the intro has.
			let (_, still) = shown(sources.get("still.mkv").unwrap()).await;
			until_time(begin.max(still).saturating_add(Duration::from_millis(1_100))).await;
			until_status(&sources, "intro.mkv", Status::Ended).await;
			until_status(&sources, "still.mkv", Status::Ended).await;
			for name in ["intro.mkv", "still.mkv"] {
				sources.get(name).unwrap().take();
			}

			let both: BTreeSet<String> = ["intro.mkv".into(), "still.mkv".into()].into();
			sources.set_on_program(&both);
			let (again, begin) = shown(sources.get("intro.mkv").unwrap()).await;
			assert_eq!(again, first);
			assert_eq!(sources.get("still.mkv").unwrap().status(), Status::Ended);

			until_time(begin.saturating_add(Duration::from_millis(1_100))).await;
			until_status(&sources, "intro.mkv", Status::Ended).await;
			sources.set_on_program(&both);
			assert_eq!(
				sources.get("intro.mkv").unwrap().status(),
				Status::Ended,
				"still on program"
			);

			sources.set_on_program(&BTreeSet::new());
			sources.set_on_program(&both);
			until_status(&sources, "intro.mkv", Status::Live).await;
			assert!(sources.get("still.mkv").unwrap().take().is_none());
		})
		.await;
	}

	/// The bus mixed along with a paused clock a block at a time, each once
	/// the clock has passed it, as the program's audio clock mixes it, keeping
	/// the first channel of what one mix heard.
	struct Ear {
		mixer: Mixer,
		reader: moq_audio::bus::Reader,
		/// When the bus starts, so a frame `n` in sounds `n` samples after it.
		origin: Instant,
		at: Instant,
		heard: Vec<f32>,
	}

	impl Ear {
		/// Mix along with the clock from `sources`' bus start.
		fn new(mixer: Mixer, sources: &Sources, mix: &Mix) -> Self {
			let origin = sources.context().audio.mixed().start();
			Self {
				mixer,
				reader: mix.reader(),
				origin,
				at: origin,
				heard: Vec::new(),
			}
		}

		/// Move the clock a block on, and mix that block.
		async fn step(&mut self) {
			self.at = self.at.saturating_add(BLOCK);
			until_time(self.at).await;
			self.mix();
		}

		fn mix(&mut self) {
			self.mixer.advance(Self::frames(BLOCK));
			while let std::task::Poll::Ready(Some(block)) = self.reader.poll_read(&kio::Waiter::noop()) {
				let channels = block.data.len() / block.frames();
				assert_eq!(block.position as usize, self.heard.len(), "a block skipped");
				self.heard.extend(block.data.iter().step_by(channels));
			}
		}

		/// The frames the bus mixes over `duration`.
		fn frames(duration: Duration) -> usize {
			let rate = moq_audio::bus::Config::default().sample_rate;
			(duration.as_nanos() * u128::from(rate) / 1_000_000_000) as usize
		}

		/// When the mix first heard anything.
		fn onset(&self) -> Option<Instant> {
			let index = self.heard.iter().position(|sample| sample.abs() > 0.01)?;
			let rate = moq_audio::bus::Config::default().sample_rate;
			Some(
				self.origin
					.saturating_add(Duration::from_secs_f64(index as f64 / f64::from(rate))),
			)
		}

		/// The loudest the mix heard over `duration` from `from`.
		fn peak(&self, from: Instant, duration: Duration) -> f32 {
			let start = Self::frames(from - self.origin);
			let heard = &self.heard[start..start + Self::frames(duration)];
			heard.iter().fold(0.0, |peak, sample| peak.max(sample.abs()))
		}
	}

	/// A file's first picture shows as its first sound is heard, within a bus
	/// block, rather than ahead of it.
	#[tokio::test(start_paused = true)]
	async fn a_media_files_sound_plays_with_its_pictures() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin, mixer) = mixing_context(dir.path());
			let mut sources = Sources::new(context);
			let collection = media(dir.path(), &[("clip.mkv", CLIP, false, false)]);
			let drivers = sources.sync(&collection);
			let program = sources.mix().clone();
			let mut ear = Ear::new(mixer, &sources, &program);
			start(&sources, drivers).await;
			in_step(&mut ear, sources.get("clip.mkv").unwrap()).await;
		})
		.await;
	}

	/// A regular MP4, its samples indexed at its end or its start, decodes and
	/// plays to its end, each picture at its moment and its sound in step.
	#[tokio::test(start_paused = true)]
	async fn a_regular_mp4_plays() {
		local(async {
			for mp4 in [REGULAR, FASTSTART] {
				let dir = tempfile::tempdir().unwrap();
				let (context, _origin) = context(dir.path());
				let mut sources = Sources::new(context);
				let collection = media(dir.path(), &[("clip.mp4", mp4, false, false)]);
				let drivers = sources.sync(&collection);
				start(&sources, drivers).await;
				let feed = sources.get("clip.mp4").unwrap();
				let (first, begin) = shown(feed).await;
				plays_on_time(feed, first, begin).await;
				until_time(begin.saturating_add(Duration::from_millis(1_100))).await;
				until_status(&sources, "clip.mp4", Status::Ended).await;

				let (context, _origin, mixer) = mixing_context(dir.path());
				let mut sources = Sources::new(context);
				let drivers = sources.sync(&collection);
				let program = sources.mix().clone();
				let mut ear = Ear::new(mixer, &sources, &program);
				start(&sources, drivers).await;
				in_step(&mut ear, sources.get("clip.mp4").unwrap()).await;
			}
		})
		.await;
	}

	/// Mix along with `feed`'s latest play until its first picture shows and
	/// its first sound is heard, and check both do as it begins: the picture
	/// at once, and the sound within a bus block.
	async fn in_step(ear: &mut Ear, feed: &Feed) {
		while !matches!(feed.next_picture(), Some(Picture::Frame(_))) {
			ear.step().await;
		}
		// Seen at the step after it showed, which may be the block after,
		// when the step woke before the picture's timer at the same moment.
		let shown = ear.at;
		let begun = feed.run().begun.unwrap();
		assert!(
			begun <= shown && shown - begun <= BLOCK,
			"the first picture shows when it begins: {:?} after",
			shown - begun
		);
		while ear.at < begun.saturating_add(Duration::from_millis(100)) {
			ear.step().await;
		}
		let onset = ear.onset().expect("it sounds");
		let apart = onset
			.saturating_duration_since(begun)
			.max(begun.saturating_duration_since(onset));
		assert!(
			apart < BLOCK,
			"its first sound is heard with its first picture: {onset:?} and {begun:?}"
		);
	}

	/// A looping file's sound runs on from its end into its start again, as
	/// loud as the first time and as its pass begins, each pass heard from
	/// when it begins.
	#[tokio::test(start_paused = true)]
	async fn a_looping_files_sound_runs_on() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin, mixer) = mixing_context(dir.path());
			let mut sources = Sources::new(context);
			let collection = media(dir.path(), &[("tone.webm", TONE, true, false)]);
			let drivers = sources.sync(&collection);
			let program = sources.mix().clone();
			let mut ear = Ear::new(mixer, &sources, &program);
			start(&sources, drivers).await;
			let feed = sources.get("tone.webm").unwrap();

			let ended = loop {
				if let Some(ended) = feed.run().ended {
					break ended;
				}
				ear.step().await;
			};
			let begun = feed.run().begun.unwrap();
			while ear.at < ended.saturating_add(Duration::from_millis(100)) {
				ear.step().await;
			}
			// Past a block that either may be heard early by, and the start of
			// the tone the codec fades in.
			let into = Duration::from_millis(15);
			let first = ear.peak(begun.saturating_add(into), Duration::from_millis(30));
			let again = ear.peak(ended.saturating_add(into), Duration::from_millis(30));
			assert!(first > 0.05, "the tone sounds: {first}");
			assert!(
				again > first / 2.0,
				"the loop starts again as loud: {again} after {first}"
			);
		})
		.await;
	}

	/// A file of sound alone shows nothing, and goes silent at its end. One of
	/// pictures alone has no sound for a mix to play.
	#[tokio::test(start_paused = true)]
	async fn an_audio_file_ends_silent() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let files = [("tone.webm", TONE, false, false), ("silent.mkv", SILENT, false, false)];
			let collection = media(dir.path(), &files);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			assert!(sources.plays("tone.webm"));
			assert!(!sources.plays("silent.mkv"));
			assert!(sources.get("silent.mkv").unwrap().strip().is_none());
			let routed = |sources: &Sources, name: &str| {
				let strip = sources.get(name).unwrap().strip.as_ref().unwrap();
				sources.mix().routes(strip)
			};
			assert!(!routed(&sources, "silent.mkv"), "its strip left the mix");
			assert!(sources.sync(&collection).is_empty());
			assert!(!routed(&sources, "silent.mkv") && routed(&sources, "tone.webm"));
			assert_eq!(sources.get("tone.webm").unwrap().status(), Status::Live);
			until_time(kio::clock::now().saturating_add(Duration::from_millis(600))).await;
			until_status(&sources, "tone.webm", Status::Ended).await;
			assert!(sources.get("tone.webm").unwrap().take().is_none());
		})
		.await;
	}

	/// A file the studio cannot read fails its source, saying why, and only a
	/// media source plays from its start.
	#[tokio::test]
	async fn a_media_file_it_cannot_read_fails() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = media(dir.path(), &[("notes.txt", b"not a video", false, false)]);
			let red = Source::Color {
				color: crate::Rgba([255, 0, 0, 255]),
			};
			collection.put_source("red", red);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;

			let feed = sources.get("notes.txt").unwrap();
			let reason = until(|| match feed.status() {
				Status::Failed(reason) => Some(reason),
				_ => None,
			})
			.await;
			assert!(
				reason.contains("notes.txt") && reason.contains("not a container"),
				"{reason}"
			);
			assert!(matches!(feed.play(), Err(Error::Stopped(_))));
			let red = sources.get("red").unwrap();
			assert!(matches!(red.play(), Err(Error::Unsupported(_))));
		})
		.await;
	}
}

#[cfg(test)]
mod model;
