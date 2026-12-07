//! Live sources: what each [`Source`] of a collection shows and plays right now.
//!
//! [`Sources::sync`] keeps one [`Feed`] per source and hands back a [`Driver`]
//! for each one it opens. The caller runs the drivers wherever suits it (a
//! capture driver is `!Send` on macOS); a driver stops once its feed is
//! dropped, which happens when the source is removed or edited.
//!
//! With [`Context::publish`] set, each local source that shows a picture,
//! and each microphone and system audio, also publishes it as its own track in
//! the studio's local broadcast, web pages and overlays aside; see
//! [`crate::publish`].

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hang::catalog::{AudioConfig, Reference, VideoConfig};
use kio::clock::Instant;
use moq_audio::bus::{Bus, Mix, Strip};
use moq_mux::catalog::Stream;
use moq_mux::sync;
use tokio::sync::{Notify, watch};

use crate::Error;
use crate::browser::Page;
use crate::collection::{Collection, Layer, Mixdown, Source};
use crate::lut::Cube;
use crate::media::Clip;
pub use crate::playout::MAX_DELAY;
use crate::playout::{Follow, Hold, RECHECK, STRETCH, VIDEO_DELAY, WRITE_LEAD, Writer, gone};
use crate::publish::{Claim, Listing, Publish, Still};
use crate::replay::{MIN_SPEED, Take, Target};

/// A source's newest picture, waiting for the compositor to draw it.
pub(crate) enum Picture {
	/// A captured or decoded video frame.
	Frame(moq_video::Frame),
	/// Tightly packed RGBA with straight alpha, such as a still image.
	Rgba { size: moq_video::Size, pixels: Vec<u8> },
	/// A texture on the compositor's device with premultiplied alpha, such as
	/// a web page.
	#[cfg_attr(
		not(any(target_os = "linux", target_os = "macos")),
		expect(dead_code, reason = "browser sources run on Linux and macOS")
	)]
	Texture(wgpu::Texture),
	/// A LUT source's table, which is not drawn but looked up.
	Lut(Cube),
	/// An overlay's HTML and assets, which the compositor lays out and paints
	/// itself, on the program clock.
	Overlay(crate::overlay::Content),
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

/// What a broadcast source plays, for a replay of it to copy.
#[derive(Default)]
struct Played {
	/// The instance of the broadcast online now.
	broadcast: Option<moq_net::broadcast::Consumer>,
	video: Option<(String, VideoConfig)>,
	audio: Option<(String, AudioConfig)>,
	/// The newest picture shown from it, where a replay of it ends.
	newest: Option<moq_net::Timestamp>,
	/// Whether it shows a still, which has no moment, rather than video.
	still: bool,
	/// Where this stream last landed on a timeline, as [`Feed::lands`] found.
	landed: Option<i64>,
}

type Playback = Arc<Mutex<Played>>;

/// A take for a replay source to play, how fast, and which play it is, as
/// [`Run::play`] counts them.
struct Play {
	take: Take,
	speed: f32,
	play: u64,
}

/// A replay source's next replay, until its driver takes it, so a replay that
/// ended holds its take no longer.
type Next = Arc<Mutex<Option<Play>>>;

/// A media or replay source's latest play: which it is, and when it began and
/// ended on the program clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Run {
	/// Which play it is: 0 for the one the source opens with, in which a
	/// replay source plays nothing, and one more for each [`Feed::play`] or
	/// [`Feed::replay`] since.
	pub play: u64,
	/// When it begins, or `None` until its first picture and sound are
	/// decoded: a media file's earlier of the two shows or sounds then, and a
	/// replay's span starts then, even where it starts in a gap. Set a little
	/// ahead: the bus sounds a write 50 ms later, so a play begins that long
	/// after it is decoded.
	pub begun: Option<Instant>,
	/// When its last picture or sound finishes, a looping one's first pass
	/// does, a replay's span does, or [`Feed::stop`] stopped it, or `None`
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

/// A picture that shows nothing, for a replay source between replays.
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
type Playing<'a> = Pin<Box<dyn Future<Output = Result<(), Error>> + 'a>>;

/// The playout clock one instance of a broadcast's audio and video share.
struct Clock {
	schedule: sync::Producer,
	/// Sent whenever a track's [`Hold`] may have moved the schedule.
	moved: watch::Sender<()>,
}

/// Decoded pictures a broadcast source holds until they are due. The rest wait
/// undecoded in the subscription, as in `moq play`, so a deep playout target
/// holds no more decoder output than this.
const QUEUED: usize = 3;

/// How long a layer's subscription holds a group it has not read yet once a
/// newer one arrives: two playouts, the studio's of its broadcast, up to
/// [`MAX_DELAY`], which its offset carries, and the viewer's own of the
/// program. Its pictures wait there undecoded, so past this a picture due
/// later still, as where the studio's path to the broadcast is that much
/// slower than the viewer's, is skipped. A longer hold would also stall the
/// layer that long at a lost group, which moq's subscription waits out for
/// the same time.
const LAYER_DELAY: Duration = MAX_DELAY.saturating_mul(2);

/// How far ahead a layer holds decoded sound, read as it arrives: as long as
/// its publisher keeps it, a bound on memory alone (about 11 MB of the bus's
/// stereo), since the offset carries the studio's path to the broadcast, which
/// no bound on playout covers.
const LAYER_SOUND: Duration = hang::container::MAX_AGE;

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
	/// where each sink's mix is mixed.
	pub bus: Bus,
	/// How far `bus`'s [`Mixer`] has mixed it, on which broadcast, media, and
	/// replay sources place their sound.
	pub mixed: Mixed,
	/// Where broadcast sources are announced: the studio's relay connection.
	pub origin: moq_net::origin::Consumer,
	/// What a relative image, LUT, or overlay asset path is relative to: the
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
		// Under the position's lock, so no source writes in between reading
		// it and the bus moving past it.
		self.position.send_modify(|position| {
			self.driver.advance(frames);
			*position = self.driver.position();
		});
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

/// A mix the studio encodes from the layers' sounds.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sink {
	/// The stream: what the layers on program play.
	Program,
	/// What recordings hold: what the recorded scene's layers play, the
	/// program's sound included where they draw the program, or else the
	/// program's.
	Recording,
	/// What the layers of the scene by this name play, the program's sound
	/// included where they draw the program, while it is published on its
	/// own.
	Scene(String),
}

/// The running sources of a collection, and the mix of each [`Sink`].
pub struct Sources {
	context: Context,
	feeds: BTreeMap<String, Feed>,
	/// Each sink's mix, which leaves out the sources published
	/// independently: the program's and the recording's always, and each
	/// published scene's.
	mixes: BTreeMap<Sink, Mix>,
	/// The mix people in the studio hear of the program: its mix with the
	/// sources published independently it plays in too.
	listened: Mix,
	/// The one source monitored alone, by name, and its mix, which holds it
	/// and nothing else: at most one entry.
	solo: BTreeMap<String, Mix>,
	/// The sources on program, as last set.
	on_program: BTreeSet<String>,
	/// The scenes on air, as last set, including one leaving in a
	/// transition.
	on_air: Vec<String>,
	/// The sources each sink plays, as the collection last synced and the
	/// scenes on air have it.
	heard: BTreeMap<Sink, BTreeSet<String>>,
	/// The picked displays and windows the last sync ran, by name, whose
	/// grants are kept, each with its kind, or `None` before the first.
	picked: Option<BTreeMap<String, Source>>,
}

impl Sources {
	/// No sources yet, nor scenes on air; [`sync`](Self::sync) starts them.
	pub fn new(context: Context) -> Self {
		let mixes = [Sink::Program, Sink::Recording]
			.into_iter()
			.map(|sink| (sink, context.bus.mix()))
			.collect();
		let listened = context.bus.mix();
		Self {
			context,
			feeds: BTreeMap::new(),
			mixes,
			listened,
			solo: BTreeMap::new(),
			on_program: BTreeSet::new(),
			on_air: Vec::new(),
			heard: BTreeMap::new(),
			picked: None,
		}
	}

	/// Note the scenes on air now, including one leaving in a transition,
	/// whose layers' sounds, with the top layer's, the program plays, so a
	/// sound in both plays on through a cut. Nothing else changes.
	pub fn set_on_air(&mut self, collection: &Collection, on_air: &[&str]) {
		if self.on_air.iter().map(String::as_str).eq(on_air.iter().copied()) {
			return;
		}
		self.on_air = on_air.iter().map(|scene| scene.to_string()).collect();
		self.route(collection);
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
	/// sources and stop removed and edited ones. A clone shares the feed of the
	/// source it clones rather than opening one. Returns a driver for each
	/// source started, which does nothing until run. The media source a
	/// stinger plays opens silent and blank, waiting for its first
	/// [play](Feed::play), rather than playing once at the start.
	///
	/// Also applies the collection's gain, mute, pan, and delay to every audio
	/// strip, routes each into the mix of every sink whose layers play it,
	/// and applies the frame rate to every web page, which never restarts a
	/// source. A removed or edited source leaves every mix at once, so its
	/// replacement never plays over it. Panics on a gain, pan, or delay
	/// [`Collection::validate`] refuses.
	pub fn sync(&mut self, collection: &Collection) -> Vec<Driver> {
		self.forget_grants(collection);
		let mixes = self.every_mix();
		self.feeds.retain(|name, feed| {
			let keep = match collection.sources.get(name) {
				// A layer moved onto its clock anew plays on, so a guest's offset
				// changing never opens their broadcast again.
				Some(source) if source.plays_alike(&feed.source) => {
					if let Source::Layer { offset, priority, .. } = source {
						feed.offset
							.send_if_modified(|moved| std::mem::replace(moved, *offset) != *offset);
						feed.priority
							.send_if_modified(|moved| std::mem::replace(moved, *priority) != *priority);
					}
					feed.source = source.clone();
					true
				}
				_ => false,
			};
			if !keep {
				leave(&mixes, feed);
			}
			keep
		});
		// A layer plays on its broadcast source's clock, so it stops with it
		// and starts again on the replacement's.
		let orphaned: Vec<String> = self
			.feeds
			.iter()
			.filter(|(_, feed)| matches!(&feed.source, Source::Layer { clock, .. } if !self.feeds.contains_key(clock)))
			.map(|(name, _)| name.clone())
			.collect();
		for name in orphaned {
			let feed = self.feeds.remove(&name).expect("listed above");
			leave(&mixes, &feed);
		}
		// A published scene's mix is its own; any other's ends.
		let published: BTreeSet<Sink> = (collection.scenes.iter())
			.filter(|scene| scene.published)
			.map(|scene| Sink::Scene(scene.name.clone()))
			.collect();
		self.mixes
			.retain(|sink, _| !matches!(sink, Sink::Scene(_)) || published.contains(sink));
		for sink in published {
			if !self.mixes.contains_key(&sink) {
				self.mixes.insert(sink, self.context.bus.mix());
			}
		}

		let mut drivers = Vec::new();
		// Layers last, once the broadcast sources whose clocks they play on run.
		let (layers, opens): (Vec<_>, Vec<_>) = collection
			.sources
			.iter()
			.filter(|(_, source)| source.opens())
			.partition(|(_, source)| matches!(source, Source::Layer { .. }));
		for (name, source) in opens.into_iter().chain(layers) {
			if !self.feeds.contains_key(name) {
				let held = collection.transition.stinger() == Some(name.as_str());
				let follows = match source {
					Source::Layer { clock, .. } => self.feeds[clock].clock.clone(),
					_ => None,
				};
				let (feed, driver) = open(name, source, &self.context, held, follows);
				self.feeds.insert(name.clone(), feed);
				drivers.push(driver);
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
			}
		}
		self.route(collection);
		drivers
	}

	/// Route every strip into the mix of each sink whose layers play it, as
	/// `collection` and the scenes on air have them.
	fn route(&mut self, collection: &Collection) {
		let on_air = self.on_air.iter().map(Layer::scene);
		let program: Vec<Layer> = on_air.chain([Layer::top()]).collect();
		let owned = |heard: BTreeSet<&str>| heard.into_iter().map(String::from).collect::<BTreeSet<String>>();
		// A stinger's clip is no layer, but plays on the program, silent but
		// while it runs between two scenes.
		let stinger = (collection.transition.stinger())
			.filter(|name| collection.sources.get(*name).is_some_and(Source::has_audio));
		let on_program = |mixdown| {
			let mut heard = collection.heard(program.clone(), mixdown);
			heard.extend(stinger);
			heard
		};
		let heard: BTreeMap<Sink, BTreeSet<String>> = (self.mixes.keys())
			.map(|sink| {
				let heard = match sink {
					Sink::Program => on_program(Mixdown::Stream),
					Sink::Recording => match collection.recorded() {
						None => on_program(Mixdown::Recording),
						// A recorded scene drawing the program records its sound,
						// stinger and all, as its own picture shows it.
						Some(scene) => {
							let layers = || [Layer::scene(scene)];
							let mut heard = collection.heard(layers(), Mixdown::Recording);
							if collection.hears_program(layers(), Mixdown::Recording) {
								heard.extend(on_program(Mixdown::Recording));
							}
							heard
						}
					},
					// A scene drawing the program plays its sound too.
					Sink::Scene(scene) => {
						let layers = || [Layer::scene(scene)];
						let mut heard = collection.heard(layers(), Mixdown::Stream);
						if collection.hears_program(layers(), Mixdown::Stream) {
							heard.extend(on_program(Mixdown::Stream));
						}
						heard
					}
				};
				(sink.clone(), owned(heard))
			})
			.collect();
		for (name, feed) in &self.feeds {
			let Some(strip) = feed.strip() else { continue };
			let plays = |sink: &Sink| heard.get(sink).is_some_and(|heard| heard.contains(name));
			// A source published independently reaches viewers by its own
			// track, never through a mix they get, but people in the studio
			// hear it.
			let published = collection.published.contains_key(name);
			for (sink, mix) in &self.mixes {
				route(mix, strip, !published && plays(sink));
			}
			route(&self.listened, strip, plays(&Sink::Program));
			for (solo, mix) in &self.solo {
				route(mix, strip, solo == name);
			}
			if let Some(sound) = &feed.sound {
				let heard = self.mixes.values().any(|mix| mix.routes(strip));
				sound.send_if_modified(|playing| std::mem::replace(playing, heard) != heard);
			}
		}
		self.heard = heard;
	}

	/// Every mix a strip may be routed into, to take a stopping one out of.
	fn every_mix(&self) -> Vec<Mix> {
		let mixes = self.mixes.values().chain([&self.listened]).chain(self.solo.values());
		mixes.cloned().collect()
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
		if let Some(feed) = self.feeds.remove(name) {
			leave(&self.every_mix(), &feed);
		}
	}

	/// Forget the grant of the display or window called `name` and
	/// [restart](Self::restart) it, so it asks the system picker afresh.
	pub fn pick_again(&mut self, name: &str) -> Result<(), Error> {
		if let Some(grants) = &self.context.grants {
			grants.forget(name)?;
		}
		self.restart(name);
		Ok(())
	}

	/// Stop every source, as removing it would: each [`Driver`] returns and
	/// its own track finishes cleanly with what it published. The mixes stay,
	/// and the next [`sync`](Self::sync) starts the sources again.
	pub fn stop(&mut self) {
		let mixes = self.every_mix();
		for feed in std::mem::take(&mut self.feeds).into_values() {
			leave(&mixes, &feed);
		}
	}

	/// The running source called `name`.
	pub fn get(&self, name: &str) -> Option<&Feed> {
		self.feeds.get(name)
	}

	/// The mix of `sink`, as the collection last synced had it, which the
	/// program, recordings, and published scenes encode: without the sources
	/// published independently, which viewers mix in from their own
	/// broadcasts. `None` for a scene not published.
	pub fn mix(&self, sink: &Sink) -> Option<&Mix> {
		self.mixes.get(sink)
	}

	/// The mix people in the studio hear of the program, such as on
	/// **Listen** or in a guest's return feed: its [`mix`](Self::mix) with
	/// the sources published independently it plays in too, as viewers hear
	/// them. The portrait picture, which carries no composition, encodes it.
	pub fn listened(&self) -> &Mix {
		&self.listened
	}

	/// The sources `sink` plays, whether or not muted, as last routed.
	pub fn heard(&self, sink: &Sink) -> impl Iterator<Item = &str> {
		self.heard.get(sink).into_iter().flatten().map(String::as_str)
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

	/// Whether `sink` plays the source called `name`: it has sound, is not
	/// muted, and a layer `sink` hears plays it.
	pub fn plays(&self, sink: &Sink, name: &str) -> bool {
		let strip = self.feeds.get(name).and_then(Feed::strip);
		let mix = self.mixes.get(sink);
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
fn leave(mixes: &[Mix], feed: &Feed) {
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
	source: Source,
	picture: Mailbox,
	delivered: Delivered,
	strip: Option<Strip>,
	status: kio::Consumer<Status>,
	page: Option<Page>,
	track: Option<kio::Consumer<Status>>,
	played: Playback,
	/// A replay source's next replay.
	plays: Option<watch::Sender<Next>>,
	/// Sent each play or stop a media source is asked for.
	cues: Option<watch::Sender<Cue>>,
	/// A media source's latest play.
	runs: Runs,
	/// Set once a media source's file turns out to hold no sound.
	silent: Arc<AtomicBool>,
	/// A broadcast source's playout clock, or the one a layer plays on.
	clock: Option<sync::Consumer>,
	/// Which start of its source this is, unique across feeds.
	generation: u64,
	/// A layer's offset onto its clock, in microseconds, which wakes its
	/// driver as it changes.
	offset: watch::Sender<i64>,
	/// A layer's priority over its tracks' kinds', which its driver moves its
	/// subscriptions to as it changes.
	priority: watch::Sender<i8>,
	/// Whether any mix plays a layer's sound, which its driver fetches only
	/// while one does.
	sound: Option<watch::Sender<bool>>,
}

/// Where a broadcast source's timestamps land on another timeline, as
/// [`Feed::lands`] finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landing {
	/// The stream it holds for, `None` when the origin names none.
	pub instance: Option<moq_net::Identity>,
	/// Microseconds to add to its timestamps to put them on the timeline.
	pub offset: i64,
}

/// The next feed's [`Feed::generation`].
static GENERATION: AtomicU64 = AtomicU64::new(0);

impl Feed {
	/// Which start of its source this is: a feed restarted, or started again
	/// under the same name, has a new one, so what was drawn from the one
	/// before can be told apart and forgotten.
	pub fn generation(&self) -> u64 {
		self.generation
	}
	/// What a replay of this broadcast source copies: the broadcast it plays,
	/// up to the newest picture it showed, which is what was just seen.
	///
	/// `None` until a broadcast source shows a picture, and for every other
	/// kind of source, whose recent past is on its own track if anywhere.
	pub fn target(&self) -> Option<Target> {
		let played = self.played.lock().unwrap();
		Some(Target {
			broadcast: played.broadcast.clone()?,
			video: played.video.clone(),
			audio: played.audio.clone(),
			end: played.newest?,
		})
	}

	/// Play `take` at `speed`, from [`MIN_SPEED`] to 1 for real time, in place
	/// of whatever this replay source plays now. Its sound plays only in real
	/// time.
	///
	/// Refused by any other kind of source, by a replay source that stopped,
	/// and for a take of sound alone, slowed down, which would play nothing.
	pub fn replay(&self, take: Take, speed: f32) -> Result<(), Error> {
		let Some(plays) = &self.plays else {
			return Err(Error::Unsupported("only a replay source plays replays".into()));
		};
		if !(MIN_SPEED..=1.0).contains(&speed) {
			return Err(Error::Invalid(format!(
				"a replay plays at {MIN_SPEED} to 1 times real time, not {speed}"
			)));
		}
		if take.video.is_none() && speed != 1.0 {
			return Err(Error::Unsupported(
				"a replay of sound alone plays only in real time".into(),
			));
		}
		if plays.is_closed() {
			return Err(self.stopped());
		}
		// Counted before the driver hears of it, so whatever the replay before
		// still reports or shows is not taken for this one's.
		let mut latest = self.runs.lock().unwrap();
		*latest = Latest {
			run: Run {
				play: latest.run.play + 1,
				..Run::default()
			},
			stopped: false,
		};
		// Cleared before the driver hears of it, so the replay cut off leaves
		// nothing up until the new one's first picture.
		self.picture.lock().unwrap().clear();
		let play = Play {
			take,
			speed,
			play: latest.run.play,
		};
		plays.send(Arc::new(Mutex::new(Some(play)))).map_err(|_| self.stopped())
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
	/// [`play`](Self::play), or a replay source's latest
	/// [`replay`](Self::replay). Never begins for any other source.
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
	/// an overlay, or a LUT.
	///
	/// A failed track leaves the source drawing and playing in the studio's
	/// own scenes.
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
			Source::Camera { .. } | Source::Broadcast { .. } | Source::Layer { .. } => Stall::Picture,
			Source::Microphone { .. } | Source::SystemAudio => Stall::Sound,
			_ => return None,
		};
		if self.status() != Status::Live || self.played.lock().unwrap().still {
			return None;
		}
		let delivered = (*self.delivered.lock().unwrap())?;
		let since = now.saturating_duration_since(delivered);
		(since >= STALL).then(|| stall(since))
	}

	/// How far a live broadcast source plays behind what arrives, to ride out
	/// network jitter: its audio's playout target and the bus's write lead,
	/// which video follows, or without audio, video's own short delay. `None`
	/// for any other source.
	pub fn delay(&self) -> Option<Duration> {
		let clock = self.clock.as_ref()?;
		(self.status() == Status::Live).then(|| clock.delay())
	}

	/// When a broadcast source plays what its broadcast stamps, or a layer
	/// what its broadcast source's does, so what else that broadcast carries
	/// can play on the same clock. `None` for any other source.
	pub fn clock(&self) -> Option<&sync::Consumer> {
		self.clock.as_ref()
	}

	/// The stream of the broadcast a broadcast source plays now, or `None`
	/// while none is online, and for any other source.
	pub fn instance(&self) -> Option<moq_net::Identity> {
		let played = self.played.lock().unwrap();
		played.broadcast.as_ref()?.info().identity.clone()
	}

	/// Where a broadcast source's timestamps land on a timeline that reads
	/// `at` at `now`: where what the stream online now shows lands there. A
	/// still has no moment, so without sound to anchor it, it lands at 0.
	/// While a new video track of the same stream has shown nothing yet, its
	/// last picture stays, so where that stream last landed. `None` while it
	/// shows nothing of a stream, such as offline, failed, or before its clock
	/// anchors, and for any other source.
	pub fn lands(&self, at: Duration, now: Instant) -> Option<Landing> {
		if !matches!(self.source, Source::Broadcast { .. }) || self.status() != Status::Live {
			return None;
		}
		let clock = self.clock.as_ref()?;
		let played = self.played.lock().unwrap();
		let instance = played.broadcast.as_ref()?.info().identity.clone();
		// Any stamp maps through the one anchor: the newest picture shown, or
		// without one, the sound playing now.
		// Its sound plays on the clock, so the clock's position is the sound's.
		let sounding = played.audio.as_ref().and(clock.position(now));
		let reference = match (played.newest, sounding) {
			(Some(newest), _) => newest,
			(None, Some(head)) => moq_net::Timestamp::try_from(head).ok()?,
			(None, None) if played.still => return Some(Landing { instance, offset: 0 }),
			(None, None) => return played.landed.map(|offset| Landing { instance, offset }),
		};
		drop(played);
		let due = clock.due(reference)?;
		let micros = |duration: Duration| i64::try_from(duration.as_micros()).ok();
		// When the reference plays, on the timeline.
		let lands = match due.checked_duration_since(now) {
			Some(ahead) => micros(at)?.checked_add(micros(ahead)?)?,
			None => micros(at)?.checked_sub(micros(now.duration_since(due))?)?,
		};
		let offset = lands.checked_sub(micros(Duration::try_from(reference).ok()?)?)?;
		let mut played = self.played.lock().unwrap();
		// Unless another stream replaced it meanwhile.
		if played
			.broadcast
			.as_ref()
			.is_some_and(|broadcast| broadcast.info().identity == instance)
		{
			played.landed = Some(offset);
		}
		Some(Landing { instance, offset })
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

	/// The newest picture not yet drawn, without whether it follows a clear.
	#[cfg(test)]
	pub(crate) fn next_picture(&self) -> Option<Picture> {
		self.take().map(|taken| taken.picture)
	}
}

/// The work behind one [`Feed`]: opening the source and delivering what it
/// produces. Built by [`Sources::sync`].
pub struct Driver {
	name: String,
	source: Source,
	context: Context,
	picture: Mailbox,
	delivered: Delivered,
	strip: Option<Strip>,
	status: kio::Producer<Status>,
	#[cfg_attr(
		not(any(target_os = "linux", target_os = "macos")),
		expect(dead_code, reason = "browser sources run on Linux and macOS")
	)]
	page: Option<Page>,
	/// The source's own track, when it publishes one.
	track: Option<Track>,
	played: Playback,
	plays: Option<watch::Receiver<Next>>,
	cues: Option<watch::Receiver<Cue>>,
	runs: Runs,
	silent: Arc<AtomicBool>,
	clock: Option<sync::Producer>,
	/// The clock of the broadcast source a layer plays on.
	follows: Option<sync::Consumer>,
	/// A layer's offset onto that clock, in microseconds.
	offset: watch::Receiver<i64>,
	/// A layer's priority over its tracks' kinds'.
	priority: watch::Receiver<i8>,
	/// Whether any mix plays a layer's sound.
	sound: Option<watch::Receiver<bool>>,
	/// A picked source's right to keep its grant, taken as it opens, so a
	/// newer one supersedes it whatever order the drivers run in.
	#[cfg(all(feature = "capture", target_os = "linux", feature = "pipewire"))]
	grant: Option<crate::grant::Claim>,
}

/// Where a source's own track goes, its claim on the local catalog's listing
/// under its name, and what the track is doing.
struct Track {
	publish: Publish,
	claim: Claim,
	status: kio::Producer<Status>,
}

impl Driver {
	/// The source's name in the collection.
	pub fn name(&self) -> &str {
		&self.name
	}

	/// Run the source until its [`Feed`] is dropped.
	///
	/// A failure is reported through [`Feed::status`] rather than returned, and
	/// a track's through [`Feed::track`]. On macOS a capture source's future is
	/// `!Send`, so run it on a local task.
	pub async fn run(self) {
		let status = self.status.clone();
		let listing = self.listing();
		let result = tokio::select! {
			_ = status.wanted_changed(true) => return,
			result = self.produce(listing.as_ref()) => result,
			() = self.mirror(listing.as_ref()) => unreachable!("a mirror never ends"),
		};
		let reason = match result {
			Ok(()) => "the source ended".into(),
			Err(err) => err.to_string(),
		};
		self.stop(reason);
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
	fn listing(&self) -> Option<Listing<'_>> {
		let track = self.track.as_ref()?;
		Listing::new(&track.claim, &track.publish)
			.inspect_err(|err| self.fail_track(Status::Failed(err.to_string())))
			.ok()
	}

	/// Keep the local catalog listing what `listing` publishes. A catalog that
	/// closes fails the track, and the source keeps running.
	async fn mirror(&self, listing: Option<&Listing<'_>>) {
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

	async fn produce(&self, listing: Option<&Listing<'_>>) -> Result<(), Error> {
		match &self.source {
			Source::Color { color } => {
				self.show(Picture::Rgba {
					size: moq_video::Size::new(1, 1),
					pixels: color.0.to_vec(),
				});
				let _still = listing.and_then(|listing| self.publish(Still::color(listing, *color)));
				std::future::pending().await
			}
			Source::Image { path } => {
				let (picture, bytes) = image(&self.context.dir.join(path))?;
				self.show(picture);
				let _still = listing.and_then(|listing| self.publish(Still::new(listing, bytes)));
				std::future::pending().await
			}
			Source::Lut { path } => {
				let path = self.context.dir.join(path);
				let failed = |err: String| Error::Lut(format!("{}: {err}", path.display()));
				let text = std::fs::read_to_string(&path).map_err(|err| failed(err.to_string()))?;
				let cube = Cube::parse(&text).map_err(failed)?;
				self.show(Picture::Lut(cube));
				std::future::pending().await
			}
			Source::Overlay { html, .. } => {
				let content = crate::overlay::check(html, &self.context.dir)?;
				self.show(Picture::Overlay(content));
				std::future::pending().await
			}
			Source::Media { path, looping, .. } => {
				let cues = self.cues.clone().expect("a media source has cues");
				self.media(&self.context.dir.join(path), *looping, cues, listing).await
			}
			Source::Broadcast { path } => self.broadcast(path).await,
			Source::Layer { path, instance, .. } => self.layer(path, instance.as_ref()).await,
			Source::Browser { url, width, height } => self.browser(url, *width, *height).await,
			Source::Replay => {
				let plays = self.plays.clone().expect("a replay source has plays");
				self.replays(plays, listing).await
			}
			Source::Clone { .. } | Source::Role { .. } | Source::Scene { .. } | Source::Program => {
				unreachable!("a clone, role, or scene opens no feed")
			}
			device => self.device(device, listing).await,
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
	async fn device(&self, source: &Source, listing: Option<&Listing<'_>>) -> Result<(), Error> {
		use moq_audio::capture::Source as Audio;
		use moq_video::capture::{DisplaySelection, Source as Video};

		let video = match source {
			Source::Camera { id } => Video::Camera(id.clone()),
			Source::Display { id } => Video::Display(id.clone().map(DisplaySelection::new).unwrap_or_default()),
			Source::Window { id } => Video::Window(id.clone()),
			Source::PickedDisplay | Source::PickedWindow => return self.picked(source, listing).await,
			Source::Microphone { id } => return self.listen(Audio::Microphone(id.clone()), listing).await,
			Source::SystemAudio => return self.listen(Audio::System, listing).await,
			Source::Color { .. }
			| Source::Image { .. }
			| Source::Media { .. }
			| Source::Broadcast { .. }
			| Source::Layer { .. }
			| Source::Browser { .. }
			| Source::Overlay { .. }
			| Source::Clone { .. }
			| Source::Role { .. }
			| Source::Lut { .. }
			| Source::Replay
			| Source::Scene { .. }
			| Source::Program => unreachable!("not a device source"),
		};

		let mut config = moq_video::capture::Config::default();
		config.source = video;
		self.capture(config, listing).await
	}

	/// Capture a display or window the system picker grants, starting from
	/// the grant [`Context::grants`] kept for this source, and keeping each
	/// grant the portal replaces it with, or forgetting it once spent.
	#[cfg(all(feature = "capture", target_os = "linux", feature = "pipewire"))]
	async fn picked(&self, source: &Source, listing: Option<&Listing<'_>>) -> Result<(), Error> {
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
	async fn picked(&self, _: &Source, _: Option<&Listing<'_>>) -> Result<(), Error> {
		Err(Error::Unsupported(
			"the system's screen-sharing picker needs Linux and the `pipewire` feature".into(),
		))
	}

	/// Capture what `config` names until it ends. A picture is also encoded
	/// onto the source's own track as it is shown, when `listing` is set.
	#[cfg(feature = "capture")]
	async fn capture(
		&self,
		mut config: moq_video::capture::Config,
		listing: Option<&Listing<'_>>,
	) -> Result<(), Error> {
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
								self.fail_encoding(&mut track, err);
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
					self.fail_encoding(&mut track, err);
				}
				self.show(Picture::Frame(frame));
			}
			Ok(())
		}
		.await;
		if let (Some(video), Err(err)) = (track, &result) {
			video.abort(err);
		}
		result
	}

	/// Fail the source's own track with `err`, ending it, while the source
	/// keeps drawing.
	fn fail_encoding(&self, track: &mut Option<crate::publish::Video<'_>>, err: Error) {
		tracing::warn!(source = %self.name, %err, "cannot encode the source");
		self.fail_track(Status::Failed(err.to_string()));
		if let Some(video) = track.take() {
			video.abort(&err);
		}
	}

	/// Capture a microphone or system audio into the bus, and with `listing`,
	/// onto the source's own track as well, from the one device open.
	#[cfg(feature = "capture")]
	async fn listen(&self, source: moq_audio::capture::Source, listing: Option<&Listing<'_>>) -> Result<(), Error> {
		let strip = self.strip.clone().expect("audio sources have a strip");
		let capture = capture(source).await?;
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
		if let (Some(audio), Err(err)) = (track, &result) {
			audio.abort(err);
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
		track: &mut Option<crate::publish::Audio<'_>>,
	) -> Result<(), Error> {
		loop {
			let buffer = capture.read().await?;
			*self.delivered.lock().unwrap() = Some(kio::clock::now());
			if let Some(audio) = track
				&& let Err(err) = audio.write(&buffer.data, buffer.captured, buffer.gap)
			{
				tracing::warn!(source = %self.name, %err, "cannot encode the source");
				self.fail_track(Status::Failed(err.to_string()));
				track.take().expect("encoding").abort(&err);
			}
		}
	}

	#[cfg(not(feature = "capture"))]
	async fn device(&self, _: &Source, _: Option<&Listing<'_>>) -> Result<(), Error> {
		Err(Error::Unsupported(
			"this build cannot capture devices (enable the `capture` feature)".into(),
		))
	}

	/// Render the page at `url` until its helper stops, or fail at once if the
	/// studio offers no helper.
	#[cfg(any(target_os = "linux", target_os = "macos"))]
	async fn browser(&self, url: &str, width: u32, height: u32) -> Result<(), Error> {
		let Some(helper) = &self.context.browser else {
			return Err(Error::Unsupported(
				"this build cannot render web pages (enable the `cef` feature)".into(),
			));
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
		let mut input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
		input.format = moq_audio::Format::F32;
		let strip = self.strip.clone().expect("browser sources have a strip");
		let sound = self.context.bus.live(input, strip)?;
		crate::browser::run(helper, open, page, &self.picture, Some(sound), &self.status).await
	}

	#[cfg(not(any(target_os = "linux", target_os = "macos")))]
	async fn browser(&self, _: &str, _: u32, _: u32) -> Result<(), Error> {
		Err(Error::Unsupported(
			"browser sources run on Linux and macOS only for now".into(),
		))
	}

	/// Follow the broadcast at `path` for as long as the feed lives, playing
	/// each instance of it that comes online.
	async fn broadcast(&self, path: &str) -> Result<(), Error> {
		let mut clock = self.clock.clone().expect("a broadcast source has a clock");
		self.follow(path, |broadcast| {
			*self.played.lock().unwrap() = Played {
				broadcast: Some(broadcast.clone()),
				..Played::default()
			};
			// Each instance's timestamps are its own.
			clock = clock.clone().reset(VIDEO_DELAY);
			Box::pin(self.play(broadcast, path, clock.clone()))
		})
		.await
	}

	/// Play the broadcast at `path` on the clock of the broadcast source this
	/// layer plays on, from each instance of it, showing nothing of one
	/// other than the stream `instance` names, whose timeline its offset is
	/// not for. An instance a relay minted can neither match nor contradict
	/// it, so it plays.
	async fn layer(&self, path: &str, instance: Option<&moq_net::Identity>) -> Result<(), Error> {
		let Some(schedule) = &self.follows else {
			return Err(Error::Invalid(format!(
				"layer `{}` plays on no broadcast source",
				self.name
			)));
		};
		self.follow(path, |broadcast| {
			let serving = broadcast.info().identity.as_ref();
			let other = instance
				.zip(serving)
				.is_some_and(|(named, serving)| !serving.is_minted() && named != serving);
			if other {
				return Box::pin(std::future::pending());
			}
			Box::pin(self.play_layer(broadcast, path, schedule))
		})
		.await
	}

	/// Play each instance of the broadcast at `path` with `start` as it comes
	/// online, until the next replaces it or it goes offline. What one showed
	/// clears as it ends, so nothing holds a frozen picture of a stream
	/// that is gone, which a viewer joining later could not see.
	async fn follow<'a>(
		&'a self,
		path: &str,
		mut start: impl FnMut(moq_net::broadcast::Consumer) -> Playing<'a>,
	) -> Result<(), Error> {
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
						playing = Some(start(broadcast));
					}
					Ok(None) => {
						if playing.take().is_some() {
							self.picture.lock().unwrap().clear();
						}
						*self.played.lock().unwrap() = Played::default();
						set(&self.status, Status::Offline);
					}
					Err(err) => return Err(err.into()),
				},
				result = async { playing.as_mut().expect("guarded").await }, if playing.is_some() => {
					playing = None;
					*self.played.lock().unwrap() = Played::default();
					self.picture.lock().unwrap().clear();
					set(&self.status, match result {
						Ok(()) => Status::Offline,
						Err(err) => Status::Failed(err.to_string()),
					});
				}
			}
		}
	}

	/// Decode one instance of a broadcast a composition lists: the first
	/// video and audio renditions its catalog offers, or a still when it has
	/// no video, switching as the catalog changes them, until the catalog
	/// ends. Both play on `schedule`, the program's clock, without moving it.
	async fn play_layer(
		&self,
		broadcast: moq_net::broadcast::Consumer,
		path: &str,
		schedule: &sync::Consumer,
	) -> Result<(), Error> {
		let format = moq_mux::catalog::CatalogFormat::detect(path).unwrap_or_default();
		let mut catalogs = moq_mux::catalog::Consumer::<()>::new(&broadcast, format).await?;
		let mut sound = self.sound.clone().expect("a layer has a sound flag");
		let mut video: Option<String> = None;
		let mut audio: Option<String> = None;
		let mut audios = None;
		let mut video_playing: Playing<'_> = Box::pin(std::future::pending());
		let mut audio_playing: Playing<'_> = Box::pin(std::future::pending());
		loop {
			tokio::select! {
				catalog = catalogs.next() => {
					let Some(catalog) = catalog?.map(|timed| timed.value) else {
						return Ok(());
					};
					let next_video = pick(catalog.video.enabled())?;
					let still = still(&catalog.binary);
					let track = match &next_video {
						Some((id, config)) => Some(Reference::track(config, id).to_string()),
						None => still.clone(),
					};
					if track != video {
						video = track;
						self.played.lock().unwrap().still = next_video.is_none() && still.is_some();
						video_playing = match (next_video, still) {
							(Some((id, config)), _) => Box::pin(self.follow_video(&broadcast, id, config, schedule)),
							(None, Some(still)) => Box::pin(self.follow_still(&broadcast, still)),
							(None, None) => {
								self.picture.lock().unwrap().clear();
								Box::pin(std::future::pending())
							}
						};
					}
					audios = Some(catalog.audio);
				}
				Ok(()) = sound.changed() => {}
				result = &mut video_playing => {
					result?;
					video_playing = Box::pin(std::future::pending());
				}
				result = &mut audio_playing => {
					result?;
					audio_playing = Box::pin(std::future::pending());
				}
			}
			// Sound no mix plays, it never fetches.
			let next_audio = match (*sound.borrow_and_update(), &audios) {
				(true, Some(audios)) => pick(audios.enabled())?,
				_ => None,
			};
			let track = next_audio
				.as_ref()
				.map(|(id, config)| Reference::track(config, id).to_string());
			if track != audio {
				audio = track;
				audio_playing = match next_audio {
					Some((id, config)) => Box::pin(self.follow_audio(&broadcast, id, config, schedule)),
					None => Box::pin(std::future::pending()),
				};
			}
		}
	}

	/// Show the newest picture of the track `name`, a PNG or JPEG file per
	/// group, as [`Still`] publishes one, whenever it arrives: a still has no
	/// moment. Fetched at hang's video priority plus a layer's own, moved in
	/// place as it changes.
	async fn follow_still(&self, broadcast: &moq_net::broadcast::Consumer, name: String) -> Result<(), Error> {
		let mut priorities = self.priority.clone();
		// The default, latest-only ranges, so an older snapshot never replaces a newer one.
		let ranked = |mut subscription: moq_net::track::Subscription, priority: i8| {
			for range in &mut subscription.ranges {
				range.priority = hang::catalog::PRIORITY.video.saturating_add(priority);
			}
			subscription
		};
		let first = ranked(moq_net::track::Subscription::default(), *priorities.borrow_and_update());
		let mut track = broadcast.track(&name)?.subscribe(first).await?;
		let control = track.control();
		// Moved apart from reading, so a picture still downloading moves too.
		let rerank = async {
			while priorities.changed().await.is_ok() {
				let priority = *priorities.borrow_and_update();
				// Closed only once the track ended, which the read reports.
				let _ = control.update(ranked(control.subscription(), priority));
			}
			std::future::pending().await
		};
		let read = async {
			while let Some(mut group) = track.recv_group().await? {
				if let Some(frame) = group.read_frame().await? {
					self.show(decode(&frame.payload).map_err(|err| Error::Image(format!("{name}: {err}")))?);
				}
			}
			Ok(())
		};
		tokio::select! {
			read = read => read,
			never = rerank => never,
		}
	}

	/// Show each picture once `schedule`, another track's clock, says it is
	/// due, the newest due one when several are, as
	/// [`play_video`](Self::play_video) does.
	async fn follow_video(
		&self,
		broadcast: &moq_net::broadcast::Consumer,
		name: String,
		config: hang::catalog::VideoConfig,
		schedule: &sync::Consumer,
	) -> Result<(), Error> {
		let mut options = moq_video::decode::Options::new();
		options.start = moq_video::decode::Start::Latest;
		options.decoder.output = self.context.output;
		options.delay = moq_video::decode::Delay {
			min: Some(VIDEO_DELAY),
			max: Some(LAYER_DELAY),
		};
		let mut priorities = self.priority.clone();
		let video = |priority: i8| hang::catalog::PRIORITY.video.saturating_add(priority);
		options.priority = video(*priorities.borrow_and_update());
		let mut consumer = moq_video::decode::Consumer::new(broadcast, &config, name, options).await?;
		let mut offsets = self.offset.clone();
		let mut queue = VecDeque::<moq_video::Frame>::new();
		let mut ended = false;
		loop {
			let now = kio::clock::now();
			let offset = *offsets.borrow_and_update();
			// A picture moved off the clock's timeline never plays.
			while queue
				.front()
				.is_some_and(|frame| shift(frame.timestamp, offset).is_none())
			{
				queue.pop_front();
			}
			let on = |frame: &moq_video::Frame| shift(frame.timestamp, offset);
			if let Some(index) = schedule.present(queue.iter().map_while(on), now) {
				let frame = queue.drain(..=index).next_back().expect("an index into the queue");
				self.show(Picture::Frame(frame));
			}
			if ended && queue.is_empty() {
				return Ok(());
			}
			let wake = queue
				.front()
				.and_then(on)
				.and_then(|at| schedule.due(at))
				.filter(|due| *due > now);
			tokio::select! {
				read = consumer.read(), if !ended && queue.len() < QUEUED => match read? {
					Some(moq_video::decode::Read::Frame(frame)) => queue.push_back(frame),
					Some(_) => {}
					None => ended = true,
				},
				() = kio::clock::sleep_until(wake.unwrap_or(now)), if wake.is_some() => {}
				// A new offset moves every moment, so the wake is found again.
				Ok(()) = offsets.changed() => {}
				Ok(()) = priorities.changed() => consumer.set_priority(video(*priorities.borrow_and_update())),
			}
		}
	}

	/// Play a track's sound into the bus when `schedule`, another track's
	/// clock, says each frame sounds, dropping a frame that sounded through
	/// more than [`STRETCH`] ago, or that arrives before the clock has a
	/// moment for it.
	async fn follow_audio(
		&self,
		broadcast: &moq_net::broadcast::Consumer,
		name: String,
		config: hang::catalog::AudioConfig,
		schedule: &sync::Consumer,
	) -> Result<(), Error> {
		let Some(strip) = self.strip.clone() else {
			return Ok(());
		};
		let bus = self.context.bus.config();
		let mut options = moq_audio::decode::Options::new();
		options.start = moq_audio::decode::Start::Latest;
		options.delay = moq_audio::decode::Delay {
			min: None,
			max: Some(LAYER_DELAY),
		};
		options.output.format = moq_audio::Format::F32;
		options.output.sample_rate = Some(bus.sample_rate);
		options.output.layout = Some(bus.layout);
		let mut priorities = self.priority.clone();
		let audio = |priority: i8| hang::catalog::PRIORITY.audio.saturating_add(priority);
		options.priority = audio(*priorities.borrow_and_update());
		let mut consumer = moq_audio::decode::Consumer::new(broadcast, &config, name, options).await?;
		let mut writer = self.writer(strip, STRETCH)?;
		let mut offsets = self.offset.clone();

		// Each frame waits here until its lead before it sounds.
		let mut queue = VecDeque::<moq_audio::Frame>::new();
		let mut ended = false;
		loop {
			let now = kio::clock::now();
			let offset = *offsets.borrow_and_update();
			let mut write = None;
			while let Some(frame) = queue.front() {
				// A sound moved off the clock's timeline never plays.
				let Some(at) = shift(frame.timestamp, offset) else {
					queue.pop_front();
					continue;
				};
				match writer.follow(schedule.due(at), length(frame, bus), now) {
					Follow::Write(sounds) => {
						let frame = queue.pop_front().expect("peeked");
						writer.write(sounds, &frame.data).await?;
					}
					Follow::Wait(at) => {
						write = Some(at.min(now.saturating_add(RECHECK)));
						break;
					}
					Follow::Drop => {
						queue.pop_front();
					}
				}
			}
			if ended && queue.is_empty() {
				return Ok(());
			}
			tokio::select! {
				read = consumer.read(), if !ended => match read? {
					Some(moq_audio::decode::Read::Frame(frame)) => {
						// One due further ahead than sound is held would hold
						// whatever a peer stamps.
						let now = kio::clock::now();
						let due = shift(frame.timestamp, *offsets.borrow()).and_then(|at| schedule.due(at));
						let placed = !gone(due, length(&frame, bus), now, STRETCH)
							&& due.is_some_and(|sounds| sounds <= now.saturating_add(LAYER_SOUND));
						if placed {
							queue.push_back(frame);
						}
					}
					// A hole or an encoder restart shows in the stamps that follow.
					Some(_) => {}
					None => ended = true,
				},
				() = kio::clock::sleep_until(write.unwrap_or(now)), if write.is_some() => {}
				Ok(()) = offsets.changed() => {}
				Ok(()) = priorities.changed() => consumer.set_priority(audio(*priorities.borrow_and_update())),
			}
		}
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
		let clock = Clock {
			schedule: clock,
			moved: watch::Sender::new(()),
		};

		// A track name always means the same content, so only a new track
		// restarts a decoder. That is the track an entry resolves to, not its
		// catalog ID: a publisher may keep the ID and point it at a replacement
		// track, as the JS publisher does on a codec change. A metadata-only
		// update, such as a jitter estimate, leaves playback alone. Video also
		// restarts when audio comes or goes, which changes how long it waits.
		let mut video: Option<(String, bool)> = None;
		let mut audio: Option<String> = None;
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
					// A broadcast without video, such as another studio's
					// published image, shows a still, as a layer of it does.
					let still = still(&catalog.binary);
					let track = match &next_video {
						Some((id, config)) => Some((Reference::track(config, id).to_string(), next_audio.is_some())),
						None => still.clone().map(|still| (still, false)),
					};
					if track != video {
						video = track;
						let mut played = self.played.lock().unwrap();
						played.video = next_video.clone();
						// The newest picture was the old track's, a moment the
						// new one may not hold.
						played.newest = None;
						played.still = next_video.is_none() && still.is_some();
						drop(played);
						// Video plays as far behind as audio's target can grow,
						// so its subscription holds that long; alone, only its
						// own delay.
						let max = if next_audio.is_some() { MAX_DELAY } else { VIDEO_DELAY };
						video_playing = match (next_video, still) {
							(Some((id, config)), _) => Box::pin(self.play_video(&broadcast, id, config, &clock, max)),
							(None, Some(still)) => Box::pin(self.follow_still(&broadcast, still)),
							(None, None) => {
								self.picture.lock().unwrap().clear();
								Box::pin(std::future::pending())
							}
						};
					}
					let track = next_audio.as_ref().map(|(id, config)| Reference::track(config, id).to_string());
					if track != audio {
						audio = track;
						self.played.lock().unwrap().audio = next_audio.clone();
						audio_playing = match next_audio {
							Some((id, config)) => Box::pin(self.play_audio(&broadcast, id, config, &clock)),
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
		clock: &Clock,
		max: Duration,
	) -> Result<(), Error> {
		let mut options = moq_video::decode::Options::new();
		options.start = moq_video::decode::Start::Latest;
		options.decoder.output = self.context.output;
		options.delay = moq_video::decode::Delay {
			min: Some(VIDEO_DELAY),
			max: Some(max),
		};
		let mut consumer = moq_video::decode::Consumer::new(broadcast, &config, name, options).await?;
		// A replacement track's stamps need not continue the old one's: its
		// hold starts afresh.
		let hold = Hold::new(&clock.schedule, moq_mux::container::Kind::Video, &clock.moved);
		let mut moved = clock.moved.subscribe();
		let schedule = clock.schedule.consume();
		let mut queue = VecDeque::<moq_video::Frame>::new();
		let mut ended = false;
		loop {
			let now = kio::clock::now();
			if let Some(index) = schedule.present(queue.iter().map(|frame| frame.timestamp), now) {
				let frame = queue.drain(..=index).next_back().expect("an index into the queue");
				self.played.lock().unwrap().newest = Some(frame.timestamp);
				self.show(Picture::Frame(frame));
			}
			if ended && queue.is_empty() {
				return Ok(());
			}
			let due = queue
				.front()
				.and_then(|frame| schedule.due(frame.timestamp))
				.filter(|due| *due > now);
			tokio::select! {
				read = consumer.read(), if !ended && queue.len() < QUEUED => match read? {
					Some(moq_video::decode::Read::Frame(frame)) => {
						hold.received(frame.timestamp, kio::clock::now());
						queue.push_back(frame);
					}
					Some(moq_video::decode::Read::Gap { .. } | moq_video::decode::Read::End { .. }) => hold.reset(),
					Some(_) => {}
					None => ended = true,
				},
				() = kio::clock::sleep_until(due.unwrap_or(now)), if due.is_some() => {}
				// The sender lives in `clock`, past this track.
				_ = moved.changed() => {}
			}
		}
	}

	/// Play the broadcast's sound into the bus on its timestamps, each frame
	/// when `clock` says it is due, holding the jitter estimate moq-audio's
	/// decoder makes on it.
	async fn play_audio(
		&self,
		broadcast: &moq_net::broadcast::Consumer,
		name: String,
		config: hang::catalog::AudioConfig,
		clock: &Clock,
	) -> Result<(), Error> {
		let Some(strip) = self.strip.clone() else {
			return Ok(());
		};
		let bus = self.context.bus.config();
		let mut options = moq_audio::decode::Options::new();
		options.start = moq_audio::decode::Start::Latest;
		options.delay = moq_audio::decode::Delay {
			min: None,
			max: Some(MAX_DELAY),
		};
		options.output.format = moq_audio::Format::F32;
		options.output.sample_rate = Some(bus.sample_rate);
		options.output.layout = Some(bus.layout);
		let mut consumer = moq_audio::decode::Consumer::new(broadcast, &config, name, options).await?;

		let mut writer = self.writer(strip, STRETCH)?;
		let hold = Hold::new(&clock.schedule, moq_mux::container::Kind::Audio, &clock.moved);
		let schedule = &clock.schedule;

		// Frames wait here for their moment while every arrival is read at
		// once: the jitter estimate times each one as `read` hands it over. A
		// frame is due no later than the delay after it arrives, and one that
		// sounded through more than the stretch ago by the time another
		// arrives is dropped, so however long a write waits on the bus, this
		// holds only what is still to sound within the longest delay.
		//
		// Each frame sounds when the clock says, or at the moment frozen for it
		// when the timeline broke after it, which the clock no longer holds.
		let queue = RefCell::new(VecDeque::<(moq_audio::Frame, Option<Instant>)>::new());
		let due =
			|(frame, frozen): &(moq_audio::Frame, Option<Instant>)| frozen.or_else(|| schedule.due(frame.timestamp));
		let queued = Notify::new();
		let received = Cell::new(false);
		let receive = async {
			// The stamps after lost media or an encoder restart need not
			// continue the ones before. The hold resets only once the next frame
			// arrives, so the clock keeps the moments of the tail still queued
			// for as long as nothing replaces it.
			let mut broke = false;
			while let Some(next) = consumer.read().await? {
				let moq_audio::decode::Read::Frame(frame) = next else {
					broke = true;
					continue;
				};
				let now = kio::clock::now();
				let mut queue = queue.borrow_mut();
				if std::mem::take(&mut broke) {
					for queued in queue.iter_mut() {
						queued.1 = due(queued);
					}
					hold.reset();
				}
				hold.received(frame.timestamp, now);
				hold.set_target(consumer.delay());
				while queue
					.front()
					.is_some_and(|front| gone(due(front), length(&front.0, bus), now, STRETCH))
				{
					queue.pop_front();
				}
				queue.push_back((frame, None));
				queued.notify_one();
			}
			received.set(true);
			queued.notify_one();
			Ok::<_, Error>(())
		};
		// Writes each frame its lead ahead of when the clock says it sounds now,
		// which a move of the schedule changes.
		let write = async {
			let mut moved = clock.moved.subscribe();
			loop {
				let now = kio::clock::now();
				let next = queue
					.borrow()
					.front()
					.map(|front| writer.follow(due(front), length(&front.0, bus), now));
				match next {
					Some(Follow::Write(sounds)) => {
						let (frame, _) = queue.borrow_mut().pop_front().expect("peeked");
						writer.write(sounds, &frame.data).await?;
					}
					Some(Follow::Drop) => {
						queue.borrow_mut().pop_front();
					}
					Some(Follow::Wait(at)) => tokio::select! {
						() = kio::clock::sleep_until(at) => {}
						() = queued.notified() => {}
						// The sender lives in `clock`, past this track.
						_ = moved.changed() => {}
					},
					None if received.get() => return Ok::<_, Error>(()),
					None => queued.notified().await,
				}
			}
		};
		tokio::try_join!(receive, write)?;
		Ok(())
	}

	/// Play each replay [`Feed::replay`] hands over, showing nothing between
	/// them. A new one cuts off the one playing.
	async fn replays(&self, mut plays: watch::Receiver<Next>, listing: Option<&Listing<'_>>) -> Result<(), Error> {
		self.picture.lock().unwrap().clear();
		set(&self.status, Status::Live);

		let mut playing: Option<Playing<'_>> = None;
		loop {
			tokio::select! {
				changed = plays.changed() => {
					// The feed is gone, which stops this driver anyway.
					if changed.is_err() {
						return std::future::pending().await;
					}
					let play = plays.borrow_and_update().lock().unwrap().take();
					playing =play.map(|play| Box::pin(self.replay(play, listing)) as Playing<'_>);
				}
				result = async { playing.as_mut().expect("guarded").await }, if playing.is_some() => {
					playing = None;
					self.picture.lock().unwrap().clear();
					set(&self.status, match result {
						Ok(()) => Status::Live,
						Err(err) => Status::Failed(err.to_string()),
					});
				}
			}
		}
	}

	/// Play one take at its speed, each picture and sound at its moment: one
	/// `t` into the span plays `t / speed` after the replay begins, once the
	/// first of each is decoded and the bus can sound it. Ends once the whole
	/// span has played.
	///
	/// Each sound is handed to the bus [`WRITE_LEAD`] ahead of its moment.
	///
	/// With `listing`, the pictures are also encoded onto the source's own
	/// track as they show, while it is used.
	async fn replay(&self, play: Play, listing: Option<&Listing<'_>>) -> Result<(), Error> {
		set(&self.status, Status::Live);
		let take = &play.take;
		let broadcast = take.consume();
		let mut video = match &take.video {
			Some((name, config)) => {
				let consumer = moq_video::decode::Consumer::new(&broadcast, config, name, self.pictures()).await?;
				Some((consumer, config))
			}
			None => None,
		};
		// Slowed down, sound would need stretching, so it plays only in real time.
		let mut audio = match (&take.audio, &self.strip) {
			(Some((name, config)), Some(strip)) if play.speed == 1.0 => {
				let consumer =
					moq_audio::decode::Consumer::new(&broadcast, config, name.clone(), self.sounds()).await?;
				Some((consumer, self.writer(strip.clone(), Duration::ZERO)?))
			}
			_ => None,
		};

		// The first of each from the start on is decoded before the clock
		// starts, so neither is late. The group in progress at the start
		// decodes from its keyframe, but plays only from the start on. A gap
		// or end before the first picture leaves nothing to clear or mark.
		let mut picture = None;
		if let Some((consumer, _)) = &mut video {
			while let Some(read) = consumer.read().await? {
				if let moq_video::decode::Read::Frame(frame) = &read
					&& frame.timestamp >= take.start
				{
					picture = Some(read);
					break;
				}
			}
		}
		// A sound across the start plays from where the replay begins.
		let mut samples = None;
		if let Some((consumer, _)) = &mut audio {
			let bus = self.context.bus.config();
			let stride = bus.layout.channels() as usize * size_of::<f32>();
			while let Some(frame) = next_samples(consumer).await? {
				let length = (frame.data.len() / stride) as f64 / f64::from(bus.sample_rate);
				if elapsed(frame.timestamp)? + Duration::from_secs_f64(length) > elapsed(take.start)? {
					samples = Some(frame);
					break;
				}
			}
		}
		// The pictures' track opens before the clock starts too, so the
		// encoder's probe holds back neither the first picture nor the sound
		// beside it.
		let mut own = Own::new(listing, kio::clock::now());
		if let (Some(moq_video::decode::Read::Frame(frame)), Some((_, config))) = (&picture, &video) {
			self.open(&mut own, frame, config).await;
		}
		let begin = kio::clock::now().saturating_add(WRITE_LEAD);
		self.ran(play.play, |run| {
			run.begun.get_or_insert(begin);
		});
		let start = elapsed(take.start)?;
		let at = |timestamp: moq_net::Timestamp| -> Result<Instant, Error> {
			let timestamp = elapsed(timestamp)?;
			Ok(match timestamp.checked_sub(start) {
				Some(into) => begin.saturating_add(into.div_f32(play.speed)),
				None => begin.saturating_sub((start - timestamp).div_f32(play.speed)),
			})
		};

		let pictures = async {
			let Some((consumer, config)) = &mut video else {
				return Ok(());
			};
			while let Some(read) = picture.take() {
				match read {
					moq_video::decode::Read::Frame(frame) if frame.timestamp < take.start => {}
					// One at the end would show for no time at all.
					moq_video::decode::Read::Frame(frame) if frame.timestamp >= take.end => break,
					moq_video::decode::Read::Frame(mut frame) => {
						kio::clock::sleep_until(at(frame.timestamp)?).await;
						self.encode(&mut own, &mut frame, config, kio::clock::now()).await?;
						self.show_play(play.play, Picture::Frame(frame));
					}
					// A stretch the broadcast was offline, paused, or lost
					// replays as the gap it was, on its own track too. Past
					// the end, the replay is over anyway.
					moq_video::decode::Read::Gap { timestamp, .. }
					| moq_video::decode::Read::End { end: timestamp, .. } => {
						let timestamp = if timestamp < take.start {
							take.start
						} else if timestamp > take.end {
							take.end
						} else {
							timestamp
						};
						kio::clock::sleep_until(at(timestamp)?).await;
						self.picture.lock().unwrap().clear();
						if let Some(video) = &mut own.track
							&& let Err(err) = video.discontinuity()
						{
							self.fail_encoding(&mut own.track, err);
						}
					}
					_ => {}
				}
				picture = consumer.read().await?;
			}
			Ok::<_, Error>(())
		};
		let sounds = async {
			let Some((consumer, writer)) = &mut audio else {
				return Ok(());
			};
			let bus = self.context.bus.config();
			let stride = bus.layout.channels() as usize * size_of::<f32>();
			while let Some(frame) = samples.take()
				&& frame.timestamp < take.end
			{
				let due = at(frame.timestamp)?;
				ahead(due).await;
				let before = begin.saturating_duration_since(due).as_nanos() * u128::from(bus.sample_rate);
				let cut = (before / 1_000_000_000) as usize * stride;
				writer
					.write(due.max(begin), frame.data.get(cut..).unwrap_or_default())
					.await?;
				samples = next_samples(consumer).await?;
			}
			// The bus drops what a closed channel has not played, so it stays
			// open until the replay ends, by when the last sound has played.
			std::future::pending().await
		};

		// The span ends where it does even when its tracks have not ended yet.
		let played = async {
			tokio::try_join!(pictures, sounds)?;
			std::future::pending().await
		};
		let end = at(take.end)?;
		// Played first, so a picture due at the very end shows before it does.
		tokio::select! {
			biased;
			result = played => return result,
			() = kio::clock::sleep_until(end) => {}
		}
		self.ran(play.play, |run| {
			run.ended.get_or_insert(end);
		});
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
	async fn media(
		&self,
		path: &Path,
		looping: bool,
		mut cues: watch::Receiver<Cue>,
		listing: Option<&Listing<'_>>,
	) -> Result<(), Error> {
		let clip = Clip::open(path)?;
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
		let mut own = Own::new(listing, kio::clock::now());
		let shows = Shows::default();
		// Show each picture handed over whose moment has come.
		let show_due = || {
			let now = kio::clock::now();
			while shows.queue.borrow().front().is_some_and(|(due, ..)| *due <= now) {
				let (_, play, frame) = shows.queue.borrow_mut().pop_front().expect("peeked");
				self.show_play(play, Picture::Frame(frame));
			}
		};
		// The last channel on a strip to close drops what it has not played
		// yet, so a loop keeps its channel, sounding on, while a new cue drops
		// it, cutting off what the play before still had queued, pictures
		// included; the next play takes a new one. Its pictures start a group
		// there too, a cut to the clip's start.
		let cut = |sound: &mut Option<Sound<'_>>, own: &mut Own<'_, '_>| {
			if let Some(sound) = sound {
				sound.writer = None;
				sound.ended = None;
			}
			shows.queue.borrow_mut().clear();
			if let Some(video) = &mut own.track
				&& let Err(err) = video.cut()
			{
				self.fail_encoding(&mut own.track, err);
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
					true
				} else {
					if let (Some(sound), Some(strip)) = (&mut sound, &self.strip)
						&& sound.writer.is_none()
					{
						sound.writer = Some(self.writer(strip.clone(), Duration::ZERO)?);
					}
					let play = async {
						let end = self
							.play_clip(&clip, sound.as_mut(), &mut own, &shows, next, cue.play)
							.await?;
						// A loop's next play hands its first over now, its
						// lead ahead, as this one did.
						if !looping {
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
						if looping {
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
				let due = shows.queue.borrow().front().map(|(due, ..)| *due);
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

	/// Note how a media or replay source's `play` runs, unless the feed has
	/// asked for another since or stopped it.
	fn ran(&self, play: u64, note: impl FnOnce(&mut Run)) {
		let mut latest = self.runs.lock().unwrap();
		if latest.run.play == play && latest.run.ended.is_none() {
			note(&mut latest.run);
		}
	}

	/// Show a picture of a media or replay source's `play`, unless the feed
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
	async fn ended(&self, cues: &mut watch::Receiver<Cue>, own: &mut Own<'_, '_>) {
		// The feed is gone, which stops this driver anyway.
		if self.serve(own, cues.changed()).await.is_err() {
			std::future::pending::<()>().await;
		}
	}

	/// Wait for `until`, meanwhile releasing the source's open encoder once
	/// nothing wants it, such as when the program reclaims its session, rather
	/// than at the next picture, which may be far off or never come.
	async fn serve<T>(&self, own: &mut Own<'_, '_>, until: impl Future<Output = T>) -> T {
		let mut until = std::pin::pin!(until);
		loop {
			let settled = async {
				match &own.track {
					Some(video) if video.is_open() => video.settle().await,
					_ => std::future::pending().await,
				}
			};
			tokio::select! {
				done = &mut until => return done,
				() = settled => {
					if let Some(video) = &mut own.track
						&& let Err(err) = video.release()
					{
						self.fail_encoding(&mut own.track, err);
					}
				}
			}
		}
	}

	/// Play `clip` once, each picture and sound at its moment, the first at
	/// `begin`, or as soon as the bus can sound it, as part of the feed's
	/// `play`.
	///
	/// Each sound is handed to the bus [`WRITE_LEAD`] ahead of its moment, and
	/// each picture to `shows` then too, to show at the same moment.
	///
	/// Returns where it ends, once all is handed over and the lead before the
	/// end has come, so a loop's next play hands its own first over
	/// in time. A sound lasts for its samples, and the last picture as long as
	/// the one before it. A clip that decodes to nothing fails.
	async fn play_clip(
		&self,
		clip: &Clip,
		mut sound: Option<&mut Sound<'_>>,
		own: &mut Own<'_, '_>,
		shows: &Shows,
		begin: Option<Instant>,
		play: u64,
	) -> Result<Instant, Error> {
		set(&self.status, Status::Live);
		let broadcast = clip.consume();
		let mut video = match &clip.video {
			Some((name, config)) => {
				let consumer =
					moq_video::decode::Consumer::new(&broadcast, config, name.clone(), self.pictures()).await?;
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

		// The first of each is decoded before the clock starts, so the earlier
		// of them is due at once.
		let mut picture = match &mut video {
			Some((consumer, _)) => next_picture(consumer).await?,
			None => None,
		};
		let mut samples = match &mut audio {
			Some(consumer) => next_samples(consumer).await?,
			None => None,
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
		let begin = begin.unwrap_or_else(|| {
			let soonest = kio::clock::now().saturating_add(WRITE_LEAD);
			own.stamped.map_or(soonest, |stamped| {
				soonest.max(stamped.saturating_add(Duration::from_millis(1)))
			})
		});
		self.ran(play, |run| {
			run.begun.get_or_insert(begin);
		});
		let at = |timestamp: moq_net::Timestamp| -> Result<Instant, Error> {
			Ok(begin.saturating_add(elapsed(timestamp)?.saturating_sub(start)))
		};
		let end = std::cell::Cell::new(begin);
		let last = |until: Instant| end.set(end.get().max(until));

		// Once every sound is handed over, which the pictures wait for after
		// their last, still giving the encoder back if the program asks.
		let sounded = Notify::new();
		let pictures = async {
			let Some((consumer, config)) = &mut video else {
				return Ok(());
			};
			let mut previous = None;
			while let Some(mut frame) = picture.take() {
				let due = at(frame.timestamp)?;
				self.serve(own, ahead(due)).await;
				last(due.saturating_add(previous.map_or(Duration::ZERO, |previous| due - previous)));
				previous = Some(due);
				self.encode(own, &mut frame, config, due).await?;
				shows.queue.borrow_mut().push_back((due, play, frame));
				shows.handed.notify_one();
				picture = self.serve(own, next_picture(consumer)).await?;
			}
			self.serve(own, sounded.notified()).await;
			Ok::<_, Error>(())
		};
		let handing = async {
			let (Some(consumer), Some(sound)) = (&mut audio, &mut sound) else {
				return Ok(());
			};
			let bus = self.context.bus.config();
			let bytes = std::mem::size_of::<f32>() * bus.layout.channels() as usize;
			// The track's timeline runs on by its samples only from a sound
			// that starts right where the last one ended, as a loop's does
			// when its sound is its longest track: any other start, such as
			// after a loop's silence while its pictures play on, is a gap.
			let mut first = true;
			while let Some(frame) = samples.take() {
				let due = at(frame.timestamp)?;
				ahead(due).await;
				let length = (frame.data.len() / bytes) as u64 * 1_000_000_000 / u64::from(bus.sample_rate);
				last(due.saturating_add(Duration::from_nanos(length)));
				let gap = std::mem::take(&mut first) && sound.ended != Some(due);
				sound.ended = Some(due.saturating_add(Duration::from_nanos(length)));
				sound
					.writer
					.as_mut()
					.expect("a channel while playing")
					.write(due, &frame.data)
					.await?;
				if let Some(track) = &mut sound.track {
					let samples: Vec<f32> = bytemuck::pod_collect_to_vec(&frame.data);
					if let Err(err) = track.write(&samples, due, gap) {
						tracing::warn!(source = %self.name, %err, "cannot encode the source");
						self.fail_track(Status::Failed(err.to_string()));
						sound.track.take().expect("encoding").abort(&err);
					}
				}
				samples = next_samples(consumer).await?;
			}
			Ok::<_, Error>(())
		};
		let sounds = async {
			let handed = handing.await;
			sounded.notify_one();
			handed
		};
		tokio::try_join!(pictures, sounds)?;
		let end = end.get();
		self.serve(own, ahead(end)).await;
		Ok(end)
	}

	/// Open the source's own track for pictures like `frame`, which says their
	/// size, of the rendition `config` describes, unless it was tried already.
	async fn open(&self, own: &mut Own<'_, '_>, frame: &moq_video::Frame, config: &VideoConfig) {
		if let Some(listing) = own.listing.filter(|_| !own.opened) {
			let video = crate::publish::Video::new(listing, frame.size(), framerate(config), frame.surface.color());
			// Pictures are stamped with when they show on `own`'s timeline,
			// which may be ahead of when they encode.
			let video = video
				.await
				.and_then(|mut video| video.anchor(own.origin).map(|()| video));
			own.track = self.publish(video);
			// Only once it has, so a play cut off while it opens leaves the
			// next picture to open it.
			own.opened = true;
		}
	}

	/// Encode a played picture onto the source's own track, opened at the
	/// first picture if not before. Stamped with when it `shows`, on the
	/// timeline `own` keeps.
	async fn encode(
		&self,
		own: &mut Own<'_, '_>,
		frame: &mut moq_video::Frame,
		config: &VideoConfig,
		shows: Instant,
	) -> Result<(), Error> {
		self.open(own, frame, config).await;
		if let Some(video) = &mut own.track {
			own.stamped = Some(shows);
			let stamp = shows.saturating_duration_since(own.origin);
			frame.timestamp =
				moq_net::Timestamp::from_micros(stamp.as_micros() as u64).map_err(moq_video::Error::from)?;
			if let Err(err) = video.encode(frame) {
				self.fail_encoding(&mut own.track, err);
			}
		}
		Ok(())
	}

	/// How a replay or media source decodes pictures: from the first group,
	/// for the compositor's device.
	fn pictures(&self) -> moq_video::decode::Options {
		let mut options = moq_video::decode::Options::new();
		options.decoder.output = self.context.output;
		options.delay = REPLAY;
		options
	}

	/// How a replay or media source decodes sound: from the first group, as
	/// the bus mixes it.
	fn sounds(&self) -> moq_audio::decode::Options {
		let bus = self.context.bus.config();
		let mut options = moq_audio::decode::Options::new();
		options.delay = REPLAY;
		options.output.format = moq_audio::Format::F32;
		options.output.sample_rate = Some(bus.sample_rate);
		options.output.layout = Some(bus.layout);
		options
	}

	/// A writer into the bus for decoded sound, as [`sounds`](Self::sounds)
	/// and broadcasts decode it, through `strip`, whose sound may trail its
	/// moments by `stretch`.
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
			stretch,
		))
	}
}

/// A media source's sound: the bus channel it plays into, taken anew on a
/// restart, and its own track.
struct Sound<'a> {
	writer: Option<Writer>,
	track: Option<crate::publish::Audio<'a>>,
	/// When the last sound written ends, or `None` after a break, such as a
	/// restart, so the next sound's track starts its timeline afresh.
	ended: Option<Instant>,
}

/// A media source's pictures, handed over [`WRITE_LEAD`] ahead of their moments
/// with their plays, and woken whenever one is.
#[derive(Default)]
struct Shows {
	queue: RefCell<VecDeque<(Instant, u64, moq_video::Frame)>>,
	handed: Notify,
}

/// A played source's own track, opened at its first picture, and the timeline
/// its pictures are stamped on: from `origin`, when they show.
struct Own<'a, 'b> {
	listing: Option<&'a Listing<'b>>,
	track: Option<crate::publish::Video<'b>>,
	/// Whether the track was opened, or failed to, so it is tried once.
	opened: bool,
	origin: Instant,
	/// When the last picture encoded onto the track shows.
	stamped: Option<Instant>,
}

impl<'a, 'b> Own<'a, 'b> {
	fn new(listing: Option<&'a Listing<'b>>, origin: Instant) -> Self {
		Self {
			listing,
			track: None,
			opened: false,
			origin,
			stamped: None,
		}
	}
}

/// Wait to hand over what is due at `due`: [`WRITE_LEAD`] ahead, so a sound
/// written then is mixed whole when due. One due at once is handed over without a
/// timer, which the timer wheel would round up to its next millisecond, a
/// moment too late.
async fn ahead(due: Instant) {
	let at = due.saturating_sub(WRITE_LEAD);
	if at > kio::clock::now() {
		kio::clock::sleep_until(at).await;
	}
}

/// The next picture `consumer` decodes, passing over gaps, or `None` at the
/// end of its track.
async fn next_picture(consumer: &mut moq_video::decode::Consumer) -> Result<Option<moq_video::Frame>, Error> {
	while let Some(read) = consumer.read().await? {
		if let moq_video::decode::Read::Frame(frame) = read {
			return Ok(Some(frame));
		}
	}
	Ok(None)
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

/// How a replay or media source reads its broadcast: from the first group,
/// where its tracks declare they start, skipping nothing as late, since all of
/// it is history.
/// Neither bound stated, so a range from the oldest group stays history,
/// delivered in full, rather than joining live.
const REPLAY: moq_mux::container::Delay = moq_mux::container::Delay { min: None, max: None };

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

/// Start the feed for `source`, and the driver that fills it, `held` from
/// playing a media file until the first [`Feed::play`]. A layer `follows`
/// the clock of the broadcast source it plays on.
fn open(name: &str, source: &Source, context: &Context, held: bool, follows: Option<sync::Consumer>) -> (Feed, Driver) {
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

	let played = Playback::default();
	let clock = matches!(source, Source::Broadcast { .. }).then(|| sync::Producer::new(VIDEO_DELAY));
	let (plays, replays) = match source {
		Source::Replay => {
			let (plays, replays) = watch::channel(Next::default());
			(Some(plays), Some(replays))
		}
		_ => (None, None),
	};
	let (cues, cued) = match source {
		Source::Media { .. } => {
			let (cues, cued) = watch::channel(Cue { play: 0, stopped: held });
			(Some(cues), Some(cued))
		}
		_ => (None, None),
	};
	let silent = Arc::<AtomicBool>::default();
	let (offset, offsets) = watch::channel(match source {
		Source::Layer { offset, .. } => *offset,
		_ => 0,
	});
	let (priority, priorities) = watch::channel(match source {
		Source::Layer { priority, .. } => *priority,
		_ => 0,
	});
	// Silent until a sync routes it into a mix.
	let sound = matches!(source, Source::Layer { .. }).then(|| watch::channel(false));
	let runs = Runs::new(Mutex::new(Latest {
		run: Run::default(),
		stopped: held,
	}));

	let feed = Feed {
		source: source.clone(),
		picture: picture.clone(),
		delivered: delivered.clone(),
		strip: strip.clone(),
		status: status.consume(),
		page: page.clone(),
		track: track.as_ref().map(|track| track.status.consume()),
		played: played.clone(),
		plays,
		cues,
		runs: runs.clone(),
		silent: silent.clone(),
		clock: match &follows {
			Some(schedule) => Some(schedule.clone()),
			None => clock.as_ref().map(sync::Producer::consume),
		},
		generation: GENERATION.fetch_add(1, Ordering::Relaxed),
		offset,
		priority,
		sound: sound.as_ref().map(|(sender, _)| sender.clone()),
	};
	let driver = Driver {
		name: name.to_string(),
		source: source.clone(),
		context: context.clone(),
		picture,
		delivered,
		strip,
		status,
		page,
		track,
		played,
		plays: replays,
		cues: cued,
		runs,
		silent,
		clock,
		follows,
		offset: offsets,
		priority: priorities,
		sound: sound.map(|(_, receiver)| receiver),
		#[cfg(all(feature = "capture", target_os = "linux", feature = "pipewire"))]
		grant: match source {
			Source::PickedDisplay | Source::PickedWindow => context.grants.as_ref().map(|grants| grants.claim(name)),
			_ => None,
		},
	};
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
	/// loads itself, before the scene's filters, or the sound of a microphone,
	/// system audio, or media file as captured or decoded, before its gain and
	/// mute.
	///
	/// A broadcast, or a layer of one, is already published by its own
	/// publisher, and a clone shows its source's track, its filters carried by
	/// the composition rather than encoded again. Web pages and overlays are seen
	/// only in the program, since H.264 would encode their transparency over
	/// black, a LUT is looked up, never shown, and a scene is drawn from other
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
			| Source::Media { .. }
			| Source::Replay => true,
			Source::Broadcast { .. }
			| Source::Layer { .. }
			| Source::Browser { .. }
			| Source::Overlay { .. }
			| Source::Clone { .. }
			| Source::Role { .. }
			| Source::Lut { .. }
			| Source::Scene { .. }
			| Source::Program => false,
		}
	}

	/// Whether the source can be published independently, reaching viewers
	/// as a broadcast of its own: one with a track of its own, which the
	/// studio publishes, or a broadcast, already its publisher's.
	pub fn independent(&self) -> bool {
		self.publishes() || matches!(self, Source::Broadcast { .. })
	}

	/// Whether what plays `self` plays `other` as is: the same source, or a
	/// layer only moved on its clock, which its feed and picture follow.
	pub fn plays_alike(&self, other: &Source) -> bool {
		match (self, other) {
			(
				Source::Layer {
					clock, path, instance, ..
				},
				Source::Layer {
					clock: other_clock,
					path: other_path,
					instance: other_instance,
					..
				},
			) => clock == other_clock && path == other_path && instance == other_instance,
			_ => self == other,
		}
	}
}

/// The image track a broadcast without video shows as a still, such as a
/// published image or color.
fn still(binary: &hang::catalog::Binary) -> Option<String> {
	binary
		.tracks
		.iter()
		.find(|(_, config)| {
			config.broadcast.is_none() && config.mime.as_deref().is_some_and(|mime| mime.starts_with("image/"))
		})
		.map(|(id, config)| Reference::track(config, id).to_string())
}

/// `timestamp` moved `offset` microseconds, or `None` off a timestamp's range.
fn shift(timestamp: moq_net::Timestamp, offset: i64) -> Option<moq_net::Timestamp> {
	// Unmoved, it keeps its own timescale.
	if offset == 0 {
		return Some(timestamp);
	}
	let at = Duration::try_from(timestamp).ok()?;
	let by = Duration::from_micros(offset.unsigned_abs());
	let moved = match offset > 0 {
		true => at.checked_add(by)?,
		false => at.checked_sub(by)?,
	};
	moq_net::Timestamp::try_from(moved).ok()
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
async fn capture(source: moq_audio::capture::Source) -> Result<moq_audio::capture::Producer, moq_audio::Error> {
	let mut config = moq_audio::capture::Config::default();
	config.source = source;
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

/// Read a still image, decoded to straight-alpha RGBA, and the file it came from.
fn image(path: &Path) -> Result<(Picture, bytes::Bytes), Error> {
	let bytes = std::fs::read(path).map_err(|err| Error::Image(format!("{}: {err}", path.display())))?;
	let picture = decode(&bytes).map_err(|err| Error::Image(format!("{}: {err}", path.display())))?;
	Ok((picture, bytes.into()))
}

/// How long a frame of interleaved `f32` at `bus`'s rate and layout sounds.
fn length(frame: &moq_audio::Frame, bus: &moq_audio::bus::Config) -> Duration {
	let stride = bus.layout.channels() as usize * size_of::<f32>();
	Duration::from_secs_f64((frame.data.len() / stride) as f64 / f64::from(bus.sample_rate))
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
		for _ in 0..1000 {
			if sources.iter().all(|(_, feed)| feed.status() != Status::Starting) {
				return;
			}
			tokio::task::yield_now().await;
		}
		panic!("sources never started");
	}

	/// Three seconds of 30 fps H.264 with a keyframe each second, but for the
	/// second `skip` the broadcast paused through, its track open for as long
	/// as the returned producer lives, as a live one is.
	pub(crate) async fn video(
		skip: Option<u64>,
	) -> (
		moq_net::broadcast::Producer,
		(String, VideoConfig),
		moq_video::encode::Publisher,
	) {
		let mut broadcast = moq_net::broadcast::Info::new().produce();
		let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
		let mut config = moq_video::encode::Config::new(64, 64, moq_video::FrameRate::new(30, 1).unwrap());
		config.backend = moq_video::encode::Backend::Software;
		let rendition = config.probe().await.unwrap();
		let reserved = catalog.reserve().with_interval(config.effective_join());
		let track = broadcast.unique_track(".avc3", reserved.track_info(hang::catalog::PRIORITY.video));
		let mut producer = moq_video::encode::Publisher::new(track, reserved, rendition).unwrap();
		let mut encoder = moq_video::encode::Encoder::new(&config).unwrap();
		let gray = vec![0x80; 64 * 64 * 4];
		for index in 0..90u64 {
			if skip == Some(index / 30) {
				if index % 30 == 0 {
					producer.discontinuity().unwrap();
				}
				continue;
			}
			if index % 30 == 0 {
				encoder.cut().unwrap();
			}
			let surface = moq_video::Surface::rgba(&gray, moq_video::Size::new(64, 64)).unwrap();
			let frame = moq_video::Frame::new(
				moq_net::Timestamp::from_micros(index * 1_000_000 / 30).unwrap(),
				surface,
			);
			encoder.encode(&frame).unwrap();
			while let Some(encoded) = encoder.receive().unwrap() {
				producer.publish(&encoded).unwrap();
			}
		}
		let video = catalog.snapshot().video.renditions.into_iter().next().unwrap();
		(broadcast, video, producer)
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
			// Through the timer driver, so the replay's due timers fire, but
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

	/// A broadcast at `path` of a one-pixel `rgba` PNG still, as a layer
	/// reads it, published while this lives.
	pub(crate) struct Still {
		_publication: moq_net::origin::Route,
		_catalog: moq_mux::catalog::Producer,
		/// The image's track, which a reader subscribes to.
		pub(crate) track: moq_net::track::Producer,
	}

	impl Still {
		pub(crate) fn new(origin: &moq_net::origin::Producer, path: &str, rgba: [u8; 4]) -> Self {
			let publication = origin.route(path, moq_net::origin::RouteOptions::hidden()).unwrap();
			let mut broadcast = publication.broadcast().clone();
			let mut catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
			let mut track = broadcast.create_track("still.png", None).unwrap();
			let pixel = image::RgbaImage::from_raw(1, 1, rgba.to_vec()).unwrap();
			let mut png = std::io::Cursor::new(Vec::new());
			pixel.write_to(&mut png, image::ImageFormat::Png).unwrap();
			track
				.write_frame(moq_net::frame::Frame::new(
					moq_net::Timestamp::unscaled(0),
					bytes::Bytes::from(png.into_inner()),
				))
				.unwrap();
			let mut still = hang::catalog::BinaryConfig::new(hang::catalog::Mode::Snapshot);
			still.mime = Some("image/png".into());
			let at = catalog.next_timestamp();
			catalog
				.mutate(
					|root| {
						root.binary.tracks.insert("still.png".into(), still);
					},
					at,
				)
				.unwrap();
			publication.announce().unwrap();
			Self {
				_publication: publication,
				_catalog: catalog,
				track,
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::test::{Still, context, listen, local, start, until, until_time, video};
	use super::*;
	use crate::collection::{Audio, Item, Rect, Rgba, Scene};

	/// A color, and a guest heard from the top layer, on program whichever
	/// scene is.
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
		collection.top.push(Item::new("guest", Rect::default()));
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
			assert_eq!(drivers.len(), 2);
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
				let (feed, driver) = open("source", &source, &context, false, None);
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

	/// Each mix plays the sources with sound its layers play: the program
	/// the scenes on air's, both through a transition, and the top layer's;
	/// the recording the recorded scene's, the program's where it draws the
	/// program, or else the program's, by their toggle; a published scene its
	/// own; and the program, and a recording holding it, a stinger's clip.
	/// Routing agrees with [`Collection::heard`].
	#[tokio::test]
	async fn each_mix_plays_its_layers() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = collection();
			collection.top.clear();
			collection.sources.insert(
				"host".into(),
				Source::Broadcast {
					path: "room/host".into(),
				},
			);
			collection.scenes = vec![
				Scene {
					items: vec![Item::new("guest", Rect::default())],
					..Scene::new("A")
				},
				Scene {
					items: vec![Item::new("host", Rect::default())],
					published: true,
					..Scene::new("B")
				},
			];
			collection.validate().unwrap();
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let (program, recording, b) = (Sink::Program, Sink::Recording, Sink::Scene("B".into()));
			let plays = |sources: &Sources, sink: &Sink| -> Vec<String> {
				["guest", "host"]
					.into_iter()
					.filter(|name| sources.plays(sink, name))
					.map(String::from)
					.collect()
			};
			assert!(plays(&sources, &program).is_empty(), "nothing on air");
			assert_eq!(plays(&sources, &b), ["host"]);
			assert!(sources.mix(&Sink::Scene("A".into())).is_none(), "not published");

			sources.set_on_air(&collection, &["A"]);
			assert_eq!(plays(&sources, &program), ["guest"]);
			assert_eq!(plays(&sources, &recording), ["guest"], "the program's");
			sources.set_on_air(&collection, &["B", "A"]);
			assert_eq!(plays(&sources, &program), ["guest", "host"], "through the transition");
			sources.set_on_air(&collection, &["B"]);
			assert_eq!(plays(&sources, &program), ["host"]);
			let heard = collection.heard([Layer::scene("B"), Layer::top()], Mixdown::Stream);
			assert!(sources.heard(&program).eq(heard), "as the collection has it");

			// A published scene drawing the program plays the program's sound.
			collection.sources.insert("program".into(), Source::Program);
			collection.scenes.push(Scene {
				items: vec![Item::new("program", Rect::fill(&collection.canvas))],
				published: true,
				..Scene::new("C")
			});
			let _drivers = sources.sync(&collection);
			assert_eq!(plays(&sources, &Sink::Scene("C".into())), ["host"]);
			collection.scenes.pop();
			assert!(sources.sync(&collection).is_empty());

			collection.scenes[1].items[0].recording = false;
			assert!(sources.sync(&collection).is_empty());
			assert_eq!(plays(&sources, &program), ["host"]);
			assert!(plays(&sources, &recording).is_empty(), "kept out of it");
			collection.scenes[0].recorded = true;
			assert!(sources.sync(&collection).is_empty());
			assert_eq!(plays(&sources, &recording), ["guest"], "the recorded scene's");
			// A recorded scene drawing the program records the program's sound.
			collection.sources.insert("program".into(), Source::Program);
			collection.scenes[1].items[0].recording = true;
			collection.scenes[0]
				.items
				.push(Item::new("program", Rect::fill(&collection.canvas)));
			let _drivers = sources.sync(&collection);
			assert_eq!(plays(&sources, &recording), ["guest", "host"], "the program it draws");
			collection.scenes[0].items.pop();
			collection.scenes[1].items[0].recording = false;
			collection.sources.remove("program");
			assert!(sources.sync(&collection).is_empty());
			assert_eq!(plays(&sources, &recording), ["guest"]);

			// A hidden layer is silent; the top layer plays on program.
			collection.scenes[1].items[0].visible = false;
			collection.top.push(Item::new("guest", Rect::default()));
			assert!(sources.sync(&collection).is_empty());
			assert_eq!(plays(&sources, &program), ["guest"]);
			assert!(plays(&sources, &b).is_empty());

			// A restart, such as a page's reload, leaves every mix at once, and
			// the source comes back in under its new strip.
			let before = sources.get("guest").unwrap().strip().unwrap().clone();
			sources.restart("guest");
			for sink in [&program, &recording] {
				assert!(
					!sources.mix(sink).unwrap().routes(&before),
					"{sink:?} keeps the old strip"
				);
			}
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			assert_eq!(plays(&sources, &program), ["guest"]);

			let muted = Audio {
				muted: true,
				..Audio::default()
			};
			collection.audio.insert("guest".into(), muted);
			assert!(sources.sync(&collection).is_empty());
			assert!(plays(&sources, &program).is_empty(), "muted");

			collection.sources.insert(
				"sting".into(),
				Source::Media {
					path: "sting.mkv".into(),
					looping: false,
					restart: false,
				},
			);
			collection.transition = crate::Transition::Stinger {
				source: "sting".into(),
				cut: Duration::from_millis(300),
			};
			let _drivers = sources.sync(&collection);
			let stung = |sources: &Sources, sink: &Sink| sources.heard(sink).any(|name| name == "sting");
			assert!(stung(&sources, &program));
			assert!(!stung(&sources, &b));
			assert!(!stung(&sources, &recording), "a recorded scene never shows the stinger");
			collection.scenes[0].recorded = false;
			assert!(sources.sync(&collection).is_empty());
			assert!(stung(&sources, &recording), "a recording of the program does");
		})
		.await;
	}

	/// A source monitored alone is in its mix through a restart, and
	/// letting go of it leaves every other mix as it was.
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

			let program = sources.mix(&Sink::Program).unwrap().clone();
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

	/// A source published independently leaves the mix the studio encodes,
	/// but people in the studio still hear it in the mix they listen to, and
	/// leave that too once it stops.
	#[tokio::test]
	async fn a_published_source_is_heard_but_not_encoded() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut collection = collection();
			let program = &Sink::Program;
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let strip = sources.get("guest").unwrap().strip().unwrap().clone();
			assert!(sources.mix(program).unwrap().routes(&strip));
			assert!(sources.listened().routes(&strip), "the program's mix too");

			collection.published.insert("guest".into(), Default::default());
			assert!(sources.sync(&collection).is_empty());
			assert!(!sources.mix(program).unwrap().routes(&strip), "encoded");
			let listened = sources.listened().clone();
			assert!(listened.routes(&strip), "not heard in the studio");

			sources.restart("guest");
			assert!(!listened.routes(&strip), "kept the old strip");

			collection.published.clear();
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let strip = sources.get("guest").unwrap().strip().unwrap().clone();
			assert!(sources.mix(program).unwrap().routes(&strip));
		})
		.await;
	}

	/// Editing a source restarts it, removing one stops it, and an untouched one
	/// keeps running. Gain, pan, delay, and routing changes reach the strip without
	/// restarting anything, and a source plays in each mix whose layers
	/// play it until it is removed.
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
			let program = sources.mix(&Sink::Program).unwrap().clone();
			assert!(program.routes(&guest));

			collection.scenes.push(Scene::new("Stream"));
			collection.scenes[1].published = true;
			collection.audio.insert(
				"guest".into(),
				Audio {
					gain: 0.25,
					muted: true,
					pan: -0.5,
					delay: Duration::from_millis(120),
				},
			);
			assert!(sources.sync(&collection).is_empty());
			assert_eq!(guest.gain(), 0.25);
			assert!(guest.muted());
			assert_eq!(guest.pan(), -0.5);
			assert_eq!(guest.delay(), Duration::from_millis(120));
			let published = Sink::Scene("Stream".into());
			let stream = sources.mix(&published).unwrap().clone();
			assert!(program.routes(&guest));
			assert!(!stream.routes(&guest), "no layer of the new scene plays it");

			collection.scenes[1].items.push(Item::new("guest", Rect::default()));
			assert!(sources.sync(&collection).is_empty());
			assert!(stream.routes(&guest), "a layer plays it");

			collection.scenes.retain(|scene| scene.name != "Stream");
			assert!(sources.sync(&collection).is_empty());
			assert!(sources.mix(&published).is_none());

			collection.sources.insert(
				"red".into(),
				Source::Color {
					color: Rgba([0, 0, 255, 255]),
				},
			);
			let drivers = sources.sync(&collection);
			assert_eq!(drivers.iter().map(Driver::name).collect::<Vec<_>>(), ["red"]);
			start(&sources, drivers).await;
			let Some(Picture::Rgba { pixels, .. }) = sources.get("red").unwrap().next_picture() else {
				panic!("the edited color shows");
			};
			assert_eq!(pixels, [0, 0, 255, 255]);

			collection.sources.remove("red");
			assert!(sources.sync(&collection).is_empty());
			assert!(sources.get("red").is_none());

			collection.sources.remove("guest");
			collection.top.clear();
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
				let at = catalog.next_timestamp();
				catalog
					.mutate(
						|catalog| {
							catalog.audio.renditions.insert("audio".into(), config);
						},
						at,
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
			let at = catalog.next_timestamp();
			catalog
				.mutate(
					|catalog| {
						catalog.audio.renditions.insert("audio".into(), config);
					},
					at,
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
		video: moq_video::encode::Publisher,
		encoder: moq_video::encode::Encoder,
		audio: Option<moq_audio::encode::Producer>,
	}

	/// A video track listed in `catalog`, writing its timestamps verbatim.
	async fn rendition<E: moq_mux::catalog::hang::CatalogExt>(
		broadcast: &moq_net::broadcast::Producer,
		catalog: &moq_mux::catalog::Producer<E>,
	) -> (moq_video::encode::Publisher, moq_video::encode::Encoder) {
		let mut config = moq_video::encode::Config::new(64, 64, moq_video::FrameRate::new(30, 1).unwrap());
		config.backend = moq_video::encode::Backend::Software;
		let rendition = config.probe().await.unwrap();
		let reserved = catalog.reserve().with_interval(config.effective_join());
		let track = broadcast.unique_track(".avc3", reserved.track_info(hang::catalog::PRIORITY.video));
		let video = moq_video::encode::Publisher::new(track, reserved, rendition).unwrap();
		(video, moq_video::encode::Encoder::new(&config).unwrap())
	}

	/// A broadcast with a video track, and an audio one with `audio`.
	async fn live(origin: &moq_net::origin::Producer, audio: bool) -> Live {
		live_at(origin, "room/guest", audio).await
	}

	/// A live broadcast at `path`, as [`live`] publishes one.
	async fn live_at(origin: &moq_net::origin::Producer, path: &str, audio: bool) -> Live {
		let publication = origin.route(path, moq_net::origin::RouteOptions::hidden()).unwrap();
		let mut broadcast = publication.broadcast().clone();
		let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
		let (video, encoder) = rendition(&broadcast, &catalog).await;
		let audio = audio.then(|| {
			let input = moq_audio::encode::Input::default();
			let mut options = moq_audio::encode::Options::default();
			options.config = moq_audio::encode::Config::from_input(moq_audio::encode::Codec::Pcm, &input);
			moq_audio::encode::Producer::new(&mut broadcast, catalog.clone(), input, &options).unwrap()
		});
		publication.announce().unwrap();
		Live {
			_publication: publication,
			broadcast,
			catalog,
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

	/// A layer, a broadcast of its own, shows each picture when its broadcast
	/// source's clock says the picture its offset puts it beside does, as the
	/// program's picture stamped alike shows, not its own delay after it
	/// arrives; a new offset moves the next picture without opening the
	/// broadcast again.
	#[tokio::test(start_paused = true)]
	async fn a_layer_plays_on_its_broadcasts_clock() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let mut live = live(&origin, false).await;
			// The camera's own broadcast, on a timeline 250 ms behind the
			// program's.
			let publication = origin
				.route("room/cam", moq_net::origin::RouteOptions::hidden())
				.unwrap();
			let mut broadcast = publication.broadcast().clone();
			let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
			let (mut cam, mut cam_encoder) = rendition(&broadcast, &catalog).await;
			publication.announce().unwrap();

			let mut collection = collection();
			let layer = |offset| Source::Layer {
				clock: "guest".into(),
				path: "room/cam".into(),
				instance: None,
				offset,
				priority: 0,
			};
			collection.sources.insert("cam".into(), layer(250_000));
			collection.validate().unwrap();
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let clock = sources.get("guest").unwrap().clock.clone().unwrap();

			until_time(kio::clock::now()).await;
			let arrived = kio::clock::now();
			picture(&mut live.video, &mut live.encoder, 1_000);
			let stamp = moq_net::Timestamp::from_millis(1_000).unwrap();
			let due = until(|| clock.due(stamp)).await;
			assert_eq!(due, arrived.saturating_add(VIDEO_DELAY));

			// Half the delay later, so on a clock of its own it would show late.
			until_time(arrived.saturating_add(VIDEO_DELAY / 2)).await;
			picture(&mut cam, &mut cam_encoder, 750);
			let layer_feed = sources.get("cam").unwrap();
			until_time(due.saturating_sub(Duration::from_millis(1))).await;
			assert!(layer_feed.next_picture().is_none(), "shown before its moment");
			until_time(due).await;
			assert_eq!(shown(layer_feed).await, Duration::from_millis(750));
			assert_eq!(layer_feed.delay(), Some(VIDEO_DELAY), "the program's");

			// Moved 100 ms later onto the clock, it plays on.
			collection.sources.insert("cam".into(), layer(350_000));
			assert!(sources.sync(&collection).is_empty(), "opened again");
			let layer_feed = sources.get("cam").unwrap();
			// The program's next picture arrives on time: an early one would pull
			// its clock toward live once it is read, racing the due found below.
			until_time(arrived.saturating_add(Duration::from_millis(200))).await;
			picture(&mut live.video, &mut live.encoder, 1_200);
			picture(&mut cam, &mut cam_encoder, 850);
			let later = moq_net::Timestamp::from_millis(1_200).unwrap();
			let due = until(|| clock.due(later)).await;
			until_time(due.saturating_sub(Duration::from_millis(1))).await;
			assert!(layer_feed.next_picture().is_none(), "shown on its old offset");
			until_time(due).await;
			assert_eq!(shown(layer_feed).await, Duration::from_millis(850));
		})
		.await;
	}

	/// A layer fetches its video at hang's video priority plus its own, as the
	/// composition ranks it, and a new priority moves that subscription in
	/// place without opening the broadcast again.
	#[tokio::test(start_paused = true)]
	async fn a_layer_fetches_at_its_priority() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let mut live = live(&origin, false).await;
			let publication = origin
				.route("room/cam", moq_net::origin::RouteOptions::hidden())
				.unwrap();
			let mut broadcast = publication.broadcast().clone();
			let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
			// As `rendition` publishes one, keeping the track to read who fetches it.
			let mut config = moq_video::encode::Config::new(64, 64, moq_video::FrameRate::new(30, 1).unwrap());
			config.backend = moq_video::encode::Backend::Software;
			let reserved = catalog.reserve().with_interval(config.effective_join());
			let track = broadcast.unique_track(".avc3", reserved.track_info(hang::catalog::PRIORITY.video));
			let published = track.clone();
			let mut cam = moq_video::encode::Publisher::new(track, reserved, config.probe().await.unwrap()).unwrap();
			let mut cam_encoder = moq_video::encode::Encoder::new(&config).unwrap();
			publication.announce().unwrap();

			let mut collection = collection();
			let layer = |priority| Source::Layer {
				clock: "guest".into(),
				path: "room/cam".into(),
				instance: None,
				offset: 0,
				priority,
			};
			collection.sources.insert("cam".into(), layer(-3));
			collection.validate().unwrap();
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			picture(&mut live.video, &mut live.encoder, 1_000);
			picture(&mut cam, &mut cam_encoder, 1_000);
			let fetched = || published.subscription().map(|sub| sub.ranges[0].priority);
			let at = |priority: i8| until(move || fetched().filter(|fetched| *fetched == priority));
			at(hang::catalog::PRIORITY.video - 3).await;

			// Saturating at the top rather than wrapping below the program.
			collection.sources.insert("cam".into(), layer(i8::MAX));
			assert!(sources.sync(&collection).is_empty(), "opened again");
			at(i8::MAX).await;
		})
		.await;
	}

	/// A timestamp moves by an offset either way, keeping its own timescale
	/// unmoved, and one moved off a timestamp's range has no place.
	#[test]
	fn a_timestamp_shifts() {
		let stamp = moq_net::Timestamp::from_millis(1_000).unwrap();
		assert_eq!(shift(stamp, 0), Some(stamp));
		assert_eq!(
			shift(stamp, 1_500).map(|at| Duration::try_from(at).unwrap()),
			Some(Duration::from_micros(1_001_500))
		);
		assert_eq!(
			shift(stamp, -1_000_000).map(|at| Duration::try_from(at).unwrap()),
			Some(Duration::ZERO)
		);
		assert_eq!(shift(stamp, -1_000_001), None);
		assert_eq!(shift(stamp, i64::MIN), None);
	}

	/// A layer whose broadcast is a still, an image file on a binary track,
	/// shows it as it arrives, fetched at hang's video priority plus its own
	/// and moved in place as that changes, and once removed, as a source a
	/// viewer switched off is, stops fetching it.
	#[tokio::test]
	async fn a_layer_shows_a_still() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let _live = live(&origin, false).await;
			let still = Still::new(&origin, "room/logo", [255, 0, 0, 255]);

			let mut collection = collection();
			let logo = |priority| Source::Layer {
				clock: "guest".into(),
				path: "room/logo".into(),
				instance: None,
				offset: 0,
				priority,
			};
			collection.sources.insert("logo".into(), logo(5));
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let layer = sources.get("logo").unwrap();
			let pixels = until(|| match layer.next_picture() {
				Some(Picture::Rgba { pixels, .. }) => Some(pixels),
				_ => None,
			})
			.await;
			assert_eq!(pixels, [255, 0, 0, 255]);
			let fetched = || still.track.subscription().map(|sub| sub.ranges[0].priority);
			assert_eq!(
				fetched(),
				Some(hang::catalog::PRIORITY.video + 5),
				"fetched at its priority while it plays"
			);

			// A new priority moves the fetch in place.
			collection.sources.insert("logo".into(), logo(-5));
			assert!(sources.sync(&collection).is_empty(), "opened again");
			until(|| (fetched() == Some(hang::catalog::PRIORITY.video - 5)).then_some(())).await;

			collection.sources.remove("logo");
			assert!(sources.sync(&collection).is_empty());
			assert!(sources.get("logo").is_none());
			until(|| still.track.subscription().is_none().then_some(())).await;
		})
		.await;
	}

	/// A broadcast without video, such as another studio's published image,
	/// shows its still, which has no moment, so it never stalls and lands on
	/// any timeline at 0.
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
			let landing = feed.lands(Duration::from_secs(5), kio::clock::now()).unwrap();
			assert_eq!(landing.offset, 0);
			assert!(landing.instance.is_some());
		})
		.await;
	}

	/// A layer fetches its broadcast's sound only while a mix plays it, and
	/// that starting or stopping never opens the layer again.
	#[tokio::test]
	async fn a_layer_fetches_only_the_sound_it_plays() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let _live = live(&origin, false).await;
			let cam = live_at(&origin, "room/cam", true).await;
			let demand = cam.audio.as_ref().unwrap().demand();
			let mut collection = collection();
			collection.sources.insert(
				"cam".into(),
				Source::Layer {
					clock: "guest".into(),
					path: "room/cam".into(),
					instance: None,
					offset: 0,
					priority: 0,
				},
			);
			collection.top.push(Item::new("cam", Rect::default()));
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			until(|| demand.wanted().then_some(())).await;

			collection.top.retain(|item| item.source != "cam");
			assert!(sources.sync(&collection).is_empty(), "opened again");
			until(|| (!demand.wanted()).then_some(())).await;

			collection.top.push(Item::new("cam", Rect::default()));
			assert!(sources.sync(&collection).is_empty(), "opened again");
			until(|| demand.wanted().then_some(())).await;
		})
		.await;
	}

	/// A layer's sound sounds when its offset puts it further past its
	/// arrival than both playouts, as when the studio's path to the broadcast
	/// is slower than the viewer's.
	#[tokio::test(start_paused = true)]
	async fn a_layer_sounds_past_both_playouts() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (mut context, origin) = context(dir.path());
			// Opened before the bus starts: while an encoder opens on its own
			// thread the runtime idles, so the paused clock jumps from one tick
			// of the origin's clock to the next, hours on a busy host, which
			// `listen` would then mix through 10 ms at a time.
			let mut live = live(&origin, false).await;
			let mut cam = live_at(&origin, "room/cam", true).await;
			let (bus, driver) = Bus::new(Default::default()).unwrap();
			let mut at = kio::clock::now();
			let (mut mixer, mixed) = Mixer::new(driver, at);
			context.bus = bus;
			context.mixed = mixed;
			let mut collection = collection();
			collection.sources.insert(
				"cam".into(),
				Source::Layer {
					clock: "guest".into(),
					path: "room/cam".into(),
					instance: None,
					offset: 5_000_000,
					priority: 0,
				},
			);
			collection.top.push(Item::new("cam", Rect::default()));
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let program = sources.mix(&Sink::Program).unwrap().clone();
			let demand = cam.audio.as_ref().unwrap().demand();
			until(|| demand.wanted().then_some(())).await;

			until_time(kio::clock::now()).await;
			let arrived = kio::clock::now();
			picture(&mut live.video, &mut live.encoder, 1_000);
			let clock = sources.get("guest").unwrap().clock.clone().unwrap();
			until(|| clock.due(moq_net::Timestamp::from_millis(1_000).unwrap())).await;
			// 20 ms frames of a steady half-scale tone at the bus's 48 kHz
			// stereo, stamped beside the program's picture.
			let loud: Vec<u8> = std::iter::repeat_n(0.5f32.to_le_bytes(), 960 * 2).flatten().collect();
			let audio = cam.audio.as_mut().unwrap();
			for millis in (1_000..1_400).step_by(20) {
				let stamp = moq_net::Timestamp::from_millis(millis).unwrap();
				audio.write(&moq_audio::Frame::new(stamp, loud.clone().into())).unwrap();
			}
			let before = listen(
				&mut mixer,
				&program,
				&mut at,
				arrived.saturating_add(Duration::from_secs(5)),
			)
			.await;
			assert_eq!(before, 0.0, "sounded before its moment");
			let heard = listen(
				&mut mixer,
				&program,
				&mut at,
				arrived.saturating_add(Duration::from_secs(6)),
			)
			.await;
			assert!(heard > 0.0, "dropped as too far ahead");
		})
		.await;
	}

	/// A layer stops with its broadcast source, and starts again on its
	/// replacement's clock, and opens again for another broadcast or stream.
	#[tokio::test]
	async fn a_layer_follows_its_broadcast_sources_replacement() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut collection = collection();
			let layer = |path: &str, instance: Option<&str>| Source::Layer {
				clock: "guest".into(),
				path: path.into(),
				instance: instance.map(|instance| instance.parse().unwrap()),
				offset: 0,
				priority: 0,
			};
			collection.sources.insert("cam".into(), layer("room/cam", None));
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			assert_eq!(drivers.len(), 3);
			start(&sources, drivers).await;
			collection.sources.insert(
				"guest".into(),
				Source::Broadcast {
					path: "room/other".into(),
				},
			);
			let mut names: Vec<String> = sources
				.sync(&collection)
				.iter()
				.map(|driver| driver.name().to_string())
				.collect();
			names.sort();
			assert_eq!(names, ["cam", "guest"]);

			for edited in [layer("room/cam", Some("abc")), layer("room/screen", Some("abc"))] {
				collection.sources.insert("cam".into(), edited);
				let names: Vec<String> = sources
					.sync(&collection)
					.iter()
					.map(|driver| driver.name().to_string())
					.collect();
				assert_eq!(names, ["cam"]);
			}
		})
		.await;
	}

	/// A video track replaced by one stamped earlier starts its own delay over,
	/// rather than showing every picture on arrival against the old track's,
	/// and lands where the old one did until it shows a picture.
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
			let landed = feed.lands(Duration::from_secs(5), kio::clock::now()).unwrap();

			let (video, mut encoder) = rendition(&live.broadcast, &live.catalog).await;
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
			// The first track's last picture stays meanwhile, so it lands
			// where that did.
			assert_eq!(feed.lands(Duration::ZERO, kio::clock::now()), Some(landed));
			until_time(arrived.saturating_add(VIDEO_DELAY)).await;
			assert!(
				shown(feed).await < Duration::try_from(first).unwrap(),
				"stamped before the first track"
			);
		})
		.await;
	}

	/// A broadcast source's offset onto a timeline puts the picture it shows
	/// where that timeline reads when it shows it, signed either way, and
	/// there is none before its clock anchors, or once it goes offline and
	/// clears its picture.
	#[tokio::test(start_paused = true)]
	async fn a_broadcast_lands_on_a_timeline() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, origin) = context(dir.path());
			let mut live = live(&origin, false).await;
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection());
			start(&sources, drivers).await;
			let feed = sources.get("guest").unwrap();
			let clock = feed.clock.clone().unwrap();
			assert_eq!(
				feed.lands(Duration::from_secs(5), kio::clock::now()),
				None,
				"unanchored"
			);
			assert_eq!(
				sources.get("red").unwrap().lands(Duration::ZERO, kio::clock::now()),
				None
			);

			until_time(kio::clock::now()).await;
			picture(&mut live.video, &mut live.encoder, 1_000);
			let stamp = moq_net::Timestamp::from_millis(1_000).unwrap();
			let due = until(|| clock.due(stamp)).await;
			until_time(due).await;
			assert_eq!(shown(feed).await, Duration::try_from(stamp).unwrap());
			let instance = feed.instance();
			assert!(instance.is_some(), "an origin names the stream");
			let now = kio::clock::now();
			let offset = |at, now| feed.lands(at, now).map(|landing| landing.offset);
			// Shown now, as the timeline reads 5 s: 4 s after its own stamp.
			assert_eq!(offset(Duration::from_secs(5), now), Some(4_000_000));
			assert_eq!(offset(Duration::from_millis(400), now), Some(-600_000));
			// Read 10 ms later, it was shown 10 ms before then.
			let later = now.saturating_add(Duration::from_millis(10));
			assert_eq!(
				feed.lands(Duration::from_secs(5), later),
				Some(Landing {
					instance,
					offset: 3_990_000
				})
			);

			// Offline, it clears its picture, so it lands nowhere.
			drop(live);
			until(|| (feed.status() == Status::Offline).then_some(())).await;
			let taken = feed.take().unwrap();
			assert!(taken.cleared, "held its last picture");
			assert_eq!(
				feed.lands(Duration::from_secs(6), later.saturating_add(Duration::from_secs(1))),
				None
			);
		})
		.await;
	}

	/// A picture shows with the sound stamped alike, the jitter estimate and
	/// the bus's write lead after both arrive, rather than on its own delay.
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
			picture(&mut live.video, &mut live.encoder, 1_000);
			let delay = until(|| Some(clock.delay()).filter(|delay| *delay != VIDEO_DELAY)).await;
			assert!(delay > crate::playout::WRITE_LEAD, "{delay:?}");
			let due = arrived.saturating_add(delay);
			until(|| (clock.due(stamp(1_000)) == Some(due)).then_some(())).await;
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
			for (name, feed) in sources.iter() {
				assert_eq!(feed.status(), Status::Failed("no thread".into()), "{name}");
			}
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
			assert!(chat.page().is_some_and(|page| page.paint().is_none()));
			assert!(chat.strip().is_some(), "a page feeds the bus");

			let failed = chat.page().unwrap().clone();
			sources.restart("chat");
			assert_eq!(sources.sync(&collection).len(), 1, "a restart starts it again");
			assert!(!sources.get("chat").unwrap().page().unwrap().same(&failed));
		})
		.await;
	}

	/// An overlay goes live for the compositor to paint, and one outside what
	/// overlays draw fails the source, naming what.
	#[tokio::test]
	async fn an_overlay_fails_on_what_it_cannot_draw() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let overlay = |html: &str| Source::Overlay {
				html: html.into(),
				width: 640,
				height: 360,
				restart: true,
			};
			let mut collection = Collection::new();
			collection.sources.insert("title".into(), overlay("<h1>Live</h1>"));
			collection.sources.insert(
				"shadow".into(),
				overlay(r#"<h1 style="text-shadow: 0 0 4px">Live</h1>"#),
			);
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;

			let title = sources.get("title").unwrap();
			assert_eq!(title.status(), Status::Live);
			assert!(matches!(title.next_picture(), Some(Picture::Overlay(_))));
			let Status::Failed(reason) = sources.get("shadow").unwrap().status() else {
				panic!("an overlay outside the subset fails");
			};
			assert!(reason.contains("`text-shadow`"), "{reason}");
		})
		.await;
	}

	/// A source started again has a feed of a new generation, so the
	/// compositor forgets what it read from the one before.
	#[tokio::test]
	async fn a_restarted_feed_is_a_new_generation() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = Collection::new();
			collection.sources.insert(
				"red".into(),
				Source::Color {
					color: crate::Rgba([255, 0, 0, 255]),
				},
			);
			drop(sources.sync(&collection));
			let first = sources.get("red").unwrap().generation();
			drop(sources.sync(&collection));
			assert_eq!(sources.get("red").unwrap().generation(), first, "a sync keeps the feed");
			sources.restart("red");
			drop(sources.sync(&collection));
			assert_ne!(sources.get("red").unwrap().generation(), first);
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
			}
		})
		.await;
	}

	/// A replay shows the span's pictures, and only those, at its speed: half
	/// speed spreads a second of them over two. Then it shows nothing.
	#[tokio::test(start_paused = true)]
	async fn a_replay_plays_its_span_at_its_speed() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = Collection::new();
			collection.sources.insert("replay".into(), Source::Replay);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let feed = sources.get("replay").unwrap();
			assert!(matches!(feed.next_picture(), Some(Picture::Rgba { pixels, .. }) if pixels == [0; 4]));

			let (broadcast, video, _live) = video(None).await;
			let target = Target {
				broadcast: broadcast.consume(),
				video: Some(video),
				audio: None,
				end: moq_net::Timestamp::from_micros(2_500_000).unwrap(),
			};
			let take = Take::new(&target, Duration::from_secs(1)).unwrap();
			let speed = 0.5;
			feed.replay(take, speed).unwrap();
			assert!(
				matches!(feed.next_picture(), Some(Picture::Rgba { .. })),
				"cleared as it is asked"
			);
			let begin = until(|| feed.run().begun).await;

			// From the start, not from the keyframe of its group at 1 s, each
			// picture `t / speed` into the replay, and none sooner. The clock
			// is held until the replay begins, then moves only to each
			// picture's moment, which the timer wheel rounds up to its
			// millisecond.
			let start = moq_net::Timestamp::from_micros(1_500_000).unwrap();
			for index in 45..75u64 {
				let timestamp = moq_net::Timestamp::from_micros(index * 1_000_000 / 30).unwrap();
				let due = begin.saturating_add(
					(Duration::try_from(timestamp).unwrap() - Duration::try_from(start).unwrap()).div_f32(speed),
				);
				assert!(feed.next_picture().is_none(), "a picture before {timestamp:?} is due");
				until_time(due).await;
				let shown = until(|| match feed.next_picture() {
					Some(Picture::Frame(frame)) => Some(frame.timestamp),
					Some(_) => panic!("cleared before {timestamp:?}"),
					None => None,
				})
				.await;
				assert_eq!(shown, timestamp);
			}

			// Nothing more, and the replay ends once the span's second has
			// played over two.
			assert!(
				feed.next_picture().is_none(),
				"the picture at the end shows for no time"
			);
			let end = begin.saturating_add(Duration::from_secs(2));
			until_time(end.saturating_sub(Duration::from_millis(1))).await;
			assert!(feed.next_picture().is_none(), "cleared before the end");
			until_time(end).await;
			until(|| matches!(feed.next_picture(), Some(Picture::Rgba { .. })).then_some(())).await;
			assert_eq!(feed.run().ended, Some(end));
			assert_eq!(feed.status(), Status::Live, "ready for the next replay");
		})
		.await;
	}

	/// A new replay cuts off the one playing, whose picture does not linger
	/// until the new one's first is due.
	#[tokio::test(start_paused = true)]
	async fn a_new_replay_clears_the_one_playing() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = Collection::new();
			collection.sources.insert("replay".into(), Source::Replay);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let feed = sources.get("replay").unwrap();

			let (broadcast, video, _live) = video(None).await;
			let take = |end| {
				let target = Target {
					broadcast: broadcast.consume(),
					video: Some(video.clone()),
					audio: None,
					end: moq_net::Timestamp::from_micros(end).unwrap(),
				};
				Take::new(&target, Duration::from_secs(1)).unwrap()
			};
			// Its first picture, at 1.5 s, is due as it begins.
			feed.replay(take(2_500_000), 1.0).unwrap();
			until_time(until(|| feed.run().begun).await).await;
			until(|| matches!(feed.next_picture(), Some(Picture::Frame(_))).then_some(())).await;
			// This one's first picture, at the same 1.5 s, is due 20 ms in. The
			// one playing is cleared as it is asked, before the driver hears
			// of it, so nothing it shows meanwhile is drawn.
			feed.replay(take(2_480_000), 1.0).unwrap();
			let shown = feed.next_picture().expect("cleared at once");
			assert!(matches!(shown, Picture::Rgba { pixels, .. } if pixels == [0; 4]));
		})
		.await;
	}

	/// A replay that starts in a gap, just before the broadcast resumed,
	/// decodes the first picture after it before it begins, so that picture
	/// shows on time.
	#[tokio::test(start_paused = true)]
	async fn a_replay_from_a_gap_shows_its_first_picture_on_time() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = Collection::new();
			collection.sources.insert("replay".into(), Source::Replay);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let feed = sources.get("replay").unwrap();

			// Paused through its second second, resuming with a picture at 2 s,
			// a millisecond after the span starts.
			let (broadcast, video, _live) = video(Some(1)).await;
			let target = Target {
				broadcast: broadcast.consume(),
				video: Some(video),
				audio: None,
				end: moq_net::Timestamp::from_micros(2_500_000).unwrap(),
			};
			let take = Take::new(&target, Duration::from_micros(501_000)).unwrap();
			feed.replay(take, 1.0).unwrap();
			let begun = until(|| feed.run().begun).await;
			// Past its moment, without holding the clock for a decode.
			until_time(begun.saturating_add(Duration::from_millis(2))).await;
			let Some(Picture::Frame(frame)) = feed.next_picture() else {
				panic!("the first picture is not up on time");
			};
			assert_eq!(frame.timestamp, moq_net::Timestamp::from_micros(2_000_000).unwrap());
		})
		.await;
	}
}

#[cfg(test)]
mod media_tests {
	use super::test::{context, listen, local, start, until, until_published, until_time};
	use super::*;
	use crate::media::tests::{CLIP, SILENT, TONE};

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
			collection.top.push(crate::Item::new(*name, crate::Rect::default()));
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

	/// A playing file on program gives its replay encoder's session back as
	/// soon as the program reclaims it, not at its next picture, which may be
	/// far off, or never come while its sound plays on.
	#[tokio::test(start_paused = true)]
	async fn a_playing_media_file_gives_its_session_back_at_once() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (mut context, _origin) = context(dir.path());
			let sessions = crate::publish::Sessions::capped(1);
			let publish = crate::publish::Publish::new(
				moq_mux::Clock::new(),
				moq_video::encode::Backend::Auto,
				sessions.clone(),
			)
			.unwrap();
			publish.set_on_program(crate::publish::OnProgram {
				shown: ["clip.mkv".to_string()].into(),
				..Default::default()
			});
			context.publish = Some(publish);
			let mut sources = Sources::new(context);
			let collection = media(dir.path(), &[("clip.mkv", CLIP, false, false)]);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let feed = sources.get("clip.mkv").unwrap();
			until_published(feed, || (sessions.spare() == 1).then_some(())).await;

			// Its pictures come every 100 ms.
			let reclaim = sessions.reclaim();
			kio::clock::timeout(Duration::from_millis(10), reclaim.closed())
				.await
				.expect("given back before the next picture");
			assert_eq!(sessions.open(), 0);
		})
		.await;
	}

	/// The file a stinger plays opens blank and silent, waiting for its first
	/// play, and each play reports when it began and ended, never a play it
	/// cut off.
	#[tokio::test(start_paused = true)]
	async fn a_stinger_clip_waits_for_its_play() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = media(dir.path(), &[("clip.mkv", CLIP, false, false)]);
			collection.transition = crate::Transition::Stinger {
				source: "clip.mkv".into(),
				cut: Duration::from_millis(500),
			};
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let feed = sources.get("clip.mkv").unwrap();
			assert_eq!(feed.status(), Status::Ended);
			until_time(kio::clock::now().saturating_add(Duration::from_millis(1_100))).await;
			assert!(feed.next_picture().is_none(), "nothing plays until asked");
			assert_eq!(feed.run(), Run::default());

			feed.play().unwrap();
			assert_eq!(feed.run().play, 1);
			let (first, shown_at) = shown(feed).await;
			let begun = feed.run().begun.expect("begun once its first picture is due");
			assert!(begun <= shown_at, "{begun:?} after {shown_at:?}");
			assert_eq!(feed.run().ended, None);

			// Cut off halfway, it never ends; the new play starts over.
			until_time(begun.saturating_add(Duration::from_millis(500))).await;
			feed.play().unwrap();
			let forgotten = Run {
				play: 2,
				..Run::default()
			};
			assert_eq!(feed.run(), forgotten, "the play before is forgotten");
			let (again, _) = shown(feed).await;
			assert_eq!(again, first);
			let begun = feed.run().begun.unwrap();

			until_time(begun.saturating_add(Duration::from_millis(1_100))).await;
			until_status(&sources, "clip.mkv", Status::Ended).await;
			let ended = feed.run().ended.expect("ended at its end");
			assert!(
				ended >= begun.saturating_add(Duration::from_secs(1)) && ended <= kio::clock::now(),
				"{:?} after it began",
				ended - begun
			);
		})
		.await;
	}

	/// A stinger's file asked to play while it still opens plays once open.
	#[tokio::test(start_paused = true)]
	async fn a_stinger_clip_asked_while_opening_plays() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = Sources::new(context);
			let mut collection = media(dir.path(), &[("clip.mkv", CLIP, false, false)]);
			collection.transition = crate::Transition::Stinger {
				source: "clip.mkv".into(),
				cut: Duration::ZERO,
			};
			let drivers = sources.sync(&collection);
			let feed = sources.get("clip.mkv").unwrap();
			assert_eq!(feed.status(), Status::Starting);
			feed.play().unwrap();
			start(&sources, drivers).await;
			shown(feed).await;
			assert_eq!(feed.run().play, 1);
			assert!(feed.run().begun.is_some());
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
			let program = sources.mix(&Sink::Program).unwrap().clone();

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

	/// One bus block: how often the bus mixes, and so how finely a mix places
	/// a sound in time.
	const BLOCK: Duration = Duration::from_millis(10);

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
			let program = sources.mix(&Sink::Program).unwrap().clone();
			let mut ear = Ear::new(mixer, &sources, &program);
			start(&sources, drivers).await;
			in_step(&mut ear, sources.get("clip.mkv").unwrap()).await;
		})
		.await;
	}

	/// A replay's first picture shows as its first sound is heard, within a
	/// bus block, rather than ahead of it.
	#[tokio::test(start_paused = true)]
	async fn a_replays_sound_plays_with_its_pictures() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (mut context, _origin) = context(dir.path());
			let (bus, driver) = Bus::new(Default::default()).unwrap();
			let (mixer, mixed) = Mixer::new(driver, kio::clock::now());
			context.bus = bus;
			context.mixed = mixed;
			let mut sources = Sources::new(context);
			let mut collection = Collection::new();
			collection.sources.insert("replay".into(), Source::Replay);
			collection.top.push(crate::Item::new("replay", crate::Rect::default()));
			let drivers = sources.sync(&collection);
			let program = sources.mix(&Sink::Program).unwrap().clone();
			let mut ear = Ear::new(mixer, &sources, &program);
			start(&sources, drivers).await;

			// The clip's whole second, pictures and sound from its start.
			std::fs::write(dir.path().join("clip.mkv"), CLIP).unwrap();
			let clip = Clip::open(&dir.path().join("clip.mkv")).unwrap();
			let target = Target {
				broadcast: clip.consume(),
				video: clip.video.clone(),
				audio: clip.audio.clone(),
				end: moq_net::Timestamp::from_secs(1).unwrap(),
			};
			let take = Take::new(&target, Duration::from_secs(1)).unwrap();
			let feed = sources.get("replay").unwrap();
			feed.replay(take, 1.0).unwrap();
			in_step(&mut ear, feed).await;
		})
		.await;
	}

	/// A replay that starts part way through a sound plays the rest of it as
	/// it begins, rather than silence until the next.
	#[tokio::test(start_paused = true)]
	async fn a_replay_plays_the_sound_across_its_start() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let (mut context, _origin) = context(dir.path());
			let (bus, driver) = Bus::new(Default::default()).unwrap();
			let (mixer, mixed) = Mixer::new(driver, kio::clock::now());
			context.bus = bus;
			context.mixed = mixed;
			let mut sources = Sources::new(context);
			let mut collection = Collection::new();
			collection.sources.insert("replay".into(), Source::Replay);
			collection.top.push(crate::Item::new("replay", crate::Rect::default()));
			let drivers = sources.sync(&collection);
			let program = sources.mix(&Sink::Program).unwrap().clone();
			let mut ear = Ear::new(mixer, &sources, &program);
			start(&sources, drivers).await;

			// The clip's sound alone, from 5 ms in: inside its first 20 ms frame.
			std::fs::write(dir.path().join("clip.mkv"), CLIP).unwrap();
			let clip = Clip::open(&dir.path().join("clip.mkv")).unwrap();
			let target = Target {
				broadcast: clip.consume(),
				video: None,
				audio: clip.audio.clone(),
				end: moq_net::Timestamp::from_millis(505).unwrap(),
			};
			let take = Take::new(&target, Duration::from_millis(500)).unwrap();
			let feed = sources.get("replay").unwrap();
			feed.replay(take, 1.0).unwrap();
			// Held until it begins, so the first sound is written as the bus
			// last mixed, and is heard just as the replay begins.
			let begun = until(|| feed.run().begun).await;
			while ear.at < begun.saturating_add(Duration::from_millis(50)) {
				ear.step().await;
			}
			let onset = ear.onset().expect("it sounds");
			assert!(
				onset < begun.saturating_add(Duration::from_millis(2)),
				"heard as it begins: {:?} after",
				onset.saturating_duration_since(begun)
			);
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
			let program = sources.mix(&Sink::Program).unwrap().clone();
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
			let program = &Sink::Program;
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
