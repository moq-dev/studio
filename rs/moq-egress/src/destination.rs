use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use moq_mux::{Source, catalog, catalog::hang::Catalog, select};
use moq_net::{broadcast, meta, origin, stats};

use crate::dialer::Failure;
use crate::egress::{Egress, Follow, Proven, Update};
use crate::endpoint::Protocol;
use crate::{Dialer, Endpoint, FailureKind};

/// How often a destination is checked for whether it is taking media.
const SAMPLE: Duration = Duration::from_secs(1);

/// A catalog lookup must not hold a healthy monitor hostage to a missing sibling route.
const LOOKUP: Duration = Duration::from_secs(1);

/// How long a dropped destination has to tell a WHIP endpoint its session is over: two exchanges,
/// each a few round trips on a new connection. One that cannot by then has likely gone.
const HANG_UP: Duration = Duration::from_secs(5);

/// Where to send a broadcast, and which of its renditions.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Target {
	/// Where the stream goes.
	pub endpoint: Endpoint,

	/// Which renditions it takes. Defaults to any video and any audio. The endpoint is dialed
	/// once the broadcast lists one of each kind named, and sent the best of each that it takes.
	renditions: select::Broadcast,
}

impl Target {
	/// Send `endpoint` the broadcast's best video and audio.
	pub fn new(endpoint: Endpoint) -> Self {
		Self {
			endpoint,
			renditions: select::Broadcast::default()
				.video(Default::default())
				.audio(Default::default()),
		}
	}

	/// Send only what `renditions` selects.
	///
	/// Stall detection observes metadata for the highest ranked selected video and audio. When
	/// encoders run on demand, select one compatible rendition per kind so
	/// protocol negotiation cannot choose a different track and activate both encoders.
	pub fn with_renditions(mut self, renditions: select::Broadcast) -> crate::Result<Self> {
		if !renditions.has_video() && !renditions.has_audio() {
			return Err(crate::Error::Config("target must select video or audio renditions"));
		}
		self.renditions = renditions;
		Ok(self)
	}

	/// Whether `catalog` has a rendition of every kind the target takes.
	fn complete(&self, catalog: &Catalog) -> bool {
		let kinds = self.renditions();
		(!kinds.has_video() || catalog.video.enabled().next().is_some())
			&& (!kinds.has_audio() || catalog.audio.enabled().next().is_some())
	}

	/// The renditions selected for this destination.
	pub fn renditions(&self) -> &select::Broadcast {
		&self.renditions
	}
}

/// What a destination is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(test, derive(Hash))]
#[non_exhaustive]
pub enum State {
	/// The broadcast does not list the renditions it takes yet.
	#[default]
	Pending,

	/// The endpoint is being dialed for the first time.
	Connecting,

	/// The endpoint is taking the stream.
	Live,

	/// The connection failed with `error`, and is being dialed again until it is live.
	Retrying {
		/// What went wrong, without the endpoint's secrets.
		error: Arc<str>,
	},

	/// The endpoint refused the stream, as it does an unknown stream key, or can never take it.
	/// It is not dialed again.
	Failed {
		/// What went wrong, without the endpoint's secrets.
		error: Arc<str>,
		/// Why this destination cannot become live.
		kind: FailureKind,
	},

	/// The broadcast ended.
	Ended,
}

impl State {
	/// Whether the destination is done, so no other state follows.
	pub fn is_final(&self) -> bool {
		matches!(self, Self::Failed { .. } | Self::Ended)
	}

	/// Classify a closed session only while its broadcast is still active.
	fn after_session(
		endpoint: &Endpoint,
		ended: Result<(), Failure>,
		took: bool,
		proven: impl FnOnce() -> bool,
	) -> Self {
		let failure = match ended {
			Err(failure) => failure,
			Ok(()) if took => Failure::Lost("the server closed the connection".into()),
			Ok(()) => Failure::Rejected("the server closed the stream without taking any of it".into()),
		};
		let (error, kind, refused) = match failure {
			Failure::Permanent { error, kind } => (error, kind, true),
			// A server may still hold the session that dropped, and refuse a second one until
			// it notices, so a key it took once is worth dialing again.
			Failure::Rejected(error) => (error, FailureKind::Rejected, !proven()),
			Failure::Lost(error) => (error, FailureKind::Rejected, false),
		};
		let error = endpoint.redact(error).into();
		if refused {
			Self::Failed { error, kind }
		} else {
			Self::Retrying { error }
		}
	}
}

/// The pure state carried by one destination across sessions.
///
/// Async I/O stays in [`Driver`]. This reducer owns the transitions that a model can explore
/// without sockets, including the fact that a destination which has delivered once retries a
/// later refusal instead of becoming permanently failed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(test, derive(Hash))]
struct DriverState<C = Box<Catalog>> {
	/// Latest unseen snapshot, coalesced by Follow while the destination backs off.
	pending: Option<C>,
	state: State,
	proven: bool,
	draining: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CatalogDecision<C> {
	Apply(C),
	Wait,
	Dial,
	Ended,
}

impl<C> DriverState<C> {
	fn live(&mut self) {
		self.state = State::Live;
		self.proven = true;
	}

	fn finish(
		&mut self,
		endpoint: &Endpoint,
		ended: Result<(), Failure>,
		took: bool,
		previously_proven: bool,
	) -> State {
		self.proven |= took || previously_proven;
		self.state = State::after_session(endpoint, ended, took, || self.proven);
		self.state.clone()
	}

	fn end(&mut self) {
		self.state = State::Ended;
	}

	fn drain(&mut self) {
		self.draining = true;
	}

	/// A finished catalog still has a WHIP session to drain.
	fn hangup(&self, whip: bool) -> Hangup {
		match (whip, self.draining) {
			(false, _) => Hangup::Close,
			(true, true) => Hangup::Await,
			(true, false) => Hangup::FinishAndAwait,
		}
	}

	fn catalog(&mut self, complete: impl FnOnce() -> bool) -> CatalogDecision<C> {
		if self.draining {
			CatalogDecision::Ended
		} else if let Some(pending) = self.pending.take() {
			CatalogDecision::Apply(pending)
		} else if complete() {
			CatalogDecision::Dial
		} else {
			CatalogDecision::Wait
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hangup {
	Close,
	FinishAndAwait,
	Await,
}

/// What a destination has taken since it was added, across redials.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Stats {
	/// Media bytes, before the protocol's own framing.
	pub bytes: u64,

	/// Media frames, audio and video.
	pub frames: u64,
}

/// A destination being sent a broadcast, until this drops.
///
/// Dropping it hangs up where the stream stands: the connection to an RTMP server closes, and a WHIP
/// endpoint is told its session is over, in the background for up to five seconds. To let the
/// endpoint have the end of a broadcast that finished, wait until it is [`closed`](Self::closed)
/// first.
pub struct Destination {
	state: kio::Consumer<State>,
	registry: stats::Registry,
	/// The last state [`Self::poll_next`] returned.
	seen: Option<State>,
}

impl Destination {
	pub(crate) fn spawn(egress: &Egress, target: Target) -> Self {
		let (driver, destination) = Driver::new(egress, target);
		let active = egress.drivers.consume();
		tokio::spawn(async move {
			driver.run().await;
			drop(active);
		});
		destination
	}

	/// What it is doing now.
	pub fn state(&self) -> State {
		self.state.read().clone()
	}

	/// What it has taken so far, as of the last second.
	pub fn stats(&self) -> Stats {
		taken(&self.registry)
	}

	/// The current [`State`], then each new one, skipping any replaced before it was read. `None`
	/// after a [final](State::is_final) one.
	pub fn poll_next(&mut self, waiter: &kio::Waiter) -> Poll<Option<State>> {
		if self.seen.as_ref().is_some_and(State::is_final) {
			return Poll::Ready(None);
		}
		let next = self
			.state
			.poll(waiter, |state| match self.seen.as_ref() == Some(&**state) {
				true => Poll::Pending,
				false => Poll::Ready(State::clone(state)),
			});
		next.map(|next| {
			let state = next.ok()?;
			self.seen = Some(state.clone());
			Some(state)
		})
	}

	/// Wait for [`Self::poll_next`].
	pub async fn next(&mut self) -> Option<State> {
		kio::wait(|waiter| self.poll_next(waiter)).await
	}

	/// Wait for its [final](State::is_final) state.
	///
	/// A stalled endpoint can keep the end of a broadcast waiting briefly, so bound this when
	/// ending one.
	pub async fn closed(&self) -> State {
		let last = kio::wait(|waiter| {
			self.state.poll(waiter, |state| match state.is_final() {
				true => Poll::Ready(State::clone(state)),
				false => Poll::Pending,
			})
		});
		last.await.unwrap_or_else(|state| State::clone(&state))
	}
}

/// Sends the broadcast to one endpoint, until its [`Destination`] drops.
struct Driver {
	dialer: Dialer,
	/// The origin, every read through it counted by `registry`.
	reader: origin::Consumer,
	/// The same origin, uncounted.
	origin: origin::Consumer,
	follow: Arc<Follow>,
	proven: Arc<Proven>,
	target: Target,
	registry: stats::Registry,
	/// Read by the [`Destination`] alone, so it has no consumer once that drops.
	state: kio::Producer<State>,
	machine: DriverState,
	/// The last listing taken from `follow`.
	seen: u64,
	view: Option<View>,
	/// The session open now, if any.
	publish: Option<Publish>,
	/// The first frame delivered by the session currently open.
	live_since: Option<kio::clock::Instant>,
}

/// One session, from dialing it until it closes.
type Publish = Pin<Box<dyn Future<Output = Result<(), Failure>> + Send>>;

/// A catalog of the renditions one endpoint takes, in a broadcast of its own that only it reads.
///
/// Neither protocol's client takes a selection, so this narrows what they see. It carries no
/// media: each rendition names the broadcast that has it.
struct View {
	broadcast: broadcast::Producer,
	catalog: catalog::Producer,
	path: moq_net::Path,
}

impl Driver {
	fn new(egress: &Egress, target: Target) -> (Self, Destination) {
		let state = kio::Producer::new(State::default());
		let consumer = state.consume();
		// Counts what this destination alone reads, whichever protocol reads it.
		let registry = stats::Registry::aggregate(stats::Config::default());
		let session = registry.tier(stats::Tier::default());
		let driver = Self {
			dialer: egress.dialer.clone(),
			reader: egress
				.origin
				.clone()
				.with_stats(session.session(stats::SessionInfo::new(moq_net::Path::empty()))),
			origin: egress.origin.clone(),
			follow: egress.follow.clone(),
			proven: egress.proven.clone(),
			target,
			registry: registry.clone(),
			state,
			machine: DriverState::default(),
			seen: 0,
			view: None,
			publish: None,
			live_since: None,
		};
		(
			driver,
			Destination {
				state: consumer,
				registry,
				seen: None,
			},
		)
	}

	fn publish(&self) -> Publish {
		let view = self.view.as_ref().expect("dial only a complete view");
		let (dialer, endpoint) = (self.dialer.clone(), self.target.endpoint.clone());
		let source = Source::new(self.reader.clone(), view.broadcast.consume());
		Box::pin(async move { dialer.publish(&endpoint, source).await })
	}

	async fn run(mut self) {
		let state = self.state.clone();
		let last = tokio::select! {
			// First, so what ends along with the destination is not taken for the stream's end.
			biased;
			_ = state.wanted_changed(true) => None,
			last = self.drive(Self::publish) => Some(last),
		};
		match last {
			Some(last) => self.set(last),
			None => self.hang_up().await,
		}
	}

	/// End the session open now, whose endpoint nobody sends to any more.
	async fn hang_up(mut self) {
		// Before anything waits, as the endpoint may be added again already.
		self.proven
			.check(&self.target.endpoint, taken(&self.registry).frames > 0);
		// An RTMP server sees the connection close. A WHIP endpoint sees packets stop, and holds the
		// session until it times out unless told, which its client does once it has nothing to send.
		let action = self
			.machine
			.hangup(matches!(self.target.endpoint.0, Protocol::Whip { .. }));
		if action != Hangup::Close {
			if action == Hangup::FinishAndAwait
				&& let Some(view) = self.view.as_mut()
			{
				let _ = view.catalog.mutate(|listed| *listed = Catalog::default(), None);
				let _ = view.catalog.finish();
			}
			if let Some(publish) = self.publish.take()
				&& let Ok(Err(failure)) = kio::clock::timeout(HANG_UP, publish).await
			{
				let error = match failure {
					Failure::Permanent { error, .. } | Failure::Rejected(error) | Failure::Lost(error) => error,
				};
				let error = self.target.endpoint.redact(error);
				tracing::debug!(endpoint = %self.target.endpoint, error, "a removed destination did not end cleanly");
			}
		}
	}

	/// Dial until the broadcast ends or the endpoint refuses it, returning which.
	async fn drive(&mut self, mut publish: impl FnMut(&Self) -> Publish) -> State {
		let mut failures = 0u32;
		loop {
			if !self.listed().await {
				return State::Ended;
			}
			if failures == 0 {
				self.set(State::Connecting);
			}

			let before = taken(&self.registry).frames;
			self.live_since = None;
			self.publish = Some(publish(self));
			let ended = self.session(before).await;
			self.publish = None;
			let took = taken(&self.registry).frames > before;
			let proven = self.proven.check(&self.target.endpoint, took);
			if self.follow.is_ended() {
				self.machine.end();
				return self.machine.state.clone();
			}

			let endpoint = &self.target.endpoint;
			let next = self.machine.finish(endpoint, ended, took, proven);
			let error = match &next {
				State::Retrying { error } => error,
				State::Failed { error, .. } => {
					tracing::warn!(%endpoint, %error, "a destination refused the stream");
					return next;
				}
				_ => unreachable!("a closed session either failed or will retry"),
			};

			if self
				.live_since
				.take()
				.is_some_and(|since| kio::clock::now() >= since.saturating_add(self.dialer.backoff.max))
			{
				failures = 0;
			}
			failures = failures.saturating_add(1);
			let delay = self.dialer.backoff.delay(failures);
			tracing::warn!(%endpoint, %error, ?delay, "a destination dropped; redialing");
			self.set(next);
			tokio::select! {
				() = kio::clock::sleep(delay) => {}
				() = self.follow.ended() => return State::Ended,
			}
		}
	}

	/// Wait until the broadcast lists every kind of rendition the target takes, or return false
	/// once it ends first.
	async fn listed(&mut self) -> bool {
		loop {
			if let Some(update) = self.follow.pending(&mut self.seen) {
				self.queue(update);
			}
			let decision = self.machine.catalog(|| {
				self.view
					.as_ref()
					.is_some_and(|view| self.target.complete(&view.catalog.snapshot()))
			});
			match decision {
				CatalogDecision::Apply(catalog) => {
					self.list(*catalog);
				}
				CatalogDecision::Dial => return true,
				CatalogDecision::Ended => return false,
				CatalogDecision::Wait => {
					let update = self.follow.next(&mut self.seen).await;
					self.queue(update);
				}
			}
		}
	}

	fn queue(&mut self, update: Update) {
		match update {
			Update::Catalog(catalog) => self.machine.pending = Some(catalog),
			Update::Ended => self.machine.drain(),
		}
	}

	/// Narrow `catalog` to what the target takes, for its session to read.
	fn list(&mut self, mut catalog: Catalog) -> bool {
		self.target.renditions().retain(&mut catalog);
		let listed = match &mut self.view {
			Some(view) if view.catalog.snapshot() == catalog => return false,
			Some(view) => view.catalog.mutate(|listed| *listed = catalog, None),
			None => View::new(catalog, self.follow.view_path.clone()).map(|view| self.view = Some(view)),
		};
		// Only a catalog too large for a frame fails, which the broadcast's own reader refused.
		if let Err(err) = listed {
			tracing::error!(endpoint = %self.target.endpoint, %err, "cannot list a destination's renditions");
		}
		true
	}

	/// Run one connection until it closes, the endpoint stalls, or the broadcast ends.
	///
	/// `before` is how many frames were taken before it.
	async fn session(&mut self, before: u64) -> Result<(), Failure> {
		let origin = self.origin.clone();
		let mut lookup = None;
		let mut monitor = None;
		let mut tick = kio::clock::interval(SAMPLE);
		let started = kio::clock::now();
		let mut ended_at: Option<kio::clock::Instant> = None;
		let mut progress = Progress {
			frames: before,
			video_unacked_since: None,
			audio_unacked_since: None,
		};
		let is_whip = matches!(self.target.endpoint.0, Protocol::Whip { .. });
		loop {
			let resolve = tokio::select! {
				biased;
				result = self.publish.as_mut().expect("opened above") => return result,
				// Discovery can wait on a remote route. Keep polling the publisher and
				// allow a newer catalog to supersede a pending lookup.
				next = async { lookup.as_mut()?.await }, if lookup.is_some() => {
					lookup = None;
					let refreshed = refresh(&mut monitor, next);
					progress.reset(refreshed.reset_video, refreshed.reset_audio);
					continue;
				}
				_ = tick.tick() => {
					let now = kio::clock::now();
					let current = taken(&self.registry).frames;
					let advanced = current > progress.frames;
					if let Some(state) = progress.sample(now, current,
						self.dialer.stall, lookup.is_some(), || moved(&mut monitor))? {
						if state == State::Live && self.live_since.is_none() {
							self.live_since = Some(now);
							self.proven.check(&self.target.endpoint, true);
						}
						self.set(state);
					}
					if is_whip
						&& self.live_since.is_none()
						&& progress.frames == before
						&& now >= started.saturating_add(HANG_UP)
					{
						return Err(Failure::Lost("the endpoint did not start taking the stream".into()));
					}
					if self.machine.draining && advanced {
						ended_at = Some(now);
					}
					if ended_at.is_some_and(|at| now >= at.saturating_add(HANG_UP)) {
						tracing::warn!(endpoint = %self.target.endpoint, "a destination did not drain after the broadcast ended");
						return Err(Failure::Lost("the endpoint did not end the stream".into()));
					}
					// A failed lookup or ended track can recover without another catalog.
					lookup.is_none() && monitor_needs_lookup(
						monitor.as_ref(),
						&self.view.as_ref().expect("opened above").catalog.snapshot(),
						&self.view.as_ref().expect("opened above").path,
					)
				}
				update = self.follow.next(&mut self.seen), if !self.machine.draining => match update {
					Update::Catalog(catalog) => {
						self.list(*catalog)
					}
					Update::Ended => {
						self.machine.drain();
						ended_at = Some(kio::clock::now());
						if let Some(Err(err)) = self.view.as_mut().map(|view| view.catalog.finish()) {
							tracing::error!(endpoint = %self.target.endpoint, %err, "cannot end a destination's catalog");
						}
						continue;
					}
				},
			};
			// Metadata is real demand. Never start an encoder for a dial or a refusal.
			if resolve && (progress.frames > before || self.live_since.is_some()) {
				let view = self.view.as_ref().expect("opened above");
				lookup = Some(Box::pin(media(&origin, view.catalog.snapshot(), view.path.clone())));
			}
		}
	}

	fn set(&mut self, state: State) {
		if state == State::Live {
			self.machine.live();
		} else {
			self.machine.state = state.clone();
		}
		if *self.state.read() != state
			&& let Ok(mut current) = self.state.write()
		{
			*current = state;
		}
	}
}

/// Only count source movement since the last successful sample or track switch.
struct Progress {
	frames: u64,
	video_unacked_since: Option<kio::clock::Instant>,
	audio_unacked_since: Option<kio::clock::Instant>,
}

impl Progress {
	fn reset(&mut self, video: bool, audio: bool) {
		if video {
			self.video_unacked_since = None;
		}
		if audio {
			self.audio_unacked_since = None;
		}
	}

	fn sample(
		&mut self,
		now: kio::clock::Instant,
		frames: u64,
		stall: Duration,
		looking_up: bool,
		moved: impl FnOnce() -> Motion,
	) -> Result<Option<State>, Failure> {
		if frames > self.frames {
			self.frames = frames;
			self.video_unacked_since = None;
			self.audio_unacked_since = None;
			moved();
			return Ok(Some(State::Live));
		}
		if !looking_up {
			let motion = moved();
			if motion.video_ended {
				self.video_unacked_since = None;
			}
			if motion.audio_ended {
				self.audio_unacked_since = None;
			}
			if motion.video {
				self.video_unacked_since.get_or_insert(now);
			}
			if motion.audio {
				self.audio_unacked_since.get_or_insert(now);
			}
			let stalled = [self.video_unacked_since, self.audio_unacked_since]
				.into_iter()
				.flatten()
				.any(|since| now.saturating_duration_since(since) >= stall);
			if stalled {
				return Err(Failure::Lost("the server stopped taking the stream".into()));
			}
		}
		Ok(None)
	}
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Motion {
	video: bool,
	audio: bool,
	video_ended: bool,
	audio_ended: bool,
}

/// What was read through `registry`, by one destination alone.
fn taken(registry: &stats::Registry) -> Stats {
	let mut stats = Stats::default();
	for (_, role, traffic) in registry.snapshot().traffic() {
		if role == stats::Role::Publisher {
			stats.bytes += traffic.bytes;
			stats.frames += traffic.frames;
		}
	}
	stats
}

impl View {
	fn new(catalog: Catalog, path: moq_net::Path) -> moq_mux::Result<Self> {
		let mut info = broadcast::Info::new();
		info.path = path.clone();
		let mut broadcast = info.produce();
		// A catalog given up front is not published until an edit changes it.
		let mut view = catalog::Producer::new(&mut broadcast, catalog::Config::default())?;
		view.mutate(|listed| *listed = catalog, None)?;
		Ok(Self {
			broadcast,
			catalog: view,
			path,
		})
	}
}

/// Observe frame headers independently of the exporter. A socket blocked on a write
/// may never subscribe to a replacement, leaving a passive track handle with no progress.
struct Monitor {
	video: Option<meta::Ordered>,
	audio: Option<meta::Ordered>,
}

async fn media(origin: &origin::Consumer, catalog: Catalog, base: moq_net::Path) -> Option<Monitor> {
	let (video, audio) = tokio::join!(
		kio::clock::timeout(
			LOOKUP,
			media_track(origin.clone(), selected_video(&catalog.video, &base))
		),
		kio::clock::timeout(
			LOOKUP,
			media_track(origin.clone(), selected_audio(&catalog.audio, &base))
		),
	);
	let monitor = Monitor {
		video: video.ok().flatten(),
		audio: audio.ok().flatten(),
	};
	(monitor.video.is_some() || monitor.audio.is_some()).then_some(monitor)
}

async fn media_track(origin: origin::Consumer, selected: Option<(&str, moq_net::Path)>) -> Option<meta::Ordered> {
	let (track, path) = selected?;
	let broadcast = origin.request(path, None).await.ok()?;
	let metadata = broadcast.meta(track).ok()?.unmetered();
	Some(metadata.subscribe(None).await.ok()?.ordered())
}

fn monitor_needs_lookup(monitor: Option<&Monitor>, catalog: &Catalog, base: &moq_net::Path) -> bool {
	let Some(monitor) = monitor else { return true };
	(monitor.video.is_none() && selected_video(&catalog.video, base).is_some())
		|| (monitor.audio.is_none() && selected_audio(&catalog.audio, base).is_some())
}

#[cfg(test)]
fn selected(catalog: &Catalog) -> Option<(&str, moq_net::Path)> {
	selected_video(&catalog.video, &moq_net::Path::empty())
		.or_else(|| selected_audio(&catalog.audio, &moq_net::Path::empty()))
}

fn selected_video<'a>(video: &'a hang::catalog::Video, base: &moq_net::Path) -> Option<(&'a str, moq_net::Path)> {
	let (name, config) = video.enabled().next()?;
	let track = config.track.as_deref().unwrap_or(name);
	let path = base.try_resolve(config.broadcast.as_ref()?)?;
	Some((track, path))
}

fn selected_audio<'a>(audio: &'a hang::catalog::Audio, base: &moq_net::Path) -> Option<(&'a str, moq_net::Path)> {
	let (name, config) = audio.enabled().next()?;
	let track = config.track.as_deref().unwrap_or(name);
	let path = base.try_resolve(config.broadcast.as_ref()?)?;
	Some((track, path))
}

/// Ignore what a replacement already held. An unrelated edit must not erase movement
/// since the last sample, even when the catalog changes more often than we sample.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Refresh {
	changed: bool,
	reset_video: bool,
	reset_audio: bool,
}

fn refresh(monitor: &mut Option<Monitor>, next: Option<Monitor>) -> Refresh {
	let Some(mut next) = next else {
		*monitor = None;
		return Refresh {
			changed: true,
			reset_video: true,
			reset_audio: true,
		};
	};
	let same = |old: &Option<meta::Ordered>, new: &Option<meta::Ordered>| match (old, new) {
		(Some(old), Some(new)) => {
			old.name() == new.name()
				&& old.broadcast().path == new.broadcast().path
				&& old.broadcast().identity == new.broadcast().identity
		}
		(None, None) => true,
		_ => false,
	};
	let (video_same, audio_same) = monitor.as_ref().map_or((false, false), |old| {
		(same(&old.video, &next.video), same(&old.audio, &next.audio))
	});
	let changed = monitor.is_none() || !video_same || !audio_same;
	if changed && let Some(old) = monitor.as_mut() {
		if video_same {
			next.video = old.video.take();
		}
		if audio_same {
			next.audio = old.audio.take();
		}
	}
	if changed {
		// Discard only a replacement subscription's current header. A retained track's
		// pending motion remains evidence for the existing stall window.
		if !video_same {
			moved_track(&mut next.video);
		}
		if !audio_same {
			moved_track(&mut next.audio);
		}
		*monitor = Some(next);
	}
	Refresh {
		changed,
		reset_video: changed && !video_same,
		reset_audio: changed && !audio_same,
	}
}

/// Whether `media` holds anything newer than when this was last asked.
fn moved(media: &mut Option<Monitor>) -> Motion {
	let Some(monitor) = media.as_mut() else {
		return Motion::default();
	};
	let (video, video_ended) = poll_motion(&mut monitor.video);
	let (audio, audio_ended) = poll_motion(&mut monitor.audio);
	if monitor.video.is_none() && monitor.audio.is_none() {
		*media = None;
	}
	Motion {
		video,
		audio,
		video_ended,
		audio_ended,
	}
}

fn moved_track(track: &mut Option<meta::Ordered>) -> bool {
	poll_motion(track).0
}

fn poll_motion(track: &mut Option<meta::Ordered>) -> (bool, bool) {
	let Some(value) = track.as_mut() else {
		return (false, false);
	};
	match value.poll_largest(&kio::Waiter::noop()) {
		Poll::Ready(Some(_)) => (true, false),
		Poll::Pending => (false, false),
		Poll::Ready(None) => {
			*track = None;
			(false, true)
		}
	}
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod model;
