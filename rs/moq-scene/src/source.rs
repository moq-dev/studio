//! Live sources: what each [`Source`] of a collection shows and plays right now.
//!
//! [`Sources::sync`] keeps one [`Feed`] per source and hands back a [`Driver`]
//! for each that needs one. Colors and text are ready immediately. The caller
//! schedules the drivers (capture is thread-bound on macOS). Removing or
//! editing a source drops its feed and stops its driver.
//!
//! With [`Context::publish`] set, each local source that shows a picture,
//! and each microphone and system audio, also publishes it as its own track in
//! the studio's local broadcast, web pages and text aside; see
//! [`crate::publish`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use hang::catalog::{Reference, VideoConfig};
use kio::clock::Instant;
use moq_audio::bus::{Bus, Mix, Strip};
use moq_audio::playout::{self, Sink as _};
use moq_mux::catalog::Stream;
pub use moq_mux::container::DELAY_MAX as MAX_DELAY;
use moq_mux::sync;
use tokio::sync::{Notify, watch};

use crate::Error;
use crate::browser::Page;
use crate::collection::{Collection, Source};
use crate::media::{Clip, Pictures};
use crate::playout::{WRITE_LEAD, Writer};
use crate::publish::{Claim, Listing, Publish, Still};

/// A source's newest picture, waiting for the compositor to draw it.
pub(crate) enum Picture {
	/// A captured or decoded video frame.
	Frame(Arc<moq_video::Frame>),
	/// Tightly packed RGBA with straight alpha, such as a still image.
	Rgba { size: moq_video::Size, pixels: Vec<u8> },
	/// A texture on the compositor's device with premultiplied alpha, such as
	/// a web page.
	#[cfg_attr(
		not(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows))),
		expect(dead_code, reason = "only browser sources deliver textures")
	)]
	Texture { view: wgpu::Texture, popup: Option<Popup> },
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
			Self::Texture { view, .. } => (view.width(), view.height()),
		}
	}
}

/// The part of a page popup that lands on its view, in source pixels.
pub(crate) struct Popup {
	pub texture: wgpu::Texture,
	pub from: wgpu::Origin3d,
	pub to: wgpu::Origin3d,
	pub size: wgpu::Extent3d,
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
	/// stopped or a page closed.
	pub fn clear(&mut self) {
		self.picture = Some(clear());
		self.cleared = true;
	}

	fn take(&mut self) -> Option<Taken> {
		let picture = self.picture.take()?;
		Some(Taken {
			picture,
			cleared: std::mem::take(&mut self.cleared),
		})
	}
}

pub(crate) type Mailbox = Arc<Mutex<Slot>>;

/// A picture the compositor takes from a source.
pub(crate) struct Taken {
	pub picture: Picture,
	/// Whether the source cleared its picture since the last one taken, even
	/// if `picture` came after the clear: nothing from before it may show.
	pub cleared: bool,
}

/// When a source last delivered a picture or, for a microphone or system
/// audio, a buffer of sound. `None` before its first.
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

/// A picture that shows nothing while a media source is stopped.
fn clear() -> Picture {
	Picture::Rgba {
		size: moq_video::Size::new(1, 1),
		pixels: vec![0; 4],
	}
}

/// How long a camera, broadcast, microphone, or system audio may go without
/// delivering before it reads as stalled. Each delivers several pictures or
/// buffers a second while it works, so a second without one is a freeze a
/// viewer sees or a silence they hear.
pub const STALL: Duration = Duration::from_secs(1);

/// What a live source stopped delivering, and for how long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stall {
	/// A camera or broadcast without a new picture: the program repeats its last one.
	Picture(Duration),
	/// A microphone or system audio without new samples: the program plays silence for it.
	Sound(Duration),
}

impl Stall {
	/// How long the source has gone without delivering.
	pub fn since(&self) -> Duration {
		match self {
			Self::Picture(since) | Self::Sound(since) => *since,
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
	/// Opening its device, file, or subscription.
	Starting,
	/// Producing pictures or sound.
	Live,
	/// Waiting for its broadcast to be announced.
	Offline,
	/// Stopped, with the reason. A broadcast source keeps waiting for the
	/// broadcast to come back; every other source stays stopped until edited
	/// or [restarted](Sources::restart).
	Failed(String),
	/// Played to its end: a media file that does not loop, holding its last
	/// picture, silent, until [played](Feed::play) again.
	Ended,
}

/// What every source shares.
#[derive(Clone)]
pub struct Context {
	/// Where microphones, system audio, and broadcasts feed their sound, and
	/// where each of the collection's audio scenes is mixed.
	pub bus: Bus,
	/// How far `bus`'s [`Mixer`] has mixed it, on which broadcast and media
	/// sources place their sound.
	pub mixed: Mixed,
	/// Where broadcast sources are announced: the studio's relay connection.
	pub origin: moq_net::origin::Consumer,
	/// What a relative image or media path is relative to: the
	/// scene file's directory.
	pub dir: PathBuf,
	/// What cameras, screens, and broadcasts deliver video as:
	/// `moq_video::render::output` of the compositor's device.
	pub output: moq_video::Output,
	/// What browser sources run in; without it they fail as unsupported.
	pub browser: Option<crate::browser::Helper>,
	/// Where local sources publish their own tracks, or `None` to publish nothing.
	pub publish: Option<Publish>,
	/// Where picked displays and windows keep their grants, or `None` to show
	/// the picker each time one opens.
	pub grants: Option<crate::Grants>,
}

/// The most a [`Mixer`] mixes at once as it catches up: how often the program's
/// audio clock advances it.
const BLOCK: Duration = Duration::from_millis(10);

/// Advances a bus sample-exact on the clock from its start, as the clock's
/// owner moves it, telling the sources how far it has mixed.
pub struct Mixer {
	driver: moq_audio::bus::Driver,
	position: watch::Sender<u64>,
}

impl Mixer {
	/// Advance `driver`'s bus, which mixes its position 0 at `start`, and
	/// follow it with the returned [`Mixed`].
	pub fn new(driver: moq_audio::bus::Driver, start: Instant) -> (Self, Mixed) {
		let (position, follow) = watch::channel(driver.position());
		let mixed = Mixed {
			start,
			position: follow,
		};
		(Self { driver, position }, mixed)
	}

	/// Mix the next `frames` of every mix, as the clock moves by that much.
	pub fn advance(&mut self, frames: usize) {
		self.update(|driver| driver.advance(frames));
	}

	/// Mix up to `elapsed` past the bus's start at `rate`, the bus's own, as
	/// the clock does. Counting from the start never accumulates rounding.
	///
	/// A clock that stalled first mixes [`bus::REACH`](moq_audio::bus::REACH),
	/// the furthest ahead a sound is handed over, so what was handed over before
	/// the stall still sounds at its moment. That is also as much as a
	/// [`Reader`](moq_audio::bus::Reader) keeps, so one that kept up until then
	/// reads it all. The rest of the stall, such as while the host slept, is
	/// jumped without publishing blocks, which bounds the work.
	pub fn advance_to(&mut self, elapsed: Duration, rate: u32) {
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

/// The running sources of a collection, and the mix of each audio scene.
pub struct Sources {
	context: Context,
	/// Whether display captures leave out this process's windows on a backend
	/// that supports it.
	exclude_self: bool,
	feeds: BTreeMap<String, Feed>,
	/// One stable filter chain per microphone or system-audio source.
	/// Keeping chains outside feeds lets an edit update a running capture.
	filters: BTreeMap<String, moq_audio::filter::Chain>,
	/// Each audio scene's mix, by name.
	mixes: BTreeMap<String, Mix>,
	/// The one source monitored alone, by name, and its mix, which holds it
	/// and nothing else: at most one entry.
	solo: BTreeMap<String, Mix>,
	/// The sources on program, as last set.
	on_program: BTreeSet<String>,
	/// The picked displays and windows the last sync ran, by name, whose
	/// grants are kept, each with its kind, or `None` before the first.
	picked: Option<BTreeMap<String, Source>>,
}

impl Sources {
	/// No sources or mixes yet; [`sync`](Self::sync) starts them.
	pub fn new(context: Context) -> Self {
		Self {
			context,
			exclude_self: false,
			feeds: BTreeMap::new(),
			filters: BTreeMap::new(),
			mixes: BTreeMap::new(),
			solo: BTreeMap::new(),
			on_program: BTreeSet::new(),
			picked: None,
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

	/// Leave out this process's windows from display captures where the backend
	/// can enforce it. Studio enables this only for a windowed macOS run.
	pub fn set_display_exclude_self(&mut self, exclude_self: bool) {
		self.exclude_self = exclude_self;
	}

	/// Run exactly the sources and audio scenes `collection` has: start new and edited
	/// sources and stop removed and edited ones. Returns a driver for each
	/// source that needs one. Colors and text show immediately.
	///
	/// Also applies the collection's gain, mute, pan, and delay to every audio
	/// strip, routes each into the mix of every audio scene that reaches it,
	/// and applies the frame rate to every web page, which never restarts a
	/// source. A removed or edited source leaves every mix at once, so its
	/// replacement never plays over it. Panics on a gain, pan, or delay
	/// [`Collection::validate`] refuses.
	pub fn sync(&mut self, collection: &Collection) -> Vec<Driver> {
		self.forget_grants(collection);
		let mixes = [&self.mixes, &self.solo];
		let mut restarted = BTreeSet::new();
		self.feeds.retain(|name, feed| {
			let keep = collection.sources.get(name) == Some(&feed.source);
			if !keep {
				restarted.insert(name.clone());
				leave(&mixes, feed);
			}
			keep
		});
		self.filters.retain(|name, _| {
			!restarted.contains(name)
				&& collection
					.sources
					.get(name)
					.is_some_and(|source| matches!(source, Source::Microphone { .. } | Source::SystemAudio))
		});
		for (name, source) in &collection.sources {
			if matches!(source, Source::Microphone { .. } | Source::SystemAudio) {
				self.filters.entry(name.clone()).or_default();
			}
		}
		let filter_keys: BTreeMap<String, moq_audio::filter::Key> = self
			.filters
			.iter()
			.map(|(name, chain)| (name.clone(), chain.key()))
			.collect();
		for name in collection.sources.keys() {
			let Some(chain) = self.filters.get(name) else { continue };
			let audio = collection.audio.get(name).cloned().unwrap_or_default();
			let filters = audio
				.filters
				.iter()
				.map(|filter| {
					filter
						.runtime(name, &filter_keys)
						.expect("collection validation accepts audio filters")
				})
				.collect();
			chain.set(filters).expect("collection validation accepts audio filters");
		}
		// Nested audio scenes are flattened: a mix sums every source an audio
		// scene reaches, each once, so a sound reached two ways is not doubled.
		let heard: BTreeMap<&str, BTreeSet<&str>> = collection
			.audio_scenes
			.iter()
			.map(|scene| (scene.name.as_str(), collection.heard(&scene.name)))
			.collect();
		self.mixes.retain(|name, _| collection.audio_scene(name).is_some());
		for scene in &collection.audio_scenes {
			if !self.mixes.contains_key(&scene.name) {
				self.mixes.insert(scene.name.clone(), self.context.bus.mix());
			}
		}

		let mut drivers = Vec::new();
		for (name, source) in collection.sources.iter().filter(|(_, source)| source.opens()) {
			if !self.feeds.contains_key(name) {
				let filters = self.filters.get(name).cloned();
				let (feed, driver) = open(name, source, &self.context, filters, self.exclude_self);
				self.feeds.insert(name.clone(), feed);
				match source {
					Source::Color { color } => {
						driver.show(Picture::Rgba {
							size: moq_video::Size::new(1, 1),
							pixels: color.0.to_vec(),
						});
						driver.publish_still(|listing| Still::color(listing, *color));
					}
					Source::Text(_) => {}
					_ => drivers.push(driver),
				}
			}
			// A page paints at the canvas's frame rate, live.
			if let Some(page) = self.feeds[name].page() {
				page.set_framerate(collection.canvas.framerate);
			}

			if let Some(strip) = self.feeds[name].strip() {
				let audio = collection.audio.get(name).cloned().unwrap_or_default();
				strip.set_gain(audio.gain);
				strip.set_muted(audio.muted);
				// The bus is stereo, the one layout that refuses no pan.
				strip.set_pan(audio.pan).expect("stereo bus pans");
				strip.set_delay(audio.delay);
				let reached = |scene: &str| heard.get(scene).is_some_and(|heard| heard.contains(name.as_str()));
				for (scene, mix) in &self.mixes {
					route(mix, strip, reached(scene));
				}
				for (solo, mix) in &self.solo {
					route(mix, strip, solo == name);
				}
			}
		}
		drivers
	}

	/// Forget the grant of each picked display or window `collection` no
	/// longer has, such as one removed or renamed, since a grant is a
	/// credential, and of each whose kind changed, such as a window made a
	/// display, since the portal refuses a grant of another kind.
	fn forget_grants(&mut self, collection: &Collection) {
		let Some(grants) = &self.context.grants else { return };
		let picked: BTreeMap<String, Source> = collection
			.sources
			.iter()
			.filter(|(_, source)| matches!(source, Source::PickedDisplay | Source::PickedWindow))
			.map(|(name, source)| (name.clone(), source.clone()))
			.collect();
		if self.picked.as_ref() == Some(&picked) {
			return;
		}
		let mut changed = self.picked.iter().flat_map(|before| {
			picked
				.iter()
				.filter(|(name, source)| before.get(*name).is_some_and(|was| was != *source))
				.map(|(name, _)| name)
		});
		let forgotten = changed
			.try_for_each(|name| grants.forget(name))
			.and_then(|()| grants.retain(&picked.keys().cloned().collect()));
		match forgotten {
			Ok(()) => self.picked = Some(picked),
			Err(err) => tracing::warn!(%err, "cannot forget the grants of removed sources"),
		}
	}

	/// Stop the source called `name`, so the next [`sync`](Self::sync) starts
	/// it again, as an edit would, such as to reload a web page. It leaves
	/// every mix at once, as an edited source does.
	pub fn restart(&mut self, name: &str) {
		self.filters.remove(name);
		if let Some(feed) = self.feeds.remove(name) {
			leave(&[&self.mixes, &self.solo], &feed);
		}
	}

	/// Stop every source, as removing it would: each [`Driver`] returns and
	/// its own track finishes cleanly with what it published. The mixes stay,
	/// and the next [`sync`](Self::sync) starts the sources again.
	pub fn stop(&mut self) {
		for feed in std::mem::take(&mut self.feeds).into_values() {
			leave(&[&self.mixes, &self.solo], &feed);
		}
	}

	/// The running source called `name`.
	pub fn get(&self, name: &str) -> Option<&Feed> {
		self.feeds.get(name)
	}

	/// The mix of the audio scene called `scene` as of the last sync.
	pub fn mix(&self, scene: &str) -> Option<&Mix> {
		self.mixes.get(scene)
	}

	/// A mix of the source called `name` alone, after its gain, mute, pan,
	/// and delay, which follows it through restarts and edits, as headphones
	/// check one microphone with; `None` lets go of it. The source need not
	/// run yet, nor have sound: its mix is silent until it does.
	pub fn solo(&mut self, name: Option<&str>) -> Option<Mix> {
		if self.solo.keys().next().map(String::as_str) != name {
			for (was, mix) in std::mem::take(&mut self.solo) {
				if let Some(strip) = self.feeds.get(&was).and_then(Feed::strip) {
					mix.unroute(strip);
				}
			}
			if let Some(name) = name {
				let mix = self.context.bus.mix();
				if let Some(strip) = self.feeds.get(name).and_then(Feed::strip) {
					mix.route(strip);
				}
				self.solo.insert(name.to_string(), mix);
			}
		}
		self.soloed().cloned()
	}

	/// The mix of the source monitored alone, while there is one.
	pub fn soloed(&self) -> Option<&Mix> {
		self.solo.values().next()
	}

	/// Whether the audio scene called `scene` plays the source called `name`:
	/// it has sound, is not muted, and the audio scene reaches it.
	pub fn plays(&self, scene: &str, name: &str) -> bool {
		let strip = self.feeds.get(name).and_then(Feed::strip);
		let mix = self.mixes.get(scene);
		strip
			.zip(mix)
			.is_some_and(|(strip, mix)| !strip.muted() && mix.routes(strip))
	}

	/// Every running source, by name.
	pub fn iter(&self) -> impl Iterator<Item = (&str, &Feed)> {
		self.feeds.iter().map(|(name, feed)| (name.as_str(), feed))
	}
}

/// Take a stopping `feed` out of every one of `mixes`, so it leaves nothing
/// behind in them, nor plays over a replacement.
fn leave(mixes: &[&BTreeMap<String, Mix>], feed: &Feed) {
	let Some(strip) = &feed.strip else { return };
	for mix in mixes.iter().flat_map(|mixes| mixes.values()) {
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
	/// Own the published still after its loader exits.
	_published: Published,
	source: Source,
	picture: Mailbox,
	delivered: Delivered,
	strip: Option<Strip>,
	status: kio::Consumer<Status>,
	page: Option<Page>,
	track: Option<kio::Consumer<Status>>,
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

	/// What the source's own track is doing, or `None` when it publishes none:
	/// nothing is published, or the source is another broadcast, a web page,
	/// or text.
	///
	/// A failed track leaves the source drawing and playing in the studio's
	/// own scenes and audio scenes.
	pub fn track(&self) -> Option<Status> {
		self.track.as_ref().map(|track| track.read().clone())
	}

	/// What a live camera, broadcast, microphone, or system audio has gone
	/// without delivering, once that is at least [`STALL`] at `now`.
	///
	/// Displays and windows are never stalled: a capture of a still screen
	/// delivers nothing until it changes. Nor is a broadcast showing a still,
	/// which sends a picture only when it changes. Neither are sources that have not
	/// delivered yet, such as an audio-only broadcast: a broadcast stalls by its
	/// picture alone.
	pub fn stalled(&self, now: Instant) -> Option<Stall> {
		let stall = match self.source {
			Source::Camera { .. } | Source::Broadcast { .. } => Stall::Picture,
			Source::Microphone { .. } | Source::SystemAudio => Stall::Sound,
			_ => return None,
		};
		if self.status() != Status::Live || self.still.load(Ordering::Relaxed) {
			return None;
		}
		let delivered = (*self.delivered.lock().unwrap())?;
		let since = now.saturating_duration_since(delivered);
		(since >= STALL).then(|| stall(since))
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

	/// A browser source's page: how it paints, and interaction with it.
	pub fn page(&self) -> Option<&Page> {
		self.page.as_ref()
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
		self.take().map(|taken| taken.picture)
	}
}

/// The work behind one [`Feed`]: opening the source and delivering what it
/// produces. Built by [`Sources::sync`].
pub struct Driver {
	published: Published,
	name: String,
	source: Source,
	context: Context,
	/// The capture chain for a microphone or system-audio source.
	#[cfg_attr(
		not(feature = "capture"),
		expect(dead_code, reason = "capture is the only consumer of a source filter chain")
	)]
	filters: Option<moq_audio::filter::Chain>,
	#[cfg(feature = "capture")]
	exclude_self: bool,
	picture: Mailbox,
	delivered: Delivered,
	strip: Option<Strip>,
	status: kio::Producer<Status>,
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	page: Option<Page>,
	/// The source's own track, when it publishes one.
	track: Option<Track>,
	still: Arc<AtomicBool>,
	cues: Option<watch::Receiver<Cue>>,
	runs: Runs,
	silent: Arc<AtomicBool>,
	clock: Option<sync::Producer>,
	/// A picked source's right to keep its grant, taken as it opens, so a
	/// newer one supersedes it whatever order the drivers run in.
	#[cfg(all(feature = "capture", target_os = "linux", feature = "pipewire"))]
	grant: Option<crate::grant::Claim>,
}

type Published = Option<Arc<OnceLock<(Still, Listing)>>>;

/// Where a source's own track goes, its claim on the local catalog's listing
/// under its name, and what the track is doing.
struct Track {
	publish: Publish,
	claim: Arc<Claim>,
	status: kio::Producer<Status>,
}

impl Driver {
	/// The source's name in the collection.
	pub fn name(&self) -> &str {
		&self.name
	}

	/// Run on a local task. Capture may be thread-bound. Other sources can
	/// also run on a multi-thread executor via [`Self::into_task`].
	pub async fn run(self) {
		match self.into_task() {
			Ok(task) => task.await,
			Err(driver) => {
				let listing = driver.listing();
				driver
					.drive(listing.as_ref(), driver.device(&driver.source, listing.as_ref()))
					.await;
			}
		}
	}

	/// The movable task for this source, or the driver back for a capture
	/// that needs to [run](Self::run) on its own thread. An image task ends
	/// after the one decode. Other tasks end when the feed leaves or fails.
	pub fn into_task(self) -> Result<impl Future<Output = ()> + Send, Box<Self>> {
		match self.source {
			Source::Image { .. } | Source::Media { .. } | Source::Broadcast { .. } | Source::Browser { .. } => {}
			_ => return Err(Box::new(self)),
		}
		Ok(async move {
			if let Source::Image { path } = &self.source {
				let path = self.context.dir.join(path);
				let status = self.status.clone();
				tokio::select! {
					biased;
					_ = status.wanted_changed(true) => {}
					result = tokio::task::spawn_blocking(move || image(&path)) => match result {
						Ok(Ok((picture, bytes))) => {
							self.show(picture);
							self.publish_still(|listing| Still::new(listing, bytes));
						}
						Ok(Err(err)) => self.stop(err.to_string()),
						Err(err) => self.stop(err.to_string()),
					}
				}
				return;
			}
			let listing = self.listing();
			self.drive(listing.as_ref(), self.produce(listing.as_ref())).await;
		})
	}

	async fn drive(&self, listing: Option<&Listing>, produce: impl Future<Output = Result<(), Error>>) {
		let status = self.status.clone();
		let result = tokio::select! {
			biased;
			_ = status.wanted_changed(true) => return,
			result = produce => result,
			() = self.mirror(listing) => unreachable!("a mirror never ends"),
		};
		self.stop(match result {
			Ok(()) => "the source ended".into(),
			Err(err) => err.to_string(),
		});
	}

	fn publish_still(&self, make: impl FnOnce(&Listing) -> Result<Still, Error>) {
		if let Some(published) = &self.published
			&& let Some(listing) = self.listing()
		{
			self.publish(make(&listing).and_then(|still| {
				listing.list_still()?;
				published
					.set((still, listing))
					.unwrap_or_else(|_| unreachable!("a still publishes once"));
				Ok(())
			}));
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
		self.fail_track(status.clone());
		set(&self.status, status);
	}

	/// The source's own catalog, listed in the studio's, when it publishes.
	fn listing(&self) -> Option<Listing> {
		let track = self.track.as_ref()?;
		Listing::new(&track.claim, &track.publish)
			.inspect_err(|err| self.fail_track(Status::Failed(err.to_string())))
			.ok()
	}

	/// Keep the local catalog listing what `listing` publishes. A catalog that
	/// closes fails the track, and the source keeps running.
	async fn mirror(&self, listing: Option<&Listing>) {
		if let Some(listing) = listing
			&& let Err(err) = listing.mirror().await
		{
			self.fail_track(Status::Failed(err.to_string()));
		}
		std::future::pending().await
	}

	fn set_track(&self, value: Status) {
		if let Some(track) = &self.track {
			set(&track.status, value);
		}
	}

	/// Fail the track, unless it already failed with its own reason.
	fn fail_track(&self, value: Status) {
		if let Some(track) = &self.track
			&& !matches!(*track.status.read(), Status::Failed(_))
		{
			set(&track.status, value);
		}
	}

	async fn produce(&self, listing: Option<&Listing>) -> Result<(), Error> {
		match &self.source {
			Source::Media { path, .. } => {
				let cues = self.cues.clone().expect("a media source has cues");
				self.media(&self.context.dir.join(path), cues, listing).await
			}
			Source::Broadcast { path } => self.broadcast(path).await,
			Source::Browser { url, width, height } => self.browser(url, *width, *height).await,
			_ => unreachable!("only streaming tasks produce"),
		}
	}

	/// Report how publishing went, keeping what was published.
	fn publish<T>(&self, result: Result<T, Error>) -> Option<T> {
		match result {
			Ok(published) => {
				self.set_track(Status::Live);
				Some(published)
			}
			Err(err) => {
				tracing::warn!(source = %self.name, %err, "cannot publish the source");
				self.fail_track(Status::Failed(err.to_string()));
				None
			}
		}
	}

	fn show(&self, picture: Picture) {
		self.picture.lock().unwrap().show(picture);
		*self.delivered.lock().unwrap() = Some(kio::clock::now());
		set(&self.status, Status::Live);
	}

	/// Capture a camera, display, window, or audio input. A picture is also
	/// encoded onto the source's own track as it is shown, when `listing` is set.
	#[cfg(feature = "capture")]
	async fn device(&self, source: &Source, listing: Option<&Listing>) -> Result<(), Error> {
		use moq_audio::capture::Source as Audio;
		use moq_video::capture::{DisplaySelection, Source as Video};

		let video = match source {
			Source::Camera { id } => Video::Camera(id.clone()),
			Source::Display { id } => {
				let mut selection = id.clone().map(DisplaySelection::new).unwrap_or_default();
				selection.exclude_self = self.exclude_self;
				Video::Display(selection)
			}
			Source::Window { id } => Video::Window(id.clone()),
			Source::PickedDisplay | Source::PickedWindow => return self.picked(source, listing).await,
			Source::Microphone { id } => return self.listen(Audio::Microphone(id.clone()), listing).await,
			Source::SystemAudio if cfg!(all(target_os = "linux", not(feature = "pipewire"))) => {
				return Err(Error::Unsupported(
					"System audio on Linux needs PipeWire, which is not included in this installation.".into(),
				));
			}
			Source::SystemAudio => return self.listen(Audio::System, listing).await,
			Source::Color { .. }
			| Source::Image { .. }
			| Source::Media { .. }
			| Source::Broadcast { .. }
			| Source::Browser { .. }
			| Source::Text(_)
			| Source::Scene { .. } => unreachable!("not a device source"),
		};

		let mut config = moq_video::capture::Config::default();
		config.source = video;
		self.capture(config, listing).await
	}

	/// Capture a display or window the system picker grants, starting from
	/// the grant [`Context::grants`] kept for this source, and keeping each
	/// grant the portal replaces it with, or forgetting it once spent.
	#[cfg(all(feature = "capture", target_os = "linux", feature = "pipewire"))]
	async fn picked(&self, source: &Source, listing: Option<&Listing>) -> Result<(), Error> {
		use moq_video::capture::portal::Kind;

		let kind = match source {
			Source::PickedDisplay => Kind::Screen,
			_ => Kind::Window,
		};
		let claim = self.grant.as_ref();
		let selection = picker::seeded(kind, claim)?;
		let mut watch = selection.restore_token();
		let mut config = moq_video::capture::Config::default();
		config.source = moq_video::capture::Source::Portal(selection);

		let result = tokio::select! {
			result = self.capture(config, listing) => result,
			err = picker::keep(&mut watch, claim) => err,
		};
		// The capture can end on a change not yet kept, such as the user
		// stopping the share, which spends the grant.
		let kept = picker::store(claim, watch.token());
		result.and(kept)
	}

	#[cfg(all(feature = "capture", not(all(target_os = "linux", feature = "pipewire"))))]
	async fn picked(&self, _: &Source, _: Option<&Listing>) -> Result<(), Error> {
		Err(Error::Unsupported(
			"The system's screen-sharing picker needs Linux and PipeWire.".into(),
		))
	}

	/// Capture what `config` names until it ends. A picture is also encoded
	/// onto the source's own track as it is shown, when `listing` is set.
	#[cfg(feature = "capture")]
	async fn capture(&self, mut config: moq_video::capture::Config, listing: Option<&Listing>) -> Result<(), Error> {
		config.output = self.context.output;
		let mut stream = moq_video::capture::open(&config).await?;

		let mut track = match listing {
			Some(listing) => {
				let size = moq_video::Size::new(stream.width(), stream.height());
				let framerate = stream.framerate().unwrap_or_else(default_framerate);
				let video = crate::publish::Video::new(listing, size, framerate, stream.color()).await;
				self.publish(video)
			}
			None => None,
		};

		// A display or window delivers nothing while its screen stands still,
		// so going into use reopens its capture, which starts with the picture
		// as it is. A camera delivers its next picture within a frame anyway.
		// A picked one repeats its last picture while its screen stands still.
		let still = matches!(
			config.source,
			moq_video::capture::Source::Display(_) | moq_video::capture::Source::Window(_)
		);
		let result = async {
			// Whether a change of use is still to be acted on: not again until
			// a picture arrives, since a closed encoder opens only on one.
			let mut settling = true;
			loop {
				let settled = async {
					match &track {
						Some(video) if settling => video.settle().await,
						_ => std::future::pending().await,
					}
				};
				// Leaving use gives the encode session back at once, and going
				// into use brings a picture, even while the capture delivers
				// nothing new.
				let frame = tokio::select! {
					frame = stream.read() => frame?,
					() = settled => {
						let Some(video) = &mut track else { continue };
						if video.is_open() {
							if let Err(err) = video.release() {
								self.fail_encoding(err);
								track.take().unwrap().abort();
							}
						} else {
							settling = false;
							if still {
								// Closed before the next opens, so the device is
								// captured once.
								drop(stream);
								stream = moq_video::capture::open(&config).await?;
								video.reopened();
							}
						}
						continue;
					}
				};
				settling = true;
				let Some(mut frame) = frame else { break };
				if let Some(video) = &mut track
					&& let Err(err) = video.encode(&mut frame)
				{
					self.fail_encoding(err);
					track.take().unwrap().abort();
				}
				self.show(Picture::Frame(Arc::new(frame)));
			}
			Ok(())
		}
		.await;
		if let (Some(video), Err(_)) = (track, &result) {
			video.abort();
		}
		result
	}

	/// Fail the source's own track with `err`, ending it, while the source
	/// keeps drawing.
	fn fail_encoding(&self, err: Error) {
		tracing::warn!(source = %self.name, %err, "cannot encode the source");
		self.fail_track(Status::Failed(err.to_string()));
	}

	/// Capture a microphone or system audio into the bus, and with `listing`,
	/// onto the source's own track as well, from the one device open.
	#[cfg(feature = "capture")]
	async fn listen(&self, source: moq_audio::capture::Source, listing: Option<&Listing>) -> Result<(), Error> {
		let strip = self.strip.clone().expect("audio sources have a strip");
		let desktop = cfg!(target_os = "linux") && source == moq_audio::capture::Source::System;
		let capture = capture(source, self.filters.as_ref())
			.await
			.map_err(|err| match desktop {
				true => needs_pipewire(err),
				false => err,
			})?;
		let channel = self.context.bus.capture(capture.consume(), strip)?;
		let mut track = listing.and_then(|listing| {
			let input = capture.consume().input().clone();
			self.publish(crate::publish::Audio::new(listing, input))
		});
		let heard = self.hear(capture.consume(), &mut track);
		set(&self.status, Status::Live);
		let result = tokio::try_join!(
			async { capture.run().await.map_err(Error::from) },
			async { channel.run().await.map_err(Error::from) },
			heard
		);
		if let (Some(audio), Err(_)) = (track, &result) {
			audio.abort();
		}
		result.map(|_| ())
	}

	/// Note each buffer `capture` delivers, so one that goes quiet reads as
	/// stalled, and encode it onto `track` while the source is used. Ends with
	/// the capture's error.
	#[cfg(feature = "capture")]
	async fn hear(
		&self,
		mut capture: moq_audio::capture::Consumer,
		track: &mut Option<crate::publish::Audio>,
	) -> Result<(), Error> {
		loop {
			let buffer = capture.read().await?;
			*self.delivered.lock().unwrap() = Some(kio::clock::now());
			if let Some(audio) = track
				&& let Err(err) = audio.write(&buffer.data, buffer.captured, buffer.gap)
			{
				tracing::warn!(source = %self.name, %err, "cannot encode the source");
				self.fail_track(Status::Failed(err.to_string()));
				track.take().expect("encoding").abort();
			}
		}
	}

	#[cfg(not(feature = "capture"))]
	async fn device(&self, _: &Source, _: Option<&Listing>) -> Result<(), Error> {
		Err(Error::Unsupported(
			"This installation cannot capture cameras, screens, windows, or microphones.".into(),
		))
	}

	/// Render the page at `url` until its helper stops, or fail at once if the
	/// studio offers no helper.
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	async fn browser(&self, url: &str, width: u32, height: u32) -> Result<(), Error> {
		let Some(helper) = &self.context.browser else {
			return Err(Error::Unsupported(crate::browser::NO_BROWSER.into()));
		};
		let page = self.page.as_ref().expect("browser sources have a page");
		let bus = self.context.bus.config().clone();
		let open = crate::browser::Open {
			url: url.to_string(),
			width,
			height,
			sample_rate: bus.sample_rate,
			channels: bus.layout.channels(),
			..Default::default()
		};
		let strip = self.strip.clone().expect("browser sources have a strip");
		let sound = crate::browser::Sound::new(self.writer(strip, playout::DEFAULT_STRETCH)?);
		crate::browser::run(helper, open, page, &self.picture, Some(sound), &self.status).await
	}

	#[cfg(not(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows))))]
	async fn browser(&self, _: &str, _: u32, _: u32) -> Result<(), Error> {
		Err(Error::Unsupported(
			crate::browser::MISSING.expect("no browser support").into(),
		))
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
							self.picture.lock().unwrap().clear();
						}
						set(&self.status, Status::Live);
						self.still.store(false, Ordering::Relaxed);
						// Each instance's timestamps are its own.
						clock = clock.reset(VIDEO_DELAY);
						playing = Some(Box::pin(self.play(broadcast, path, clock.clone())));
					}
					Ok(None) => {
						if playing.take().is_some() {
							self.picture.lock().unwrap().clear();
						}
						set(&self.status, Status::Offline);
					}
					Err(err) => return Err(err.into()),
				},
				result = async { playing.as_mut().expect("guarded").await }, if playing.is_some() => {
					playing = None;
					self.picture.lock().unwrap().clear();
					set(&self.status, match result {
						Ok(()) => Status::Offline,
						Err(err) => Status::Failed(err.to_string()),
					});
				}
			}
		}
	}

	/// Show the newest picture of the track `name`, a PNG or JPEG file per
	/// group, as [`Still`] publishes one, whenever it arrives: a still has no
	/// moment.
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
						self.still.store(next_video.is_none() && still.is_some(), Ordering::Relaxed);
						video_playing = match (next_video, still) {
							(Some((id, config)), _) => Box::pin(self.play_video(
								&broadcast, id, config, &clock, paired, video_delay.subscribe(),
							)),
							(None, Some(still)) => Box::pin(self.follow_still(&broadcast, still)),
							(None, None) => {
								self.picture.lock().unwrap().clear();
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
		let output = playout::Mix::new(self.context.bus.clone(), strip, self.context.mixed.start());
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
	/// With `listing`, the pictures are also encoded onto the source's own
	/// track, stamped when they show, while it is used, on one timeline across
	/// plays.
	async fn media(&self, path: &Path, mut cues: watch::Receiver<Cue>, listing: Option<&Listing>) -> Result<(), Error> {
		let clip = Clip::load(path).await?;
		// Without sound it has no strip to mix or meter.
		self.silent.store(clip.audio.is_none(), Ordering::Relaxed);
		let mut sound = match (&clip.audio, &self.strip) {
			(Some(_), Some(_)) => {
				// Its track opens now, the pictures' at the first picture.
				let track = listing.and_then(|listing| {
					let bus = self.context.bus.config();
					let mut input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
					input.format = moq_audio::Format::F32;
					self.publish(crate::publish::Audio::new(listing, input))
				});
				Some(Sound {
					writer: None,
					track,
					ended: None,
				})
			}
			_ => None,
		};
		let input = clip.input.clone();
		let mut prepared = Some(clip);
		let mut own = Own::new(listing, kio::clock::now());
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
		// included; the next play takes a new one. Its pictures start a group
		// there too, a cut to the clip's start.
		let cut = |sound: &mut Option<Sound>, own: &mut Own<'_>| {
			if let Some(sound) = sound {
				sound.writer = None;
				sound.ended = None;
			}
			shows.queue.lock().unwrap().clear();
			if let Some(video) = &mut own.track
				&& let Err(err) = video.cut()
			{
				self.fail_encoding(err);
				own.track.take().unwrap().abort();
			}
		};
		let plays = async {
			let mut cue = *cues.borrow_and_update();
			// Where a loop's next play starts: where the last one ended, so
			// loops keep exact time whatever opening the decoders takes.
			let mut next = None;
			loop {
				// Whether to rest until the next cue, rather than take it at once.
				let rest = if cue.stopped {
					prepared = None;
					true
				} else {
					if let (Some(sound), Some(strip)) = (&mut sound, &self.strip)
						&& sound.writer.is_none()
					{
						sound.writer = Some(self.writer(strip.clone(), Duration::ZERO)?);
					}
					let play = async {
						let clip = match prepared.take() {
							Some(clip) => clip,
							None => input.replay().await?,
						};
						let (end, following) = self
							.play_clip(clip, sound.as_mut(), &mut own, &shows, next, cue.play)
							.await?;
						// A loop's next play hands its first over now, its
						// lead ahead, as this one did.
						prepared = following;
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
					set(&self.status, Status::Ended);
					self.ended(&mut cues, &mut own).await;
				}
				cut(&mut sound, &mut own);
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

	/// Wait out a media source that ended or stopped until `cues` changes. Its
	/// own track gets no more pictures, so its encoder is released here once
	/// nothing uses the source, giving the encode session back.
	async fn ended(&self, cues: &mut watch::Receiver<Cue>, own: &mut Own<'_>) {
		// The feed is gone, which stops this driver anyway.
		if self.serve(own, cues.changed()).await.is_err() {
			std::future::pending::<()>().await;
		}
	}

	/// Wait for `until`, meanwhile releasing the source's open encoder once
	/// its last subscriber leaves. Another picture may never come.
	async fn serve<T>(&self, own: &mut Own<'_>, until: impl Future<Output = T>) -> T {
		let mut until = std::pin::pin!(until);
		loop {
			let settled = async {
				match &own.track {
					Some(video) => video.unused().await,
					_ => std::future::pending().await,
				}
			};
			tokio::select! {
				done = &mut until => return done,
				() = settled => {
					if let Some(video) = &mut own.track
						&& let Err(err) = video.release()
					{
						self.fail_encoding(err);
						own.track.take().unwrap().abort();
					}
				}
			}
		}
	}

	/// Play `clip` once, each picture and sound at its moment, the first at
	/// `begin`, or as soon as the bus can sound it, as part of the feed's
	/// `play`.
	///
	/// It begins [`WRITE_LEAD`] after its first picture and sound are decoded.
	/// Each picture is handed to `shows` that long ahead of its moment, and each
	/// sound to the bus as soon as the bus holds it, so this driver may stall
	/// for most of [`bus::REACH`](moq_audio::bus::REACH) before the clip skips.
	///
	/// Returns where it ends, once all is handed over and the lead before the
	/// end has come, so a loop's next play hands its own first over
	/// in time. A sound lasts for its samples, and the last picture as long as
	/// the one before it. A clip that decodes to nothing fails.
	async fn play_clip(
		&self,
		clip: Clip,
		mut sound: Option<&mut Sound>,
		own: &mut Own<'_>,
		shows: &Shows,
		begin: Option<Instant>,
		play: u64,
	) -> Result<(Instant, Option<Clip>), Error> {
		set(&self.status, Status::Live);
		let broadcast = clip.consume();
		let mut video = match &clip.video {
			Some((name, config)) => {
				let consumer = Pictures::new(&broadcast, name, config, self.context.output).await?;
				Some((consumer, config))
			}
			None => None,
		};
		let mut audio = match (&clip.audio, &sound) {
			(Some((name, config)), Some(_)) => {
				Some(moq_audio::decode::Consumer::new(&broadcast, config, name.clone(), self.sounds()).await?)
			}
			_ => None,
		};

		// Decode the first of each before the clock starts. The video
		// worker requests packets one by one. The audio decoder runs
		// synchronously and only waits on its packet reader.
		let (stream, mut picture) = match &mut video {
			Some((consumer, _)) => consumer.first(clip.stream).await?,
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
		// The pictures' track opens before the clock starts, so the encoder's
		// probe holds back neither the first picture nor the sound beside it.
		if let (Some(frame), Some((_, config))) = (&picture, &video) {
			self.open(own, frame, config).await;
		}
		// A cut's play begins after the last picture already published, even
		// one cut off before it showed, so the track's time never repeats.
		let stamped = own.stamped;
		let soonest = || {
			let soonest = kio::clock::now().saturating_add(WRITE_LEAD);
			stamped.map_or(soonest, |stamped| {
				soonest.max(stamped.saturating_add(Duration::from_millis(1)))
			})
		};
		// Its first sound is on the bus before anything says when it begins, so
		// a stall right after cannot leave the sound behind its pictures.
		let (begin, queued) = match (begin, &samples, &mut sound) {
			(Some(begin), ..) => (begin, 0),
			(None, Some(frame), Some(sound)) => {
				let after = elapsed(frame.timestamp)?.saturating_sub(start);
				sound
					.writer
					.as_mut()
					.expect("a channel while playing")
					.begin(soonest, after, &frame.data)
					.await?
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

			// Once every sound is handed over, which the pictures wait for after
			// their last, still giving the encoder back once the last reader leaves.
			let sounded = Notify::new();
			let pictures = async {
				let Some((consumer, config)) = &mut video else {
					return Ok(begin);
				};
				let mut end = begin;
				let mut previous = None;
				while let Some(frame) = picture.take() {
					let mut frame = Arc::new(frame);
					let due = at(frame.timestamp)?;
					self.serve(own, ahead(due, WRITE_LEAD)).await;
					end = end.max(due.saturating_add(previous.map_or(Duration::ZERO, |previous| due - previous)));
					previous = Some(due);
					self.encode(own, &mut frame, config, due).await;
					shows.queue.lock().unwrap().push_back((due, play, frame));
					shows.handed.notify_one();
					picture = self.serve(own, consumer.next()).await?;
				}
				self.serve(own, sounded.notified()).await;
				Ok::<_, Error>(end)
			};
			// Sounds on the bus, on their way to the source's own track.
			let (tracked, mut tracking) = tokio::sync::mpsc::unbounded_channel();
			let (writer, track, ended) = match sound {
				Some(Sound { writer, track, ended }) => (writer.as_mut(), Some(track), Some(ended)),
				None => (None, None, None),
			};
			let handing = async move {
				let (Some(consumer), Some(writer), Some(ended)) = (&mut audio, writer, ended) else {
					return Ok(begin);
				};
				let bus = self.context.bus.config();
				let bytes = std::mem::size_of::<f32>() * bus.layout.channels() as usize;
				let length = |data: &[u8]| {
					let frames = (data.len() / bytes) as u64;
					Duration::from_nanos(frames * 1_000_000_000 / u64::from(bus.sample_rate))
				};
				// The track's timeline runs on by its samples only from a sound
				// that starts right where the last one ended, as a loop's does
				// when its sound is its longest track: any other start, such as
				// after a loop's silence while its pictures play on, is a gap.
				let mut end = begin;
				let mut first = true;
				let mut queued = queued;
				while let Some(frame) = samples.take() {
					let due = at(frame.timestamp)?;
					ahead(due, moq_audio::bus::REACH).await;
					let over = due.saturating_add(length(&frame.data));
					end = end.max(over);
					let gap = std::mem::take(&mut first) && *ended != Some(due);
					*ended = Some(over);
					let queued = std::mem::take(&mut queued);
					let (before, rest) = frame.data.split_at(queued);
					writer.write(due.saturating_add(length(before)), rest).await?;
					// Fails only once the track has, or without one.
					let _ = tracked.send((due, frame.data, gap));
					samples = next_samples(consumer).await?;
				}
				Ok::<_, Error>(end)
			};
			let tracks = async move {
				let Some(track) = track else { return };
				while let Some((due, data, gap)) = tracking.recv().await {
					let Some(open) = track.as_mut() else { return };
					// With its pictures, so a cut has nothing later to take back.
					ahead(due, WRITE_LEAD).await;
					let samples: Vec<f32> = bytemuck::pod_collect_to_vec(&data);
					if let Err(err) = open.write(&samples, due, gap) {
						tracing::warn!(source = %self.name, %err, "cannot encode the source");
						self.fail_track(Status::Failed(err.to_string()));
						track.take().expect("encoding").abort();
					}
				}
			};
			let sounds = async {
				let (handed, ()) = tokio::join!(handing, tracks);
				sounded.notify_one();
				handed
			};
			let (picture_end, sound_end) = tokio::try_join!(pictures, sounds)?;
			let end = picture_end.max(sound_end);
			self.serve(own, ahead(end, WRITE_LEAD)).await;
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
		Ok((end, following.transpose()?))
	}

	/// Open the source's own track for pictures like `frame`, which says their
	/// size, of the rendition `config` describes, unless it was tried already.
	async fn open(&self, own: &mut Own<'_>, frame: &moq_video::Frame, config: &VideoConfig) {
		if let Some(listing) = own.listing.filter(|_| !own.opened) {
			let video = crate::publish::MediaVideo::new(listing, frame, framerate(config), own.origin).await;
			own.track = self.publish(video);
			// Only once it has, so a play cut off while it opens leaves the
			// next picture to open it.
			own.opened = true;
		}
	}

	/// Encode a played picture onto the source's own track, opened at the
	/// first picture if not before. Stamped with when it `shows`, on the
	/// timeline `own` keeps.
	async fn encode(&self, own: &mut Own<'_>, frame: &mut Arc<moq_video::Frame>, config: &VideoConfig, shows: Instant) {
		self.open(own, frame, config).await;
		if let Some(video) = &mut own.track {
			own.stamped = Some(shows);
			let stamp = shows.saturating_duration_since(own.origin);
			if let Err(err) = video.encode(frame, stamp).await {
				self.fail_encoding(err);
				own.track.take().unwrap().abort();
			}
		}
	}

	/// Decode to the bus format, from the first group for a media file.
	fn sounds(&self) -> moq_audio::decode::Options {
		let bus = self.context.bus.config();
		let mut options = moq_audio::decode::Options::new();
		options.delay.max = None;
		options.output.format = moq_audio::Format::F32;
		options.output.sample_rate = Some(bus.sample_rate);
		options.output.layout = Some(bus.layout);
		options
	}

	/// A positioned channel for a media file (exact) or browser page (stretching).
	fn writer(&self, strip: Strip, stretch: Duration) -> Result<Writer, Error> {
		let bus = self.context.bus.config();
		let mut input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
		input.format = moq_audio::Format::F32;
		let channel = self.context.bus.positioned(input, strip, stretch)?;
		Ok(Writer::new(
			channel,
			self.context.mixed.clone(),
			bus.sample_rate,
			bus.layout.channels(),
		))
	}
}

/// A media source's sound: the bus channel it plays into, taken anew on a
/// restart, and its own track.
struct Sound {
	writer: Option<Writer>,
	track: Option<crate::publish::Audio>,
	/// When the last sound written ends, or `None` after a break, such as a
	/// restart, so the next sound's track starts its timeline afresh.
	ended: Option<Instant>,
}

/// A media source's pictures, handed over [`WRITE_LEAD`] ahead of their moments
/// with their plays, and woken whenever one is.
#[derive(Default)]
struct Shows {
	queue: Mutex<VecDeque<(Instant, u64, Arc<moq_video::Frame>)>>,
	handed: Notify,
}

/// A played source's own track, opened at its first picture, and the timeline
/// its pictures are stamped on: from `origin`, when they show.
struct Own<'a> {
	listing: Option<&'a Listing>,
	track: Option<crate::publish::MediaVideo>,
	/// Whether the track was opened, or failed to, so it is tried once.
	opened: bool,
	origin: Instant,
	/// When the last picture encoded onto the track shows.
	stamped: Option<Instant>,
}

impl<'a> Own<'a> {
	fn new(listing: Option<&'a Listing>, origin: Instant) -> Self {
		Self {
			listing,
			track: None,
			opened: false,
			origin,
			stamped: None,
		}
	}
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

/// The frame rate a rendition's own track is encoded at: its catalog's, or 30
/// fps when it names none.
fn framerate(config: &VideoConfig) -> moq_video::FrameRate {
	config
		.framerate
		.filter(|rate| rate.is_finite() && *rate >= 1.0)
		.and_then(|rate| moq_video::FrameRate::new(rate.round() as u32, 1).ok())
		.unwrap_or_else(|| moq_video::FrameRate::new(30, 1).expect("a valid frame rate"))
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
fn open(
	name: &str,
	source: &Source,
	context: &Context,
	filters: Option<moq_audio::filter::Chain>,
	exclude_self: bool,
) -> (Feed, Driver) {
	#[cfg(not(feature = "capture"))]
	let _ = exclude_self;
	let picture = Mailbox::default();
	let delivered = Delivered::default();
	let strip = source.has_audio().then(Strip::default);
	let status = kio::Producer::new(Status::Starting);
	let page = matches!(source, Source::Browser { .. }).then(Page::default);
	// Claimed here, in the order sources open, so an edited source's
	// replacement owns the listing however their drivers are scheduled.
	let track = context
		.publish
		.clone()
		.filter(|_| source.publishes())
		.map(|publish| Track {
			claim: publish.claim(name),
			publish,
			status: kio::Producer::new(Status::Starting),
		});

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

	let published =
		(track.is_some() && matches!(source, Source::Image { .. } | Source::Color { .. })).then(Arc::default);
	let feed = Feed {
		_published: published.clone(),
		source: source.clone(),
		picture: picture.clone(),
		delivered: delivered.clone(),
		strip: strip.clone(),
		status: status.consume(),
		page: page.clone(),
		track: track.as_ref().map(|track| track.status.consume()),
		still: still.clone(),
		cues,
		runs: runs.clone(),
		silent: silent.clone(),
		clock: clock.as_ref().map(sync::Producer::consume),
	};
	let driver = Driver {
		published,
		name: name.to_string(),
		source: source.clone(),
		context: context.clone(),
		filters,
		#[cfg(feature = "capture")]
		exclude_self,
		picture,
		delivered,
		strip,
		status,
		#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
		page,
		track,
		still,
		cues: cued,
		runs,
		silent,
		clock,
		#[cfg(all(feature = "capture", target_os = "linux", feature = "pipewire"))]
		grant: match source {
			Source::PickedDisplay | Source::PickedWindow => context.grants.as_ref().map(|grants| grants.claim(name)),
			_ => None,
		},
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

/// The system picker's grants, as a picked source keeps them.
#[cfg(all(feature = "capture", target_os = "linux", feature = "pipewire"))]
mod picker {
	use moq_video::capture::portal::{Kind, RestoreToken, RestoreTokenConsumer, Selection};

	use crate::Error;
	use crate::grant::Claim;

	/// A selection of `kind`, seeded with the grant `claim` holds.
	pub(super) fn seeded(kind: Kind, claim: Option<&Claim>) -> Result<Selection, Error> {
		let selection = Selection::new(kind);
		Ok(match claim.map(Claim::get).transpose()?.flatten() {
			Some(grant) => selection.with_restore_token(RestoreToken::new(grant)),
			None => selection,
		})
	}

	/// Keep each grant `watch` sees under `claim`, until the selection is gone.
	pub(super) async fn keep(watch: &mut RestoreTokenConsumer, claim: Option<&Claim>) -> Result<(), Error> {
		while let Some(grant) = watch.changed().await {
			store(claim, grant)?;
		}
		std::future::pending().await
	}

	/// Keep `grant` under `claim`, or forget the grant on `None`.
	pub(super) fn store(claim: Option<&Claim>, grant: Option<RestoreToken>) -> Result<(), Error> {
		match claim {
			Some(claim) => claim.set(grant.as_ref().map(RestoreToken::as_str)),
			None => Ok(()),
		}
	}

	#[cfg(test)]
	mod tests {
		use std::path::Path;

		use super::*;

		#[tokio::test]
		async fn a_picked_source_keeps_each_grant_across_opens() {
			let dir = tempfile::tempdir().unwrap();
			let grants = crate::Grants::new(dir.path().join("portal.toml"), Path::new("/scene.toml"));
			let claim = grants.claim("Screen");
			claim.set(Some("kept")).unwrap();

			// The grant kept by an earlier run seeds the next.
			let selection = seeded(Kind::Screen, Some(&claim)).unwrap();
			let mut watch = selection.restore_token();
			assert_eq!(watch.token(), Some(RestoreToken::new("kept")));
			let other = grants.claim("Other");
			assert!(
				seeded(Kind::Window, Some(&other))
					.unwrap()
					.restore_token()
					.token()
					.is_none()
			);

			// The portal replacing it, as a grant does, is kept at once.
			let keeping = keep(&mut watch, Some(&claim));
			tokio::pin!(keeping);
			selection.clone().with_restore_token(RestoreToken::new("replaced"));
			tokio::select! {
				biased;
				_ = &mut keeping => unreachable!("keeps until the selection is gone"),
				() = tokio::task::yield_now() => {}
			}
			assert_eq!(claim.get().unwrap().as_deref(), Some("replaced"));

			// A spent grant is forgotten.
			store(Some(&claim), None).unwrap();
			assert_eq!(claim.get().unwrap(), None);
		}
	}
}

impl Source {
	/// Whether the source publishes its own track: a picture the studio captures or
	/// loads itself, or the sound of a microphone, system audio, or media file as
	/// captured or decoded, before its bus gain and mute.
	///
	/// A broadcast already has a publisher. Web pages and text are seen
	/// only in the program, since H.264 would encode their transparency over
	/// black, and a scene is drawn from other
	/// sources.
	pub fn publishes(&self) -> bool {
		match self {
			Source::Camera { .. }
			| Source::Display { .. }
			| Source::Window { .. }
			| Source::PickedDisplay
			| Source::PickedWindow
			| Source::Microphone { .. }
			| Source::SystemAudio
			| Source::Color { .. }
			| Source::Image { .. }
			| Source::Media { .. } => true,
			Source::Broadcast { .. } | Source::Browser { .. } | Source::Text(_) | Source::Scene { .. } => false,
		}
	}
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

/// The frame rate a capture is encoded at when the device reports none.
#[cfg(feature = "capture")]
fn default_framerate() -> moq_video::FrameRate {
	moq_video::FrameRate::new(30, 1).expect("a valid frame rate")
}

fn set(status: &kio::Producer<Status>, value: Status) {
	if let Ok(mut status) = status.write() {
		*status = value;
	}
}

/// Open `source` in a layout the bus can mix. Past stereo a device's channels
/// carry no speaker positions to downmix by, such as a microphone array's or an
/// interface's inputs, so a device that defaults to more is asked for stereo,
/// then mono, and fails with the formats it offers if it has neither.
#[cfg(feature = "capture")]
async fn capture(
	source: moq_audio::capture::Source,
	filters: Option<&moq_audio::filter::Chain>,
) -> Result<moq_audio::capture::Producer, moq_audio::Error> {
	let mut config = moq_audio::capture::Config::default();
	config.source = source;
	if let Some(filters) = filters {
		config.filters = filters.clone();
	}
	let capture = moq_audio::capture::Producer::open(config.clone()).await?;
	if !matches!(capture.consume().input().layout, moq_audio::Layout::Discrete(_)) {
		return Ok(capture);
	}
	drop(capture);
	config.channels = Some(2);
	match moq_audio::capture::Producer::open(config.clone()).await {
		Err(moq_audio::Error::Unsupported(_)) => {
			config.channels = Some(1);
			moq_audio::capture::Producer::open(config).await
		}
		result => result,
	}
}

/// `err` from opening system audio on Linux, saying what it needs: the
/// backend's own reason, such as a refused connection, does not.
#[cfg(feature = "capture")]
fn needs_pipewire(err: moq_audio::Error) -> moq_audio::Error {
	match err {
		moq_audio::Error::Capture(reason) => moq_audio::Error::Capture(format!(
			"system audio on Linux comes through PipeWire, which is not running or cannot capture it: {reason}"
		)),
		err => err,
	}
}

/// Read a still image, decoded to straight-alpha RGBA, and the file it came from.
fn image(path: &Path) -> Result<(Picture, bytes::Bytes), Error> {
	let bytes = std::fs::read(path).map_err(|err| Error::Image(format!("{}: {err}", path.display())))?;
	let picture = decode(&bytes).map_err(|err| Error::Image(format!("{}: {err}", path.display())))?;
	Ok((picture, bytes.into()))
}

/// A PNG or JPEG file's picture, within the image crate's default limits.
fn decode(bytes: &[u8]) -> Result<Picture, image::ImageError> {
	let image = image::load_from_memory(bytes)?.into_rgba8();
	Ok(Picture::Rgba {
		size: moq_video::Size::new(image.width(), image.height()),
		pixels: image.into_raw(),
	})
}

/// Helpers for tests across the crate.
#[cfg(test)]
pub(crate) mod test {
	use super::*;

	/// A context with no relay or device behind it, so broadcasts stay offline
	/// while the returned origin lives, whose bus starts now. Call from a
	/// [`tokio::task::LocalSet`].
	pub(crate) fn context(dir: &Path) -> (Context, moq_net::origin::Producer) {
		let (origin, driver) = moq_net::origin::Producer::new(Default::default());
		tokio::task::spawn_local(moq_net::clock::run(driver));
		let (bus, driver) = Bus::new(Default::default()).unwrap();
		let (_, mixed) = Mixer::new(driver, kio::clock::now());
		let context = Context {
			bus,
			mixed,
			origin: origin.consume(),
			dir: dir.to_path_buf(),
			output: moq_video::Output::Cpu,
			browser: None,
			publish: None,
			grants: None,
		};
		(context, origin)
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

	/// [`until`], failing with why once `feed`'s own track fails, rather than
	/// waiting on what it will never publish.
	pub(crate) async fn until_published<T>(feed: &Feed, mut f: impl FnMut() -> Option<T>) -> T {
		until(|| {
			if let Some(Status::Failed(why)) = feed.track() {
				panic!("the source's track failed: {why}");
			}
			f()
		})
		.await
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
		collection.sources.insert(
			"red".into(),
			Source::Color {
				color: Rgba([255, 0, 0, 255]),
			},
		);
		collection.sources.insert(
			"guest".into(),
			Source::Broadcast {
				path: "room/guest".into(),
			},
		);
		collection.audio_scenes[0].sounds.insert("guest".into());
		collection
	}

	/// A picture that replaces a clear before the compositor takes it still
	/// says the source cleared, once.
	#[test]
	fn a_clear_outlives_the_picture_after_it() {
		let mut slot = Slot::default();
		slot.show(clear());
		assert!(!slot.take().unwrap().cleared);
		slot.clear();
		slot.show(Picture::Rgba {
			size: moq_video::Size::new(2, 1),
			pixels: vec![255; 8],
		});
		let taken = slot.take().unwrap();
		assert!(taken.cleared);
		assert!(matches!(taken.picture, Picture::Rgba { size, .. } if size == moq_video::Size::new(2, 1)));
		assert!(slot.take().is_none());
		slot.show(clear());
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

	/// A camera or broadcast that stops delivering pictures, or a microphone or
	/// system audio that stops delivering sound, reads as stalled once [`STALL`]
	/// passes; a display, a still, and a source that never delivered do not.
	#[tokio::test]
	async fn a_live_source_without_new_deliveries_stalls() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let start = kio::clock::now();
			let opened = |source: Source| {
				let (feed, driver) = open("source", &source, &context, None, false);
				set(&driver.status, Status::Live);
				(feed, driver)
			};

			let (camera, driver) = opened(Source::Camera { id: None });
			assert_eq!(camera.stalled(start.saturating_add(STALL)), None, "no picture yet");
			*driver.delivered.lock().unwrap() = Some(start);
			assert_eq!(camera.stalled(start.saturating_add(STALL / 2)), None);
			assert_eq!(
				camera.stalled(start.saturating_add(STALL * 3)),
				Some(Stall::Picture(STALL * 3))
			);
			set(&driver.status, Status::Failed("unplugged".into()));
			assert_eq!(
				camera.stalled(start.saturating_add(STALL * 3)),
				None,
				"a failure says why on its own"
			);

			for source in [Source::Microphone { id: None }, Source::SystemAudio] {
				let (audio, driver) = opened(source);
				assert_eq!(audio.stalled(start.saturating_add(STALL)), None, "no sound yet");
				*driver.delivered.lock().unwrap() = Some(start);
				assert_eq!(audio.stalled(start.saturating_add(STALL / 2)), None);
				assert_eq!(
					audio.stalled(start.saturating_add(STALL * 3)),
					Some(Stall::Sound(STALL * 3))
				);
			}

			let (display, driver) = opened(Source::Display { id: None });
			*driver.delivered.lock().unwrap() = Some(start);
			assert_eq!(
				display.stalled(start.saturating_add(STALL * 3)),
				None,
				"a still screen sends nothing"
			);
		})
		.await;
	}

	/// A Linux build without PipeWire opens a show with system audio, and says
	/// what the source needs without naming a Cargo feature.
	#[cfg(all(feature = "capture", target_os = "linux", not(feature = "pipewire")))]
	#[tokio::test]
	async fn system_audio_without_pipewire_says_what_it_needs() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = collection();
			collection.sources.insert("music".into(), Source::SystemAudio);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			assert_eq!(
				sources.get("music").unwrap().status(),
				Status::Failed(
					"unsupported source: System audio on Linux needs PipeWire, which is not included in this installation."
						.into()
				)
			);
		})
		.await;
	}

	/// A desktop not running PipeWire is told that system audio needs it, with
	/// the backend's reason kept.
	#[cfg(feature = "capture")]
	#[test]
	fn system_audio_on_linux_names_pipewire() {
		let refused = needs_pipewire(moq_audio::Error::Capture("connection refused".into()));
		assert_eq!(
			refused.to_string(),
			"audio capture: system audio on Linux comes through PipeWire, which is not running or cannot capture it: \
			 connection refused"
		);
	}

	/// An audio scene plays a source with sound that it reaches and that is
	/// not muted: one it holds, or one an audio scene it holds holds, once.
	#[tokio::test]
	async fn an_audio_scene_plays_only_what_it_reaches() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = collection();
			let program = crate::AudioScene::DEFAULT;
			collection.audio_scenes.push(crate::AudioScene {
				scenes: [program.to_string()].into(),
				..crate::AudioScene::new("Headphones")
			});
			collection.audio_scenes.push(crate::AudioScene::new("Music"));
			collection.validate().unwrap();
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			assert!(sources.plays(program, "guest"));
			assert!(sources.plays("Headphones", "guest"), "through the one it holds");
			assert!(!sources.plays("Music", "guest"), "held by none it reaches");
			assert!(!sources.plays(program, "red"), "a color is silent");
			assert!(!sources.plays(program, "nobody"));
			assert!(!sources.plays("Nothing", "guest"));

			// A restart, such as a page's reload, leaves every mix at once, and
			// the source comes back in under its new strip.
			let before = sources.get("guest").unwrap().strip().unwrap().clone();
			sources.restart("guest");
			for scene in [program, "Headphones"] {
				assert!(
					!sources.mix(scene).unwrap().routes(&before),
					"{scene} keeps the old strip"
				);
			}
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			assert!(sources.plays(program, "guest"));

			// Held directly too, it still plays once.
			collection.audio_scenes[1].sounds.insert("guest".into());
			collection.audio_scenes[0].sounds.clear();
			assert!(sources.sync(&collection).is_empty());
			assert!(!sources.plays(program, "guest"), "left out of the program");
			assert!(sources.plays("Headphones", "guest"));

			let muted = Audio {
				muted: true,
				..Audio::default()
			};
			collection.audio.insert("guest".into(), muted);
			assert!(sources.sync(&collection).is_empty());
			assert!(!sources.plays("Headphones", "guest"), "muted everywhere");
		})
		.await;
	}

	/// A source monitored alone is in its mix through a restart, and
	/// letting go of it leaves every audio scene as it was.
	#[tokio::test]
	async fn a_solo_mix_holds_its_source_alone() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let collection = collection();
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let strip = |sources: &Sources, name: &str| sources.get(name).unwrap().strip().unwrap().clone();
			let solo = sources.solo(Some("guest")).unwrap();
			assert!(solo.routes(&strip(&sources, "guest")));

			let before = strip(&sources, "guest");
			sources.restart("guest");
			assert!(!solo.routes(&before), "a restart leaves it");
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			assert!(solo.routes(&strip(&sources, "guest")), "and comes back in");

			let program = sources.mix(crate::AudioScene::DEFAULT).unwrap().clone();
			assert!(
				sources
					.solo(Some("guest"))
					.is_some_and(|again| again.routes(&strip(&sources, "guest")))
			);
			assert!(sources.solo(None).is_none());
			assert!(program.routes(&strip(&sources, "guest")), "the program keeps it");
		})
		.await;
	}

	/// Editing a source restarts it, removing one stops it, and an untouched one
	/// keeps running. Gain, pan, delay, and routing changes reach the strip without
	/// restarting anything, and a source plays in every audio scene holding it
	/// until it is removed.
	#[tokio::test]
	async fn sync_restarts_only_what_changed() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = collection();
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let guest = sources.get("guest").unwrap().strip().unwrap().clone();
			let program = sources.mix(crate::AudioScene::DEFAULT).unwrap().clone();
			assert!(program.routes(&guest));

			collection.audio_scenes.push(crate::AudioScene::new("Stream"));
			collection.audio.insert(
				"guest".into(),
				Audio {
					gain: 0.25,
					muted: true,
					pan: -0.5,
					delay: Duration::from_millis(120),
					filters: Vec::new(),
				},
			);
			assert!(sources.sync(&collection).is_empty());
			assert_eq!(guest.gain(), 0.25);
			assert!(guest.muted());
			assert_eq!(guest.pan(), -0.5);
			assert_eq!(guest.delay(), Duration::from_millis(120));
			let stream = sources.mix("Stream").unwrap().clone();
			assert!(program.routes(&guest));
			assert!(!stream.routes(&guest), "not held by the new audio scene");

			collection.audio_scenes[1].sounds.insert("guest".into());
			assert!(sources.sync(&collection).is_empty());
			assert!(stream.routes(&guest), "held");

			collection.audio_scenes.retain(|scene| scene.name != "Stream");
			assert!(sources.sync(&collection).is_empty());
			assert!(sources.mix("Stream").is_none());

			collection.sources.insert(
				"red".into(),
				Source::Color {
					color: Rgba([0, 0, 255, 255]),
				},
			);
			let drivers = sources.sync(&collection);
			assert!(drivers.is_empty(), "the edited color shows inline");
			start(&sources, drivers).await;
			let Some(Picture::Rgba { pixels, .. }) = sources.get("red").unwrap().next_picture() else {
				panic!("the edited color shows");
			};
			assert_eq!(pixels, [0, 0, 255, 255]);

			collection.sources.remove("red");
			assert!(sources.sync(&collection).is_empty());
			assert!(sources.get("red").is_none());

			collection.sources.remove("guest");
			collection.audio_scenes[0].sounds.clear();
			assert!(sources.sync(&collection).is_empty());
			assert!(!program.routes(&guest), "a removed source leaves at once");
		})
		.await;
	}

	/// A broadcast source follows catalog updates: when a better rendition
	/// appears, it switches to it without the broadcast restarting.
	#[tokio::test]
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
	#[tokio::test]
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
	#[tokio::test]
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
	#[tokio::test]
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

			sources.sync(&Collection::new());
			running.await.unwrap();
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
			collection.sources.insert(
				"logo".into(),
				Source::Image {
					path: "logo.png".into(),
				},
			);
			collection.sources.insert(
				"missing".into(),
				Source::Image {
					path: "missing.png".into(),
				},
			);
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

	/// Without a helper to run it in, a browser source fails rather than
	/// staying blank, until a restart starts a new page.
	#[tokio::test]
	async fn a_page_without_a_helper_says_so() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let mut collection = Collection::new();
			collection.sources.insert(
				"chat".into(),
				Source::Browser {
					url: "https://example.com".into(),
					width: 400,
					height: 800,
				},
			);
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let chat = sources.get("chat").unwrap();
			let Status::Failed(reason) = chat.status() else {
				panic!("a page without a helper fails");
			};
			assert!(reason.contains("web pages") || reason.contains("Linux"), "{reason}");
			assert!(!reason.contains("feature"), "{reason}");
			assert!(chat.page().is_some_and(|page| page.paint().is_none()));
			assert!(chat.strip().is_some(), "a page feeds the bus");

			let failed = chat.page().unwrap().clone();
			sources.restart("chat");
			assert_eq!(sources.sync(&collection).len(), 1, "a restart starts it again");
			assert!(!sources.get("chat").unwrap().page().unwrap().same(&failed));
		})
		.await;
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
				let text = crate::Text::new(words);
				let bounds = text.bounds().unwrap();
				collection.sources.insert("title".into(), Source::Text(text));
				let drivers = sources.sync(&collection);
				let title = sources.get("title").unwrap();
				assert_eq!(title.status(), Status::Live);
				let Some(Picture::Rgba { size, .. }) = title.next_picture() else {
					panic!("{words} shows");
				};
				assert_eq!((size.width, size.height), bounds);
				start(&sources, drivers).await;
				assert_eq!(sources.get("title").unwrap().status(), Status::Live);
				assert!(sources.sync(&collection).is_empty(), "it is drawn once");
			}
		})
		.await;
	}

	#[tokio::test]
	async fn removing_or_renaming_a_picked_source_forgets_its_grant() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let grants = crate::Grants::new(dir.path().join("portal.toml"), Path::new("/scene.toml"));
			for name in ["Screen", "Window", "Camera"] {
				grants.claim(name).set(Some(name)).unwrap();
			}
			let (mut context, _origin) = context(dir.path());
			context.grants = Some(grants.clone());
			let mut sources = Sources::new(context);
			let mut collection = Collection::new();
			collection.sources.insert("Screen".into(), Source::PickedDisplay);
			collection.sources.insert("Window".into(), Source::PickedWindow);
			collection.sources.insert("Camera".into(), Source::Camera { id: None });
			drop(sources.sync(&collection));
			// Read through another studio's claims, which this one's do not affect.
			let reader = crate::Grants::new(dir.path().join("portal.toml"), Path::new("/scene.toml"));
			let kept = |name| reader.claim(name).get().unwrap().is_some();
			assert!(kept("Screen") && kept("Window"));
			assert!(!kept("Camera"), "only a picked source holds a grant");

			collection.sources.remove("Window");
			let screen = collection.sources.remove("Screen").unwrap();
			collection.sources.insert("Renamed".into(), screen);
			drop(sources.sync(&collection));
			assert!(!kept("Screen") && !kept("Window"));

			// A window made a display under its name, as "Capture the whole
			// screen instead" does, asks the picker afresh.
			collection.sources.insert("Game".into(), Source::PickedWindow);
			drop(sources.sync(&collection));
			grants.claim("Game").set(Some("window")).unwrap();
			grants.claim("Renamed").set(Some("screen")).unwrap();
			assert!(kept("Game"));
			collection.sources.insert("Game".into(), Source::PickedDisplay);
			drop(sources.sync(&collection));
			assert!(!kept("Game"), "a grant of another kind is forgotten");
			assert!(kept("Renamed"), "the rest are kept");
		})
		.await;
	}

	#[cfg(not(feature = "capture"))]
	#[tokio::test]
	async fn a_build_without_capture_says_so() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let mut collection = Collection::new();
			collection.sources.insert("cam".into(), Source::Camera { id: None });
			collection.sources.insert("mic".into(), Source::Microphone { id: None });
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			for name in ["cam", "mic"] {
				let Status::Failed(reason) = sources.get(name).unwrap().status() else {
					panic!("{name} cannot capture");
				};
				assert!(reason.contains("capture"), "{reason}");
				assert!(!reason.contains("feature"), "{reason}");
			}
		})
		.await;
	}
}

#[cfg(test)]
mod media_tests {
	mod stall_test;
	mod stream_test;
	use super::test::{context, listen, local, start, until, until_time};
	use super::*;
	use crate::media::tests::{CLIP, FASTSTART, REGULAR, SILENT, TONE};

	/// A collection of media sources, each named for its file in `dir`, which
	/// is written with its bytes, and whether it loops and restarts.
	fn media(dir: &Path, files: &[(&str, &[u8], bool, bool)]) -> Collection {
		let mut collection = Collection::new();
		for (name, bytes, looping, restart) in files {
			std::fs::write(dir.join(name), bytes).unwrap();
			let source = Source::Media {
				path: name.into(),
				looping: *looping,
				restart: *restart,
			};
			collection.sources.insert(name.to_string(), source);
			collection.audio_scenes[0].sounds.insert(name.to_string());
		}
		collection
	}

	/// The next picture `feed` shows, passing over the clear a restart puts up,
	/// and when it showed. The clock moves only to a play's beginning, which
	/// comes the write lead after its first picture decodes.
	async fn shown(feed: &Feed) -> (moq_net::Timestamp, Instant) {
		loop {
			let next = until(|| match feed.next_picture() {
				Some(Picture::Frame(frame)) => Some(Ok(frame.timestamp)),
				Some(Picture::Rgba { pixels, .. }) if pixels == [0; 4] => None,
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
			let cleared = feed.next_picture();
			assert!(
				matches!(cleared, Some(Picture::Rgba { pixels, .. }) if pixels == [0; 4]),
				"the held picture is cleared at once"
			);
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
			let (mut context, _origin) = context(dir.path());
			let (bus, driver) = Bus::new(Default::default()).unwrap();
			let mut at = kio::clock::now();
			let (mut mixer, mixed) = Mixer::new(driver, at);
			context.bus = bus;
			context.mixed = mixed;
			let mut sources = Sources::new(context);
			let mut collection = media(dir.path(), &[("clip.mkv", CLIP, false, false)]);
			let red = Source::Color {
				color: crate::Rgba([255, 0, 0, 255]),
			};
			collection.sources.insert("red".into(), red);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let feed = sources.get("clip.mkv").unwrap();
			let program = sources.mix(crate::AudioScene::DEFAULT).unwrap().clone();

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
			let blank = feed.next_picture();
			assert!(
				matches!(blank, Some(Picture::Rgba { pixels, .. }) if pixels == [0; 4]),
				"blank at once"
			);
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
			let origin = sources.context().mixed.start();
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
			let (mut context, _origin) = context(dir.path());
			let (bus, driver) = Bus::new(Default::default()).unwrap();
			let (mixer, mixed) = Mixer::new(driver, kio::clock::now());
			context.bus = bus;
			context.mixed = mixed;
			let mut sources = Sources::new(context);
			let collection = media(dir.path(), &[("clip.mkv", CLIP, false, false)]);
			let drivers = sources.sync(&collection);
			let program = sources.mix(crate::AudioScene::DEFAULT).unwrap().clone();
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

				let (mut context, _origin) = self::context(dir.path());
				let (bus, driver) = Bus::new(Default::default()).unwrap();
				let (mixer, mixed) = Mixer::new(driver, kio::clock::now());
				context.bus = bus;
				context.mixed = mixed;
				let mut sources = Sources::new(context);
				let drivers = sources.sync(&collection);
				let program = sources.mix(crate::AudioScene::DEFAULT).unwrap().clone();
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
			let (mut context, _origin) = context(dir.path());
			let (bus, driver) = Bus::new(Default::default()).unwrap();
			let (mixer, mixed) = Mixer::new(driver, kio::clock::now());
			context.bus = bus;
			context.mixed = mixed;
			let mut sources = Sources::new(context);
			let collection = media(dir.path(), &[("tone.webm", TONE, true, false)]);
			let drivers = sources.sync(&collection);
			let program = sources.mix(crate::AudioScene::DEFAULT).unwrap().clone();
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
			let program = crate::AudioScene::DEFAULT;
			assert!(sources.plays(program, "tone.webm"));
			assert!(!sources.plays(program, "silent.mkv"));
			assert!(sources.get("silent.mkv").unwrap().strip().is_none());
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
			collection.sources.insert("red".into(), red);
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
