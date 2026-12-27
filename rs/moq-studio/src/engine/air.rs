//! Going live and ending the stream.
//!
//! Off air the studio composes, previews, and records with no relay session
//! that publishes. Going live dials a session to each relay, announces the
//! program's broadcast on them, and opens its encoders; ending the stream
//! ends every track it lists, so each encoder publishes what it holds, and
//! closes the sessions once the relays have the broadcast's tail, as quitting
//! does. Each time on air is a broadcast of its own, with its own instance.
//!
//! Broadcast sources and guests arrive through sessions of their own, which
//! only subscribe, so they are seen off air too.

use super::*;

/// The longest going live waits for a relay to take the session.
const DIAL: Duration = Duration::from_secs(15);

/// Why a go-live the engine's [stop](Engine::stop) overtook failed.
pub(crate) const QUITTING: &str = "the studio is quitting";

/// The portrait picture's renditions' catalog preference: below the
/// landscape ones, the show's main format, as a secondary orientation ranks.
const PORTRAIT_PREFERENCE: i32 = -1;

/// The one audio rendition shared by the private recording and live program.
const AUDIO_TRACK: &str = "audio";

/// Forward one encoded audio group into the live importer.
async fn forward_audio_group(
	group: &mut moq_net::group::Consumer,
	importer: &mut moq_mux::codec::opus::Import,
	stopped: &mut tokio::sync::oneshot::Receiver<()>,
	audio_match: &mut tokio::sync::watch::Receiver<bool>,
	last: &mut Option<moq_net::Timestamp>,
) -> anyhow::Result<AudioForward> {
	let mut forwarded = false;
	loop {
		let frame = tokio::select! {
			_ = &mut *stopped => return Ok(AudioForward::Stopped),
			changed = audio_match.changed() => {
				if changed.is_err() {
					return Ok(AudioForward::Stopped);
				}
				return Ok(AudioForward::Changed);
			}
			frame = group.read_frame() => frame.context("reading audio frame")?,
		};
		let Some(frame) = frame else { break };
		// Legacy audio markers have no payload. They mark a discontinuity and
		// must not be imported as Opus packets.
		if frame.payload.is_empty() {
			continue;
		}
		let frame = hang::container::Frame::decode(frame.payload).context("decoding audio frame")?;
		if frame.payload.is_empty() {
			continue;
		}
		// A fresh subscription can replay the marker or the group that was
		// already forwarded. Keep the importer timeline monotonic across a
		// scene switch instead of letting one stale packet kill live audio.
		if last.is_some_and(|last| frame.timestamp <= last) {
			continue;
		}
		importer
			.decode(frame.payload, Some(frame.timestamp))
			.context("publishing live audio")?;
		*last = Some(frame.timestamp);
		forwarded = true;
	}
	if forwarded {
		importer.cut(None).context("cutting live audio group")?;
	}
	Ok(AudioForward::Group)
}

enum AudioForward {
	Group,
	Changed,
	Stopped,
}

/// Feed the live audio importer from the private recording mix while the two
/// scenes match, or from a local program-mix encoder while they differ.
struct LiveAudio {
	private: moq_net::broadcast::Consumer,
	local: moq_net::broadcast::Producer,
	local_catalog: moq_scene::publish::Catalog,
	program: mix::Pick,
	importer: moq_mux::codec::opus::Import,
	input: moq_audio::encode::Input,
	options: moq_audio::encode::Options,
	audio_match: tokio::sync::watch::Receiver<bool>,
	epoch: Duration,
	rate: u32,
	stopped: tokio::sync::oneshot::Receiver<()>,
}

async fn encode_live_audio(live: LiveAudio) -> anyhow::Result<moq_mux::codec::opus::Import> {
	let LiveAudio {
		private,
		local,
		local_catalog,
		program,
		mut importer,
		input,
		options,
		mut audio_match,
		epoch,
		rate,
		mut stopped,
	} = live;
	let mut matching = *audio_match.borrow();
	let mut last_audio = None;
	loop {
		if matching {
			let mut source = private.track(AUDIO_TRACK)?.subscribe(None).await?;
			loop {
				tokio::select! {
					_ = &mut stopped => return Ok(importer),
					changed = audio_match.changed() => {
						if changed.is_err() {
							return Ok(importer);
						}
						matching = *audio_match.borrow();
						importer.discontinuity()?;
						break;
					}
					group = source.recv_group() => {
						let Some(mut group) = group.context("reading private audio")? else {
							return Ok(importer);
						};
						match forward_audio_group(&mut group, &mut importer, &mut stopped, &mut audio_match, &mut last_audio).await? {
							AudioForward::Group => {}
							AudioForward::Changed => {
								matching = *audio_match.borrow();
								importer.discontinuity()?;
								break;
							}
							AudioForward::Stopped => return Ok(importer),
						}
					}
				}
			}
		} else {
			let mut audio = moq_audio::encode::Producer::new(&local, local_catalog.clone(), input.clone(), &options)?;
			let name = audio.track_name().to_string();
			let mut source = local.consume().track(&name)?.subscribe(None).await?;
			let mut follow = program.follow();
			let encode = tokio::spawn(async move { mix::encode(&mut follow, &mut audio, epoch, rate).await });
			tokio::pin!(encode);
			loop {
				tokio::select! {
					_ = &mut stopped => {
						encode.as_mut().abort();
						let _ = encode.as_mut().await;
						return Ok(importer);
					}
					changed = audio_match.changed() => {
						if changed.is_err() {
							encode.as_mut().abort();
							let _ = encode.as_mut().await;
							return Ok(importer);
						}
						matching = *audio_match.borrow();
						encode.as_mut().abort();
						let _ = encode.as_mut().await;
						importer.discontinuity()?;
						break;
					}
					encoded = &mut encode => {
						encoded.context("encoding live audio")??;
						return Ok(importer);
					}
					group = source.recv_group() => {
						let Some(mut group) = group.context("reading local audio")? else {
							encode.as_mut().abort();
							let _ = encode.as_mut().await;
							return Ok(importer);
						};
						match forward_audio_group(&mut group, &mut importer, &mut stopped, &mut audio_match, &mut last_audio).await? {
							AudioForward::Group => {}
							AudioForward::Changed => {
								matching = *audio_match.borrow();
								encode.as_mut().abort();
								let _ = encode.as_mut().await;
								importer.discontinuity()?;
								break;
							}
							AudioForward::Stopped => {
								encode.as_mut().abort();
								let _ = encode.as_mut().await;
								return Ok(importer);
							}
						}
					}
				}
			}
		}
	}
}

/// Where the program goes live.
#[derive(Clone)]
pub struct Destination {
	/// The relays to publish to, the preferred first. Their clients are the
	/// show's, which outlive the stream, so going live again dials from them.
	pub relays: Vec<Relay>,
	/// The broadcast path on them.
	pub broadcast: String,
	/// Whether the program video's canvas size is copied and encoded only
	/// while someone watches it, rather than all the time. The half size
	/// always is.
	pub on_demand: bool,
	/// The RTMP and WHIP servers to send to beside the relays. One that fails
	/// never keeps the program from going live.
	pub outputs: Vec<Output>,
}

/// Whether the program is on air.
#[derive(Clone, Debug, PartialEq)]
pub enum OnAir {
	Off,
	/// Dialing the relays and opening the encoders.
	Starting,
	Live(Live),
	/// Handing the relays the broadcast's tail.
	Ending,
}

impl OnAir {
	/// The stream on air, if it is.
	pub fn live(&self) -> Option<&Live> {
		match self {
			Self::Live(live) => Some(live),
			_ => None,
		}
	}
}

/// The stream on air.
#[derive(Clone, Debug, PartialEq)]
pub struct Live {
	/// The broadcast path on the relays.
	pub path: String,
	/// Whether the canvas size encodes only while someone watches.
	pub on_demand: bool,
	/// When it went live.
	pub since: Instant,
	/// Each relay's endpoint without its routing path, the preferred first. This
	/// is safe to show in the LIVE tooltip.
	pub relays: Vec<String>,
	/// Each relay's redacted URL, including its routing path, the preferred
	/// first. These are shown only in the LIVE popover and copied with the
	/// broadcast path.
	pub addresses: Vec<String>,
}

/// A stream that has gone off air.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aired {
	/// When it went live.
	pub since: Instant,
	/// How long it was on air, until END STREAM.
	pub lasted: Duration,
}

/// The engine's stream.
pub(super) enum Slot {
	Off,
	Starting,
	Live(Box<Air>),
	Ending,
}

/// A stream on air: the sessions publishing it and what its broadcast lists
/// beside the video, which the program clock encodes ([`Lines`]).
pub(super) struct Air {
	live: Live,
	/// A session to each relay, which reconnects on its own. Their clients
	/// are the show's, which its watching sessions and the next stream share.
	connections: Vec<moq_tokio::Connecting>,
	/// The program's broadcast, which closes once dropped.
	publication: moq_net::origin::Route,
	catalog: moq_scene::publish::Catalog,
	/// Ends the program audio, which then finishes its track.
	audio_stop: tokio::sync::oneshot::Sender<()>,
	audio: tokio::task::JoinHandle<()>,
	/// Its audio's claim on the connection's bandwidth, which it does not
	/// follow: Opus at this rate is never what congests the uplink. Listed
	/// under its track's name in [`Stats::grants`].
	_audio_grant: bandwidth::Reservation,
	audio_track: String,
	/// The servers it goes out on beside the relays, until it ends.
	outputs: Option<outputs::Outputs>,
	/// Where the broadcasts are announced, which the sessions publish.
	_origin: moq_net::origin::Producer,
}

impl Drop for Air {
	fn drop(&mut self) {
		self.publication.broadcast().close();
		// Already over once landed. Otherwise its end was cut short, such as by
		// quitting's bound, and nothing is left to wait for either.
		self.audio.abort();
		for connection in &self.connections {
			connection.abort(moq_net::Error::Session(moq_net::SessionError::Cancel));
		}
	}
}

/// How far a go-live has come, where a test can stop the studio.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Stage {
	/// A relay took the session.
	Dialed,
	/// The program's encoders opened.
	Opened,
	/// The broadcast is announced.
	Announced,
	/// Everything started, short of the engine saying it is live.
	Lifted,
}

/// Called at each [`Stage`] of a go-live.
#[cfg(test)]
pub(super) type Lifting = Box<dyn FnMut(Stage) + Send>;

/// What a go-live owns until its encoders, audio, and announcement all
/// succeed. Dropping it rolls every partial setup back, including grants and
/// encoder threads.
pub(super) struct LiftScope {
	main: Option<Line>,
	shared: Option<Shared>,
	audio_track: Option<String>,
	pub(super) audio: Option<tokio::task::JoinHandle<()>>,
	forced: Option<Arc<AtomicBool>>,
	stats: Arc<Stats>,
}

impl LiftScope {
	#[cfg(test)]
	pub(super) async fn open(renditions: Renditions, canvas: Canvas) -> anyhow::Result<Self> {
		let stats = renditions.stats.clone();
		let main = Line::open(renditions, canvas).await;
		if main.ladder.is_none() {
			let err = stats
				.video
				.error()
				.unwrap_or_else(|| "the canvas encoder did not open".into());
			main.end().join();
			anyhow::bail!(err);
		}
		Ok(Self::new(main, stats))
	}

	fn new(main: Line, stats: Arc<Stats>) -> Self {
		Self {
			main: Some(main),
			shared: None,
			audio_track: None,
			audio: None,
			forced: None,
			stats,
		}
	}

	fn force(&mut self, renditions: &Renditions) {
		renditions.set_forced(true);
		self.forced = Some(renditions.forced.clone());
	}

	pub(super) fn register_audio(&mut self, track: String, grant: bandwidth::Consumer) {
		self.stats.grants.lock().unwrap().insert(track.clone(), grant);
		self.audio_track = Some(track);
	}

	fn commit(mut self) -> (Line, Shared, String, tokio::task::JoinHandle<()>) {
		// The successful lift transfers the encoder hold to the live line. Keep
		// the flag alive after this scope is consumed so `Drop` cannot clear it.
		self.forced.take();
		(
			self.main.take().expect("lift has a main line"),
			self.shared.take().expect("lift has a shared line"),
			self.audio_track.take().expect("lift registered audio"),
			self.audio.take().expect("lift started audio"),
		)
	}
}

impl Drop for LiftScope {
	fn drop(&mut self) {
		if let Some(forced) = &self.forced {
			forced.store(false, Ordering::Relaxed);
		}
		if let Some(audio) = &self.audio {
			audio.abort();
		}
		if let Some(track) = &self.audio_track {
			self.stats.grants.lock().unwrap().remove(track);
		}
		if let Some(shared) = self.shared.take() {
			let _ = shared.end(&self.stats);
		}
		if let Some(main) = self.main.take() {
			main.end().join();
		}
	}
}

/// What the program clock feeds while on air.
pub(super) struct Lines {
	/// The program's.
	pub main: Line,
	/// The full-size track attached to the private program encoder. It shares
	/// encoded frames with a local recording and disables only its relay output
	/// when the uplink grant cannot fund it.
	pub shared: Option<Shared>,
	/// The portrait picture's, while the show goes out in both: renditions in
	/// the program's broadcast and catalog beside the landscape ones, ranked
	/// below them, so a player picks by its viewport's orientation and one
	/// without a viewport takes landscape.
	pub portrait: Option<Line>,
	/// The encoders the servers beside the relays take, which their own thread
	/// opens and ends.
	pub outputs: Arc<outputs::Feeding>,
}

pub(super) struct Shared {
	control: EncoderControl,
	private: Renditions,
	/// The live allocator, retained separately from the private recording's
	/// unlimited allocator for canvas rollovers.
	bandwidth: bandwidth::Allocator,
	broadcast: moq_net::broadcast::Producer,
	catalog: moq_scene::publish::Catalog,
	id: u64,
	priority: i8,
	gate: Gate,
	on_demand: bool,
	enabled: bool,
	grant: String,
	active: bool,
	bitrate: Option<bandwidth::Rate>,
	half_ceiling: Option<bandwidth::Rate>,
	has_half: bool,
	retry_requested: bool,
}

impl Shared {
	fn rollover(&mut self, control: EncoderControl) -> anyhow::Result<()> {
		let old = self.control.clone();
		let old_id = self.id;
		let old_grant = self.grant.clone();
		let _ = old.send(EncoderCommand::Detach { id: old_id, done: None });
		self.private.stats.grants.lock().unwrap().remove(&old_grant);

		let config = control.config.clone();
		let reserved = self.catalog.reserve().with_interval(config.effective_join());
		let suffix = moq_scene::publish::suffix(&control.video.codec)?;
		let info = reserved
			.track_info(self.priority)
			.with_refresh(moq_net::track::Refresh::default().with_ratio(ladder::REFRESH));
		let track = self.broadcast.unique_track(suffix, info);
		let producer = moq_video::encode::Publisher::new(track.clone(), reserved, control.video.clone())?;
		let size = config.size();
		let lower = ladder::sizes(size)
			.get(1)
			.map(|size| ladder::ceiling(*size, config.framerate));
		let gate = Gate::new(
			&self.bandwidth,
			track.demand(),
			ladder::ceiling(size, config.framerate),
			lower,
			false,
		);
		let grant = track.name().to_string();
		self.private
			.stats
			.grants
			.lock()
			.unwrap()
			.insert(grant.clone(), gate.grant());
		let id = next_shared_output();
		control.send(EncoderCommand::Attach {
			id,
			producer: Box::new(producer),
			demand: track.demand(),
			opened: None,
		})?;
		self.control = control;
		self.id = id;
		self.gate = gate;
		self.grant = grant;
		self.enabled = false;
		self.active = true;
		self.bitrate = None;
		self.half_ceiling = lower;
		self.has_half = lower.is_some();
		self.retry_requested = false;
		Ok(())
	}

	fn feed(&mut self) {
		if !self.active {
			return;
		}
		let recording = self.private.recording_watched.load(Ordering::Acquire);
		let watched = self.gate.watched();
		if !self.control.alive() {
			let current = self.private.control();
			if current
				.as_ref()
				.is_none_or(|control| control.generation == self.control.generation)
			{
				self.private.set_control(None);
			}
		}
		if self.private.control().is_none() {
			if (recording || watched) && !self.retry_requested {
				self.private.request_retry();
				self.retry_requested = true;
			} else if !recording && !watched {
				self.retry_requested = false;
			}
		} else {
			self.retry_requested = false;
		}
		if let Some(control) = self.private.control()
			&& control.generation != self.control.generation
			&& let Err(err) = self.rollover(control)
		{
			tracing::warn!(%err, "cannot attach the resized live program track");
			self.private.set_forced(false);
			self.active = false;
			return;
		}
		// A live full-size output is an additional subscriber of the private
		// encoder. On-demand destinations should open it only for a viewer. A
		// regular destination keeps it running while it is live.
		self.private.set_forced(!self.on_demand || watched);
		self.private.stats.live_watched.store(watched, Ordering::Release);
		if watched && self.private.control().is_none() {
			self.private.request_retry();
		}
		let step = self.gate.step();
		let bitrate = (!recording).then_some(step).and_then(|step| match step {
			Step::Encode(rate) => Some(rate),
			Step::Idle | Step::Disabled => None,
		});
		if bitrate != self.bitrate {
			if let Err(err) = self.control.send(EncoderCommand::SetBitrate { bitrate }) {
				tracing::warn!(%err, "the shared program encoder stopped");
			}
			self.bitrate = bitrate;
		}
		// Idle means that no viewer is reading yet. Keep the rendition listed so
		// the first viewer can select it. Disable it only when the grant makes it
		// unusable and viewers should move to the half-size rung.
		// Recording keeps the private encoder at full quality, but the relay
		// output still follows the normal hysteresis and probing policy. When
		// there is no half-size rung, Gate::new has no lower boundary and this
		// remains enabled at every grant.
		let enabled = step != Step::Disabled || !self.has_half;
		let cut = enabled && !self.enabled && matches!(step, Step::Encode(_));
		if enabled != self.enabled || cut {
			if let Err(err) = self.control.send(EncoderCommand::SetOutput {
				id: self.id,
				enabled,
				cut,
			}) {
				tracing::warn!(%err, "the shared program encoder stopped");
			}
			self.enabled = enabled;
		}
	}

	fn end(mut self, stats: &Stats) -> Option<tokio::sync::oneshot::Receiver<anyhow::Result<()>>> {
		let (done, reply) = tokio::sync::oneshot::channel();
		let sent = self
			.control
			.send(EncoderCommand::Detach {
				id: self.id,
				done: Some(done),
			})
			.is_ok();
		self.private.set_forced(false);
		stats.grants.lock().unwrap().remove(&self.grant);
		stats.live_watched.store(false, Ordering::Release);
		self.active = false;
		sent.then_some(reply)
	}
}

impl Lines {
	/// Start the portrait picture's line at `canvas`, reporting in `video`,
	/// or end it with `None`, handing back what it leaves running. Its
	/// encoders are probed for on its first feed, off the program clock.
	pub fn set_portrait(&mut self, canvas: Option<Canvas>, video: impl FnOnce() -> Arc<VideoStats>) -> Option<Ended> {
		match canvas {
			None => self.portrait.take().map(Line::end),
			Some(_) if self.portrait.is_some() => None,
			Some(canvas) => {
				let renditions = Renditions {
					video: video(),
					preference: PORTRAIT_PREFERENCE,
					purpose: Purpose::Published,
					..self.main.renditions.clone()
				};
				self.portrait = Some(Line::new(renditions, canvas, None, false));
				None
			}
		}
	}

	/// Stop handing every line frames, so each encode thread publishes what
	/// it holds and finishes its track.
	pub fn end(self) -> Ending {
		let stats = self.main.renditions.stats.clone();
		let mut main = self.main.end();
		if let Some(shared) = self.shared
			&& let Some(detached) = shared.end(&stats)
		{
			main.detached.push(detached);
		}
		let mut ended = vec![main];
		ended.extend(self.portrait.map(Line::end));
		ended
	}

	/// Advance the attached full-size track's grant state before the private
	/// program line queues the encoded frame.
	pub fn feed_shared(&mut self) {
		if let Some(shared) = &mut self.shared {
			let has_half = self.main.has_role(Role::Half);
			if has_half != shared.has_half {
				if has_half {
					shared.gate.set_lower(shared.half_ceiling);
				} else {
					shared.gate.alone();
				}
				shared.has_half = has_half;
			}
		}
		if let Some(shared) = &mut self.shared {
			shared.feed();
		}
	}
}

/// What ending a stream leaves running, to wait on before the sessions close.
type Ending = Vec<Ended>;

/// What the program clock takes from going live and gives back on ending,
/// at its next tick.
#[derive(Default)]
pub(super) struct Handoff {
	start: Option<Lines>,
	end: Option<tokio::sync::oneshot::Sender<Ending>>,
	/// Set once the program clock stops, after which nothing is taken.
	closed: bool,
}

impl Handoff {
	/// What to start and whether to end, this tick.
	pub fn take(&mut self) -> (Option<Lines>, Option<tokio::sync::oneshot::Sender<Ending>>) {
		(self.start.take(), self.end.take())
	}

	/// Take nothing more, handing back what was waiting.
	pub fn close(&mut self) -> (Option<Lines>, Option<tokio::sync::oneshot::Sender<Ending>>) {
		self.closed = true;
		self.take()
	}
}

/// A session to a relay that only subscribes.
pub(super) struct Watch {
	pub(super) connection: moq_tokio::Connecting,
	pub(super) client: moq_tokio::Client,
	pub(super) link: health::Link,
}

/// Dial a session to each of `relays` that publishes what `origin` announces,
/// such as the broadcast at `path`, with each one's link.
pub(super) fn publish(
	relays: Vec<Relay>,
	origin: &moq_net::origin::Producer,
	path: &moq_net::Path,
) -> (Vec<moq_tokio::Connecting>, Vec<health::Link>) {
	relays
		.into_iter()
		.map(|Relay { client, url }| {
			tracing::info!(url = %moq_tokio::RedactedUrl::new(&url), broadcast = %path, "going live");
			let endpoint = endpoint(&url);
			let connection = client.with_publisher(origin).connect(url);
			let monitor = connection.monitor();
			health::report_failed_dial("going live", endpoint.clone(), monitor.clone());
			(connection, health::Link { endpoint, monitor })
		})
		.unzip()
}

/// Dial a session to each of `relays` that only subscribes, into
/// `subscribe`, the first relay's routes preferred.
pub(super) fn subscribe(relays: &[Relay], subscribe: &moq_net::origin::Producer) -> Vec<Watch> {
	relays
		.iter()
		.enumerate()
		.map(|(rank, relay)| {
			// The first relay's route to a broadcast wins while it has one,
			// whether it carries the same instance as the failover's or another.
			let priority = match rank {
				0 => moq_net::origin::Priority::default(),
				_ => moq_net::origin::Priority::new(-1),
			};
			let subscribe = subscribe.clone().with_priority(priority);
			let connection = relay
				.client
				.clone()
				.with_subscriber(subscribe)
				.connect(relay.url.clone());
			let link = health::Link {
				endpoint: endpoint(&relay.url),
				monitor: connection.monitor(),
			};
			health::report_failed_dial("watching", link.endpoint.clone(), link.monitor.clone());
			Watch {
				connection,
				client: relay.client.clone(),
				link,
			}
		})
		.collect()
}

/// Close each of `connections` once its relay has what it was sent, bounded
/// at [`CLOSE`]. Their clients stay open: the show's watching sessions share
/// them, and its endpoint, still running, sends each close to the relay.
pub(super) async fn close(connections: &[moq_tokio::Connecting]) -> anyhow::Result<()> {
	let mut closing = tokio::task::JoinSet::new();
	for connection in connections {
		let connection = connection.clone();
		closing.spawn(async move { connection.close().await });
	}
	let drained = kio::clock::timeout(CLOSE, closing.join_all())
		.await
		.map_err(|_| anyhow::anyhow!("the relays did not take the stream's end within {CLOSE:?}"))?;
	for drained in drained {
		drained.context("a relay session closed without taking the stream's end")?;
	}
	Ok(())
}

impl Engine {
	/// Whether the program is on air.
	pub fn on_air(&self) -> OnAir {
		self.on_air.borrow().clone()
	}

	/// The last stream to go off air, kept as it ends rather than as the
	/// window sees it, since hotkeys go live and end while it draws nothing.
	pub fn aired(&self) -> Option<Aired> {
		*self.aired.lock().unwrap()
	}

	/// Whether the program is on air, as it changes.
	pub fn on_air_changes(&self) -> tokio::sync::watch::Receiver<OnAir> {
		self.on_air.subscribe()
	}

	/// The GPU the program is drawn on, which going live's encoder check
	/// times encoders on.
	pub fn gpu(&self) -> &Gpu {
		&self.gpu
	}

	/// Move the stream to `slot`, and say so.
	fn set_air(&self, slot: &mut Slot, to: Slot) {
		let on_air = match &to {
			Slot::Off => OnAir::Off,
			Slot::Starting => OnAir::Starting,
			Slot::Live(air) => OnAir::Live(air.live.clone()),
			Slot::Ending => OnAir::Ending,
		};
		*slot = to;
		self.on_air.send_replace(on_air);
	}

	/// Go live to `destination`: dial each relay, failing with why when none
	/// takes the session, then open the program's encoders and announce its
	/// broadcast. The program audio
	/// follows the audio scene on program, and guests' return feeds show the
	/// program from now on.
	///
	/// Fails if the engine [stops](Self::stop) first, giving up a dial and
	/// taking down whatever has started.
	///
	/// Call inside the tokio runtime that serves the relay connections.
	pub async fn go_live(&self, destination: Destination) -> anyhow::Result<()> {
		{
			let mut slot = self.air.lock().unwrap();
			match &*slot {
				Slot::Off => {}
				Slot::Starting => anyhow::bail!("already going live"),
				Slot::Live(_) => anyhow::bail!("already live"),
				Slot::Ending => anyhow::bail!("the last stream is still ending"),
			}
			anyhow::ensure!(!self.is_stopped(), QUITTING);
			self.set_air(&mut slot, Slot::Starting);
		}
		let lifted = self.lift(destination).await;
		let overtaken = {
			let mut slot = self.air.lock().unwrap();
			match lifted {
				Ok(air) if !self.is_stopped() => {
					self.set_air(&mut slot, Slot::Live(Box::new(air)));
					return Ok(());
				}
				// Ending rather than off until it is down, which a close waits
				// out.
				Ok(air) => {
					self.set_air(&mut slot, Slot::Ending);
					air
				}
				Err(err) => {
					self.set_air(&mut slot, Slot::Off);
					return Err(err);
				}
			}
		};
		if let Err(err) = self.take_down(overtaken).await {
			tracing::warn!(error = format!("{err:#}"), "quitting cut a stream going live");
		}
		anyhow::bail!(QUITTING)
	}

	/// Tell the test driving this go-live it has come to `stage`.
	#[cfg(test)]
	fn reached(&self, stage: Stage) {
		if let Some(lifting) = &mut *self.lifting.lock().unwrap() {
			lifting(stage);
		}
	}

	/// Dial `destination`'s relays and start the stream on them.
	async fn lift(&self, destination: Destination) -> anyhow::Result<Air> {
		let Destination {
			relays,
			broadcast,
			on_demand,
			outputs,
		} = destination;
		anyhow::ensure!(!relays.is_empty(), "no relay to go live on");
		let path =
			moq_net::Path::new(broadcast.as_str()).with_context(|| format!("cannot publish at `{broadcast}`"))?;
		let origin = moq_tokio::origin::spawn();
		let display_relays = relays.iter().map(|relay| endpoint(&relay.url)).collect();
		let addresses = relays
			.iter()
			.map(|relay| moq_tokio::RedactedUrl::new(&relay.url).to_string())
			.collect();
		let (connections, links) = publish(relays, &origin, &path);
		dial(&connections, &links, self.stopped_changes()).await?;
		#[cfg(test)]
		self.reached(Stage::Dialed);
		// Before the encoders, whose opening nothing cuts short.
		anyhow::ensure!(!self.is_stopped(), QUITTING);

		// Reserve on every relay so each link probes for its tracks. A track
		// follows the lowest grant among the relays reading it. The catalog
		// claims nothing itself, which would count each track twice.
		let bandwidth = match connections.as_slice() {
			[connection] => connection.allocator(),
			connections => bandwidth::Allocator::lowest(connections.iter().map(moq_tokio::Connecting::allocator)),
		};
		let publication = origin
			.route(&path, moq_net::origin::RouteOptions::hidden())
			.context("cannot create the broadcast")?;
		let mut broadcast = publication.broadcast().clone();
		let config = moq_mux::catalog::Config::default()
			.with_catalog(Default::default())
			.with_clock(self.program.clock.clone());
		let catalog = moq_scene::publish::Catalog::new(&mut broadcast, config)?;
		// Held until the video and audio are listed, so the first catalog
		// carries both.
		let reserved = catalog.reserve();
		let renditions = Renditions {
			gpu: self.gpu.clone(),
			broadcast: broadcast.clone(),
			catalog: catalog.clone(),
			record: false,
			purpose: Purpose::PublishedShared,
			bandwidth: bandwidth.clone(),
			on_demand,
			live: true,
			stats: self.stats.clone(),
			video: self.stats.video.clone(),
			preference: 0,
			control: Arc::default(),
			control_ready: tokio::sync::watch::Sender::new(None),
			startup_error: Arc::default(),
			forced: Arc::default(),
			generation: Arc::default(),
			recording_watched: self.program.recording_video.recording_watched.clone(),
			retry: Arc::default(),
			video_failed: kio::Producer::default(),
		};
		// Probe the live catalog's full and half renditions. The full-size
		// rendition is attached to the already-running private program encoder,
		// while the half-size rung keeps its own grant for slow viewers.
		let canvas = self.state.lock().unwrap().compositor.canvas();
		let mut probe = Probe::open(&self.gpu, canvas, Purpose::Published).await?;
		let full = probe.rungs.remove(0);
		let half = Probe {
			rungs: probe.rungs,
			refused: probe.refused,
		};
		let mut full_video = full.video;
		full_video.preference = 0;
		let full_reserved = catalog.reserve().with_interval(full.config.effective_join());
		let full_suffix = moq_scene::publish::suffix(&full_video.codec)?;
		let full_info = full_reserved
			.track_info(ladder::priority(
				0,
				1 + if half.rungs.iter().any(|probed| probed.role == Role::Half) {
					1
				} else {
					0
				},
			))
			.with_refresh(moq_net::track::Refresh::default().with_ratio(ladder::REFRESH));
		let full_track = broadcast.unique_track(full_suffix, full_info);
		let full_priority = full_track.info().priority;
		let full_producer = moq_video::encode::Publisher::new(full_track.clone(), full_reserved, full_video)?;
		let full_ceiling = ladder::ceiling(full.config.size(), full.config.framerate);
		let half_ceiling = half
			.rungs
			.iter()
			.find(|probed| probed.role == Role::Half)
			.map(|probed| ladder::ceiling(probed.config.size(), probed.config.framerate));
		let has_half = half_ceiling.is_some();
		let full_gate = Gate::new(&bandwidth, full_track.demand(), full_ceiling, half_ceiling, false);
		let full_grant = full_track.name().to_string();

		let (ladder, opened) = renditions.start(half)?;
		let main = Line::new(renditions, canvas, Some(ladder), true);
		let mut scope = LiftScope::new(main, self.stats.clone());
		opened.await.context("the half-size encoder stopped")??;
		#[cfg(test)]
		self.reached(Stage::Opened);

		let (input, options) = audio_options();
		let rate = input.sample_rate;
		let channels = input.layout.channels();
		// The live track always imports packets. When the scenes match, those
		// packets come from the private recording track. When they differ, a
		// temporary local producer encodes the program mix and its packets enter
		// the same importer. This keeps one live rendition while following scene
		// changes without ever exposing the recording-only mix.
		let reserved_audio = catalog.reserve();
		let track = broadcast
			.create_track(AUDIO_TRACK, reserved_audio.track_info(hang::catalog::PRIORITY.audio))
			.ok_or_else(|| anyhow::anyhow!("the live audio track already exists"))?;
		let config = moq_mux::codec::opus::Config::new(rate, channels).into();
		let importer = moq_mux::codec::opus::Import::new(track, reserved_audio, config)?;
		let audio_track = importer.name().to_string();
		let audio_grant = bandwidth.reserve(&importer.demand(), AUDIO_BITRATE);
		let private_broadcast = self.program.recording.broadcast().consume();
		let mut local_broadcast = moq_net::broadcast::Info::new().produce();
		let local_catalog = moq_scene::publish::Catalog::new(
			&mut local_broadcast,
			moq_mux::catalog::Config::default()
				.with_catalog(Default::default())
				.with_clock(self.program.clock.clone()),
		)?;
		let audio_match = self.audio_match.subscribe();
		scope.register_audio(audio_track.clone(), audio_grant.consume());
		drop(reserved);
		if self.state.lock().unwrap().compositor.canvas() != canvas {
			anyhow::bail!("the canvas changed while going live; try again");
		}

		// Attach only after every fallible setup step above has succeeded. If
		// opening the private encoder fails, ending the half-size line and
		// dropping the live producer leaves no forced encoder behind.
		let private = self.program.recording_video.clone();
		let existing = private.control();
		let control = match existing.clone() {
			Some(control) if private.control_ready.borrow().is_some() => control,
			_ => {
				scope.force(&private);
				// An existing control belongs to the current ladder. Forcing it
				// open is enough, and avoids replacing its track while this
				// publication is being attached. A retry is needed only when the
				// previous ladder failed before it could create a control.
				if existing.is_none() {
					private.request_retry();
				}
				let mut ready = private.control_ready.subscribe();
				let mut stopped = self.stopped_changes();
				let waited = tokio::select! {
					biased;
					_ = stopped.wait_for(|stopped| *stopped) => return Err(anyhow::anyhow!(QUITTING)),
					waited = kio::clock::timeout(DIAL, ready.wait_for(|control| control.is_some())) => {
						waited.map(|result| result.map(|_| ()))
					},
				};
				match waited {
					Ok(Ok(_)) => {}
					Ok(Err(err)) => {
						if let Some(startup) = private.startup_error.lock().unwrap().take() {
							return Err(startup);
						}
						return Err(anyhow::Error::from(err).context("the program encoder stopped"));
					}
					Err(err) => {
						if let Some(startup) = private.startup_error.lock().unwrap().take() {
							return Err(startup);
						}
						return Err(anyhow::Error::from(err).context("the program encoder did not start"));
					}
				}
				ready.borrow().clone().context("the program encoder is not running")?
			}
		};
		let id = next_shared_output();
		let (opened, wait_opened) = if on_demand {
			(None, None)
		} else {
			let (sender, receiver) = tokio::sync::oneshot::channel();
			(Some(sender), Some(receiver))
		};
		self.stats
			.grants
			.lock()
			.unwrap()
			.insert(full_grant.clone(), full_gate.grant());
		let shared = Shared {
			control: control.clone(),
			private,
			bandwidth: bandwidth.clone(),
			broadcast: broadcast.clone(),
			catalog: catalog.clone(),
			id,
			priority: full_priority,
			gate: full_gate,
			on_demand,
			enabled: false,
			grant: full_grant,
			active: true,
			bitrate: None,
			half_ceiling,
			has_half,
			retry_requested: false,
		};
		scope.shared = Some(shared);
		if on_demand {
			self.program.recording_video.set_forced(false);
		} else {
			scope.force(&self.program.recording_video);
		}
		if let Err(err) = control.send(EncoderCommand::Attach {
			id,
			producer: Box::new(full_producer),
			demand: full_track.demand(),
			opened,
		}) {
			if self.is_stopped() {
				return Err(anyhow::anyhow!(QUITTING));
			}
			return Err(err).context("cannot attach the live program track");
		}
		if let Some(receiver) = wait_opened {
			receiver.await.context("the program encoder stopped")??;
		}

		// One identity on every relay, so a viewer moving between them resumes
		// mid-group rather than restarting.
		let instance = publication.identity();
		let announced = match self.is_stopped() {
			true => Err(anyhow::anyhow!(QUITTING)),
			false => publication.announce().context("cannot announce the broadcast"),
		};
		announced?;
		#[cfg(test)]
		self.reached(Stage::Announced);

		let publisher = health::Publisher {
			observer: hang::health::Observer::new(path.clone(), Some(instance)),
			catalog: catalog.clone(),
			relays: links.clone(),
		};
		// The audio scene on program, encoded on the runtime, never the
		// program clock's thread.
		let program = self.program_audio.clone();
		// A stream before this one whose audio failed is not this one's.
		*self.stats.audio_error.lock().unwrap() = None;
		let (audio_stop, stopped) = tokio::sync::oneshot::channel::<()>();
		let (stats, epoch) = (self.stats.clone(), self.program.epoch);
		scope.audio = Some(tokio::spawn(async move {
			match encode_live_audio(LiveAudio {
				private: private_broadcast,
				local: local_broadcast,
				local_catalog,
				program,
				importer,
				input,
				options,
				audio_match,
				epoch,
				rate,
				stopped,
			})
			.await
			{
				Ok(importer) => drop(importer.finish()),
				Err(err) => stats.fail_audio(format!("{err:#}")),
			}
		}));

		let (main, shared, audio_track, audio) = scope.commit();
		// Last, so going live never waits on them, nor fails for one.
		let source = outputs::Origin {
			gpu: self.gpu.clone(),
			stats: self.stats.clone(),
			clock: self.program.clock.clone(),
			epoch: self.program.epoch,
			audio: self.program_audio.clone(),
			shown: outputs::Shown {
				framerate: canvas.framerate,
				portrait: self.state.lock().unwrap().collection.is_tall(),
			},
		};
		let (outputs, feeding) = outputs::Outputs::start(source, outputs);
		let lines = Lines {
			main,
			shared: Some(shared),
			portrait: None,
			outputs: feeding,
		};
		let unfed = {
			let mut handoff = self.handoff.lock().unwrap();
			match handoff.closed {
				true => Some(lines),
				false => {
					handoff.start = Some(lines);
					None
				}
			}
		};
		// The program clock closes it only once the engine stops, so nothing
		// will feed them, and `go_live` takes the rest down.
		for ended in unfed.map(Lines::end).into_iter().flatten() {
			ended.join();
		}
		self.on_air_program
			.send_replace(Some(publication.broadcast().consume()));
		*self.sampler.lock().unwrap() = health::Sampler::new(Some(publisher));

		#[cfg(test)]
		self.reached(Stage::Lifted);
		Ok(Air {
			live: Live {
				path: path.to_string(),
				on_demand,
				since: kio::clock::now(),
				relays: display_relays,
				addresses,
			},
			connections,
			publication,
			catalog,
			audio_stop,
			audio,
			_audio_grant: audio_grant,
			audio_track,
			outputs: Some(outputs),
			_origin: origin,
		})
	}

	/// End the stream: each encoder publishes what it holds and finishes its
	/// track, the broadcast's catalog finishes, and each relay session closes
	/// once the relay has received what it was sent, so a viewer or a
	/// recording on the relay reaches the end rather than a cut. Bounded at
	/// [`CLOSE`] for the sessions. Fails when nothing is on air.
	pub async fn end_stream(&self) -> anyhow::Result<()> {
		let air = {
			let mut slot = self.air.lock().unwrap();
			let air = match std::mem::replace(&mut *slot, Slot::Off) {
				Slot::Live(air) => air,
				other => {
					let why = match &other {
						Slot::Off => "not live",
						Slot::Starting => "still going live",
						Slot::Live(_) => unreachable!("matched above"),
						Slot::Ending => "already ending",
					};
					*slot = other;
					anyhow::bail!(why);
				}
			};
			self.set_air(&mut slot, Slot::Ending);
			*self.aired.lock().unwrap() = Some(Aired {
				since: air.live.since,
				lasted: air.live.since.elapsed(),
			});
			air
		};
		self.take_down(*air).await
	}

	/// Take `air` off air, whose slot is [`Slot::Ending`] until it is.
	async fn take_down(&self, air: Air) -> anyhow::Result<()> {
		let ending = {
			let mut handoff = self.handoff.lock().unwrap();
			match handoff.closed {
				// The program clock ended the encoders as it stopped.
				true => None,
				false => {
					let (reply, ending) = tokio::sync::oneshot::channel();
					handoff.end = Some(reply);
					Some(ending)
				}
			}
		};
		let ending = match ending {
			// The program clock stopping meanwhile drops the reply, having
			// ended the encoders itself.
			Some(ending) => ending.await.unwrap_or_default(),
			None => Ending::default(),
		};
		let landed = self.land(air, ending).await;
		let mut slot = self.air.lock().unwrap();
		self.set_air(&mut slot, Slot::Off);
		landed
	}

	/// Finish `air` once its encoders, `ending`, have, then close its
	/// sessions.
	async fn land(&self, mut air: Air, ended: Ending) -> anyhow::Result<()> {
		// Beside the relays, so neither waits for the other to take its end.
		let outputs = std::mem::take(&mut air.outputs).map(outputs::Outputs::finish);
		let outputs = tokio::spawn(async move {
			if let Some(outputs) = outputs {
				outputs.await;
			}
		});
		let joined = tokio::task::spawn_blocking(move || {
			let mut detached = Vec::new();
			for ended in ended {
				let Ended {
					threads,
					probe,
					detached: mut waiting,
				} = ended;
				detached.append(&mut waiting);
				Ended {
					threads,
					probe,
					detached: Vec::new(),
				}
				.join();
			}
			detached
		});
		let detached = match joined.await {
			Ok(detached) => detached,
			Err(_) => {
				tracing::error!("waiting on the encoders panicked");
				Vec::new()
			}
		};
		for detached in detached {
			match detached.await {
				Ok(Ok(())) => {}
				Ok(Err(err)) => tracing::warn!(%err, "shared video output did not finish cleanly"),
				Err(_) => tracing::warn!("shared video output stopped before finishing"),
			}
		}
		// Dropped, so the audio finishes its track.
		let (stop, _) = tokio::sync::oneshot::channel();
		drop(std::mem::replace(&mut air.audio_stop, stop));
		if (&mut air.audio).await.is_err() {
			tracing::error!("the program audio panicked");
		}
		self.stats.grants.lock().unwrap().remove(&air.audio_track);
		// Fails only once the catalog failed, which ended its tracks already.
		let _ = air.catalog.clone().finish();
		self.on_air_program.send_replace(None);
		*self.sampler.lock().unwrap() = health::Sampler::new(None);

		let closed = close(&air.connections).await;
		if outputs.await.is_err() {
			tracing::error!("ending the destinations panicked");
		}
		closed
	}

	/// Send the stream on air to `outputs` beside its relays from now on.
	pub fn send_to(&self, outputs: Vec<Output>) {
		if let Slot::Live(air) = &*self.air.lock().unwrap()
			&& let Some(sending) = &air.outputs
		{
			sending.set(outputs);
		}
	}

	/// How each server the stream goes out on beside its relays is doing.
	pub fn destinations(&self) -> Vec<health::Destination> {
		match &*self.air.lock().unwrap() {
			Slot::Live(air) => air.outputs.iter().flat_map(outputs::Outputs::status).collect(),
			_ => Vec::new(),
		}
	}

	/// Subscribe to broadcast sources and guests through
	/// `relays`, the preferred first, instead of those followed before. Not
	/// once the engine stops, as a follow still under way at a close would.
	pub fn watch(&self, relays: &[Relay]) {
		// Under the lock `unwatch` takes, which a close does once `stop` has
		// run, so these are either closed with the rest or never dialed.
		let mut current = self.watching.lock().unwrap();
		if *self.stopped.borrow() {
			return;
		}
		let watching = subscribe(relays, &self.subscribe);
		// Each dropped stops dialing, and its session goes.
		drop(std::mem::replace(&mut *current, watching));
	}

	/// Each relay [watched](Self::watch), with its state and round trip.
	pub fn watched(&self) -> Vec<(health::Relay, Option<Duration>)> {
		let watching = self.watching.lock().unwrap();
		watching
			.iter()
			.map(|watch| {
				let rtt = watch.link.monitor.stats().and_then(|stats| stats.rtt);
				(health::relay(&watch.link), rtt)
			})
			.collect()
	}

	/// Whether the preferred relay [watched](Self::watch), the one going live
	/// is measured to, is still on its first dial, neither connected nor
	/// failed yet.
	pub fn dialing(&self) -> bool {
		use moq_tokio::connection::Phase;
		let watching = self.watching.lock().unwrap();
		watching.first().is_some_and(|watch| {
			matches!(
				watch.link.monitor.state().phase,
				Phase::Connecting { failure: None, .. }
			)
		})
	}

	/// How many sessions the relays [watched](Self::watch) have connected,
	/// which the first connect and each reconnect, such as on a new network
	/// path, count up.
	pub fn connects(&self) -> u64 {
		let watching = self.watching.lock().unwrap();
		watching.iter().map(|watch| watch.link.monitor.state().connects).sum()
	}

	/// Close each watching session, so its relay hears the close.
	pub(super) async fn unwatch(&self) {
		let watching = std::mem::take(&mut *self.watching.lock().unwrap());
		let mut closing = tokio::task::JoinSet::new();
		for Watch { connection, client, .. } in watching {
			closing.spawn(async move {
				// A session that only subscribes has nothing to drain.
				let _ = connection.close().await;
				client.close().await;
			});
		}
		closing.join_all().await;
	}
}

/// Wait until any of `connections` has a session, or fail with why the first
/// one could not, within [`DIAL`], or once `stopped` is set. A connection's
/// first dial is not retried: only a session that was established reconnects.
async fn dial(
	connections: &[moq_tokio::Connecting],
	links: &[health::Link],
	mut stopped: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
	let mut dialing: tokio::task::JoinSet<(usize, anyhow::Result<()>)> = tokio::task::JoinSet::new();
	for (index, connection) in connections.iter().enumerate() {
		let connection = connection.clone();
		dialing.spawn(async move {
			let established = connection.await.map(drop).map_err(anyhow::Error::from);
			(index, established)
		});
	}
	let mut failures: Vec<(usize, anyhow::Error)> = Vec::new();
	let first = async {
		while let Some(joined) = dialing.join_next().await {
			match joined {
				Ok((_, Ok(()))) => return true,
				Ok((index, Err(err))) => failures.push((index, err)),
				Err(err) => failures.push((usize::MAX, anyhow::anyhow!("the dial panicked: {err}"))),
			}
		}
		false
	};
	let connected = tokio::select! {
		biased;
		_ = stopped.wait_for(|stopped| *stopped) => anyhow::bail!(QUITTING),
		connected = kio::clock::timeout(DIAL, first) => connected,
	};
	match connected {
		Ok(true) => Ok(()),
		Ok(false) => {
			failures.sort_by_key(|(index, _)| *index);
			let (index, err) = failures.into_iter().next().expect("every dial failed");
			let endpoint = links.get(index).map_or("the relay", |link| link.endpoint.as_str());
			Err(err.context(format!("cannot reach {endpoint}")))
		}
		Err(_) => {
			// Each relay, and its latest failed dial where one failed rather
			// than hung. A relay whose loop gave up, such as on an auth
			// rejection, is closed, so its monitor no longer says why; its
			// dial did.
			let relays: Vec<String> = connections
				.iter()
				.zip(links)
				.enumerate()
				.map(|(index, (connection, link))| {
					let gave_up = failures.iter().find(|(failed, _)| *failed == index);
					match (gave_up, connection.monitor().failure()) {
						(Some((_, err)), _) => format!("{}: {err:#}", link.endpoint),
						(None, Some(err)) => format!("{}: {err}", link.endpoint),
						(None, None) => format!("{}: no answer", link.endpoint),
					}
				})
				.collect();
			anyhow::bail!(
				"no relay took the session within {} s ({})",
				DIAL.as_secs(),
				relays.join("; ")
			)
		}
	}
}

/// The relay at `url` as the window names it: only the scheme, host, and
/// port, since a path can carry a credential, and the window may be on a
/// shared screen. A URL without a host, such as a unix socket's, keeps its
/// path, which is the address.
pub fn endpoint(url: &url::Url) -> String {
	match url.host_str() {
		Some(host) => match url.port() {
			Some(port) => format!("{}://{host}:{port}", url.scheme()),
			None => format!("{}://{host}", url.scheme()),
		},
		None => format!("{}:{}", url.scheme(), url.path()),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Dial a relay that never answers, from a socket the caller holds.
	fn unanswered(
		origin: &moq_net::origin::Producer,
	) -> (std::net::UdpSocket, Vec<moq_tokio::Connecting>, Vec<health::Link>) {
		moq_tokio::crypto::install_default();
		let client = moq_tokio::connect::Config::default()
			.init(Default::default())
			.expect("client");
		let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
		let url = format!("https://{}/", silent.local_addr().unwrap()).parse().unwrap();
		let path = moq_net::Path::new("studio").unwrap();
		let (connections, links) = publish(vec![Relay { client, url }], origin, &path);
		(silent, connections, links)
	}

	/// The engine stopping gives up a dial under way, and one not begun yet,
	/// rather than waiting out its bound: time is paused, so a dial that
	/// ignored it would run to its own error.
	#[tokio::test(start_paused = true)]
	async fn stopping_gives_up_the_dial() {
		let origin = moq_tokio::origin::spawn();
		let (_silent, connections, links) = unanswered(&origin);
		let stopped = tokio::sync::watch::Sender::new(false);
		{
			let mut dialing = std::pin::pin!(dial(&connections, &links, stopped.subscribe()));
			tokio::select! {
				biased;
				_ = &mut dialing => panic!("nothing answers"),
				() = std::future::ready(()) => {}
			}
			stopped.send_replace(true);
			let err = dialing.await.expect_err("the dial is given up");
			assert_eq!(err.to_string(), QUITTING);
		}
		let err = dial(&connections, &links, stopped.subscribe()).await;
		assert_eq!(err.expect_err("nothing is dialed").to_string(), QUITTING);
	}

	/// A stream whose end is cut short, such as by quitting's bound, leaves
	/// neither its audio nor a session running, whoever else holds one.
	#[tokio::test]
	async fn a_dropped_stream_leaves_nothing_running() {
		const TIMEOUT: Duration = Duration::from_secs(10);
		let origin = moq_tokio::origin::spawn();
		let (_silent, connections, _links) = unanswered(&origin);
		let held = connections[0].clone();
		let publication = origin
			.route("studio", moq_net::origin::RouteOptions::hidden())
			.expect("the broadcast");
		let mut broadcast = publication.broadcast().clone();
		let config = moq_mux::catalog::Config::default().with_catalog(Default::default());
		let catalog = moq_scene::publish::Catalog::new(&mut broadcast, config).expect("the catalog");
		let track = broadcast.create_track("audio", None).expect("the audio's track");
		let (running, ended) = tokio::sync::oneshot::channel::<()>();
		let air = Air {
			live: Live {
				path: "studio".into(),
				on_demand: false,
				since: kio::clock::now(),
				relays: Vec::new(),
				addresses: Vec::new(),
			},
			_audio_grant: held.allocator().reserve(&track.demand(), AUDIO_BITRATE),
			connections,
			publication,
			catalog,
			audio_stop: tokio::sync::oneshot::channel().0,
			audio: tokio::spawn(async move {
				let _running = running;
				std::future::pending().await
			}),
			audio_track: "audio".into(),
			outputs: None,
			_origin: origin,
		};
		drop(air);
		let ended = kio::clock::timeout(TIMEOUT, ended).await;
		assert!(ended.expect("the audio ends").is_err());
		let stopped = kio::clock::timeout(TIMEOUT, held).await;
		assert!(stopped.expect("the session ends").is_err());
	}

	/// When no relay takes the session in time, the error names why each
	/// one did not: a relay whose loop already gave up keeps the reason it
	/// gave up with, beside the one that never answered, rather than reading
	/// as unanswered because its closed monitor no longer holds it.
	#[tokio::test(start_paused = true)]
	async fn a_relay_that_gave_up_keeps_its_reason_past_the_timeout() {
		moq_tokio::crypto::install_default();
		let client = moq_tokio::connect::Config::default()
			.init(Default::default())
			.expect("client");
		// No backend dials this scheme, so its loop gives up at once.
		let primary: url::Url = "ftp://127.0.0.1:1/".parse().unwrap();
		// Bound but never read, so the failover never answers.
		let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
		let failover: url::Url = format!("https://{}/", silent.local_addr().unwrap()).parse().unwrap();
		let relays = vec![
			Relay {
				client: client.clone(),
				url: primary,
			},
			Relay { client, url: failover },
		];
		let running = tokio::sync::watch::Sender::new(false);
		let origin = moq_tokio::origin::spawn();
		let (connections, links) = publish(relays, &origin, &moq_net::Path::new("studio").unwrap());
		let err = dial(&connections, &links, running.subscribe())
			.await
			.expect_err("no relay answers");
		let err = format!("{err:#}");
		assert!(err.contains("no relay took the session"), "{err}");
		assert!(
			err.contains("ftp://127.0.0.1:1: can't dial ftp://: no transport carries it"),
			"{err}"
		);
		assert!(err.contains("no answer"), "the failover hung: {err}");
	}

	/// A failover relay that refuses the first dial does not stop going live
	/// on the relay that answers, but it is never dialed again, so it reads as
	/// failed, an unhealthy problem rather than a lost fallback, and its
	/// failure is reported for the log.
	#[tokio::test(flavor = "multi_thread")]
	async fn a_refused_failover_fails_loudly() {
		const TIMEOUT: Duration = Duration::from_secs(10);
		moq_tokio::crypto::install_default();
		let fixture = moq_relay::test_relay().await.expect("test relay");
		let ready = fixture.relay.ready();
		tokio::spawn(fixture.relay.run());
		ready.wait().await.expect("relay ready");
		let mut config = moq_tokio::connect::Config::default();
		config.tls.fingerprint = vec![fixture.fingerprint.clone()];
		let client = config.init(Default::default()).expect("client");
		// A loopback port nothing listens on, so its dial is refused.
		let refusing = std::net::TcpListener::bind("127.0.0.1:0")
			.unwrap()
			.local_addr()
			.unwrap();
		let failover: url::Url = format!("tcp://{refusing}/").parse().unwrap();
		let relays = vec![
			Relay {
				client: client.clone(),
				url: fixture.url.clone(),
			},
			Relay { client, url: failover },
		];
		let running = tokio::sync::watch::Sender::new(false);
		let origin = moq_tokio::origin::spawn();
		let (connections, links) = publish(relays, &origin, &moq_net::Path::new("studio").unwrap());
		kio::clock::timeout(TIMEOUT, dial(&connections, &links, running.subscribe()))
			.await
			.expect("the dial settles")
			.expect("the primary takes the session");

		let failed = kio::clock::timeout(TIMEOUT, health::failed_dial(&links[1].monitor))
			.await
			.expect("the refused dial ends");
		assert!(failed.is_some(), "the refused dial reports no failure");
		assert!(
			kio::clock::timeout(TIMEOUT, health::failed_dial(&links[0].monitor))
				.await
				.expect("the primary's dial ends")
				.is_none(),
			"the primary failed"
		);
		let states: Vec<_> = links.iter().map(|link| health::relay(link).state).collect();
		assert_eq!(states[0], health::State::Connected);
		assert!(matches!(&states[1], health::State::Failed(_)), "{:?}", states[1]);
	}
}
