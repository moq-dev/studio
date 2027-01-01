//! The actor-owned program loop and its lifecycle state.

use super::render::encode_preview;
use super::*;

fn retire_video(stops: &mut tokio::task::JoinSet<Vec<moq_video::encode::Finished>>, video: VideoOutput) {
	stops.spawn_blocking(move || {
		let mut video = video;
		video.stop()
	});
}

#[cfg(test)]
mod test;

pub(super) enum ProgramEvent {
	AudioFailed(String),
	SavedDestinations {
		result: anyhow::Result<destinations::Store>,
		reply: oneshot::Sender<anyhow::Result<CommandResult>>,
		affected: Option<String>,
	},
	RelayReady {
		generation: u64,
		result: anyhow::Result<moq_tokio::Connection>,
	},
	RelayState {
		generation: u64,
		state: moq_tokio::connection::Observation,
	},
	VideoReady {
		generation: u64,
		result: anyhow::Result<VideoOutput>,
	},
	Ended {
		finished: Option<Vec<moq_video::encode::Finished>>,
	},
	OffAirVideoReady {
		generation: u64,
		result: anyhow::Result<VideoOutput>,
	},
	JpegReady {
		key: JpegKey,
		revision: u64,
		generation: u64,
		size: moq_video::Size,
		result: anyhow::Result<bytes::Bytes>,
		replies: Vec<oneshot::Sender<anyhow::Result<CommandResult>>>,
	},
}
pub(super) struct AutosaveWorker {
	requests: Option<std_mpsc::Sender<AutosaveRequest>>,
	thread: Option<JoinHandle<()>>,
	last_saved: Arc<Mutex<Option<Vec<u8>>>>,
}

struct AutosaveRequest {
	path: PathBuf,
	bytes: Vec<u8>,
}

impl AutosaveWorker {
	pub(super) fn new(initial: Option<Vec<u8>>) -> anyhow::Result<Self> {
		let (sender, receiver) = std_mpsc::channel();
		let last_saved = Arc::new(Mutex::new(initial));
		let worker_saved = last_saved.clone();
		let thread = std::thread::Builder::new()
			.name("show-autosave".into())
			.spawn(move || autosave_worker(receiver, worker_saved))
			.context("cannot start autosave worker")?;
		Ok(Self {
			requests: Some(sender),
			thread: Some(thread),
			last_saved,
		})
	}

	fn queue(&self, request: AutosaveRequest) {
		let Some(sender) = &self.requests else { return };
		let _ = sender.send(request);
	}
}

impl Drop for AutosaveWorker {
	fn drop(&mut self) {
		self.requests.take();
		if let Some(thread) = self.thread.take()
			&& thread.join().is_err()
		{
			tracing::error!("autosave worker panicked");
		}
	}
}

fn autosave_worker(receiver: std_mpsc::Receiver<AutosaveRequest>, last_saved: Arc<Mutex<Option<Vec<u8>>>>) {
	while let Ok(mut request) = receiver.recv() {
		// Coalesce a burst of edits. `recv_timeout` both waits for the debounce
		// interval and wakes immediately when the actor shuts down.
		loop {
			match receiver.recv_timeout(Duration::from_millis(100)) {
				Ok(newer) => request = newer,
				Err(std_mpsc::RecvTimeoutError::Timeout) => break,
				Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
			}
		}
		match autosave_once(&request, &last_saved) {
			AutosaveOutcome::Saved | AutosaveOutcome::Refused => continue,
			AutosaveOutcome::Failed => {}
		}
		// Keep a failed request alive for the next edit, or make one final attempt
		// after the sender closes. A full disk must not spin this worker forever.
		match receiver.recv_timeout(Duration::from_millis(100)) {
			Ok(newer) => {
				request = newer;
				if let AutosaveOutcome::Saved = autosave_once(&request, &last_saved) {
					continue;
				}
			}
			Err(std_mpsc::RecvTimeoutError::Disconnected) => {
				let _ = autosave_once(&request, &last_saved);
			}
			Err(std_mpsc::RecvTimeoutError::Timeout) => {
				let _ = autosave_once(&request, &last_saved);
			}
		}
	}
}

enum AutosaveOutcome {
	Saved,
	Refused,
	Failed,
}

fn autosave_once(request: &AutosaveRequest, last_saved: &Arc<Mutex<Option<Vec<u8>>>>) -> AutosaveOutcome {
	let expected = last_saved.lock().unwrap().clone();
	let current = match std::fs::read(&request.path) {
		Ok(bytes) => Some(bytes),
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
		Err(error) => {
			tracing::error!(path = %request.path.display(), %error, "cannot inspect show before autosave");
			return AutosaveOutcome::Failed;
		}
	};
	if current != expected {
		tracing::error!(path = %request.path.display(), "refusing autosave after an external show.toml change");
		return AutosaveOutcome::Refused;
	}
	let bytes = request.bytes.clone();
	let text = match String::from_utf8(bytes.clone()) {
		Ok(text) => text,
		Err(error) => {
			tracing::error!(path = %request.path.display(), %error, "autosave text was not UTF-8");
			return AutosaveOutcome::Failed;
		}
	};
	match autosave::write_file_if_unchanged(&request.path, &text, expected.as_deref()) {
		Ok(true) => {
			*last_saved.lock().unwrap() = Some(bytes);
			AutosaveOutcome::Saved
		}
		Ok(false) => {
			tracing::error!(path = %request.path.display(), "refusing autosave after an external show.toml change");
			AutosaveOutcome::Refused
		}
		Err(error) => {
			tracing::error!(path = %request.path.display(), %error, "cannot autosave show");
			AutosaveOutcome::Failed
		}
	}
}

pub(super) struct ShowDoc {
	pub(super) collection: Arc<Collection>,
	pub(super) history: History,
	pub(super) revision: u64,
	/// Ephemeral automatic program routing. Persistent `Audio::heard` remains
	/// producer-owned and is never rewritten by Take or Cut.
	pub(super) live_heard: BTreeSet<String>,
	pub(super) scene_path: Option<PathBuf>,
	pub(super) last_requested: Option<Vec<u8>>,
	pub(super) dirty: bool,
	pub(super) autosave: Option<AutosaveWorker>,
}

pub(super) struct RenderLoop {
	pub(super) gpu: Gpu,
	pub(super) sources: Sources,
	pub(super) compositor: Compositor,
	pub(super) io: tokio::runtime::Handle,
	pub(super) start: Instant,
	pub(super) clock: ProgramClock,
	pub(super) last_video: Option<moq_net::Timestamp>,
	pub(super) peak_audio_levels: BTreeMap<String, f32>,
	pub(super) peak_window_start: Instant,
	pub(super) encoder_samples: VecDeque<(Instant, u64)>,
	pub(super) health: HealthSnapshot,
	pub(super) source_tasks: tokio::task::JoinSet<()>,
	pub(super) export: export::Pool,
	pub(super) readbacks: HashMap<moq_video::Size, moq_video::render::readback::Readback>,
	pub(super) readback_lru: VecDeque<moq_video::Size>,
	pub(super) read_cache: Arc<Mutex<ReadCache>>,
	pub(super) thumbnails: thumbnails::Thumbnails,
}

pub(super) struct LiveHandles {
	pub(super) outputs: outputs::Outputs,
	pub(super) recorder: record::Recorder,
	/// The local publication is independent of any relay session. Every
	/// consumer can attach to it without taking the program actor's state.
	pub(super) _local_origin: moq_net::origin::Producer,
	pub(super) _publication: moq_net::origin::Route,
	pub(super) _off_air: moq_net::origin::Route,
	pub(super) _catalog: moq_mux::catalog::Producer,
	pub(super) _off_air_catalog: moq_mux::catalog::Producer,
	pub(super) publication_demand: moq_net::broadcast::Demand,
	pub(super) audio: audio::Worker,
	pub(super) off_air_demand: moq_net::broadcast::Demand,
	pub(super) audio_finished: Option<moq_audio::encode::Finished>,
	pub(super) video: Option<VideoOutput>,
	pub(super) off_air_video: Option<VideoOutput>,
	pub(super) off_air_video_opening: bool,
	pub(super) off_air_video_failed: bool,
	pub(super) off_air_video_generation: u64,
	pub(super) off_air_video_open: Option<tokio::task::JoinHandle<()>>,
	pub(super) ending_video: bool,
	pub(super) video_stops: tokio::task::JoinSet<Vec<moq_video::encode::Finished>>,
	pub(super) video_allocator: watch::Sender<moq_net::bandwidth::Allocator>,
	pub(super) relay_config: Option<Relay>,
	pub(super) relay: Option<moq_tokio::Connection>,
	pub(super) relay_generation: u64,
	/// The dial in flight, or waiting out its backoff.
	pub(super) relay_dial: Option<tokio::task::JoinHandle<()>>,
	pub(super) relay_retry: crate::retry::Retry,
	pub(super) relay_since: Option<Instant>,
	pub(super) relay_watch: Option<tokio::task::JoinHandle<()>>,
	pub(super) video_generation: u64,
	pub(super) video_open: Option<tokio::task::JoinHandle<()>>,
	pub(super) ending: Option<tokio::task::JoinHandle<()>>,
}

pub(super) struct Publishers {
	pub(super) show: watch::Sender<Arc<ShowState>>,
	pub(super) ops: watch::Sender<Arc<OpsState>>,
	pub(super) telemetry: watch::Sender<Arc<TelemetrySnapshot>>,
}

pub(super) struct Program {
	pub(super) live_controller: live::LiveController,
	pub(super) doc: ShowDoc,
	pub(super) render: RenderLoop,
	pub(super) handles: LiveHandles,
	pub(super) guests: Option<guests::Guests>,
	pub(super) show_published: watch::Sender<Arc<ShowState>>,
	pub(super) ops_published: watch::Sender<Arc<OpsState>>,
	pub(super) telemetry_published: watch::Sender<Arc<TelemetrySnapshot>>,
	pub(super) stopped: watch::Sender<bool>,
	pub(super) stop_flag: Arc<AtomicBool>,
	pub(super) events: mpsc::UnboundedReceiver<ProgramEvent>,
	pub(super) event_sender: mpsc::UnboundedSender<ProgramEvent>,
	pub(super) preview_dirty: bool,
	pub(super) preview_generation: u64,
	pub(super) preview_inflight: bool,
	pub(super) preview_retry: bool,
	pub(super) preview_waiting: Vec<oneshot::Sender<anyhow::Result<CommandResult>>>,
}

pub(super) fn program_origin(local: &moq_net::origin::Producer) -> moq_net::origin::Consumer {
	local
		.consume()
		.scope_exact("", &[moq_net::Path::new("program").unwrap()])
		.expect("the local program route")
}

pub(super) fn preview_origin(local: &moq_net::origin::Producer) -> moq_net::origin::Consumer {
	local
		.consume()
		.scope_exact(
			"",
			&[
				moq_net::Path::new("program").unwrap(),
				moq_net::Path::new("off-air").unwrap(),
			],
		)
		.expect("the preview routes")
}

impl Program {
	/// The actor completes each action list before accepting another command.
	fn transition(&mut self, input: live::Input) {
		self.drain_video_stops();
		use live::Action;
		let mut inputs = VecDeque::from([input]);
		while let Some(input) = inputs.pop_front() {
			for action in self.live_controller.transition(input) {
				match action {
					Action::SyncOutputs => {
						self.sync_outputs();
						inputs.push_back(live::Input::OutputsState {
							configured: self.handles.outputs.configured(),
							viable: self.handles.outputs.sending(),
							live: self.handles.outputs.live(),
						});
					}
					Action::StopOutputs => {
						self.handles.outputs.stop();
						self.render.export.shrink(export::SLOTS);
					}
					Action::DialRelay => {
						self.handles.relay_retry = Default::default();
						self.spawn_relay_connect(Duration::ZERO);
					}
					Action::RetryRelay => {
						let lasted = self
							.handles
							.relay_since
							.take()
							.map_or(Duration::ZERO, |since| since.elapsed());
						let delay = self.handles.relay_retry.next(lasted);
						self.spawn_relay_connect(delay);
					}
					Action::CancelRelayDial => {
						self.handles.relay_generation = self.handles.relay_generation.wrapping_add(1);
						if let Some(dial) = self.handles.relay_dial.take() {
							dial.abort();
						}
					}
					Action::AbortRelay => {
						self.handles.relay_generation = self.handles.relay_generation.wrapping_add(1);
						if let Some(watch) = self.handles.relay_watch.take() {
							watch.abort();
						}
						self.handles.relay_since = None;
						// Shutdown awaits close after the recorder and egress have drained.
						if self.live_controller.shutting_down() {
							continue;
						}
						let Some(relay) = self.handles.relay.take() else {
							continue;
						};
						relay.abort(moq_net::Error::Session(moq_net::SessionError::Internal));
					}
					Action::CloseRelay => {
						self.handles.relay_generation = self.handles.relay_generation.wrapping_add(1);
						if let Some(watch) = self.handles.relay_watch.take() {
							watch.abort();
						}
					}
					Action::ResetAllocator => {
						self.handles.video_allocator.send_replace(Default::default());
					}
					Action::OpenVideo => self.spawn_video_open(),
					Action::FlushVideo => {
						// End Stream drains and stops the worker in a background task.
						// Keeping this action in the controller preserves the transition
						// trace without blocking the actor thread.
					}
					Action::StopVideo => {
						// Stop off the actor. EndStream's final result is retained by
						// `Ended`, while ordinary resize and demand stops are dropped.
						self.stop_video();
					}
					Action::StopRecorder => self.handles.recorder.stop(),
					Action::CloseRecorder => self.handles.recorder.close(),
					Action::DropAudio => self.handles.audio.opus.clear(),
				}
			}
		}
	}

	pub(super) fn new(
		launch: Launch,
		Publishers {
			show: show_published,
			ops: ops_published,
			telemetry: telemetry_published,
		}: Publishers,
		stopped: watch::Sender<bool>,
		stop_flag: Arc<AtomicBool>,
		io: tokio::runtime::Handle,
		read_cache: Arc<Mutex<ReadCache>>,
	) -> anyhow::Result<Self> {
		let Launch {
			gpu,
			mut collection,
			scene_path,
			origin,
			guests,
			media_dir,
			mut media_excluded,
			relay: relay_config,
			command_capacity: _,
			destination_policy,
			destinations,
			recordings,
			#[cfg(test)]
			video_allocator,
			#[cfg(test)]
			manual_clock,
		} = launch;
		#[cfg(not(test))]
		let video_allocator = Default::default();
		#[cfg(test)]
		if let Some(send) = manual_clock {
			let clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
			send.send(clock).unwrap();
		}
		let clock = ProgramClock::new();
		let start = kio::clock::now();
		let (mixer, audio) = source::AudioBus::new(Default::default(), start)?;
		let local_origin = moq_tokio::origin::spawn();
		let origin = origin.unwrap_or_else(|| program_origin(&local_origin));
		// Keep the default credential and autosave locations private even when an
		// embedder constructs Launch directly and omits the CLI's exclusions.
		let scene = scene_path.as_deref().unwrap_or(Path::new("show.toml"));
		let destinations = destinations.unwrap_or_else(|| destinations::default_path(scene));
		media_excluded.push(destinations.clone());
		let state_dir = scene_path
			.as_ref()
			.and_then(|path| path.parent())
			.filter(|parent| !parent.as_os_str().is_empty())
			.unwrap_or(Path::new("."))
			.join(".moq-studio");
		media_excluded.push(state_dir);
		let media_root = media_dir
			.or_else(|| {
				scene_path.as_ref().map(|path| {
					path.parent()
						.filter(|parent| !parent.as_os_str().is_empty())
						.unwrap_or(Path::new("."))
						.to_path_buf()
				})
			})
			.map(|path| moq_scene::source::MediaRoot::new(path, media_excluded))
			.transpose()?;
		let context = source::Context {
			audio,
			origin,
			media_root,
			output: moq_video::render::output(&gpu.device),
		};
		let sources = Sources::new(context);
		let initial_saved = scene_path
			.as_ref()
			.and_then(|path| std::fs::read(path).ok())
			.filter(|bytes| {
				String::from_utf8(bytes.clone())
					.ok()
					.and_then(|text| Collection::from_toml(&text).ok())
					.is_some_and(|saved| saved == collection)
			});
		let guests = guests
			.map(|joining| guests::Guests::new(joining, &sources, &clock, start))
			.transpose()?;
		let dirty = guests
			.as_ref()
			.map(|room| room.restore(&mut collection))
			.transpose()?
			.unwrap_or(false);
		let mut compositor = Compositor::new(&gpu.device, &gpu.queue, collection.canvas())?;
		compositor.fit(&collection)?;
		let publication = local_origin
			.route("program", moq_net::origin::RouteOptions::hidden())
			.context("cannot create the local program publication")?;
		let off_air = local_origin
			.route("off-air", moq_net::origin::RouteOptions::hidden())
			.context("cannot create the local off-air publication")?;
		let mut broadcast = publication.broadcast().clone();
		let mut off_air_broadcast = off_air.broadcast().clone();
		let publication_demand = broadcast.demand_where(|name| name != "audio");
		let off_air_demand = off_air_broadcast.demand_where(|name| name != "audio");
		let catalog = moq_mux::catalog::Producer::new(
			&mut broadcast,
			moq_mux::catalog::Config::default().with_clock(clock.clock().clone()),
		)?;
		let off_air_catalog = moq_mux::catalog::Producer::new(
			&mut off_air_broadcast,
			moq_mux::catalog::Config::default().with_clock(clock.clock().clone()),
		)?;
		let bus = sources.context().audio.config();
		let input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
		let options = program_audio_options(&input);
		let audio = moq_audio::encode::Producer::new(&broadcast, catalog.clone(), input, &options)?;
		let off_air_audio = moq_audio::encode::Producer::new(
			&off_air_broadcast,
			off_air_catalog.clone(),
			moq_audio::encode::Input::new(bus.sample_rate, bus.layout),
			&options,
		)?;
		publication.announce()?;
		off_air.announce()?;
		let first = collection
			.scenes()
			.iter()
			.find(|scene| collection.takes(scene.id()).is_ok())
			.map(|scene| scene.id());
		compositor.cut(&collection, first)?;
		let autosave = scene_path
			.as_ref()
			.map(|_| AutosaveWorker::new(initial_saved))
			.transpose()?;

		let (event_sender, events) = mpsc::unbounded_channel();
		let outputs = outputs::Outputs::new(destinations, destination_policy)?;
		let program = moq_mux::Source::new(local_origin.consume(), broadcast.consume());
		let recorder = record::Recorder::new(record::Inputs { program, video: true }, &recordings, scene)?;
		let audio = audio::Worker::start(
			&io,
			mixer,
			&sources,
			clock.clone(),
			start,
			[audio, off_air_audio],
			event_sender.clone(),
		);
		let mut actor = Self {
			live_controller: live::LiveController::new(relay_config.is_some()),
			doc: ShowDoc {
				collection: Arc::new(collection),
				history: History::new(),
				revision: 0,
				live_heard: BTreeSet::new(),
				scene_path,
				last_requested: None,
				dirty,
				autosave,
			},
			render: RenderLoop {
				gpu,
				sources,
				compositor,
				io,
				start,
				clock,
				last_video: None,
				peak_audio_levels: BTreeMap::new(),
				peak_window_start: start,
				encoder_samples: VecDeque::new(),
				health: HealthSnapshot::default(),
				source_tasks: tokio::task::JoinSet::new(),
				export: Default::default(),
				readbacks: HashMap::new(),
				readback_lru: VecDeque::new(),
				read_cache: read_cache.clone(),
				thumbnails: thumbnails::Thumbnails::new(read_cache),
			},
			handles: LiveHandles {
				outputs,
				recorder,
				_local_origin: local_origin,
				_publication: publication,
				_off_air: off_air,
				_catalog: catalog,
				_off_air_catalog: off_air_catalog,
				publication_demand,
				audio,
				off_air_demand,
				audio_finished: None,
				video: None,
				off_air_video: None,
				off_air_video_opening: false,
				off_air_video_failed: false,
				off_air_video_generation: 0,
				off_air_video_open: None,
				ending_video: false,
				video_stops: tokio::task::JoinSet::new(),
				video_allocator: watch::Sender::new(video_allocator),
				relay_config,
				relay: None,
				relay_generation: 0,
				relay_dial: None,
				relay_retry: Default::default(),
				relay_since: None,
				relay_watch: None,
				video_generation: 0,
				video_open: None,
				ending: None,
			},
			guests,
			show_published,
			ops_published,
			telemetry_published,
			stopped,
			stop_flag,
			events,
			event_sender,
			preview_dirty: true,
			preview_generation: 0,
			preview_inflight: false,
			preview_retry: false,
			preview_waiting: Vec::new(),
		};
		let first_visible = actor.scene_sources(first);
		if let Some(guests) = &actor.guests {
			let staged = guests.room.staged(&actor.doc.collection, &first_visible, None);
			actor.doc.dirty |= guests::clear_heard(&mut actor.doc.collection, &staged)?;
		}
		actor.hear_sources(BTreeSet::new(), first_visible);
		actor.changed();
		Ok(actor)
	}

	pub(super) async fn run(mut self, mut receiver: mpsc::Receiver<Envelope>) {
		let period = Duration::from_secs(1) / self.doc.collection.canvas().framerate_value().max(1);
		let mut interval = kio::clock::interval_at(self.render.start, period);
		interval.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
		let mut telemetry =
			kio::clock::interval_at(self.render.start.saturating_add(TELEMETRY_PERIOD), TELEMETRY_PERIOD);
		telemetry.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
		while !self.live_controller.shutting_down() && !self.stop_flag.load(Ordering::Acquire) {
			tokio::select! {
				event = guests::next(&mut self.guests) => {
					if let Err(error) = self.guest_event(event) {
						tracing::error!(%error, "cannot process room event");
					}
				},
				event = self.events.recv() => if let Some(event) = event {
					self.handle_event(event);
				},
				envelope = receiver.recv(), if !self.handles.outputs.saving => match envelope {
					Some(envelope) => {
						let old_canvas = self.doc.collection.canvas();
						self.handle(envelope);
						let new_canvas = self.doc.collection.canvas();
						if old_canvas.framerate_value() != new_canvas.framerate_value() {
							interval = kio::clock::interval_at(
								kio::clock::now(),
								Duration::from_secs(1) / new_canvas.framerate_value().max(1),
							);
							interval.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
						}
					},
					None => break,
				},
				tick = interval.tick() => self.frame(tick),
				_ = telemetry.tick() => self.publish(),

				Some(result) = self.render.source_tasks.join_next(), if !self.render.source_tasks.is_empty() => {
					if let Err(error) = result {
						tracing::error!(%error, "source driver stopped unexpectedly");
					}
				},
				tick = self.handles.audio.pts.changed() => {
					if tick.is_err() {
						tracing::error!("program audio clock stopped");
						break;
					}
					self.observe_demand();
				},
			}
		}
		self.shutdown_lifecycle();
		if let Some(open) = self.handles.video_open.take() {
			let _ = open.await;
		}
		if let Some(open) = self.handles.off_air_video_open.take() {
			let _ = open.await;
		}
		if let Some(ending) = self.handles.ending.take() {
			let _ = ending.await;
		}
		// Opening and ending workers report through the actor queue. Process every
		// report before retiring the remaining handles so a late successful opener
		// cannot be dropped synchronously after shutdown has been acknowledged.
		while let Ok(event) = self.events.try_recv() {
			self.handle_event(event);
		}
		let video = self.handles.video.take();
		let stop_video = tokio::task::spawn_blocking(move || {
			video.map(|mut video| {
				if let Some(sender) = &video.frames {
					VideoOutput::flush_sender(sender);
				}
				video.stop()
			})
		});
		let mut shutdown_finished = stop_video.await.ok().flatten().unwrap_or_default();
		while let Some(result) = self.handles.video_stops.join_next().await {
			if let Ok(finished) = result {
				shutdown_finished.extend(finished);
			}
		}
		// The video worker has drained its queued frames, so close the catalogs
		// before waiting for the recorder to finish consuming them.
		self.finish_audio();
		self.handles.audio.stop();
		let (_, _, _, audio) = tokio::join!(
			self.handles.recorder.done(),
			self.handles.outputs.drained(),
			self.render.source_tasks.shutdown(),
			&mut self.handles.audio.task,
		);
		if let Err(error) = audio
			&& !error.is_cancelled()
		{
			tracing::error!(%error, "program audio task failed");
		}
		drop(shutdown_finished);
		self.transition(live::Input::Drained);
		self.publish();
		if let Some(relay) = self.handles.relay.take()
			&& let Err(error) = relay.close().await
		{
			tracing::warn!(%error, "relay did not close cleanly during shutdown");
		}
		self.stopped.send_replace(true);
	}

	pub(super) fn shutdown_lifecycle(&mut self) {
		self.transition(live::Input::Shutdown);
		self.guests.take();
		self.render.sources.stop();
		self.render.source_tasks.abort_all();
		self.handles.audio.stop_ticks();
		// Drain the final frames before finishing the catalog that describes them.
		self.handles.off_air_video_generation = self.handles.off_air_video_generation.wrapping_add(1);
		self.handles.off_air_video_opening = false;
		self.handles.off_air_video_failed = false;
		if let Some(video) = self.handles.off_air_video.take() {
			retire_video(&mut self.handles.video_stops, video);
		}
		self.doc.flush_autosave();
		self.doc.autosave.take();
		self.publish();
	}

	pub(super) fn handle(&mut self, envelope: Envelope) {
		let Envelope { command, reply } = envelope;
		#[cfg(test)]
		if let Command::HoldRender(resume) = command {
			self.publish();
			let _ = reply.send(Ok(CommandResult::Snapshot(self.snapshot())));
			let _ = resume.recv();
			return;
		}
		if let Command::Extension(ExtensionCommand::Egress(change)) = command {
			self.save_destinations(change, reply);
			return;
		}
		if matches!(command, Command::PreviewFrame) {
			self.handle_preview(reply);
			return;
		}
		if let Command::Thumbnail(thumbnail) = command {
			self.render.request_thumbnail(thumbnail, reply);
			return;
		}
		let result = if matches!(command, Command::GoLive) {
			self.start_live()
		} else if matches!(command, Command::EndStream) {
			self.end_live()
		} else {
			self.apply(command)
		};
		let _ = reply.send(result);
	}

	pub(super) fn start_live(&mut self) -> anyhow::Result<CommandResult> {
		self.ensure_audio()?;
		self.handles.outputs.clear_errors();
		self.transition(live::Input::GoLive);
		if self.live_controller.state() != LiveState::Ending {
			self.publish_ops();
		}
		Ok(CommandResult::Snapshot(self.snapshot()))
	}

	pub(super) fn ensure_audio(&mut self) -> anyhow::Result<()> {
		if let Some(error) = self.handles.audio.opus.error() {
			anyhow::bail!("program audio encoder: {error}");
		}
		if !self.handles.audio.opus.is_empty() {
			self.transition(live::Input::AudioOpened);
			return Ok(());
		}
		let bus = self.render.sources.context().audio.config();
		let input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
		let options = program_audio_options(&input);
		let audio = moq_audio::encode::Producer::new(
			self.handles._publication.broadcast(),
			self.handles._catalog.clone(),
			input,
			&options,
		)?;
		self.handles.audio.opus.set(Ok(audio));
		self.transition(live::Input::AudioOpened);
		Ok(())
	}

	pub(super) fn handle_event(&mut self, event: ProgramEvent) {
		match event {
			ProgramEvent::AudioFailed(error) => {
				self.transition(live::Input::AudioFailed(error));
				self.publish();
			}
			ProgramEvent::JpegReady {
				key,
				revision,
				generation,
				size,
				result,
				mut replies,
			} => {
				if let JpegKey::Thumbnail(thumbnail) = &key {
					let current = self.render.compositor.thumbnail_revision(thumbnail).unwrap_or(0);
					if revision != current {
						// The original request may still be answered by the frame it
						// asked for. Later requests remain in `waiting` for the next
						// render, and the obsolete JPEG never enters the cache.
						self.render.thumbnails.finished(thumbnail);
						match result {
							Ok(jpeg) => {
								for reply in replies {
									let _ = reply.send(Ok(CommandResult::Thumbnail(Some(jpeg.clone()))));
								}
							}
							Err(error) => {
								let message = format!("{error:#}");
								for reply in replies {
									let _ = reply.send(Err(anyhow::anyhow!("{message}")));
								}
							}
						}
						return;
					}
					self.render.thumbnails.finished(thumbnail);
					replies.extend(self.render.thumbnails.take_waiting(thumbnail));
				}
				let stale_preview = matches!(key, JpegKey::Preview(_))
					&& (generation != self.preview_generation
						|| self.preview_target().is_some_and(
							|(target, _)| matches!((&target, &key), (JpegKey::Preview(a), JpegKey::Preview(b)) if a != b),
						));
				if stale_preview {
					self.preview_inflight = false;
					self.preview_retry = true;
					self.preview_waiting.append(&mut replies);
					return;
				}
				if matches!(key, JpegKey::Preview(_)) {
					self.preview_inflight = false;
					replies.extend(std::mem::take(&mut self.preview_waiting));
				}
				let result = result.map(|jpeg| {
					let command = match &key {
						JpegKey::Preview(_) => CommandResult::PreviewFrame {
							size,
							jpeg: jpeg.clone(),
						},
						JpegKey::Thumbnail(_) => CommandResult::Thumbnail(Some(jpeg.clone())),
					};
					self.render.read_cache.lock().unwrap().insert(
						key,
						JpegEntry {
							revision,
							size,
							jpeg: jpeg.clone(),
						},
					);
					command
				});
				match result {
					Ok(command) => {
						for reply in replies {
							let _ = reply.send(Ok(command.clone()));
						}
					}
					Err(error) => {
						let message = format!("{error:#}");
						for reply in replies {
							let _ = reply.send(Err(anyhow::anyhow!("{message}")));
						}
					}
				}
			}
			ProgramEvent::Ended { finished } => {
				self.handles.ending.take();
				self.handles.ending_video = false;
				drop(finished);
				if !self.handles.recorder.active()
					&& !self.handles.publication_demand.wanted()
					&& self.handles.video.is_some()
				{
					self.stop_video();
				}
				self.transition(live::Input::Ended);
				if self.handles.video.is_some()
					&& (self.handles.recorder.active() || self.handles.publication_demand.wanted())
				{
					self.transition(live::Input::VideoOpened);
				}
				self.publish_ops();
				if self.live_controller.take_pending_go_live()
					&& let Err(error) = self.start_live()
				{
					tracing::error!(%error, "queued Go Live failed after End Stream");
				}
				self.publish_ops();
			}
			ProgramEvent::SavedDestinations {
				result,
				reply,
				affected,
			} => {
				self.handles.outputs.saving = false;
				let _ = reply.send(result.map(|store| {
					self.handles.outputs.replace_store(store, affected);
					self.transition(live::Input::DestinationsEdited);
					self.publish();
					CommandResult::Snapshot(self.snapshot())
				}));
			}
			ProgramEvent::VideoReady { generation, result } if generation == self.handles.video_generation => {
				self.handles.video_open = None;
				self.observe_demand();
				match result {
					Ok(video) => {
						let keep = self.handles.recorder.active() || self.handles.publication_demand.wanted();
						if self.live_controller.shutting_down()
							|| (!keep && self.live_controller.state() == LiveState::Ending)
						{
							retire_video(&mut self.handles.video_stops, video);
							self.transition(live::Input::VideoCancelled);
						} else {
							self.handles.video = Some(video);
							self.transition(live::Input::VideoOpened);
						}
					}
					Err(error) => self.transition(live::Input::VideoFailed(format!("{error:#}"))),
				}
				self.publish();
			}
			ProgramEvent::OffAirVideoReady { generation, result }
				if generation == self.handles.off_air_video_generation =>
			{
				self.handles.off_air_video_opening = false;
				self.handles.off_air_video_open = None;
				if self.render.compositor.off_air().is_some() && self.handles.off_air_demand.wanted() {
					match result {
						Ok(video) => {
							self.handles.off_air_video_failed = false;
							self.handles.off_air_video = Some(video);
						}
						Err(error) => {
							self.handles.off_air_video_failed = true;
							tracing::warn!(%error, "off-air video encoder unavailable");
						}
					}
				} else if let Ok(video) = result {
					retire_video(&mut self.handles.video_stops, video);
				}
				self.publish();
			}
			ProgramEvent::VideoReady {
				generation,
				result: Ok(video),
				..
			} => {
				let tracked = self.handles.video_open.take().is_some();
				retire_video(&mut self.handles.video_stops, video);
				if tracked && generation != self.handles.video_generation {
					self.transition(live::Input::VideoCancelled);
				}
			}
			ProgramEvent::VideoReady {
				generation,
				result: Err(_),
				..
			} => {
				let tracked = self.handles.video_open.take().is_some();
				if tracked && generation != self.handles.video_generation {
					self.transition(live::Input::VideoCancelled);
				}
			}
			ProgramEvent::OffAirVideoReady { result: Ok(video), .. } => {
				self.handles.off_air_video_open = None;
				retire_video(&mut self.handles.video_stops, video);
			}
			ProgramEvent::OffAirVideoReady { result: Err(_), .. } => {
				self.handles.off_air_video_open = None;
			}
			ProgramEvent::RelayReady { generation, result } if generation == self.handles.relay_generation => {
				self.handles.relay_dial = None;
				match result {
					Ok(relay) => {
						if matches!(
							relay.monitor().state().phase,
							moq_tokio::connection::Phase::Closed { .. }
						) {
							self.transition(live::Input::RelayClosed);
							self.publish();
							return;
						}
						self.handles.relay_since = Some(kio::clock::now());
						self.handles.video_allocator.send_replace(relay.allocator());
						relay.allocator().set_target(Some(crate::ladder::target(
							self.doc.collection.canvas().size(),
							self.doc.collection.canvas().framerate(),
						)));
						self.handles.relay = Some(relay);
						self.spawn_relay_watch();
						self.transition(live::Input::RelayConnected);
					}
					Err(error) => self.transition(live::Input::RelayFailed(format!("{error:#}"))),
				}
				self.publish();
			}
			ProgramEvent::RelayState { generation, state } if generation == self.handles.relay_generation => {
				use moq_tokio::connection::Phase;
				let input = match state.phase {
					Phase::Connected { .. } | Phase::Migrating { .. } => live::Input::RelayConnected,
					Phase::Closed { .. } => {
						self.handles.relay = None;
						self.handles.relay_watch = None;
						live::Input::RelayClosed
					}
					_ => live::Input::RelayDisconnected,
				};
				self.transition(input);
				self.publish();
			}
			// Cancellation can race an already queued successful dial.
			ProgramEvent::RelayReady { result: Ok(relay), .. } => {
				relay.abort(moq_net::Error::Session(moq_net::SessionError::Cancel));
			}
			_ => {}
		}
	}

	pub(super) fn observe_demand(&mut self) {
		if self.live_controller.shutting_down() {
			return;
		}
		self.handles.outputs.prune_failed();
		self.transition(live::Input::DemandChanged(self.handles.publication_demand.wanted()));
		self.handles.audio.recover_preview(|| {
			let bus = self.render.sources.context().audio.config();
			let input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
			let options = program_audio_options(&input);
			moq_audio::encode::Producer::new(
				self.handles._off_air.broadcast(),
				self.handles._off_air_catalog.clone(),
				input,
				&options,
			)
		});
		let off_air_wanted = self.render.compositor.off_air().is_some() && self.handles.off_air_demand.wanted();
		if off_air_wanted
			&& self.handles.off_air_video.is_none()
			&& !self.handles.off_air_video_opening
			&& !self.handles.off_air_video_failed
		{
			self.spawn_off_air_video_open();
		} else if !off_air_wanted {
			self.stop_off_air_video();
		}
		self.transition(live::Input::OutputsState {
			configured: self.handles.outputs.configured(),
			viable: self.handles.outputs.sending(),
			live: self.handles.outputs.live(),
		});
		if !self.handles.recorder.active() {
			self.transition(live::Input::RecordingFinished);
		}
	}

	pub(super) fn spawn_relay_connect(&mut self, delay: Duration) {
		let config = self.handles.relay_config.clone().expect("configured relay");
		self.handles.relay_generation = self.handles.relay_generation.wrapping_add(1);
		let generation = self.handles.relay_generation;
		let origin = program_origin(&self.handles._local_origin);
		let events = self.event_sender.clone();
		self.handles.relay_dial = Some(tokio::spawn(async move {
			kio::clock::sleep(delay).await;
			let result = config
				.client
				.with_publisher(origin)
				.connect(config.url)
				.await
				.context("cannot establish the program relay");
			let _ = events.send(ProgramEvent::RelayReady { generation, result });
		}));
	}

	pub(super) fn spawn_video_open(&mut self) {
		if self.handles.video_open.is_some() {
			return;
		}
		let allocator = self.handles.video_allocator.subscribe();
		self.handles.video_generation = self.handles.video_generation.wrapping_add(1);
		let generation = self.handles.video_generation;
		let gpu = self.render.gpu.clone();
		let scalers = self.render.export.scalers.clone();
		let broadcast = self.handles._publication.broadcast().clone();
		let catalog = self.handles._catalog.clone();
		let canvas = self.doc.collection.canvas();
		let events = self.event_sender.clone();
		let runtime = tokio::runtime::Handle::current();
		self.handles.video_open = Some(tokio::task::spawn_blocking(move || {
			let result = runtime
				.block_on(VideoOutput::new(
					&gpu, &scalers, &broadcast, catalog, canvas, allocator, generation,
				))
				.context("cannot open the program video encoder");
			let _ = events.send(ProgramEvent::VideoReady { generation, result });
		}));
	}

	pub(super) fn spawn_off_air_video_open(&mut self) {
		if self.handles.off_air_video_open.is_some() {
			return;
		}
		self.handles.off_air_video_opening = true;
		self.handles.off_air_video_failed = false;
		self.handles.off_air_video_generation = self.handles.off_air_video_generation.wrapping_add(1);
		let generation = self.handles.off_air_video_generation;
		let allocator = watch::Sender::new(moq_net::bandwidth::Allocator::default()).subscribe();
		let gpu = self.render.gpu.clone();
		let scalers = self.render.export.scalers.clone();
		let broadcast = self.handles._off_air.broadcast().clone();
		let catalog = self.handles._off_air_catalog.clone();
		let canvas = self.doc.collection.canvas();
		let events = self.event_sender.clone();
		let runtime = tokio::runtime::Handle::current();
		self.handles.off_air_video_open = Some(tokio::task::spawn_blocking(move || {
			let result = runtime
				.block_on(VideoOutput::new(
					&gpu, &scalers, &broadcast, catalog, canvas, allocator, generation,
				))
				.context("cannot open the off-air video encoder");
			let _ = events.send(ProgramEvent::OffAirVideoReady { generation, result });
		}));
	}

	pub(super) fn spawn_relay_watch(&mut self) {
		if let Some(watch) = self.handles.relay_watch.take() {
			watch.abort();
		}
		let Some(relay) = self.handles.relay.as_ref() else {
			return;
		};
		self.handles.relay_generation = self.handles.relay_generation.wrapping_add(1);
		let generation = self.handles.relay_generation;
		let monitor = relay.monitor();
		let events = self.event_sender.clone();
		self.handles.relay_watch = Some(tokio::spawn(async move {
			// The connection may already have closed between dial and watch.
			// Waiting on that terminal revision would skip its only close event.
			let mut state = monitor.state();
			loop {
				let revision = state.lifecycle_revision;
				let closed = matches!(state.phase, moq_tokio::connection::Phase::Closed { .. });
				if events.send(ProgramEvent::RelayState { generation, state }).is_err() || closed {
					break;
				}
				let Ok(next) = monitor.lifecycle_changed(revision).await else {
					break;
				};
				state = next;
			}
		}));
	}

	pub(super) fn end_live(&mut self) -> anyhow::Result<CommandResult> {
		self.observe_demand();
		let already_ending = self.live_controller.state() == LiveState::Ending;
		self.transition(live::Input::EndStream);
		if already_ending {
			return Ok(CommandResult::Snapshot(self.snapshot()));
		}
		self.handles.outputs.clear_errors();
		let keep_video = self.handles.recorder.active() || self.handles.publication_demand.wanted();
		// A sender clone keeps the worker alive while the ending task flushes a
		// retained ladder. Do not clone it when the worker itself is being taken,
		// otherwise `VideoOutput::stop` can wait forever for the clone to drop.
		let video_sender = keep_video
			.then(|| {
				self.handles
					.video
					.as_ref()
					.and_then(|video| video.frames.as_ref().cloned())
			})
			.flatten();
		let video = (!keep_video).then(|| self.handles.video.take()).flatten();
		if video.is_some() {
			// The controller must stop claiming this worker before Ended. The
			// ending task now owns the only handle and will retire it there.
			self.transition(live::Input::VideoTransferred);
		}
		let ending_video = video.is_some() || video_sender.is_some();
		if let Some(watch) = self.handles.relay_watch.take() {
			watch.abort();
		}
		self.handles.relay_generation = self.handles.relay_generation.wrapping_add(1);
		let relay = self.handles.relay.take();
		let events = self.event_sender.clone();
		if let Some(ending) = self.handles.ending.take() {
			ending.abort();
		}
		self.handles.ending = Some(tokio::spawn(async move {
			let video = tokio::task::spawn_blocking(move || {
				if let Some(mut video) = video {
					if let Some(sender) = &video.frames {
						VideoOutput::flush_sender(sender);
					}
					Some(video.stop())
				} else {
					if let Some(sender) = video_sender.as_ref() {
						VideoOutput::flush_sender(sender);
					}
					None
				}
			})
			.await
			.ok()
			.flatten();
			if let Some(relay) = relay
				&& let Err(error) = relay.close().await
			{
				tracing::warn!(%error, "relay did not close cleanly after End Stream");
			}
			let _ = events.send(ProgramEvent::Ended { finished: video });
		}));
		self.handles.ending_video = ending_video;
		self.publish_ops();
		Ok(CommandResult::Snapshot(self.snapshot()))
	}

	pub(super) fn handle_preview(&mut self, reply: oneshot::Sender<anyhow::Result<CommandResult>>) {
		if self.preview_dirty {
			self.preview_waiting.push(reply);
			return;
		}
		if self.preview_inflight {
			self.preview_waiting.push(reply);
			return;
		}
		let Some((key, revision)) = self.preview_target() else {
			self.preview_waiting.push(reply);
			self.preview_retry = true;
			return;
		};
		let generation = self.preview_generation;
		if let Some(entry) = self.render.read_cache.lock().unwrap().get(&key) {
			let _ = reply.send(Ok(CommandResult::PreviewFrame {
				size: entry.size,
				jpeg: entry.jpeg.clone(),
			}));
			return;
		}
		let result = self.render.preview_copy(self.doc.collection.canvas());
		match result {
			Ok(Some((size, pending))) => {
				self.preview_inflight = true;
				let events = self.event_sender.clone();
				tokio::spawn(async move {
					let result = tokio::task::spawn_blocking(move || encode_preview(size, pending))
						.await
						.map_err(|error| anyhow::anyhow!("preview worker stopped: {error}"))
						.and_then(|result| result);
					let _ = events.send(ProgramEvent::JpegReady {
						key,
						revision,
						generation,
						size,
						result,
						replies: vec![reply],
					});
				});
			}
			Ok(None) => {
				self.preview_waiting.push(reply);
				self.preview_retry = true;
			}
			Err(error) => {
				let _ = reply.send(Err(error));
			}
		}
	}

	pub(super) fn preview_target(&self) -> Option<(JpegKey, u64)> {
		self.render.compositor.preview_revision().map_or_else(
			|| {
				Some((
					JpegKey::Preview(PreviewStage::Program),
					self.render.compositor.program_frame().revision(),
				))
			},
			|revision| Some((JpegKey::Preview(PreviewStage::OffAir), revision)),
		)
	}

	pub(super) fn stop_video(&mut self) {
		if let Some(video) = self.handles.video.take() {
			retire_video(&mut self.handles.video_stops, video);
		}
		self.render.health.encoder_load = 0;
	}

	pub(super) fn drain_video_stops(&mut self) {
		while let Some(result) = self.handles.video_stops.try_join_next() {
			let _ = result;
		}
	}

	pub(super) fn stop_off_air_video(&mut self) {
		self.handles.off_air_video_generation = self.handles.off_air_video_generation.wrapping_add(1);
		self.handles.off_air_video_opening = false;
		self.handles.off_air_video_failed = false;
		if let Some(video) = self.handles.off_air_video.take() {
			retire_video(&mut self.handles.video_stops, video);
		}
	}

	pub(super) fn apply(&mut self, command: Command) -> anyhow::Result<CommandResult> {
		let mut label = None;
		if let Command::Take(id) | Command::Cut(Some(id)) | Command::SetOffAir(Some(id)) = &command {
			self.doc.collection.scene_by_id(*id).ok_or(edit::Rejected::Missing)?;
		}
		match command {
			Command::Guest(action) => return self.guest_command(action),
			Command::Edit {
				mutation,
				expected_revision,
			} => {
				if expected_revision.is_some_and(|expected| expected != self.doc.revision) {
					return Err(edit::Rejected::Revision.into());
				}
				let clear = match &mutation {
					edit::Mutation::PatchAudio(name, patch) if patch.heard == Some(false) => Some(name.clone()),
					_ => None,
				};
				let (draft, gesture) = mutation.draft(&self.doc.collection)?;
				if self.commit(draft, gesture, |name| clear.as_deref() == Some(name))? {
					self.sync_sources();
					self.changed();
				}
			}
			Command::Undo | Command::Redo => {
				let cursor = self.doc.history.position();
				let target = if matches!(command, Command::Undo) {
					cursor.checked_sub(1)
				} else {
					(cursor < self.doc.history.entries().len()).then_some(cursor + 1)
				};
				if let Some(target) = target {
					label = self
						.doc
						.history
						.entries()
						.nth(cursor.min(target))
						.map(|edit| edit.label.clone());
					let mut history = self.doc.history.clone();
					let mut next = (*self.doc.collection).clone();
					let mut heard = self.doc.live_heard.clone();
					history.seek_routed(&mut next, &mut heard, target)?;
					if matches!(command, Command::Undo) {
						// An undo can remove a placement from the old program scene while
						// the same source remains on air in another scene taken since then.
						// Keep that independent automatic route. Redo deliberately does
						// not do this because it reapplies the placement's route change.
						let program = Self::drawn_sources(&next, self.render.compositor.program_scene());
						heard.extend(
							self.doc
								.live_heard
								.iter()
								.filter(|name| program.contains(*name))
								.cloned(),
						);
					}
					self.prune_routes(&next, &mut heard);
					self.adopt_collection(next)?;
					self.doc.history = history;
					self.doc.live_heard = heard;
					self.sync_sources();
					self.changed();
				}
			}
			Command::Take(scene) => {
				if self.render.compositor.program_scene() == Some(scene) {
					self.render.compositor.set_off_air(&self.doc.collection, None)?;
				} else {
					let before = self.visible_sources();
					self.doc.collection.takes(scene)?;
					self.render.compositor.transition(
						&self.doc.collection,
						Some(scene),
						self.doc.collection.transition().clone(),
						kio::clock::now(),
					)?;
					self.hear_sources(before, self.scene_sources(Some(scene)));
				}
				self.changed();
			}
			Command::Cut(scene) => {
				if let Some(scene) = scene {
					self.doc.collection.takes(scene)?;
				}
				let before = self.visible_sources();
				self.render.compositor.cut(&self.doc.collection, scene)?;
				self.hear_sources(before, self.scene_sources(scene));
				self.changed();
			}
			Command::SetOffAir(scene) => {
				self.render.compositor.set_off_air(&self.doc.collection, scene)?;
				self.changed();
			}
			Command::Play(name) => self.media(&name, true)?,
			Command::Stop(name) => self.media(&name, false)?,
			Command::Panic => {
				let mut draft = self
					.doc
					.collection
					.draft("Panic: mute inputs, hide top layer, cut to blank");
				for (name, source) in self.doc.collection.sources() {
					if matches!(source, Source::Broadcast { .. }) {
						let audio = self.doc.collection.audio().get(name).cloned().unwrap_or_default();
						if !audio.muted() || audio.heard() {
							draft.set_audio(name, Some(audio.with_heard(false).with_muted(true)))?;
						}
					}
				}
				for (index, item) in self.doc.collection.top().iter().enumerate() {
					let mut hidden = item.clone();
					hidden.visible = false;
					draft.set_item(&Layer::top(), index, hidden)?;
				}
				let show = self.doc.collection.clone();
				self.commit(draft, None, |name| {
					matches!(show.sources().get(name), Some(Source::Broadcast { .. }))
				})?;
				self.render.compositor.cut(&self.doc.collection, None)?;
				self.sync_sources();
				self.changed();
			}
			#[cfg(test)]
			Command::HoldRender(_) => unreachable!("handled by Program::handle"),
			Command::PreviewFrame | Command::Thumbnail(_) => unreachable!("handled by Program::handle"),
			Command::GoLive | Command::EndStream => unreachable!("handled by Program::handle"),
			Command::Extension(ExtensionCommand::Egress(_)) => unreachable!("handled by Program::handle"),
			Command::Extension(ExtensionCommand::StartRecording) => {
				self.ensure_audio()?;
				anyhow::ensure!(self.handles.audio.opus.available(), "program audio unavailable");
				self.handles.recorder.start()?;
				self.transition(live::Input::StartRecording);
				self.publish_ops();
			}
			Command::Extension(ExtensionCommand::StopRecording) => {
				self.transition(live::Input::StopRecording);
				self.publish_ops();
			}
			Command::Shutdown => {
				self.transition(live::Input::Shutdown);
				self.publish();
			}
		}
		let snapshot = self.snapshot();
		let result = label.map_or_else(
			|| CommandResult::Snapshot(snapshot.clone()),
			|label| CommandResult::Label(Some(label), snapshot.clone()),
		);
		Ok(result)
	}

	pub(super) fn media(&mut self, name: &str, play: bool) -> anyhow::Result<()> {
		match self.doc.collection.sources().get(name) {
			None => return Err(edit::Rejected::Missing.into()),
			Some(Source::Media { .. }) => {}
			Some(_) => return Err(edit::Rejected::NotMediaSource.into()),
		}
		let feed = self
			.render
			.sources
			.get(name)
			.with_context(|| format!("media source `{name}` is not running"))?;
		if play {
			feed.play()?;
		} else {
			feed.stop()?;
		}
		self.publish_ops();
		Ok(())
	}

	/// Validate the draft before changing either the mixer or history.
	/// The caller publishes once, after any accompanying routing or cut.
	pub(super) fn commit(
		&mut self,
		draft: Draft,
		gesture: Option<u64>,
		silence: impl Fn(&str) -> bool,
	) -> anyhow::Result<bool> {
		let (next, edit) = draft.into_parts()?;
		let mut heard = self.doc.live_heard.clone();
		self.prune_routes(&next, &mut heard);
		let scene = self.render.compositor.program_scene();
		let before = self.visible_sources();
		for name in Self::drawn_sources(&next, scene) {
			if next.sources().get(&name).is_some_and(Source::has_audio)
				&& (!before.contains(&name) || !self.doc.collection.sources().get(&name).is_some_and(Source::has_audio))
			{
				heard.insert(name);
			}
		}
		heard.retain(|name| !silence(name));
		if edit.changes.is_empty() && heard == self.doc.live_heard {
			return Ok(false);
		}
		self.adopt_collection(next)?;
		let routes = heard
			.symmetric_difference(&self.doc.live_heard)
			.map(|name| (name.clone(), heard.contains(name)))
			.collect();
		self.doc.live_heard = heard;
		self.doc.history.record_routed(edit, gesture, routes);
		Ok(true)
	}

	pub(super) fn prune_routes(&self, next: &Collection, heard: &mut BTreeSet<String>) {
		// A replacement can inherit the live input on program, but never
		// start an unrelated off-air input under a reused name.
		let visible = Self::drawn_sources(next, self.render.compositor.program_scene());
		heard.retain(|name| {
			next.sources().get(name).is_some_and(Source::has_audio)
				&& (visible.contains(name)
					|| self.doc.collection.sources().get(name) == next.sources().get(name)
					|| !self.doc.live_heard.contains(name))
		});
	}

	pub(super) fn adopt_collection(&mut self, next: Collection) -> anyhow::Result<()> {
		self.check_guests(&next)?;
		// Refresh asynchronous recorder completion before applying the resize guard.
		self.observe_demand();
		let resized = next.canvas() != self.doc.collection.canvas();
		anyhow::ensure!(
			!resized || self.live_controller.can_resize(),
			edit::Rejected::StreamActive
		);
		if resized {
			self.render.compositor.fit(&next)?;
		}
		self.doc.collection = Arc::new(next);
		self.render.compositor.retain(&self.doc.collection);
		self.doc.dirty = true;
		if resized {
			// A program opener may still be probing the old canvas. Its generation
			// is invalidated before the replacement is requested.
			self.handles.video_generation = self.handles.video_generation.wrapping_add(1);
			// Both local preview encoders use the new canvas. Off-air demand is independent
			// from the live controller, so stop it before replacing the collection.
			self.stop_off_air_video();
			self.transition(live::Input::CanvasChanged);
			self.observe_demand();
		}
		Ok(())
	}

	pub(super) fn sync_sources(&mut self) {
		self.render
			.peak_audio_levels
			.retain(|name, _| self.doc.collection.sources().contains_key(name));
		let drivers = self
			.render
			.sources
			.sync_routed(&self.doc.collection, &self.doc.live_heard);
		for driver in drivers {
			self.render.source_tasks.spawn_on(driver.run(), &self.render.io);
		}
		self.render.sources.set_on_program(&self.visible_sources());
		if let Some(guests) = &mut self.guests {
			guests.sync(&self.doc.collection, &self.render.sources);
		}
	}

	pub(super) fn media_playback(&self, name: &str, feed: &moq_scene::source::Feed) -> Option<PlaybackState> {
		matches!(self.doc.collection.sources().get(name), Some(Source::Media { .. })).then(|| {
			let run = feed.run();
			PlaybackState {
				play: run.play,
				begun: run.begun,
				ended: run.ended,
				// An ended timestamp also describes the first pass of a looping
				// source. The feed is stopped only after an explicit Stop, and a
				// subsequent Play resets `ended`.
				stopped: feed.is_stopped(),
			}
		})
	}

	pub(super) fn visible_sources(&self) -> BTreeSet<String> {
		self.scene_sources(self.render.compositor.program_scene())
	}

	pub(super) fn scene_sources(&self, scene: Option<SceneId>) -> BTreeSet<String> {
		Self::drawn_sources(&self.doc.collection, scene)
	}

	pub(super) fn drawn_sources(show: &Collection, scene: Option<SceneId>) -> BTreeSet<String> {
		let layers = scene.into_iter().map(LayerId::Scene).chain([LayerId::Top]);
		show.drawn(layers).into_iter().map(|item| item.source.clone()).collect()
	}

	pub(super) fn hear_sources(&mut self, before: BTreeSet<String>, after: BTreeSet<String>) {
		for name in after.difference(&before) {
			let Some(source) = self.doc.collection.sources().get(name) else {
				continue;
			};
			if !source.has_audio() {
				continue;
			}
			self.doc.live_heard.insert(name.clone());
		}
		self.sync_sources();
	}

	pub(super) fn changed(&mut self) {
		self.doc.revision = self.doc.revision.wrapping_add(1);
		self.preview_generation = self.preview_generation.wrapping_add(1);
		self.preview_dirty = true;
		self.preview_retry = false;
		let mut cache = self.render.read_cache.lock().unwrap();
		cache.set_revision(JpegKey::Preview(PreviewStage::Program), None);
		cache.set_revision(JpegKey::Preview(PreviewStage::OffAir), None);
		drop(cache);

		self.publish();
		self.doc.flush_autosave();
	}

	pub(super) fn finish_audio(&mut self) {
		let (off_air, opus) = self.handles.audio.finish();
		if let Some(Err(err)) = off_air {
			tracing::error!(%err, "off-air audio encoder did not finish cleanly");
		}
		if let Some(result) = opus {
			match result {
				Ok(finished) => self.handles.audio_finished = Some(finished),
				Err(err) => tracing::error!(%err, "program audio encoder did not finish cleanly"),
			}
		}
		if let Err(err) = self.handles._catalog.finish() {
			tracing::error!(%err, "program catalog did not finish cleanly");
		}
		if let Err(err) = self.handles._off_air_catalog.finish() {
			tracing::error!(%err, "off-air catalog did not finish cleanly");
		}
	}

	pub(super) fn frame(&mut self, tick: Instant) {
		self.handles.outputs.reap_retiring();
		let started = kio::clock::now();
		let shown = self.render.thumbnails.shown(started);
		self.render.compositor.set_thumbnails(shown.clone());
		if let Err(err) = self
			.render
			.compositor
			.render(&self.doc.collection, &self.render.sources, tick)
		{
			self.render.health.render_error = Some(err.to_string());
			self.render.thumbnails.fail(&err);
			self.preview_retry = false;
			for reply in self.preview_waiting.drain(..) {
				let _ = reply.send(Err(anyhow::anyhow!("cannot render preview: {err}")));
			}

			return;
		}
		self.preview_dirty = false;
		{
			let mut read_cache = self.render.read_cache.lock().unwrap();
			read_cache.set_revision(
				JpegKey::Preview(PreviewStage::Program),
				Some(self.render.compositor.program_frame().revision()),
			);
			if let Some(revision) = self.render.compositor.preview_revision() {
				read_cache.set_revision(JpegKey::Preview(PreviewStage::OffAir), Some(revision));
			} else {
				read_cache.set_revision(JpegKey::Preview(PreviewStage::OffAir), None);
			}
			for (thumbnail, _) in shown {
				read_cache.set_revision(
					JpegKey::Thumbnail(thumbnail.clone()),
					self.render.compositor.thumbnail_revision(&thumbnail),
				);
			}
		}
		if !self.preview_inflight && (!self.preview_waiting.is_empty() || self.preview_retry) {
			self.preview_retry = false;
			let replies = std::mem::take(&mut self.preview_waiting);
			for reply in replies {
				self.handle_preview(reply);
			}
		}
		self.render.health.render_error = None;
		self.render.health.frame_time = Some(started.elapsed());
		self.render.answer_thumbnails(&self.event_sender);
		self.render.update_peaks();
		if let Ok(pts) = self.render.clock.capture_video(tick) {
			self.render.last_video = Some(pts);
			let mut tick = export::Tick {
				pool: &mut self.render.export,
				gpu: &self.render.gpu,
				compositor: &self.render.compositor,
				copies: &mut self.render.health.gpu_copies,
				timestamp: pts,
				current: None,
				off_air: None,
				capacity: export::capacity(
					self.handles.video.is_some(),
					self.handles.off_air_video.is_some(),
					self.handles.outputs.worker_count(),
					self.handles.video_stops.len(),
					self.handles.outputs.retiring(),
					self.handles.ending_video,
				),
			};
			if let Some(video) = &mut self.handles.video {
				video.send(&mut tick, self.handles.recorder.active());
			}
			let mut off_air_error = None;
			if let Some(video) = &mut self.handles.off_air_video {
				video.send_off_air(&mut tick);
				off_air_error = video.failure();
			}
			self.handles
				.outputs
				.frame(&mut tick, self.doc.collection.canvas().framerate_value());
			if let Some(error) = off_air_error {
				tracing::warn!(%error, "off-air video encoder stopped");
				self.stop_off_air_video();
				self.handles.off_air_video_failed = true;
			}
		}
		self.render.export.shrink(
			(export::QUEUED + 1)
				.saturating_mul(
					(self.handles.video.is_some() as usize)
						+ (self.handles.off_air_video.is_some() as usize)
						+ self.handles.outputs.worker_count()
						+ self.handles.video_stops.len()
						+ self.handles.outputs.retiring()
						+ self.handles.ending_video as usize,
				)
				.saturating_add(1)
				.max(export::SLOTS),
		);
		let video_failed = self.handles.video.as_ref().and_then(VideoOutput::failure);
		let mut encoded = 0u64;
		for video in self
			.handles
			.video
			.iter()
			.chain(self.handles.off_air_video.iter())
			.chain(self.handles.outputs.workers())
		{
			self.render.health.gpu_copies = self
				.render
				.health
				.gpu_copies
				.saturating_add(video.copies.swap(0, Ordering::Relaxed));
			encoded = encoded.saturating_add(video.encoded.swap(0, Ordering::Relaxed));
		}
		self.render.encoder_samples.push_back((started, encoded));
		while self
			.render
			.encoder_samples
			.front()
			.is_some_and(|(sample, _)| started.saturating_duration_since(*sample) >= ENCODER_WINDOW)
		{
			self.render.encoder_samples.pop_front();
		}
		let total = self.render.encoder_samples.iter().map(|(_, count)| *count).sum::<u64>();
		let elapsed = self
			.render
			.encoder_samples
			.front()
			.map_or(ENCODER_WINDOW, |(sample, _)| {
				started.saturating_duration_since(*sample).max(ENCODER_WINDOW)
			});
		self.render.health.encoder_load = total
			.saturating_mul(1_000_000_000)
			.checked_div(elapsed.as_nanos().min(u128::from(u64::MAX)) as u64)
			.unwrap_or(0);
		if let Some(error) = video_failed {
			self.transition(live::Input::VideoFailed(error));
			self.publish();
		}
	}

	pub(super) fn snapshot(&self) -> Arc<TelemetrySnapshot> {
		self.telemetry_published.borrow().clone()
	}

	pub(super) fn publish(&mut self) {
		self.publish_with_ops(false);
	}

	pub(super) fn publish_ops(&mut self) {
		self.publish_with_ops(true);
	}

	pub(super) fn publish_with_ops(&mut self, force_ops: bool) {
		let guests = self
			.guests
			.as_ref()
			.map(|room| room.publish(self.live_controller.state(), self.handles._publication.broadcast()))
			.unwrap_or_default();
		let mut health = self.render.health.clone();
		health.render_error = health
			.render_error
			.or_else(|| self.live_controller.render_error().map(str::to_owned));
		let destinations = self.handles.outputs.snapshot();
		let recording = self.handles.recorder.status();
		let previous_show = self.show_published.borrow().clone();
		let previous_ops = self.ops_published.borrow().clone();
		let ops_changed = force_ops
			|| guests != previous_ops.guests
			|| destinations != previous_ops.destinations
			|| recording != previous_ops.recording;
		let ops = if ops_changed {
			Arc::new(OpsState {
				ops_revision: previous_ops.ops_revision.wrapping_add(1),
				guests: guests.clone(),
				destinations: destinations.clone(),
				recording: recording.clone(),
			})
		} else {
			previous_ops
		};
		let durable_changed = previous_show.revision != self.doc.revision;
		let show = if durable_changed {
			let label = |position| {
				self.doc
					.history
					.entries()
					.nth(position)
					.map(|entry| entry.label.clone())
			};
			Arc::new(ShowState {
				revision: self.doc.revision,
				collection: self.doc.collection.clone(),
				program_scene: self.render.compositor.program_scene(),
				off_air_scene: self.render.compositor.off_air(),
				undo: self.doc.history.position().checked_sub(1).and_then(label),
				redo: label(self.doc.history.position()),
			})
		} else {
			previous_show
		};

		let mut sources = BTreeMap::new();
		for (name, feed) in self.render.sources.iter() {
			let audio = self.doc.collection.audio().get(name);
			sources.insert(
				name.to_owned(),
				SourceSnapshot {
					status: feed.status(),
					heard: self.doc.live_heard.contains(name) || audio.is_some_and(|a| a.heard()),
					muted: audio.is_some_and(|a| a.muted()),
					peak: self.render.peak_audio_levels.get(name).copied().unwrap_or_default(),
					playback: self.media_playback(name, feed),
					size: feed
						.picture_size()
						.or_else(|| self.render.compositor.picture_size(name))
						.or_else(|| feed.source().size()),
				},
			);
		}
		// Publish telemetry before notifying the operational and show watches. This
		// keeps a WebSocket that wakes on either watch from observing an older sample.
		let audio_pts = *self.handles.audio.pts.borrow();
		self.telemetry_published.send_replace(Arc::new(TelemetrySnapshot {
			show: show.clone(),
			ops: ops.clone(),
			sources,
			peak_audio_levels: self.render.peak_audio_levels.clone(),
			live: self.live_controller.state(),
			health,
			video_pts: self.render.last_video,
			audio_pts,
			#[cfg(test)]
			canvas_opens: self.handles.video_generation,
			#[cfg(test)]
			preview_encoders: (self.handles.video.is_some(), self.handles.off_air_video.is_some()),
			#[cfg(test)]
			destination_tracks: self.handles.outputs.tracks(),
			#[cfg(test)]
			source_tasks: self.render.source_tasks.len(),
			#[cfg(test)]
			peak_window_start: self.render.peak_window_start,
		}));
		if ops_changed {
			self.ops_published.send_replace(ops);
		}
		if durable_changed {
			self.show_published.send_replace(show.clone());
		}
	}
}

impl ShowDoc {
	pub(super) fn flush_autosave(&mut self) {
		let (Some(path), Some(worker)) = (&self.scene_path, &self.autosave) else {
			return;
		};
		if !self.dirty {
			return;
		}
		let Ok(text) = self.collection.to_toml() else { return };
		let bytes = text.into_bytes();
		// An older write may still be in flight during undo. Skip a duplicate
		// request, but keep dirty so shutdown rechecks after any failed retries.
		if self.last_requested.as_ref() == Some(&bytes) && worker.last_saved.lock().unwrap().as_ref() == Some(&bytes) {
			return;
		}
		worker.queue(AutosaveRequest {
			path: path.clone(),
			bytes: bytes.clone(),
		});
		self.last_requested = Some(bytes);
	}
}

impl Drop for Program {
	fn drop(&mut self) {
		if !*self.stopped.borrow() {
			if let Some(ending) = self.handles.ending.take() {
				ending.abort();
			}
			self.shutdown_lifecycle();
			self.stopped.send_replace(true);
			if let Some(relay) = self.handles.relay.take() {
				relay.abort(moq_net::Error::Session(moq_net::SessionError::Cancel));
			}
		}
	}
}
