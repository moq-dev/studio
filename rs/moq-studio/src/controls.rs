//! What the operator does from a button, a hotkey, or the command palette:
//! take a scene, mute a sound, panic, record, and go live and end the stream,
//! each registered once in the table here. Hotkeys fire from outside the
//! window's frames, so a key pressed while
//! a game has focus acts at once, even while the window is hidden and draws
//! nothing.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Context;
use moq_scene::SceneId;

use crate::engine::air::QUITTING;
use crate::engine::{Engine, OnAir, State};
use crate::mods::Mods;
use crate::stream::{Stream, Switched};

/// Something the studio does, from a hotkey, the command palette, or a
/// button. Bindings are saved by the variant's name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Action {
	/// Take a scene, by name, on program by the show's transition.
	Scene(String),
	/// Start recording, or stop the recording under way.
	Record,
	/// Cut to the safe scene and mute every microphone and guest.
	Panic,
	/// Go live to the show's relays at once, without waiting on the check GO
	/// LIVE waits on.
	GoLive,
	/// End the stream, handing the relays its tail first.
	EndStream,
	/// Mute a sound, by its source's name, or unmute it.
	Mute(String),
}

/// What an action is for, which the Hotkeys pane and the palette group it by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
	Live,
	Scenes,
	Sounds,
}

impl Group {
	/// Each group, in the order the Hotkeys pane and the palette list them.
	pub const ALL: [Self; 3] = [Self::Live, Self::Scenes, Self::Sounds];

	pub fn name(self) -> &'static str {
		match self {
			Self::Live => "Live",
			Self::Scenes => "Scenes",
			Self::Sounds => "Sounds",
		}
	}
}

/// An action every show has, as the table registers it.
struct Fixed {
	action: Action,
	group: Group,
	/// What the desktop's shortcut settings keep its key under, the same
	/// across runs, so a key the operator picked there stays.
	#[cfg_attr(
		not(any(target_os = "linux", test)),
		expect(dead_code, reason = "only Wayland's portal binds through the desktop")
	)]
	id: &'static str,
	name: &'static str,
	/// A word or two the Hotkeys pane shows beside the name.
	detail: Option<&'static str>,
	/// What else the palette finds it by.
	words: &'static [&'static str],
}

/// The actions every show has, each registered once, in the order the
/// Hotkeys pane and the palette list them within their group. Each scene and
/// sound adds its own: see [`Action::listed`].
const FIXED: [Fixed; 4] = [
	Fixed {
		action: Action::GoLive,
		group: Group::Live,
		id: "go-live",
		name: "Go live",
		detail: None,
		words: &["start", "stream", "broadcast"],
	},
	Fixed {
		action: Action::EndStream,
		group: Group::Live,
		id: "end-stream",
		name: "End stream",
		detail: None,
		words: &["stop", "off air", "finish"],
	},
	Fixed {
		action: Action::Panic,
		group: Group::Live,
		id: "panic",
		name: "Panic",
		detail: Some("safe scene, mics muted"),
		words: &["safe", "emergency", "mute all", "hide"],
	},
	Fixed {
		action: Action::Record,
		group: Group::Live,
		id: "record",
		name: "Start or stop recording",
		detail: None,
		words: &["rec"],
	},
];

impl Action {
	/// Every action `state`'s show has, by group, in the order the Hotkeys
	/// pane and the palette list them: the table's, a scene's for each scene,
	/// and a mute for each sound.
	pub fn listed(state: &State) -> Vec<Self> {
		let scenes = state
			.collection()
			.scenes
			.iter()
			.map(|scene| Self::Scene(scene.name.clone()));
		let sounds = state
			.sources
			.iter()
			.filter(|(name, _)| sounds(state, name))
			.map(|(name, _)| Self::Mute(name.to_string()));
		let mut listed: Vec<Self> = FIXED.iter().map(|fixed| fixed.action.clone()).collect();
		listed.extend(scenes.chain(sounds));
		// Stable, so each group keeps its order.
		listed.sort_by_key(|action| Group::ALL.iter().position(|group| *group == action.group()));
		listed
	}

	fn fixed(&self) -> &'static Fixed {
		FIXED
			.iter()
			.find(|fixed| fixed.action == *self)
			.expect("every action without a name is in the table")
	}

	/// What it is for.
	pub fn group(&self) -> Group {
		match self {
			Self::Scene(_) => Group::Scenes,
			Self::Mute(_) => Group::Sounds,
			fixed => fixed.fixed().group,
		}
	}

	/// What the desktop's shortcut settings keep its key under, the same
	/// across runs, or `None` for a scene's, which is named for its key so
	/// it follows the scene through renames. A source is never renamed.
	#[cfg_attr(
		not(any(target_os = "linux", test)),
		expect(dead_code, reason = "only Wayland's portal binds through the desktop")
	)]
	pub fn id(&self) -> Option<String> {
		match self {
			Self::Scene(_) => None,
			Self::Mute(name) => Some(format!("mute/{name}")),
			fixed => Some(fixed.fixed().id.into()),
		}
	}

	/// A word or two the Hotkeys pane shows beside the name.
	pub fn detail(&self) -> Option<&'static str> {
		match self {
			Self::Scene(_) | Self::Mute(_) => None,
			fixed => fixed.fixed().detail,
		}
	}

	/// What else the palette finds it by, besides its name and group.
	pub fn words(&self) -> &'static [&'static str] {
		match self {
			Self::Scene(_) => &["pad", "switch"],
			Self::Mute(_) => &["unmute", "sound", "audio", "mic", "silence"],
			fixed => fixed.fixed().words,
		}
	}
}

impl std::fmt::Display for Action {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::Scene(name) => write!(f, "Take scene `{name}`"),
			Self::Mute(name) => write!(f, "Mute or unmute `{name}`"),
			fixed => f.write_str(fixed.fixed().name),
		}
	}
}

/// How long a go-live waits for encoder checks still running.
const PROBED: std::time::Duration = std::time::Duration::from_secs(10);

/// The encoder checks, each holding a hardware encode session the
/// program's would count against, and whether a go-live is opening the
/// program's, which admits no new check.
#[derive(Default)]
struct Probes {
	running: usize,
	starting: bool,
}

/// An encoder check running, until dropped: see [`Controls::probing`].
pub struct Probing(Arc<tokio::sync::watch::Sender<Probes>>);

impl Drop for Probing {
	fn drop(&mut self) {
		self.0.send_modify(|probes| probes.running -= 1);
	}
}

/// One go-live, from the press through the worker's return or unwind.
pub(crate) struct GoingGuard(Arc<Controls>);

impl GoingGuard {
	pub(crate) fn claim(controls: &Arc<Controls>) -> anyhow::Result<Self> {
		anyhow::ensure!(!controls.going.swap(true, Ordering::AcqRel), "already going live");
		Ok(Self(controls.clone()))
	}
}

impl Drop for GoingGuard {
	fn drop(&mut self) {
		// Release probes before admitting the next go-live, whose own gate
		// this would otherwise lift.
		self.0.probes.send_modify(|probes| probes.starting = false);
		self.0.going.store(false, Ordering::Release);
		// Follow relays saved during startup now if it failed, or when the
		// stream ends if it succeeded.
		drop(self.0.follow_saved_relays());
	}
}

/// The engine as panels and hotkeys drive it, with the picks both share.
pub struct Controls {
	pub engine: Arc<Engine>,
	runtime: tokio::runtime::Handle,
	/// Where the show streams, as Settings edits it.
	pub stream: Mutex<Stream>,
	/// Why the last go-live failed, until the Go live popover or the status
	/// bar shows it.
	pub refused: Mutex<Option<String>>,
	/// Whether a go-live is under way, from the press until it is live or
	/// refused, which covers reading the tokens before the engine says
	/// Starting, so a second press is refused at once.
	going: AtomicBool,
	/// Why Settings, Destinations holds an edit not saved yet, which a
	/// go-live waits for rather than going to the relay before it.
	pub unsaved: Mutex<Option<String>>,
	/// Whether the show is closing, which refuses every action. Closing holds
	/// [`Self::going`] too, so the two are claimed by one atomic swap: a
	/// press that a go-live won is one closing refuses, and the reverse. Set
	/// under the state lock, so an edit made under it lands before closing
	/// saves the show or is refused.
	closing: AtomicBool,
	/// Whether the relays wait to be followed: the show's, until its first
	/// follow, and those saved on air until the stream ends, since following
	/// them then would cut the broadcast sources and guests on program.
	rewatch: AtomicBool,
	/// Held while the relays are followed, and by a go-live while it follows
	/// any still waiting, so each follow reads the settings after the last
	/// one landed, and none is followed once it is on air.
	following: Mutex<()>,
	/// Held while the destinations are sent to the stream on air, so each
	/// reads the settings after the last one landed.
	sending: Mutex<()>,
	/// The relay and guest settings of the room last joined, and whether it
	/// could be.
	joined: Mutex<Option<(JoinedAt, Result<(), String>)>>,
	/// The encoder checks running, which a go-live waits out, a stale one's
	/// included, which ends once the frame it is on does, and admits no more
	/// of until it is live or refused.
	probes: Arc<tokio::sync::watch::Sender<Probes>>,
	/// Whether the next recording gives each source a file of its own too.
	pub record_sources: AtomicBool,
	/// The mods switched on.
	pub mods: Mods,
	/// How the last action a hotkey fired went, until the status bar takes it.
	fired: Arc<Mutex<Option<Result<String, String>>>>,
	/// The go-live check's results as a test hands them over, in place of
	/// timing the encoder and measuring the connection.
	#[cfg(test)]
	pub(crate) fed: Mutex<Option<Fed>>,
}

/// A go-live check's results fed in by a test of the window's flow, which
/// must not hinge on how loaded its host is: the encoder's timings at once,
/// and what the connection carries once the test sends it.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct Fed {
	/// How each of the program's canvases encodes, in their order.
	pub encodings: Vec<crate::probe::Encoding>,
	/// What the connection carries, measuring until it is set.
	pub carries: tokio::sync::watch::Receiver<Option<moq_net::bandwidth::Rate>>,
}

/// What a guests' room is joined by: the relay, and the guest settings.
type JoinedAt = (Option<url::Url>, crate::guests::Config);

impl Controls {
	pub fn new(engine: Arc<Engine>, stream: Stream, runtime: tokio::runtime::Handle) -> Self {
		Self {
			engine,
			runtime,
			stream: Mutex::new(stream),
			refused: Mutex::default(),
			going: AtomicBool::new(false),
			unsaved: Mutex::default(),
			closing: AtomicBool::new(false),
			rewatch: AtomicBool::new(false),
			following: Mutex::new(()),
			sending: Mutex::new(()),
			joined: Mutex::default(),
			probes: Arc::new(tokio::sync::watch::Sender::new(Probes::default())),
			record_sources: AtomicBool::new(false),
			mods: Mods::default(),
			fired: Arc::default(),
			#[cfg(test)]
			fed: Mutex::default(),
		}
	}

	/// Do `action`, saying what it did.
	pub fn fire(self: &Arc<Self>, action: &Action) -> anyhow::Result<String> {
		self.open()?;
		match action {
			Action::Scene(name) => {
				let mut state = self.editing()?;
				let scene = state.named(name)?;
				take(&mut state, scene)
			}
			Action::Panic => {
				let rooms = self.engine.rooms();
				self.editing()?.panic(&rooms)
			}
			Action::Record => {
				let recorder = &self.engine.recorder;
				match recorder.status().filter(|status| !status.done) {
					Some(status) if status.stopping => anyhow::bail!("the last recording is still finishing"),
					Some(_) => {
						recorder.stop();
						Ok("stopping the recording".into())
					}
					None => {
						recorder.start(self.record_sources.load(Ordering::Relaxed))?;
						Ok(format!("recording into {}", recorder.dir().display()))
					}
				}
			}
			Action::GoLive => self.go_live(),
			Action::EndStream => self.end_stream(),
			Action::Mute(name) => mute(&mut *self.editing()?, name),
		}
	}

	/// Fails once the show is closing. Checked under the state lock before an
	/// edit, which closing is claimed under.
	pub fn open(&self) -> anyhow::Result<()> {
		anyhow::ensure!(!self.closing.load(Ordering::Acquire), "the show is closing");
		Ok(())
	}

	/// The state, locked to edit, unless the show is closing.
	fn editing(&self) -> anyhow::Result<MutexGuard<'_, State>> {
		let state = self.engine.state.lock().unwrap();
		self.open()?;
		Ok(state)
	}

	/// Why `action` cannot run now, under `state` locked by the caller, if it
	/// cannot, as the palette shows it beside the action.
	pub fn refused(&self, state: &State, action: &Action) -> Option<String> {
		if let Err(err) = self.open() {
			return Some(err.to_string());
		}
		let collection = state.collection();
		match action {
			Action::GoLive if self.engine.on_air() != OnAir::Off => Some("the program is already on air".into()),
			Action::GoLive if self.going() => Some("already going live".into()),
			Action::EndStream if self.engine.on_air().live().is_none() => Some("the program is not on air".into()),
			Action::Scene(name) => state.named(name).err().map(|err| err.to_string()),
			Action::Mute(name) if !collection.sources.contains_key(name) => {
				Some(format!("there is no source `{name}`"))
			}
			Action::Mute(name) if !sounds(state, name) => Some(format!("`{name}` has no sound")),
			Action::Record => self
				.engine
				.recorder
				.status()
				.is_some_and(|status| status.stopping && !status.done)
				.then(|| "the last recording is still finishing".into()),
			_ => None,
		}
	}

	/// Go live to the show's relays, in the background: reading their
	/// tokens blocks on the credential store, and dialing them takes a while.
	/// How it went shows in the status bar, and a refusal in the Go live
	/// popover too.
	pub fn go_live(self: &Arc<Self>) -> anyhow::Result<String> {
		anyhow::ensure!(
			self.engine.on_air() == OnAir::Off,
			"the program is already on air, or on its way on or off"
		);
		self.open()?;
		if let Some(why) = self.unsaved.lock().unwrap().clone() {
			anyhow::bail!(why);
		}
		let going = GoingGuard::claim(self)?;
		*self.refused.lock().unwrap() = None;
		let controls = self.clone();
		let spawned = std::thread::Builder::new().name("go live".into()).spawn(move || {
			// Each relay's client binds its socket on the runtime.
			let _runtime = controls.runtime.enter();
			// One snapshot of the settings, both followed, if their relays wait
			// to be, and gone live with, after any follow already under way.
			// A save after it waits for this stream to end.
			let stream = {
				let _following = controls.following.lock().unwrap();
				let (stream, waiting) = controls.snapshot();
				controls.catch_up(&stream, waiting);
				stream
			};
			// Wait out the encoder checks still running before opening anything.
			let probed = controls.runtime.block_on(controls.probed());
			let destination = probed.and_then(|()| stream.destination(Switched::default()));
			let result = destination.and_then(|destination| {
				let to = destination.broadcast.clone();
				controls.runtime.block_on(controls.engine.go_live(destination))?;
				// A save since the settings were read, which found nothing on air
				// to change.
				controls.send_saved();
				Ok(format!("live as {to}"))
			});
			let result = result.map_err(|err| format!("{err:#}"));
			if let Err(err) = &result {
				*controls.refused.lock().unwrap() = Some(err.clone());
			}
			drop(going);
			controls.report(&Action::GoLive, result);
		});
		spawned.context("cannot go live")?;
		Ok("going live".into())
	}

	/// Note an encoder check running until the returned guard drops, which
	/// a go-live waits for before the program's encoders open, or `None`
	/// while a go-live is opening them, whose sessions it would take.
	pub fn probing(&self) -> Option<Probing> {
		let mut admitted = false;
		self.probes.send_if_modified(|probes| {
			admitted = !probes.starting;
			probes.running += usize::from(admitted);
			admitted
		});
		admitted.then(|| Probing(self.probes.clone()))
	}

	/// Whether an encoder check is running, a stale one's included.
	pub fn probes_running(&self) -> bool {
		self.probes.borrow().running > 0
	}

	/// Admit no more encoder checks until this go-live ends, and wait out
	/// those running, bounded at [`PROBED`], past which the program's
	/// encoders open anyway and a refused one says why. Fails once the engine
	/// stops.
	pub(crate) async fn probed(&self) -> anyhow::Result<()> {
		self.probes.send_modify(|probes| probes.starting = true);
		let mut probes = self.probes.subscribe();
		let mut stopped = self.engine.stopped_changes();
		let waited = tokio::select! {
			biased;
			_ = stopped.wait_for(|stopped| *stopped) => anyhow::bail!(QUITTING),
			waited = kio::clock::timeout(PROBED, probes.wait_for(|probes| probes.running == 0)) => waited.is_ok(),
		};
		if !waited {
			tracing::warn!("going live beside an encoder check still running");
		}
		Ok(())
	}

	/// Whether a go-live is under way, from the press until it is live or
	/// refused.
	pub fn going(&self) -> bool {
		self.going.load(Ordering::Acquire)
	}

	/// Claim the show for closing, which refuses every action from now on, from
	/// a hotkey included, until [`Self::release_close`]. Refused while a stream
	/// is on air, on its way on or off, or going live, whose press the engine
	/// does not show until it has read the tokens and checked the encoders.
	/// Takes the state lock, so an edit under way lands before this returns.
	pub fn reserve_close(&self) -> anyhow::Result<()> {
		anyhow::ensure!(
			!self.going.swap(true, Ordering::AcqRel),
			"end the stream first: it is going live"
		);
		if self.engine.on_air() != OnAir::Off {
			self.going.store(false, Ordering::Release);
			anyhow::bail!("end the stream first");
		}
		let _state = self.engine.state.lock().unwrap();
		self.closing.store(true, Ordering::Release);
		Ok(())
	}

	/// Give the show back after a close that left it open.
	pub fn release_close(&self) {
		self.closing.store(false, Ordering::Release);
		self.going.store(false, Ordering::Release);
	}

	/// Take `stream` as the settings, as Settings saved them. When
	/// `followed_changed`, such as a new relay or guests' room, follow them
	/// now if off air, or once the stream ends; says whether they wait for it.
	/// Otherwise a guests' room that failed is tried again, off air. A stream
	/// on air goes out on the destinations as saved at once.
	pub fn set_stream(self: &Arc<Self>, stream: Stream, followed_changed: bool) -> bool {
		{
			// Marked with the settings it belongs to, so a snapshot never
			// holds the new relays without knowing they wait to be followed.
			let mut current = self.stream.lock().unwrap();
			*current = stream;
			if followed_changed {
				self.rewatch.store(true, Ordering::Release);
			}
		}
		self.resend();
		if !followed_changed {
			// A room that failed is tried again on any save, such as once its
			// key file is back, off air.
			if self.room_failure().is_some() {
				drop(self.follow_saved_relays());
			}
			return false;
		}
		let waits = self.going() || self.engine.on_air() != OnAir::Off;
		drop(self.follow_saved_relays());
		waits
	}

	/// Send the stream on air, if one is, to the destinations as the settings
	/// hold them, trying again each that failed, in the background, since the
	/// credential store blocks.
	pub fn resend(self: &Arc<Self>) {
		if self.engine.on_air().live().is_none() {
			return;
		}
		let controls = self.clone();
		let spawned = std::thread::Builder::new()
			.name("resend".into())
			.spawn(move || controls.send_saved());
		if let Err(err) = spawned {
			tracing::error!(%err, "cannot change where the stream goes");
		}
	}

	/// [`Self::resend`] on this thread, which blocks on the credential store.
	fn send_saved(&self) {
		let _sending = self.sending.lock().unwrap();
		let stream = self.stream.lock().unwrap().clone();
		self.engine.send_to(stream.outputs());
	}

	/// Follow `stream`'s relays, which wait to be followed again if any could
	/// not be set up, such as on a token the credential store would not read,
	/// so the next go-live, end of stream, or save tries them again; and join
	/// its guests' room on them, unless joined already. Call it holding
	/// [`Self::following`], inside the runtime.
	fn follow(&self, stream: &Stream) {
		if !crate::show::follow(&self.engine, stream) {
			self.rewatch.store(true, Ordering::Release);
		}
		self.join_room(stream);
	}

	/// Follow `stream`'s relays if they `waiting` to be, or else join its
	/// guests' room if the last try failed, so a room whose key file is back
	/// joins at the next go-live, end of stream, or save, as well as on Try
	/// again. Call it holding [`Self::following`], inside the runtime.
	fn catch_up(&self, stream: &Stream, waiting: bool) {
		match waiting {
			true => self.follow(stream),
			false => self.join_room(stream),
		}
	}

	/// Join the guests' room `stream` names, unless joined to it already: a
	/// room that failed is tried again, such as once its key file is back.
	/// Call it holding [`Self::following`], which keeps two joins apart, as
	/// [`Self::joined`] is let go while one reads the key file, so the UI
	/// reading the failure never waits on the disk; inside the runtime.
	fn join_room(&self, stream: &Stream) {
		let room = (stream.relay().cloned(), stream.guests());
		{
			let mut joined = self.joined.lock().unwrap();
			match &*joined {
				Some((at, Ok(()))) if *at == room => return,
				// The engine starts in no room.
				None if room.1 == crate::guests::Config::default() => {
					*joined = Some((room, Ok(())));
					return;
				}
				_ => {}
			}
		}
		// Panic mutes its guests even if it cannot be joined, such as when
		// its key file is gone, since one already in a scene may still play.
		if let Some(path) = room.1.path() {
			self.engine.remember_room(&path);
		}
		// Stop changes before the next room reads the guest file, so it
		// cannot miss a guest removal.
		if let Some(left) = self.engine.room() {
			let carry_to = room
				.1
				.room_key
				.as_deref()
				.filter(|_| left.matches(room.0.as_ref(), &room.1));
			left.leave();
			if let Some(to) = carry_to
				&& let Err(err) = left.carry_removals_to(to)
			{
				let err = anyhow::anyhow!("carrying removed guests to {}: {err:#}", to.display());
				tracing::error!(error = format!("{err:#}"), "guests cannot join");
				let result = self.engine.join(None).and(Err(err));
				*self.joined.lock().unwrap() = Some((room, result.map_err(|err| format!("{err:#}"))));
				return;
			}
		}
		let joining =
			crate::guests::Joining::connect(&room.1, room.0.as_ref(), &stream.client(), stream.quic().clone());
		// A room that cannot be leaves the last one too, since its settings
		// are gone; it is tried again once they change.
		let result = match joining {
			Ok(joining) => self.engine.join(joining),
			Err(err) => self.engine.join(None).and(Err(err)),
		};
		if let Err(err) = &result {
			tracing::error!(error = format!("{err:#}"), "guests cannot join");
		}
		*self.joined.lock().unwrap() = Some((room, result.map_err(|err| format!("{err:#}"))));
	}

	/// Try the guests' room that failed again, on a thread of its own, since
	/// the credential store blocks. Off air only: on air, the settings may
	/// hold a room that waits for the stream to end, and its end tries again.
	pub fn retry_room(self: &Arc<Self>) {
		drop(self.follow_saved_relays());
	}

	/// Why guests cannot join the room the settings name, if they cannot.
	pub fn room_failure(&self) -> Option<String> {
		let joined = self.joined.lock().unwrap();
		joined.as_ref().and_then(|(_, result)| result.clone().err())
	}

	/// The settings, and whether their relays wait to be followed, which
	/// this takes on, as one, so a save never falls between the two.
	fn snapshot(&self) -> (Stream, bool) {
		let stream = self.stream.lock().unwrap();
		(stream.clone(), self.rewatch.swap(false, Ordering::AcqRel))
	}

	/// Whether a follow waits or runs, so the relays being watched may not be
	/// the ones the settings name yet, such as just after a save.
	pub fn refollowing(&self) -> bool {
		self.rewatch.load(Ordering::Acquire) || self.following.try_lock().is_err()
	}

	/// Follow broadcast sources and guests through the
	/// show's relays, as the settings hold them once the follow runs, in the
	/// background. Ordered with every save and go-live after it, as a save's
	/// follow is, so it never lands after a later one with relays since
	/// replaced, nor once a stream is on air.
	pub fn follow_relays(self: &Arc<Self>) -> Option<std::thread::JoinHandle<()>> {
		self.rewatch.store(true, Ordering::Release);
		self.follow_saved_relays()
	}

	/// Follow the saved relays, if any wait to be, or join the guests' room
	/// if it failed, on a thread of its own, since the credential store
	/// blocks, unless a stream is on air or on its way, which follows them
	/// itself, or the show is closing, which a new thread would hold open.
	fn follow_saved_relays(self: &Arc<Self>) -> Option<std::thread::JoinHandle<()>> {
		if self.closing.load(Ordering::Acquire) || self.engine.is_stopped() {
			return None;
		}
		let controls = self.clone();
		let spawned = std::thread::Builder::new().name("follow".into()).spawn(move || {
			let _following = controls.following.lock().unwrap();
			if controls.going() || controls.engine.on_air() != OnAir::Off {
				return;
			}
			let (stream, waiting) = controls.snapshot();
			// Each relay's client binds its socket on the runtime.
			let _runtime = controls.runtime.enter();
			controls.catch_up(&stream, waiting);
		});
		spawned
			.inspect_err(|err| tracing::warn!(error = format!("{err:#}"), "cannot follow the relays"))
			.ok()
	}

	/// End the stream in the background, handing the relays its tail first.
	pub fn end_stream(self: &Arc<Self>) -> anyhow::Result<String> {
		anyhow::ensure!(self.engine.on_air().live().is_some(), "the program is not on air");
		let controls = self.clone();
		self.runtime.spawn(async move {
			let result = controls.engine.end_stream().await;
			drop(controls.follow_saved_relays());
			let result = result.map(|()| "the stream ended".to_string());
			controls.report(&Action::EndStream, result.map_err(|err| format!("{err:#}")));
		});
		Ok("ending the stream".into())
	}

	/// Do `action` for a hotkey, keeping how it went for the status bar.
	pub fn press(self: &Arc<Self>, action: &Action) {
		self.report(action, self.fire(action).map_err(|err| format!("{err:#}")));
	}

	/// Keep how `action`, fired by a hotkey, went for the status bar.
	pub fn report(&self, action: &Action, result: Result<String, String>) {
		*self.fired.lock().unwrap() = Some(result.map_err(|err| format!("{action}: {err}")));
	}

	/// How the last action a hotkey fired went, once.
	pub fn fired(&self) -> Option<Result<String, String>> {
		self.fired.lock().unwrap().take()
	}
}

/// Mute the sound called `name`, or unmute it, under `state` locked by the
/// caller, as its strip's button does.
pub fn mute(state: &mut State, name: &str) -> anyhow::Result<String> {
	let collection = state.collection();
	anyhow::ensure!(collection.sources.contains_key(name), "there is no source `{name}`");
	anyhow::ensure!(sounds(state, name), "`{name}` has no sound");
	let mut audio = collection.audio.get(name).cloned().unwrap_or_default();
	audio.muted = !audio.muted;
	let (verb, done) = match audio.muted {
		true => ("Mute", "muted"),
		false => ("Unmute", "unmuted"),
	};
	let mut draft = collection.draft(format!("{verb} `{name}`"));
	draft.set_audio(name, Some(audio))?;
	state.commit(draft, None)?;
	Ok(format!("{done} `{name}`"))
}

/// Whether the source called `name` has sound, and so a mute.
pub(crate) fn sounds(state: &State, name: &str) -> bool {
	state.sources.get(name).is_some_and(|feed| feed.strip().is_some())
}

/// Take `scene` on program, under `state` locked by the caller.
pub fn take(state: &mut State, scene: SceneId) -> anyhow::Result<String> {
	state.take(scene, kio::clock::Instant::now())?;
	let name = state.collection().scene_by_id(scene).map(|scene| &scene.name);
	Ok(format!("took `{}`", name.context("the scene is gone")?))
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Each action without a name of its own is in the table once, under an
	/// id no other has, so the desktop never confuses two keys.
	#[test]
	fn every_action_is_registered_once() {
		// Every variant, so a new one fails to build here until it is placed.
		let registered = |action: &Action| match action {
			Action::Scene(_) | Action::Mute(_) => false,
			Action::Record | Action::Panic | Action::GoLive | Action::EndStream => true,
		};
		for (index, fixed) in FIXED.iter().enumerate() {
			assert!(registered(&fixed.action), "{:?}", fixed.action);
			for other in &FIXED[index + 1..] {
				assert_ne!(fixed.action, other.action);
				assert_ne!(fixed.id, other.id);
			}
			assert_eq!(fixed.action.to_string(), fixed.name);
		}
		let scene = Action::Scene("Gameplay".into());
		let mute = Action::Mute("Gameplay".into());
		assert_eq!(scene.id(), None, "named for its key");
		assert_ne!(mute.id(), Some("scene/Gameplay".into()));
		assert_eq!((scene.group(), mute.group()), (Group::Scenes, Group::Sounds));
	}

	/// Each group lists its actions in the table's order, the groups in
	/// theirs.
	#[test]
	fn groups_keep_the_tables_order() {
		let order = |group: Group| {
			FIXED
				.iter()
				.filter(move |fixed| fixed.group == group)
				.map(|fixed| &fixed.action)
		};
		let mut seen = Vec::new();
		for group in Group::ALL {
			seen.extend(order(group));
		}
		assert_eq!(seen.len(), FIXED.len(), "every action has a group the pane lists");
		let live: Vec<_> = order(Group::Live).cloned().collect();
		assert_eq!(live, [Action::GoLive, Action::EndStream, Action::Panic, Action::Record]);
	}
}
