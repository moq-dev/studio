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
	/// Stall detection observes metadata for the highest ranked selected video (otherwise
	/// audio). When encoders run on demand, select one compatible rendition per kind so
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
		let state = kio::Producer::new(State::default());
		let consumer = state.consume();
		// Counts what this destination alone reads, whichever protocol reads it.
		let registry = stats::Registry::aggregate(stats::Config::default());
		let session = registry.tier(stats::Tier::default());
		let driver = Driver {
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
			seen: 0,
			view: None,
			publish: None,
		};
		let active = egress.drivers.consume();
		tokio::spawn(async move {
			driver.run().await;
			drop(active);
		});
		Self {
			state: consumer,
			registry,
			seen: None,
		}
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
	/// An endpoint that stopped reading keeps the end of a broadcast waiting, so bound this when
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
	/// The last listing taken from `follow`.
	seen: u64,
	view: Option<View>,
	/// The session open now, if any.
	publish: Option<Publish>,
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
}

impl Driver {
	async fn run(mut self) {
		let state = self.state.clone();
		let last = tokio::select! {
			// First, so what ends along with the destination is not taken for the stream's end.
			biased;
			_ = state.wanted_changed(true) => None,
			last = self.drive() => Some(last),
		};
		match last {
			Some(last) => self.set(last),
			None => self.hang_up().await,
		}
	}

	/// End the session open now, whose endpoint nobody sends to any more.
	async fn hang_up(mut self) {
		// Before anything waits, as the endpoint may be added again already.
		self.is_proven();
		// An RTMP server sees the connection close. A WHIP endpoint sees packets stop, and holds the
		// session until it times out unless told, which its client does once it has nothing to send.
		if let Protocol::Whip { .. } = self.target.endpoint.0
			&& let Some(publish) = self.publish.take()
			&& let Some(mut view) = self.view.take()
			&& view.catalog.mutate(|listed| *listed = Catalog::default(), None).is_ok()
			&& view.catalog.finish().is_ok()
			&& let Ok(Err(failure)) = kio::clock::timeout(HANG_UP, publish).await
		{
			let error = match failure {
				Failure::Permanent { error, .. } | Failure::Rejected(error) | Failure::Lost(error) => error,
			};
			tracing::debug!(endpoint = %self.target.endpoint, error, "a removed destination did not end cleanly");
		}
	}

	/// Did this destination take media, or do we remember a previous one that did?
	fn is_proven(&self) -> bool {
		self.proven
			.check(&self.target.endpoint, taken(&self.registry).frames > 0)
	}

	/// Dial until the broadcast ends or the endpoint refuses it, returning which.
	async fn drive(&mut self) -> State {
		let mut failures = 0;
		loop {
			if !self.listed().await {
				return State::Ended;
			}
			if failures == 0 {
				self.set(State::Connecting);
			}

			let before = taken(&self.registry).frames;
			let started = kio::clock::now();
			let ended = self.session(before).await;
			self.publish = None;
			let took = taken(&self.registry).frames > before;
			if self.follow.is_ended() {
				return State::Ended;
			}

			let endpoint = &self.target.endpoint;
			let next = State::after_session(endpoint, ended, took, || self.is_proven());
			let error = match &next {
				State::Retrying { error } => error,
				State::Failed { error, .. } => {
					tracing::warn!(%endpoint, %error, "a destination refused the stream");
					return next;
				}
				_ => unreachable!("a closed session either failed or will retry"),
			};

			if started.elapsed() > self.dialer.backoff.max {
				failures = 0;
			}
			failures += 1;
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
			// Take what is already listed, so a redial starts from the current catalog.
			if self
				.view
				.as_ref()
				.is_some_and(|view| self.target.complete(&view.catalog.snapshot()))
			{
				return !self.follow.is_ended();
			}
			match self.follow.next(&mut self.seen).await {
				Update::Catalog(catalog) => self.list(*catalog),
				Update::Ended => return false,
			}
		}
	}

	/// Narrow `catalog` to what the target takes, for its session to read.
	fn list(&mut self, mut catalog: Catalog) {
		self.target.renditions().retain(&mut catalog);
		let listed = match &mut self.view {
			Some(view) => view.catalog.mutate(|listed| *listed = catalog, None),
			None => View::new(catalog).map(|view| self.view = Some(view)),
		};
		// Only a catalog too large for a frame fails, which the broadcast's own reader refused.
		if let Err(err) = listed {
			tracing::error!(endpoint = %self.target.endpoint, %err, "cannot list a destination's renditions");
		}
	}

	/// Run one connection until it closes, the endpoint stalls, or the broadcast ends.
	///
	/// `before` is how many frames were taken before it.
	async fn session(&mut self, before: u64) -> Result<(), Failure> {
		let Some(view) = &self.view else {
			return Err(Failure::Lost("the broadcast lists nothing to send".into()));
		};
		let origin = self.origin.clone();
		let mut lookup = None;
		let mut monitor = None;
		let (dialer, endpoint) = (self.dialer.clone(), self.target.endpoint.clone());
		let source = Source::new(self.reader.clone(), view.broadcast.consume());
		self.publish = Some(Box::pin(async move { dialer.publish(&endpoint, source).await }));

		let mut tick = kio::clock::interval(SAMPLE);
		let mut ended = false;
		let mut progress = Progress {
			frames: before,
			since: kio::clock::now(),
		};
		loop {
			let resolve = tokio::select! {
				biased;
				result = self.publish.as_mut().expect("opened above") => return result,
				// Discovery can wait on a remote route. Keep polling the publisher and
				// allow a newer catalog to supersede a pending lookup.
				next = async { lookup.as_mut()?.await }, if lookup.is_some() => {
					lookup = None;
					if refresh(&mut monitor, next) {
						// Give a replacement a full stall window to start delivering.
						progress.since = kio::clock::now();
					}
					continue;
				}
				_ = tick.tick() => {
					if let Some(state) = progress.sample(kio::clock::now(), taken(&self.registry).frames,
						self.dialer.stall, lookup.is_some(), || moved(&mut monitor))? {
						self.set(state);
					}
					// A failed lookup or ended track can recover without another catalog.
					monitor.is_none() && lookup.is_none()
				}
				update = self.follow.next(&mut self.seen), if !ended => match update {
					Update::Catalog(catalog) => {
						self.list(*catalog);
						true
					}
					Update::Ended => {
						ended = true;
						if let Some(Err(err)) = self.view.as_mut().map(|view| view.catalog.finish()) {
							tracing::error!(endpoint = %self.target.endpoint, %err, "cannot end a destination's catalog");
						}
						continue;
					}
				},
			};
			// Metadata is real demand. Never start an encoder for a dial or a refusal.
			if resolve && progress.frames > before {
				let view = self.view.as_ref().expect("opened above");
				lookup = Some(Box::pin(media(&origin, view.catalog.snapshot())));
			}
		}
	}

	fn set(&self, state: State) {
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
	since: kio::clock::Instant,
}

impl Progress {
	fn sample(
		&mut self,
		now: kio::clock::Instant,
		frames: u64,
		stall: Duration,
		looking_up: bool,
		moved: impl FnOnce() -> bool,
	) -> Result<Option<State>, Failure> {
		if frames > self.frames {
			self.frames = frames;
			self.since = now;
			moved();
			return Ok(Some(State::Live));
		}
		if !looking_up && now.saturating_duration_since(self.since) >= stall && moved() {
			return Err(Failure::Lost("the server stopped taking the stream".into()));
		}
		Ok(None)
	}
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
	fn new(catalog: Catalog) -> moq_mux::Result<Self> {
		let mut broadcast = broadcast::Info::new().produce();
		// A catalog given up front is not published until an edit changes it.
		let mut view = catalog::Producer::new(&mut broadcast, catalog::Config::default())?;
		view.mutate(|listed| *listed = catalog, None)?;
		Ok(Self {
			broadcast,
			catalog: view,
		})
	}
}

/// Observe frame headers independently of the exporter. A socket blocked on a write
/// may never subscribe to a replacement, leaving a passive track handle with no progress.
async fn media(origin: &origin::Consumer, catalog: Catalog) -> Option<meta::Ordered> {
	let (track, path) = selected(&catalog)?;
	let broadcast = origin.request(path, None).await.ok()?;
	let metadata = broadcast.meta(track).ok()?.unmetered();
	Some(metadata.subscribe(None).await.ok()?.ordered())
}

fn selected(catalog: &Catalog) -> Option<(&str, moq_net::Path)> {
	let video =
		(catalog.video.enabled()).map(|(name, config)| (config.track.as_ref().unwrap_or(name), &config.broadcast));
	let audio =
		(catalog.audio.enabled()).map(|(name, config)| (config.track.as_ref().unwrap_or(name), &config.broadcast));
	let (track, broadcast) = video.chain(audio).next()?;
	let path = moq_net::Path::empty().try_resolve(broadcast.as_ref()?)?;
	Some((track, path))
}

/// Ignore what a replacement already held. An unrelated edit must not erase movement
/// since the last sample, even when the catalog changes more often than we sample.
fn refresh(monitor: &mut Option<meta::Ordered>, next: Option<meta::Ordered>) -> bool {
	if let (Some(old), Some(new)) = (&monitor, &next)
		&& old.name() == new.name()
		&& old.broadcast().path == new.broadcast().path
		&& old.broadcast().identity == new.broadcast().identity
	{
		return false;
	}
	*monitor = next;
	moved(monitor);
	monitor.is_some()
}

/// Whether `media` holds anything newer than when this was last asked.
fn moved(media: &mut Option<meta::Ordered>) -> bool {
	let Some(track) = media else { return false };
	match track.poll_largest(&kio::Waiter::noop()) {
		Poll::Ready(Some(_)) => true,
		Poll::Pending => false,
		Poll::Ready(None) => {
			*media = None;
			false
		}
	}
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod model;
