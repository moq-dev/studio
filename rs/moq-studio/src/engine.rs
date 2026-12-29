//! The headless, actor-owned mixer engine.
//!
//! The public [`Engine`] is deliberately a small handle. The program thread
//! owns the collection, edit history, live sources, compositor, and program
//! clock. Readers receive immutable snapshots over a watch channel and never
//! take a lock used by the render loop.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::task::Poll;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context;
use kio::clock::Instant;
use kuic_sock::DialPolicy;
use moq_scene::source::{self, Sources, Status};
use moq_scene::{
	Audio, Collection, Compositor, Detail, Edit, History, Id, Item, Layer, LayerId, SceneId, Source, Thumbnail,
};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{autosave, destinations, record};

mod canvas;
mod outputs;
mod thumbnails;
pub use outputs::Status as DestinationStatus;

pub mod guests;

pub const AUDIO_BITRATE: moq_net::bandwidth::Rate = moq_net::bandwidth::Rate::from_kbps(128);
const COMMAND_CAPACITY: usize = 64;
const AUDIO_PERIOD: Duration = Duration::from_millis(10);
const AUDIO_RESYNC: Duration = Duration::from_millis(100);
const PEAK_WINDOW: Duration = Duration::from_millis(100);

/// Headless device selection for the compositor and encoder probe.
#[derive(Clone)]
pub struct Gpu {
	pub device: wgpu::Device,
	pub queue: wgpu::Queue,
}

impl Gpu {
	/// Open the best adapter for headless rendering.
	pub async fn new() -> anyhow::Result<Self> {
		let backends = wgpu::Backends::PRIMARY;
		let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
			backends,
			..wgpu::InstanceDescriptor::new_without_display_handle()
		});
		let descriptor = wgpu::DeviceDescriptor {
			label: Some("moq-studio"),
			..Default::default()
		};
		let mut adapters = instance.enumerate_adapters(backends).await;
		adapters.sort_by_key(|adapter| match adapter.get_info().device_type {
			wgpu::DeviceType::DiscreteGpu => 0,
			wgpu::DeviceType::IntegratedGpu => 1,
			wgpu::DeviceType::VirtualGpu => 2,
			wgpu::DeviceType::Other => 3,
			wgpu::DeviceType::Cpu => 4,
		});
		if adapters.is_empty() {
			anyhow::bail!("no GPU adapter for {backends:?}");
		}
		let mut failures = Vec::new();
		for adapter in adapters {
			let info = adapter.get_info();
			match moq_video::render::request_device(&adapter, &descriptor).await {
				Ok((device, queue)) => {
					tracing::info!(adapter = %info.name, backend = %info.backend, "using GPU adapter");
					return Ok(Self { device, queue });
				}
				Err(error) => {
					tracing::warn!(adapter = %info.name, backend = %info.backend, %error, "skipping GPU adapter");
					failures.push(format!("{} ({}) => {error:#}", info.name, info.backend));
				}
			}
		}
		anyhow::bail!("cannot open any GPU adapter: {}", failures.join("; "))
	}
}

/// The lifecycle of the program output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LiveState {
	#[default]
	Off,
	Starting,
	Live,
	Ending,
}

/// The source data made available to API readers.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceSnapshot {
	pub status: Status,
	pub heard: bool,
	pub muted: bool,
	pub peak: f32,
	pub playback: Option<PlaybackState>,
	/// The picture's width and height in pixels, once known.
	pub size: Option<(u32, u32)>,
}

/// State of a media source's current run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaybackState {
	pub play: u64,
	pub begun: Option<Instant>,
	pub ended: Option<Instant>,
	pub stopped: bool,
}

/// Lightweight performance and output health data. Counters are updated by
/// the program actor, so a snapshot is internally consistent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HealthSnapshot {
	pub frame_time: Option<Duration>,
	pub gpu_copies: u64,
	/// Encoded video frames per second across program rungs and direct destinations.
	pub encoder_load: u64,
	pub render_error: Option<String>,
}

/// Immutable state published after every command and rendered frame.
#[derive(Clone, Debug)]
pub struct StateSnapshot {
	pub revision: u64,
	pub collection: Arc<Collection>,
	pub program_scene: Option<SceneId>,
	pub off_air_scene: Option<SceneId>,
	pub undo: Option<String>,
	pub redo: Option<String>,
	pub sources: BTreeMap<String, SourceSnapshot>,
	pub guests: guests::Roster,
	pub peak_audio_levels: BTreeMap<String, f32>,
	pub live: LiveState,
	pub destinations: Vec<DestinationStatus>,
	pub recording: Option<record::Status>,
	#[cfg(test)]
	pub canvas_opens: u64,
	#[cfg(test)]
	pub destination_tracks: usize,
	pub health: HealthSnapshot,
	/// Latest timestamps stamped on program video and audio.
	pub video_pts: Option<moq_net::Timestamp>,
	pub audio_pts: Option<moq_net::Timestamp>,
}

impl StateSnapshot {
	fn initial(collection: Collection) -> Self {
		Self {
			revision: 0,
			collection: Arc::new(collection),
			program_scene: None,
			off_air_scene: None,
			undo: None,
			redo: None,
			sources: BTreeMap::new(),
			guests: Default::default(),
			peak_audio_levels: BTreeMap::new(),
			live: LiveState::Off,
			destinations: Vec::new(),
			recording: None,
			#[cfg(test)]
			canvas_opens: 0,
			#[cfg(test)]
			destination_tracks: 0,
			health: HealthSnapshot::default(),
			video_pts: None,
			audio_pts: None,
		}
	}
}

/// The typed operations accepted by the program actor.
#[derive(Debug)]
pub enum Command {
	/// Edits sharing a gesture, such as the steps of one drag, undo together.
	ApplyEdit(Edit, Option<u64>),
	Undo,
	Redo,
	Take(SceneId),
	Cut(Option<SceneId>),
	SetOffAir(Option<SceneId>),
	SetAudio {
		source: String,
		audio: Option<Audio>,
	},
	Play(String),
	Stop(String),
	AddTopItem(Item),
	UpdateTopItem {
		id: Id,
		item: Item,
	},
	DeleteTopItem(Id),
	Panic,
	PreviewFrame,
	/// A small picture of one scene or source, drawn while someone keeps asking.
	Thumbnail(Thumbnail),
	GoLive,
	EndStream,
	Guest(guests::Action),
	/// Destination and recording controls.
	Extension(ExtensionCommand),
	Shutdown,
}

#[derive(Debug)]
pub enum ExtensionCommand {
	Egress(destinations::Change),
	StartRecording,
	StopRecording,
}

/// A command's result. Mutating operations return the same immutable state that
/// is published to readers, avoiding a second read race in API handlers.
#[derive(Clone, Debug)]
pub enum CommandResult {
	Snapshot(Arc<StateSnapshot>),
	Label(Option<String>, Arc<StateSnapshot>),
	Message(String, Arc<StateSnapshot>),
	Invite(crate::guests::Invite, Arc<StateSnapshot>),
	PreviewFrame {
		size: moq_video::Size,
		jpeg: bytes::Bytes,
	},
	/// `None` until it has a picture to show.
	Thumbnail(Option<bytes::Bytes>),
}

struct Envelope {
	command: Command,
	reply: oneshot::Sender<anyhow::Result<CommandResult>>,
}

/// Configuration used to create an actor-owned engine.
pub struct Launch {
	pub gpu: Gpu,
	pub collection: Collection,
	/// The scene file used by the autosave worker. `None` disables autosaving.
	pub scene_path: Option<PathBuf>,
	pub destinations: Option<PathBuf>,
	pub recordings: PathBuf,
	#[cfg(test)]
	pub video_allocator: moq_net::bandwidth::Allocator,
	/// Existing relay subscriptions. A local origin is used when absent.
	pub origin: Option<moq_net::origin::Consumer>,
	pub guests: Option<crate::guests::Joining>,
	/// Optional relay publisher. The client presents the local program origin
	/// and is kept alive for the duration of each live session.
	pub relay: Option<Relay>,
	/// Directory relative paths in the collection resolve against.
	pub source_dir: Option<PathBuf>,
	pub command_capacity: usize,
	/// Which destination addresses the egress dialer may reach.
	pub destination_policy: DialPolicy,
}

impl Launch {
	pub fn new(gpu: Gpu, collection: Collection) -> Self {
		Self {
			gpu,
			collection,
			scene_path: None,
			destinations: None,
			recordings: "recordings".into(),
			#[cfg(test)]
			video_allocator: Default::default(),
			origin: None,
			guests: None,
			relay: None,
			source_dir: None,
			command_capacity: COMMAND_CAPACITY,
			destination_policy: DialPolicy::public(),
		}
	}
}

#[derive(Clone)]
pub struct Relay {
	pub client: moq_tokio::Client,
	pub url: url::Url,
}

/// A handle to the actor. Cloning it is cheap and safe for API readers.
#[derive(Clone)]
pub struct Engine {
	commands: mpsc::Sender<Envelope>,
	snapshot: watch::Receiver<Arc<StateSnapshot>>,
	stopped: watch::Receiver<bool>,
	program: moq_net::origin::Consumer,
	stop_flag: Arc<AtomicBool>,
	join: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl Drop for Engine {
	fn drop(&mut self) {
		// Explicit `shutdown` is the synchronous API.  The last handle still
		// owns the command sender while `Drop` runs, so hand the actor a shutdown
		// envelope and let a reaper join it after this handle releases that sender.
		// This keeps a dropped handle from leaving a program thread behind while
		// avoiding a blocking join from an arbitrary Tokio task.
		if Arc::strong_count(&self.join) != 1 {
			return;
		}
		let Some(thread) = self.join.lock().unwrap().take() else {
			return;
		};
		self.stop_flag.store(true, Ordering::Release);
		let (reply, _result) = oneshot::channel();
		let _ = self.commands.try_send(Envelope {
			command: Command::Shutdown,
			reply,
		});
		std::thread::Builder::new()
			.name("program-reaper".into())
			.spawn(move || {
				if thread.join().is_err() {
					tracing::error!("program thread panicked while being dropped");
				}
			})
			.ok();
	}
}

impl Engine {
	/// Start the dedicated program thread and return its non-blocking handle.
	pub async fn start(launch: Launch) -> anyhow::Result<Self> {
		let capacity = launch.command_capacity.max(1);
		let initial = Arc::new(StateSnapshot::initial(launch.collection.clone()));
		let (commands, receiver) = mpsc::channel(capacity);
		let (published, snapshot) = watch::channel(initial);
		let (stopped, stopped_rx) = watch::channel(false);
		let stop_flag = Arc::new(AtomicBool::new(false));
		let actor_stop = stop_flag.clone();
		let initial_saved = launch.scene_path.as_ref().and_then(|path| std::fs::read(path).ok());
		let (ready_tx, ready_rx) = oneshot::channel();
		let thread = std::thread::Builder::new()
			.name("program".into())
			.spawn(move || {
				let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
					Ok(runtime) => runtime,
					Err(err) => {
						let _ = ready_tx.send(Err(anyhow::anyhow!("cannot start program runtime: {err}")));
						return;
					}
				};
				runtime.block_on(async move {
					let actor = match Program::new(launch, published, stopped.clone(), actor_stop, initial_saved) {
						Ok(actor) => {
							let program = program_origin(&actor._local_origin);
							let _ = ready_tx.send(Ok(program));
							actor
						}
						Err(err) => {
							let _ = ready_tx.send(Err(err));
							return;
						}
					};
					let _ = moq_tokio::panic::isolate(actor.run(receiver)).await;
				});
			})
			.context("cannot start program thread")?;
		let program = ready_rx.await.context("program thread stopped while starting")??;
		Ok(Self {
			commands,
			snapshot,
			stopped: stopped_rx,
			program,
			stop_flag,
			join: Arc::new(Mutex::new(Some(thread))),
		})
	}

	/// Dispatch a command over the bounded actor channel.
	pub async fn dispatch(&self, command: Command) -> anyhow::Result<CommandResult> {
		let (reply, result) = oneshot::channel();
		self.commands
			.send(Envelope { command, reply })
			.await
			.map_err(|_| anyhow::anyhow!("the program actor is stopped"))?;
		result
			.await
			.map_err(|_| anyhow::anyhow!("the program actor dropped a reply"))?
	}

	pub fn snapshot(&self) -> Arc<StateSnapshot> {
		self.snapshot.borrow().clone()
	}
	pub fn subscribe(&self) -> watch::Receiver<Arc<StateSnapshot>> {
		self.snapshot.clone()
	}
	pub fn stopped(&self) -> bool {
		*self.stopped.borrow()
	}
	pub fn stopped_changes(&self) -> watch::Receiver<bool> {
		self.stopped.clone()
	}
	/// Subscribe to the local program publication. The route is hidden from
	/// discovery and remains available to the control, egress, and recording
	/// services that hold this consumer.
	pub fn program(&self) -> moq_net::origin::Consumer {
		self.program.clone()
	}

	pub async fn apply_edit(&self, edit: Edit, gesture: Option<u64>) -> anyhow::Result<Arc<StateSnapshot>> {
		result_snapshot(self.dispatch(Command::ApplyEdit(edit, gesture)).await?)
	}
	pub async fn undo(&self) -> anyhow::Result<(Option<String>, Arc<StateSnapshot>)> {
		result_label(self.dispatch(Command::Undo).await?)
	}
	pub async fn redo(&self) -> anyhow::Result<(Option<String>, Arc<StateSnapshot>)> {
		result_label(self.dispatch(Command::Redo).await?)
	}
	pub async fn take(&self, scene: SceneId) -> anyhow::Result<Arc<StateSnapshot>> {
		result_snapshot(self.dispatch(Command::Take(scene)).await?)
	}
	pub async fn cut(&self, scene: Option<SceneId>) -> anyhow::Result<Arc<StateSnapshot>> {
		result_snapshot(self.dispatch(Command::Cut(scene)).await?)
	}
	pub async fn panic(&self) -> anyhow::Result<Arc<StateSnapshot>> {
		result_snapshot(self.dispatch(Command::Panic).await?)
	}
	pub async fn preview_frame(&self) -> anyhow::Result<(moq_video::Size, bytes::Bytes)> {
		match self.dispatch(Command::PreviewFrame).await? {
			CommandResult::PreviewFrame { size, jpeg } => Ok((size, jpeg)),
			_ => anyhow::bail!("the program returned the wrong preview result"),
		}
	}
	/// A JPEG of `thumbnail`, or `None` while it has no picture yet.
	pub async fn thumbnail(&self, thumbnail: Thumbnail) -> anyhow::Result<Option<bytes::Bytes>> {
		match self.dispatch(Command::Thumbnail(thumbnail)).await? {
			CommandResult::Thumbnail(jpeg) => Ok(jpeg),
			_ => anyhow::bail!("the program returned the wrong thumbnail result"),
		}
	}

	/// Stop the actor and join every program task. The actor drains its frame
	/// and audio state before acknowledging this command.
	pub async fn shutdown(&self) -> anyhow::Result<()> {
		if self.stopped() {
			return Ok(());
		}
		let result = self.dispatch(Command::Shutdown).await;
		if !self.stopped() {
			let mut stopped = self.stopped.clone();
			stopped
				.changed()
				.await
				.map_err(|_| anyhow::anyhow!("the program actor stopped without completing shutdown"))?;
		}
		if let Err(error) = result
			&& !self.stopped()
		{
			return Err(error);
		}
		let thread = self.join.lock().unwrap().take();
		if let Some(thread) = thread {
			tokio::task::spawn_blocking(move || thread.join())
				.await
				.map_err(|_| anyhow::anyhow!("program join task panicked"))?
				.map_err(|_| anyhow::anyhow!("program thread panicked"))?;
		}
		Ok(())
	}
}

fn result_snapshot(result: CommandResult) -> anyhow::Result<Arc<StateSnapshot>> {
	match result {
		CommandResult::Snapshot(snapshot)
		| CommandResult::Label(_, snapshot)
		| CommandResult::Message(_, snapshot)
		| CommandResult::Invite(_, snapshot) => Ok(snapshot),
		CommandResult::PreviewFrame { .. } | CommandResult::Thumbnail(_) => {
			anyhow::bail!("the program returned a preview frame")
		}
	}
}

fn result_label(result: CommandResult) -> anyhow::Result<(Option<String>, Arc<StateSnapshot>)> {
	match result {
		CommandResult::Label(label, snapshot) => Ok((label, snapshot)),
		other => Ok((None, result_snapshot(other)?)),
	}
}

/// A clock adapter shared by program video and encoded audio. Every stamp is
/// captured from the same [`moq_mux::Clock`], with a one-microsecond floor to
/// keep video PTS monotonic when two render ticks land in one clock tick.
#[derive(Clone, Debug)]
pub struct ProgramClock {
	clock: moq_mux::Clock,
	last_video: Option<moq_net::Timestamp>,
}

impl ProgramClock {
	pub fn new() -> Self {
		Self {
			clock: moq_mux::Clock::new(),
			last_video: None,
		}
	}
	pub fn from_clock(clock: moq_mux::Clock) -> Self {
		Self {
			clock,
			last_video: None,
		}
	}
	pub fn clock(&self) -> &moq_mux::Clock {
		&self.clock
	}
	pub fn capture_audio(&self, at: Instant) -> anyhow::Result<moq_net::Timestamp> {
		Ok(self.clock.capture(at)?)
	}

	/// Stamp a bus block whose first sample is `position` at `rate`. The bus
	/// remains sample-exact while the published timestamp follows the host
	/// clock, including a suspend gap.
	pub fn capture_audio_block(&self, start: Instant, position: u64, rate: u32) -> anyhow::Result<moq_net::Timestamp> {
		let nanos = u128::from(position) * 1_000_000_000 / u128::from(rate);
		let at = start.saturating_add(Duration::from_nanos(nanos.min(u128::from(u64::MAX)) as u64));
		self.capture_audio(at)
	}
	pub fn capture_video(&mut self, at: Instant) -> anyhow::Result<moq_net::Timestamp> {
		let mut timestamp = self.clock.capture(at)?;
		if let Some(previous) = self.last_video
			&& timestamp.as_micros()? <= previous.as_micros()?
		{
			timestamp = moq_net::Timestamp::from_micros(previous.as_micros()?.saturating_add(1) as u64)?;
		}
		self.last_video = Some(timestamp);
		Ok(timestamp)
	}
}
impl Default for ProgramClock {
	fn default() -> Self {
		Self::new()
	}
}

/// Options for the program Opus track. The input is stamped from the shared
/// host clock, so a block captured beside a video tick follows the same wall
/// mapping even when the audio device's sample clock drifts.
pub fn program_audio_options(input: &moq_audio::encode::Input) -> moq_audio::encode::Options {
	let mut options = moq_audio::encode::Options::default();
	options.track = Some("audio".into());
	options.config = moq_audio::encode::Config::from_input(moq_audio::encode::Codec::Opus, input);
	options.config.bitrate = Some(AUDIO_BITRATE);
	options.clock = Some(moq_audio::encode::Clock::Host);
	options
}

/// The program video ladder.  GPU copies and codec work happen on this
/// dedicated worker so the program actor keeps accepting control commands at
/// the frame clock even when a hardware encoder is draining a frame.
struct VideoOutput {
	idle: bool,
	frames: Option<std_mpsc::SyncSender<VideoWorkerInput>>,
	thread: Option<JoinHandle<Vec<moq_video::encode::Finished>>>,
	encoded: Arc<AtomicU64>,
	copies: Arc<AtomicU64>,
	failed: Arc<Mutex<Option<String>>>,
	demands: Vec<moq_net::track::Demand>,
	device: wgpu::Device,
	queue: wgpu::Queue,
	size: moq_video::Size,
}

struct VideoInput {
	recording: bool,
	texture: wgpu::Texture,
	timestamp: moq_net::Timestamp,
	revision: u64,
}

enum VideoWorkerInput {
	Idle,
	Frame(VideoInput),
	Flush(std_mpsc::SyncSender<()>),
}

struct VideoRung {
	gate: Option<canvas::RungGate>,
	exporter: moq_video::render::export::Exporter,
	producer: moq_video::encode::Producer,
	scaler: Option<moq_scene::Scaler>,
}

enum ProgramEvent {
	SavedDestinations {
		result: anyhow::Result<destinations::Store>,
		reply: oneshot::Sender<anyhow::Result<CommandResult>>,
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
}

struct AutosaveWorker {
	requests: Option<std_mpsc::Sender<AutosaveRequest>>,
	thread: Option<JoinHandle<()>>,
	last_saved: Arc<Mutex<Option<Vec<u8>>>>,
}

struct AutosaveRequest {
	path: PathBuf,
	bytes: Vec<u8>,
}

impl AutosaveWorker {
	fn new(initial: Option<Vec<u8>>) -> anyhow::Result<Self> {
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

impl VideoOutput {
	async fn new(
		gpu: &Gpu,
		broadcast: &moq_net::broadcast::Producer,
		catalog: moq_mux::catalog::Producer,
		canvas: moq_scene::Canvas,
		allocator: watch::Receiver<moq_net::bandwidth::Allocator>,
		generation: u64,
	) -> anyhow::Result<Self> {
		let sizes = crate::ladder::sizes(canvas.size());
		let mut rungs = Vec::with_capacity(sizes.len());
		let mut lower = None;
		let mut lower_rate = None;
		for (index, size) in sizes.iter().copied().enumerate().rev() {
			let config = crate::ladder::encoder_config(size, canvas.framerate());
			let (exporter, config, _) = moq_video::render::export::Exporter::new(&gpu.device, &gpu.queue, &config)
				.await
				.with_context(|| format!("cannot open H.264 {}x{} exporter", size.width, size.height))?;
			let ceiling = config.resolved_bitrate();
			let mut options = moq_video::encode::Options::new(config);
			if index == 0 {
				options.track = Some(format!("canvas-{generation}"));
			}
			options.lower = lower.take();
			let producer = moq_video::encode::Producer::new(broadcast, catalog.clone(), options)
				.await
				.with_context(|| format!("cannot open H.264 {}x{} producer", size.width, size.height))?;
			lower = Some(producer.rung());
			let gate = canvas::RungGate::new(
				allocator.clone(),
				&producer,
				catalog.clone(),
				ceiling,
				lower_rate,
				index == 0,
			);
			lower_rate = Some(ceiling);
			rungs.push(VideoRung {
				gate: Some(gate),
				exporter,
				producer,
				scaler: (index != 0).then(|| moq_scene::Scaler::new(&gpu.device, &gpu.queue, size)),
			});
		}
		rungs.reverse();
		Self::spawn(gpu, canvas.size(), rungs)
	}

	fn spawn(gpu: &Gpu, size: moq_video::Size, rungs: Vec<VideoRung>) -> anyhow::Result<Self> {
		let encoded = Arc::new(AtomicU64::new(0));
		let worker_encoded = encoded.clone();
		let copies = Arc::new(AtomicU64::new(0));
		let worker_copies = copies.clone();
		let failed = Arc::new(Mutex::new(None));
		let worker_failed = failed.clone();
		let demands = rungs.iter().map(|rung| rung.producer.demand()).collect();
		let (sender, receiver) = std_mpsc::sync_channel(3);
		let thread = std::thread::Builder::new()
			.name("program-video".into())
			.spawn(move || -> Vec<moq_video::encode::Finished> {
				let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
					Ok(runtime) => runtime,
					Err(error) => {
						tracing::error!(%error, "cannot start program video runtime");
						*worker_failed.lock().unwrap() = Some(error.to_string());
						return Vec::new();
					}
				};
				runtime.block_on(video_worker(
					receiver,
					rungs,
					worker_encoded,
					worker_copies,
					worker_failed,
				))
			})
			.context("cannot start program video worker")?;
		Ok(Self {
			idle: false,
			frames: Some(sender),
			thread: Some(thread),
			encoded,
			copies,
			failed,
			demands,
			device: gpu.device.clone(),
			queue: gpu.queue.clone(),
			size,
		})
	}

	fn demanded(&self) -> bool {
		self.demands.iter().any(moq_net::track::Demand::wanted)
	}

	fn failure(&self) -> Option<String> {
		self.failed.lock().unwrap().clone().or_else(|| {
			self.thread
				.as_ref()
				.is_some_and(std::thread::JoinHandle::is_finished)
				.then(|| "program video worker stopped unexpectedly".to_owned())
		})
	}

	fn send(&mut self, texture: &wgpu::Texture, timestamp: moq_net::Timestamp, revision: u64, recording: bool) {
		let Some(sender) = &self.frames else { return };
		// Release hardware after the last subscriber leaves, including a
		// failed initial dial. A recording can still be attaching to its track.
		if !self.demanded() {
			if !recording && !self.idle {
				self.idle = sender.try_send(VideoWorkerInput::Idle).is_ok();
			}
			return;
		}
		self.idle = false;
		// The compositor reuses its output texture on the next render. Copy it to
		// an owned texture before handing it to the worker so the worker never
		// races a later draw or layout change.
		let frame = self.device.create_texture(&wgpu::TextureDescriptor {
			label: Some("program video frame"),
			size: wgpu::Extent3d {
				width: self.size.width,
				height: self.size.height,
				depth_or_array_layers: 1,
			},
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format: wgpu::TextureFormat::Rgba8Unorm,
			usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
			view_formats: moq_scene::view_formats(&self.device),
		});
		let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
			label: Some("program video frame copy"),
		});
		encoder.copy_texture_to_texture(
			texture.as_image_copy(),
			frame.as_image_copy(),
			wgpu::Extent3d {
				width: self.size.width,
				height: self.size.height,
				depth_or_array_layers: 1,
			},
		);
		self.queue.submit([encoder.finish()]);
		self.copies.fetch_add(1, Ordering::Relaxed);
		// A full bounded queue is normal backpressure. The worker will encode
		// the next frame and the compositor remains responsive. A disconnected
		// queue means the worker exited and is a real output failure.
		match sender.try_send(VideoWorkerInput::Frame(VideoInput {
			recording,
			texture: frame,
			timestamp,
			revision,
		})) {
			Ok(()) | Err(std_mpsc::TrySendError::Full(_)) => {}
			Err(std_mpsc::TrySendError::Disconnected(_)) => {
				*self.failed.lock().unwrap() = Some("program video worker stopped".into());
			}
		}
	}

	/// Wait until every frame already queued has reached the producers. The
	/// producers remain open, so local readers continue receiving after a relay
	/// session drains and closes.
	fn flush(&self) {
		let Some(sender) = &self.frames else { return };
		let (done, complete) = std_mpsc::sync_channel(0);
		if sender.send(VideoWorkerInput::Flush(done)).is_ok() {
			let _ = complete.recv();
		}
	}

	fn stop(&mut self) -> Vec<moq_video::encode::Finished> {
		self.frames.take();
		match self.thread.take() {
			Some(thread) => match thread.join() {
				Ok(finished) => finished,
				Err(_) => {
					tracing::error!("program video worker panicked");
					Vec::new()
				}
			},
			None => Vec::new(),
		}
	}
}

impl Drop for VideoOutput {
	fn drop(&mut self) {
		self.frames.take();
		let Some(thread) = self.thread.take() else { return };
		if thread.thread().id() == std::thread::current().id() {
			return;
		}
		if thread.join().is_err() {
			tracing::error!("program video worker panicked while dropping");
		}
	}
}

async fn video_worker(
	receiver: std_mpsc::Receiver<VideoWorkerInput>,
	mut rungs: Vec<VideoRung>,
	encoded: Arc<AtomicU64>,
	copies: Arc<AtomicU64>,
	failed: Arc<Mutex<Option<String>>>,
) -> Vec<moq_video::encode::Finished> {
	'frames: while let Ok(input) = receiver.recv() {
		let input = match input {
			VideoWorkerInput::Frame(input) => input,
			VideoWorkerInput::Idle => {
				for rung in &mut rungs {
					if let Err(error) = rung.producer.discontinuity().await {
						*failed.lock().unwrap() = Some(error.to_string());
						break 'frames;
					}
				}
				continue;
			}
			VideoWorkerInput::Flush(done) => {
				let _ = done.send(());
				continue;
			}
		};
		for rung in &mut rungs {
			if let Some(canvas) = &mut rung.gate {
				match canvas.encode(&mut rung.producer, input.recording).await {
					Ok(true) => {}
					Ok(false) => continue,
					Err(error) => {
						*failed.lock().unwrap() = Some(error.to_string());
						break 'frames;
					}
				}
			}
			let texture = rung
				.scaler
				.as_mut()
				.map_or(&input.texture, |scaler| scaler.scale(&input.texture, input.revision));
			let pending = match rung.exporter.copy(texture, input.timestamp) {
				Ok(Some(pending)) => {
					copies.fetch_add(1, Ordering::Relaxed);
					pending
				}
				Ok(None) => continue,
				Err(error) => {
					tracing::error!(%error, "program video GPU copy failed");
					*failed.lock().unwrap() = Some(error.to_string());
					continue;
				}
			};
			let frame = match pending.wait() {
				Ok(frame) => frame,
				Err(error) => {
					tracing::error!(%error, "program video readback failed");
					*failed.lock().unwrap() = Some(error.to_string());
					continue;
				}
			};
			if let Err(error) = rung.producer.write(Arc::new(frame)).await {
				tracing::error!(%error, "video encoder failed");
				*failed.lock().unwrap() = Some(error.to_string());
				break 'frames;
			}
			if rung.producer.name().is_some() {
				encoded.fetch_add(1, Ordering::Relaxed);
			}
		}
	}
	let mut finished = Vec::new();
	for rung in rungs {
		match rung.producer.finish().await {
			Ok(handle) => finished.push(handle),
			Err(error) => tracing::error!(%error, "program H.264 encoder did not finish cleanly"),
		}
	}
	finished
}

/// Automatic program routing can add or change audio entries without creating a
/// user-visible history entry. Align those entries with the edit's recorded
/// pre-state while the edit is applied, then restore the live routing decision.
fn align_history_audio(collection: &mut Collection, edit: &Edit, forward: bool) -> BTreeMap<String, bool> {
	let mut preserved = BTreeMap::new();
	let changes: Vec<_> = if forward {
		edit.changes.iter().collect()
	} else {
		edit.changes.iter().rev().collect()
	};
	let mut expected = BTreeMap::new();
	for change in &changes {
		if let moq_scene::Change::Audio { name, before, after } = change {
			expected
				.entry(name.clone())
				.or_insert_with(|| if forward { before.clone() } else { after.clone() });
		}
	}
	for (name, audio) in &expected {
		let expected_heard = audio.as_ref().is_some_and(|audio| audio.heard);
		if collection
			.audio
			.get(name)
			.is_some_and(|current| audio.is_none() || current.heard != expected_heard)
		{
			preserved.insert(name.clone(), collection.audio[name].heard);
		}
		match audio {
			Some(audio) => {
				collection.audio.insert(name.clone(), audio.clone());
			}
			None => {
				collection.audio.remove(name);
			}
		}
	}
	for change in changes {
		if let moq_scene::Change::Source { name, before, after } = change {
			let removes =
				(if forward { before } else { after }).is_some() && (if forward { after } else { before }).is_none();
			if removes
				&& !expected.contains_key(name)
				&& let Some(audio) = collection.audio.remove(name)
			{
				preserved.insert(name.clone(), audio.heard);
			}
		}
	}
	preserved
}

fn restore_history_audio(collection: &mut Collection, preserved: &BTreeMap<String, bool>) {
	for (name, heard) in preserved {
		if let Some(audio) = collection.audio.get_mut(name) {
			audio.heard = *heard;
		} else if collection.sources.get(name).is_some_and(Source::has_audio) {
			collection.audio.insert(
				name.clone(),
				Audio {
					heard: *heard,
					..Audio::default()
				},
			);
		}
	}
}

fn encode_preview(
	size: moq_video::Size,
	pending: moq_video::render::readback::Pending,
) -> anyhow::Result<bytes::Bytes> {
	let rgba = pending.wait()?.into_data();
	let mut jpeg = Vec::new();
	jpeg_encoder::Encoder::new(&mut jpeg, 85).encode(
		&rgba,
		size.width.try_into().context("preview is too wide for JPEG")?,
		size.height.try_into().context("preview is too tall for JPEG")?,
		jpeg_encoder::ColorType::Rgba,
	)?;
	Ok(jpeg.into())
}

struct Program {
	outputs: outputs::Outputs,
	recorder: record::Recorder,
	gpu: Gpu,
	collection: Collection,
	history: History,
	sources: Sources,
	guests: Option<guests::Guests>,
	compositor: Compositor,
	mixer: source::Mixer,
	bus_rate: u32,
	start: Instant,
	clock: ProgramClock,
	last_audio: Option<moq_net::Timestamp>,
	last_audio_position: Option<u64>,
	last_video: Option<moq_net::Timestamp>,
	last_encoder_sample: Instant,
	peak_audio_levels: BTreeMap<String, f32>,
	peak_window_start: Instant,
	revision: u64,
	live: LiveState,
	health: HealthSnapshot,
	source_tasks: Vec<tokio::task::JoinHandle<()>>,
	scene_path: Option<PathBuf>,
	last_requested: Option<Vec<u8>>,
	dirty: bool,
	output_failed: bool,
	autosave: Option<AutosaveWorker>,
	published: watch::Sender<Arc<StateSnapshot>>,
	stopped: watch::Sender<bool>,
	stop_flag: Arc<AtomicBool>,
	shutdown: bool,
	/// The local publication is independent of any relay session. Every
	/// consumer can attach to it without taking the program actor's state.
	_local_origin: moq_net::origin::Producer,
	_publication: moq_net::origin::Route,
	_catalog: moq_mux::catalog::Producer,
	publication_demand: moq_net::broadcast::Demand,
	audio: Option<moq_audio::encode::Producer>,
	audio_demand: Option<moq_net::track::Demand>,
	opus_writing: bool,
	audio_failed: Option<String>,
	audio_finished: Option<moq_audio::encode::Finished>,
	audio_reader: moq_audio::bus::Reader,
	video: Option<VideoOutput>,
	video_failed: bool,
	video_demand_seen: bool,
	video_finished: Vec<moq_video::encode::Finished>,
	video_allocator: watch::Sender<moq_net::bandwidth::Allocator>,
	relay_config: Option<Relay>,
	relay: Option<moq_tokio::Connection>,
	relay_requested: bool,
	relay_connected: bool,
	relay_generation: u64,
	/// The dial in flight, or waiting out its backoff.
	relay_dial: Option<tokio::task::JoinHandle<()>>,
	relay_retry: crate::retry::Retry,
	relay_since: Option<Instant>,
	relay_watch: Option<tokio::task::JoinHandle<()>>,
	relay_close: Option<tokio::task::JoinHandle<()>>,
	video_generation: u64,
	video_open_pending: bool,
	events: mpsc::UnboundedReceiver<ProgramEvent>,
	event_sender: mpsc::UnboundedSender<ProgramEvent>,
	preview_readback: Option<moq_video::render::readback::Readback>,
	thumbnails: thumbnails::Thumbnails,
}

fn program_origin(local: &moq_net::origin::Producer) -> moq_net::origin::Consumer {
	local
		.consume()
		.scope_exact("", &[moq_net::Path::new("program").unwrap()])
		.expect("the local program route")
}

impl Program {
	fn new(
		launch: Launch,
		published: watch::Sender<Arc<StateSnapshot>>,
		stopped: watch::Sender<bool>,
		stop_flag: Arc<AtomicBool>,
		initial_saved: Option<Vec<u8>>,
	) -> anyhow::Result<Self> {
		let Launch {
			gpu,
			mut collection,
			scene_path,
			origin,
			guests,
			source_dir,
			relay: relay_config,
			command_capacity: _,
			destination_policy,
			destinations,
			recordings,
			#[cfg(test)]
			video_allocator,
		} = launch;
		#[cfg(not(test))]
		let video_allocator = Default::default();
		let clock = ProgramClock::new();
		let start = kio::clock::now();
		let (bus, driver) = moq_audio::bus::Bus::new(Default::default())?;
		let bus_rate = bus.config().sample_rate;
		let (mixer, mixed) = source::Mixer::new(driver, start);
		let local_origin = moq_tokio::origin::spawn();
		let origin = origin.unwrap_or_else(|| program_origin(&local_origin));
		let dir = source_dir
			.or_else(|| {
				scene_path
					.as_ref()
					.and_then(|path| path.parent().map(Path::to_path_buf))
			})
			.unwrap_or_else(|| PathBuf::from("."));
		let context = source::Context {
			bus: bus.clone(),
			mixed,
			origin,
			dir,
			output: moq_video::render::output(&gpu.device),
		};
		let sources = Sources::new(context);
		let initial_saved = initial_saved.filter(|bytes| {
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
		let mut compositor = Compositor::new(&gpu.device, &gpu.queue, collection.canvas)?;
		compositor.fit(&collection)?;
		let publication = local_origin
			.route("program", moq_net::origin::RouteOptions::hidden())
			.context("cannot create the local program publication")?;
		let mut broadcast = publication.broadcast().clone();
		let publication_demand = broadcast.demand_where(|name| name != "audio");
		let catalog = moq_mux::catalog::Producer::new(
			&mut broadcast,
			moq_mux::catalog::Config::default().with_clock(clock.clock().clone()),
		)?;
		let input = moq_audio::encode::Input::new(bus.config().sample_rate, bus.config().layout);
		let options = program_audio_options(&input);
		let audio = moq_audio::encode::Producer::new(&broadcast, catalog.clone(), input, &options)?;
		publication.announce()?;
		let first = collection
			.scenes
			.iter()
			.find(|scene| collection.takes(scene.id).is_ok())
			.map(|scene| scene.id);
		compositor.cut(&collection, first)?;
		collection.validate()?;
		let autosave = scene_path
			.as_ref()
			.map(|_| AutosaveWorker::new(initial_saved))
			.transpose()?;
		let audio_reader = sources.mix().reader();

		let (event_sender, events) = mpsc::unbounded_channel();
		let scene = scene_path.as_deref().unwrap_or(Path::new("show.toml"));
		let outputs = outputs::Outputs::new(
			destinations.unwrap_or_else(|| destinations::default_path(scene)),
			destination_policy,
		)?;
		let program = moq_mux::Source::new(local_origin.consume(), broadcast.consume());
		let recorder = record::Recorder::new(record::Inputs { program, video: true }, &recordings, scene)?;
		let mut actor = Self {
			outputs,
			recorder,
			gpu,
			collection,
			history: History::new(),
			sources,
			guests,
			compositor,
			mixer,
			bus_rate,
			start,
			clock,
			last_audio: None,
			last_audio_position: None,
			last_video: None,
			last_encoder_sample: start,
			peak_audio_levels: BTreeMap::new(),
			peak_window_start: start,
			revision: 0,
			live: LiveState::Off,
			health: HealthSnapshot::default(),
			source_tasks: Vec::new(),
			scene_path,
			last_requested: None,
			dirty,
			output_failed: false,
			autosave,
			published,
			stopped,
			stop_flag,
			shutdown: false,
			_local_origin: local_origin,
			_publication: publication,
			_catalog: catalog,
			publication_demand,
			audio_demand: Some(audio.demand()),
			opus_writing: false,
			audio: Some(audio),
			audio_failed: None,
			audio_finished: None,
			audio_reader,
			video: None,
			video_failed: false,
			video_demand_seen: false,
			video_finished: Vec::new(),
			video_allocator: watch::Sender::new(video_allocator),
			relay_config,
			relay: None,
			relay_requested: false,
			relay_connected: false,
			relay_generation: 0,
			relay_dial: None,
			relay_retry: Default::default(),
			relay_since: None,
			relay_watch: None,
			relay_close: None,
			video_generation: 0,
			video_open_pending: false,
			events,
			event_sender,
			preview_readback: None,
			thumbnails: Default::default(),
		};
		let first_visible = actor.scene_sources(first);
		if let Some(guests) = &actor.guests {
			actor.dirty |= guests.room.stage(&mut actor.collection, &first_visible, None);
		}
		actor.hear_sources(BTreeSet::new(), first_visible);
		actor.sync_sources()?;
		actor.publish();
		Ok(actor)
	}

	async fn run(mut self, mut receiver: mpsc::Receiver<Envelope>) {
		let period = Duration::from_secs(1) / self.collection.canvas.framerate.max(1);
		let mut interval = kio::clock::interval_at(self.start, period);
		interval.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
		let mut audio_interval = kio::clock::interval_at(self.start, AUDIO_PERIOD);
		audio_interval.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
		while !self.shutdown && !self.stop_flag.load(Ordering::Acquire) {
			tokio::select! {
				event = guests::next(&mut self.guests) => {
					if let Err(error) = self.guest_event(event) {
						tracing::error!(%error, "cannot process room event");
					}
				},
				event = self.events.recv() => if let Some(event) = event {
					self.handle_event(event);
				},
				envelope = receiver.recv(), if !self.outputs.saving => match envelope {
					Some(envelope) => {
						let old_canvas = self.collection.canvas;
						self.handle(envelope).await;
						let new_canvas = self.collection.canvas;
						if old_canvas.framerate != new_canvas.framerate {
							interval = kio::clock::interval_at(
								kio::clock::now(),
								Duration::from_secs(1) / new_canvas.framerate.max(1),
							);
							interval.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
						}
					},
					None => self.shutdown = true,
				},
				tick = interval.tick() => self.frame(tick),
				tick = audio_interval.tick() => {
					self.mixer.advance_to(tick.saturating_duration_since(self.start), self.bus_rate);
					self.encode_audio();
					self.ensure_video_demand();
				},
			}
		}
		let relay = self.relay.take();
		self.shutdown_lifecycle();
		tokio::join!(self.recorder.done(), self.outputs.drained());
		self.publish();
		self.stopped.send_replace(true);
		if let Some(close) = self.relay_close.take() {
			let _ = close.await;
		}
		if let Some(relay) = relay
			&& let Err(error) = relay.close().await
		{
			tracing::warn!(%error, "relay did not close cleanly during shutdown");
		}
	}

	fn shutdown_lifecycle(&mut self) {
		self.outputs.stop();
		self.recorder.close();
		self.cancel_relay_dial();
		if let Some(watch) = self.relay_watch.take() {
			watch.abort();
		}
		self.video_allocator.send_replace(Default::default());
		self.relay_requested = false;
		self.guests.take();
		self.sources.stop();
		for task in self.source_tasks.drain(..) {
			task.abort();
		}
		self.stop_video();
		self.finish_audio();
		self.flush_autosave();
		self.autosave.take();
		self.live = LiveState::Off;
		self.publish();
	}

	async fn handle(&mut self, envelope: Envelope) {
		let Envelope { command, reply } = envelope;
		if let Command::Extension(ExtensionCommand::Egress(change)) = command {
			self.save_destinations(change, reply);
			return;
		}
		if matches!(command, Command::PreviewFrame) {
			self.handle_preview(reply);
			return;
		}
		if let Command::Thumbnail(thumbnail) = command {
			self.request_thumbnail(thumbnail, reply);
			return;
		}
		let result = if matches!(command, Command::GoLive) {
			self.start_live()
		} else if matches!(command, Command::EndStream) {
			self.end_live()
		} else {
			self.apply(command).map(|(result, shutdown)| {
				if shutdown {
					self.shutdown = true;
				}
				result
			})
		};
		let _ = reply.send(result);
	}

	fn start_live(&mut self) -> anyhow::Result<CommandResult> {
		if self.audio.is_none() {
			let bus = self.sources.context().bus.config();
			let input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
			let options = program_audio_options(&input);
			let audio = moq_audio::encode::Producer::new(
				self._publication.broadcast(),
				self._catalog.clone(),
				input,
				&options,
			)?;
			self.audio_demand = Some(audio.demand());
			self.audio = Some(audio);
			self.audio_failed = None;
		}
		self.relay_requested = true;
		self.sync_outputs();
		self.output_failed = false;
		self.video_failed = false;
		self.live = LiveState::Starting;
		self.publish();
		if self.outputs.sending() {
			self.live = LiveState::Live;
			self.changed(false);
		}
		if self.relay_config.is_some() && self.relay.is_none() {
			self.relay_retry = Default::default();
			self.spawn_relay_connect(Duration::ZERO);
		} else if self.relay_config.is_none() && self.outputs.sending() {
			// The relay ladder is only needed if a local consumer asks for it.
			return Ok(CommandResult::Snapshot(self.snapshot()));
		} else if self.video.is_some() {
			if self.relay_config.is_none() || self.relay_connected {
				self.live = LiveState::Live;
				self.changed(false);
			}
		} else if !self.video_open_pending {
			self.spawn_video_open();
		}
		Ok(CommandResult::Snapshot(self.snapshot()))
	}

	fn relay_failure(&mut self, error: anyhow::Error) {
		self.relay_requested = self.outputs.sending();
		self.live = if self.relay_requested {
			LiveState::Live
		} else {
			LiveState::Off
		};
		self.relay_connected = false;
		self.health.render_error = Some(format!("program relay: {error:#}"));
		self.redial_relay();
		self.publish();
		if self.publication_demand.wanted() && !self.video_open_pending && self.video.is_none() {
			self.spawn_video_open();
		}
	}

	fn handle_event(&mut self, event: ProgramEvent) {
		match event {
			ProgramEvent::SavedDestinations { result, reply } => {
				self.outputs.saving = false;
				let _ = reply.send(result.map(|store| {
					self.outputs.store = store;
					self.sync_outputs();
					self.changed(false);
					CommandResult::Snapshot(self.snapshot())
				}));
			}
			ProgramEvent::VideoReady { generation, result } if generation == self.video_generation => {
				self.video_open_pending = false;
				match result {
					Ok(video) => {
						if self.live == LiveState::Off && !self.recorder.active() && !self.publication_demand.wanted() {
							drop(video);
							return;
						}
						self.video = Some(video);
						self.video_failed = false;
						self.output_failed = false;
						if self.relay_requested && (self.relay_config.is_none() || self.relay_connected) {
							self.live = LiveState::Live;
						}
						self.changed(false);
					}
					Err(error) => {
						self.video_failed = true;
						self.output_failed = true;
						self.recorder.stop();
						self.health.render_error = Some(format!("program video encoder: {error:#}"));
						if let Some(watch) = self.relay_watch.take() {
							watch.abort();
						}
						if let Some(relay) = self.relay.take() {
							relay.abort(moq_net::Error::Session(moq_net::SessionError::Internal));
						}
						self.relay_connected = false;
						if !self.outputs.sending() {
							self.live = LiveState::Off;
							self.relay_requested = false;
						}
						self.publish();
					}
				}
			}
			ProgramEvent::RelayReady { generation, result } if generation == self.relay_generation => {
				self.relay_dial = None;
				match result {
					Ok(relay) => {
						if !self.relay_requested {
							relay.abort(moq_net::Error::Session(moq_net::SessionError::Cancel));
							return;
						}
						self.relay_connected = true;
						self.relay_since = Some(kio::clock::now());
						self.relay = Some(relay);
						self.health.render_error = None;
						if let Some(relay) = self.relay.as_ref() {
							self.video_allocator.send_replace(relay.allocator());
							relay.allocator().set_target(Some(crate::ladder::target(
								self.collection.canvas.size(),
								self.collection.canvas.framerate(),
							)));
						}
						self.spawn_relay_watch();
						if self.video.is_some() {
							self.live = LiveState::Live;
							self.health.render_error = None;
							self.changed(false);
						} else if !self.video_open_pending {
							self.spawn_video_open();
						}
					}
					Err(error) => self.relay_failure(error),
				}
			}
			ProgramEvent::RelayState { generation, state } if generation == self.relay_generation => {
				let connected = matches!(
					state.phase,
					moq_tokio::connection::Phase::Connected { .. } | moq_tokio::connection::Phase::Migrating { .. }
				);
				self.relay_connected = connected;
				if connected {
					if self.relay_requested {
						if self.video.is_some() {
							self.live = LiveState::Live;
							self.health.render_error = None;
						} else if !self.video_open_pending {
							self.spawn_video_open();
						}
					}
				} else if self.relay_requested {
					self.live = if self.outputs.sending() {
						LiveState::Live
					} else {
						LiveState::Starting
					};
					self.health.render_error = Some("program relay is disconnected".into());
				}
				if matches!(state.phase, moq_tokio::connection::Phase::Closed { .. }) {
					self.relay = None;
					self.relay_requested = self.outputs.sending();
					self.live = if self.relay_requested {
						LiveState::Live
					} else {
						LiveState::Off
					};
					self.video_allocator.send_replace(Default::default());
					self.redial_relay();
				}
				self.publish();
			}
			_ => {}
		}
	}

	fn ensure_video_demand(&mut self) {
		let wanted = self.publication_demand.wanted() || self.recorder.active();
		if !wanted {
			self.video_demand_seen = false;
			self.video_failed = false;
			if self.video.is_some()
				&& (!self.relay_requested || (self.relay_config.is_none() && self.outputs.sending()))
			{
				self.stop_video();
				self.video_finished.clear();
			}
			return;
		}
		if self.video.is_some() || self.video_open_pending || self.video_demand_seen || self.video_failed {
			return;
		}
		self.video_demand_seen = true;
		self.spawn_video_open();
	}

	/// Direct destinations keep the show live without the relay, so its viewers
	/// need it dialed again. A show with nothing else sending has ended instead.
	fn redial_relay(&mut self) {
		if self.relay_requested {
			let lasted = self.relay_since.take().map_or(Duration::ZERO, |since| since.elapsed());
			let delay = self.relay_retry.next(lasted);
			self.spawn_relay_connect(delay);
		}
	}

	fn cancel_relay_dial(&mut self) {
		if let Some(dial) = self.relay_dial.take() {
			dial.abort();
		}
	}

	fn spawn_relay_connect(&mut self, delay: Duration) {
		if self.relay_dial.is_some() {
			return;
		}
		let Some(config) = self.relay_config.clone() else {
			return;
		};
		self.relay_generation = self.relay_generation.wrapping_add(1);
		let generation = self.relay_generation;
		let origin = program_origin(&self._local_origin);
		let events = self.event_sender.clone();
		self.relay_dial = Some(tokio::spawn(async move {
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

	fn spawn_video_open(&mut self) {
		let allocator = self.video_allocator.subscribe();
		if self.video_open_pending {
			return;
		}
		self.video_open_pending = true;
		self.video_generation = self.video_generation.wrapping_add(1);
		let generation = self.video_generation;
		let gpu = self.gpu.clone();
		let broadcast = self._publication.broadcast().clone();
		let catalog = self._catalog.clone();
		let canvas = self.collection.canvas;
		let events = self.event_sender.clone();
		std::thread::Builder::new()
			.name("program-video-open".into())
			.spawn(move || {
				let runtime = tokio::runtime::Builder::new_current_thread()
					.enable_all()
					.build()
					.expect("program video runtime");
				let result = runtime
					.block_on(VideoOutput::new(
						&gpu, &broadcast, catalog, canvas, allocator, generation,
					))
					.context("cannot open the program video encoder");
				let _ = events.send(ProgramEvent::VideoReady { generation, result });
			})
			.expect("program video opener thread");
	}

	fn spawn_relay_watch(&mut self) {
		if let Some(watch) = self.relay_watch.take() {
			watch.abort();
		}
		let Some(relay) = self.relay.as_ref() else { return };
		self.relay_generation = self.relay_generation.wrapping_add(1);
		let generation = self.relay_generation;
		let monitor = relay.monitor();
		let events = self.event_sender.clone();
		self.relay_watch = Some(tokio::spawn(async move {
			let mut revision = monitor.state().lifecycle_revision;
			loop {
				let Ok(state) = monitor.lifecycle_changed(revision).await else {
					break;
				};
				revision = state.lifecycle_revision;
				let closed = matches!(state.phase, moq_tokio::connection::Phase::Closed { .. });
				if events.send(ProgramEvent::RelayState { generation, state }).is_err() || closed {
					break;
				}
			}
		}));
	}

	fn end_live(&mut self) -> anyhow::Result<CommandResult> {
		self.outputs.stop();
		self.relay_requested = false;
		self.cancel_relay_dial();
		if self.live != LiveState::Off {
			self.live = LiveState::Ending;
			self.publish();
		}
		if let Some(video) = &self.video {
			video.flush();
		}
		if let Some(watch) = self.relay_watch.take() {
			watch.abort();
		}
		self.video_allocator.send_replace(Default::default());
		if let Some(relay) = self.relay.take() {
			self.relay_connected = false;
			if let Some(close) = self.relay_close.take() {
				close.abort();
			}
			self.relay_close = Some(tokio::spawn(async move {
				if let Err(error) = relay.close().await {
					tracing::warn!(%error, "relay did not close cleanly after End Stream");
				}
			}));
		}
		if self.video.is_some() && !self.recorder.active() && !self.publication_demand.wanted() {
			self.stop_video();
			self.video_finished.clear();
		}
		self.live = LiveState::Off;
		self.changed(false);
		Ok(CommandResult::Snapshot(self.snapshot()))
	}

	fn handle_preview(&mut self, reply: oneshot::Sender<anyhow::Result<CommandResult>>) {
		let result = self.preview_copy();
		match result {
			Ok((size, pending)) => {
				tokio::spawn(async move {
					let result = tokio::task::spawn_blocking(move || encode_preview(size, pending))
						.await
						.map_err(|error| anyhow::anyhow!("preview worker stopped: {error}"))
						.and_then(|result| result)
						.map(|jpeg| CommandResult::PreviewFrame { size, jpeg });
					let _ = reply.send(result);
				});
			}
			Err(error) => {
				let _ = reply.send(Err(error));
			}
		}
	}

	fn preview_copy(&mut self) -> anyhow::Result<(moq_video::Size, moq_video::render::readback::Pending)> {
		let texture = self.compositor.preview().unwrap_or_else(|| self.compositor.program());
		let canvas = self.compositor.preview_canvas().unwrap_or(self.collection.canvas);
		let size = moq_video::Size::new(canvas.width, canvas.height);
		if self
			.preview_readback
			.as_ref()
			.is_none_or(|readback| readback.size() != size)
		{
			self.preview_readback = Some(moq_video::render::readback::Readback::new(
				&self.gpu.device,
				&self.gpu.queue,
				size,
			)?);
		}
		let pending = self
			.preview_readback
			.as_mut()
			.expect("preview readback was created")
			.copy(texture)?
			.context("no preview readback buffer available")?;
		Ok((size, pending))
	}

	fn stop_video(&mut self) {
		if let Some(mut video) = self.video.take() {
			self.video_finished.extend(video.stop());
		}
		self.health.encoder_load = 0;
	}

	fn apply(&mut self, command: Command) -> anyhow::Result<(CommandResult, bool)> {
		let mut label = None;
		let shutdown = matches!(command, Command::Shutdown);
		match command {
			Command::Guest(action) => return self.guest_command(action).map(|result| (result, false)),
			Command::ApplyEdit(edit, gesture) => self.commit(edit, gesture)?,
			Command::Undo => {
				let mut history = self.history.clone();
				let mut collection = self.collection.clone();
				let target = history.entries().nth(history.position().saturating_sub(1)).cloned();
				let preserved = target
					.as_ref()
					.map(|edit| align_history_audio(&mut collection, edit, false))
					.unwrap_or_default();
				if let Some(edit) = history.undo(&mut collection)? {
					restore_history_audio(&mut collection, &preserved);
					self.check_guests(&collection)?;
					self.fit_canvas(&collection)?;
					label = Some(edit.label.clone());
					self.history = history;
					self.collection = collection;
					self.adopt_collection()?;
				}
			}
			Command::Redo => {
				let mut history = self.history.clone();
				let mut collection = self.collection.clone();
				let target = history.entries().nth(history.position()).cloned();
				let preserved = target
					.as_ref()
					.map(|edit| align_history_audio(&mut collection, edit, true))
					.unwrap_or_default();
				if let Some(edit) = history.redo(&mut collection)? {
					restore_history_audio(&mut collection, &preserved);
					self.check_guests(&collection)?;
					self.fit_canvas(&collection)?;
					label = Some(edit.label.clone());
					self.history = history;
					self.collection = collection;
					self.adopt_collection()?;
				}
			}
			Command::Take(scene) => {
				if self.compositor.program_scene() == Some(scene) {
					self.compositor.set_off_air(&self.collection, None)?;
				} else {
					let before = self.visible_sources();
					self.collection.takes(scene)?;
					self.compositor.transition(
						&self.collection,
						Some(scene),
						self.collection.transition.clone(),
						kio::clock::now(),
					)?;
					self.hear_sources(before, self.scene_sources(Some(scene)));
				}
				self.changed(false);
			}
			Command::Cut(scene) => {
				if let Some(scene) = scene {
					self.collection.takes(scene)?;
				}
				let before = self.visible_sources();
				self.compositor.cut(&self.collection, scene)?;
				self.hear_sources(before, self.scene_sources(scene));
				self.changed(false);
			}
			Command::SetOffAir(scene) => {
				self.compositor.set_off_air(&self.collection, scene)?;
				self.changed(false);
			}
			Command::SetAudio { source, audio } => {
				let was_heard = self.collection.audio.get(&source).is_some_and(|audio| audio.heard);
				let audio = audio.map(|mut audio| {
					if was_heard && !audio.heard {
						audio.muted = true;
					}
					audio
				});
				let mut draft = self.collection.draft(format!("Set audio for `{source}`"));
				draft.set_audio(&source, audio)?;
				self.commit(draft.finish()?, None)?;
			}
			Command::Play(name) => self.media(&name, true)?,
			Command::Stop(name) => self.media(&name, false)?,
			Command::AddTopItem(item) => {
				let was = self.visible_sources();
				let mut draft = self.collection.draft("Add always-on-top item");
				draft.insert_item(&Layer::top(), self.collection.top.len(), item)?;
				self.hear_draft(&mut draft, &was)?;
				self.commit(draft.finish()?, None)?;
			}
			Command::UpdateTopItem { id, item } => {
				let index = self
					.collection
					.index_of_item(LayerId::Top, id)
					.context("top item is gone")?;
				let was = self.visible_sources();
				let item = Item { id, ..item };
				let mut draft = self.collection.draft("Update always-on-top item");
				draft.set_item(&Layer::top(), index, item)?;
				self.hear_draft(&mut draft, &was)?;
				self.commit(draft.finish()?, None)?;
			}
			Command::DeleteTopItem(id) => {
				let index = self
					.collection
					.index_of_item(LayerId::Top, id)
					.context("top item is gone")?;
				let mut draft = self.collection.draft("Delete always-on-top item");
				draft.remove_item(&Layer::top(), index)?;
				self.commit(draft.finish()?, None)?;
			}
			Command::Panic => {
				let mut draft = self
					.collection
					.draft("Panic: mute inputs, hide top layer, cut to blank");
				for (name, source) in &self.collection.sources {
					if matches!(source, Source::Broadcast { .. }) {
						let audio = self.collection.audio.get(name).cloned().unwrap_or_default();
						if !audio.muted || audio.heard {
							draft.set_audio(
								name,
								Some(Audio {
									heard: false,
									muted: true,
									..audio
								}),
							)?;
						}
					}
				}
				for (index, item) in self.collection.top.iter().enumerate() {
					draft.set_item(
						&Layer::top(),
						index,
						Item {
							visible: false,
							..item.clone()
						},
					)?;
				}
				let edit = draft.finish()?;
				if !edit.changes.is_empty() {
					self.commit_quiet(edit, None)?;
				}
				self.compositor.cut(&self.collection, None)?;
				self.sync_sources()?;
				self.changed(false);
			}
			Command::PreviewFrame | Command::Thumbnail(_) => unreachable!("handled by Program::handle"),
			Command::GoLive | Command::EndStream => unreachable!("handled by Program::handle"),
			Command::Extension(ExtensionCommand::Egress(_)) => unreachable!("handled by Program::handle"),
			Command::Extension(ExtensionCommand::StartRecording) => {
				anyhow::ensure!(self.audio.is_some(), "program audio unavailable");
				self.recorder.start()?;
				self.video_failed = false;
				if self.video.is_none() && !self.video_open_pending {
					self.spawn_video_open();
				}
				self.changed(false);
			}
			Command::Extension(ExtensionCommand::StopRecording) => {
				self.recorder.stop();
				self.changed(false);
			}
			Command::Shutdown => {
				self.live = LiveState::Ending;
				self.publish();
			}
		}
		let snapshot = self.snapshot();
		let result = label.map_or_else(
			|| CommandResult::Snapshot(snapshot.clone()),
			|label| CommandResult::Label(Some(label), snapshot.clone()),
		);
		Ok((result, shutdown))
	}

	fn media(&mut self, name: &str, play: bool) -> anyhow::Result<()> {
		anyhow::ensure!(
			matches!(self.collection.sources.get(name), Some(Source::Media { .. })),
			"`{name}` is not a media source"
		);
		let feed = self
			.sources
			.get(name)
			.with_context(|| format!("media source `{name}` is not running"))?;
		if play {
			feed.play()?;
		} else {
			feed.stop()?;
		}
		self.changed(false);
		Ok(())
	}

	fn commit(&mut self, edit: Edit, gesture: Option<u64>) -> anyhow::Result<()> {
		if edit.changes.is_empty() {
			return Ok(());
		}
		let before = self.visible_sources();
		let edit = self.with_heard_changes(edit, &before)?;
		self.commit_quiet(edit, gesture)?;
		self.changed(false);
		Ok(())
	}

	fn with_heard_changes(&self, mut edit: Edit, before: &BTreeSet<String>) -> anyhow::Result<Edit> {
		let mut candidate = self.collection.clone();
		candidate.apply(&edit)?;
		let layers = self
			.compositor
			.program_scene()
			.into_iter()
			.map(LayerId::Scene)
			.chain([LayerId::Top]);
		let after: BTreeSet<_> = candidate
			.drawn(layers)
			.into_iter()
			.map(|item| item.source.clone())
			.collect();
		for name in after.difference(before) {
			let Some(source) = candidate.sources.get(name) else {
				continue;
			};
			if !source.has_audio() {
				continue;
			}
			let before_audio = self.collection.audio.get(name).cloned();
			let audio = candidate.audio.get(name).cloned().unwrap_or_default();
			if !audio.heard {
				let heard = Audio { heard: true, ..audio };
				if let Some(moq_scene::Change::Audio { after, .. }) = edit
					.changes
					.iter_mut()
					.find(|change| matches!(change, moq_scene::Change::Audio { name: changed, .. } if changed == name))
				{
					*after = Some(heard);
				} else {
					edit.changes.push(moq_scene::Change::Audio {
						name: name.clone(),
						before: before_audio,
						after: Some(heard),
					});
				}
			}
		}
		Ok(edit)
	}

	/// Apply an edit and synchronize the actor without publishing a partial
	/// revision. Panic uses this to make audio, video, and the blank cut appear
	/// in one snapshot.
	fn commit_quiet(&mut self, edit: Edit, gesture: Option<u64>) -> anyhow::Result<()> {
		if edit.changes.is_empty() {
			return Ok(());
		}
		let mut next = self.collection.clone();
		next.apply(&edit)?;
		// Fit the candidate before publishing it. An invalid canvas must leave
		// collection, history, compositor, and autosave unchanged.
		self.check_guests(&next)?;
		self.fit_canvas(&next)?;
		self.collection = next;
		self.history.record(edit, gesture);
		self.dirty = true;
		self.compositor.retain(&self.collection);
		self.sync_sources()?;
		Ok(())
	}

	fn fit_canvas(&mut self, next: &Collection) -> anyhow::Result<()> {
		anyhow::ensure!(
			next.canvas == self.collection.canvas
				|| (self.live == LiveState::Off
					&& !self.video_open_pending
					&& (self.video.is_none() || self.recorder.active())),
			"end the stream before changing the canvas"
		);
		self.compositor.fit(next)?;
		if next.canvas != self.collection.canvas && self.video.is_some() {
			// Releasing the finished tracks ends the recorder's current listing.
			// The next segment waits for the new canvas, including FPS-only edits.
			self.stop_video();
			self.video_finished.clear();
			self.video_demand_seen = false;
		}
		Ok(())
	}

	fn adopt_collection(&mut self) -> anyhow::Result<()> {
		self.compositor.retain(&self.collection);
		self.sync_sources()?;
		self.dirty = true;
		self.changed(false);
		Ok(())
	}

	fn sync_sources(&mut self) -> anyhow::Result<()> {
		let drivers = self.sources.sync(&self.collection);
		for driver in drivers {
			self.source_tasks.push(tokio::spawn(async move { driver.run().await }));
		}
		self.sources.set_on_program(&self.visible_sources());
		if let Some(guests) = &mut self.guests {
			guests.sync(&self.collection, &self.sources);
		}
		Ok(())
	}

	fn media_playback(&self, name: &str, feed: &moq_scene::source::Feed) -> Option<PlaybackState> {
		matches!(self.collection.sources.get(name), Some(Source::Media { .. })).then(|| {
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

	fn visible_sources(&self) -> BTreeSet<String> {
		self.scene_sources(self.compositor.program_scene())
	}

	fn scene_sources(&self, scene: Option<SceneId>) -> BTreeSet<String> {
		let layers = scene.into_iter().map(LayerId::Scene).chain([LayerId::Top]);
		self.collection
			.drawn(layers)
			.into_iter()
			.map(|item| item.source.clone())
			.collect()
	}

	fn hear_draft(&self, draft: &mut moq_scene::Draft, before: &BTreeSet<String>) -> anyhow::Result<()> {
		let layers = self
			.compositor
			.program_scene()
			.into_iter()
			.map(LayerId::Scene)
			.chain([LayerId::Top]);
		let after: BTreeSet<_> = draft
			.collection()
			.drawn(layers)
			.into_iter()
			.map(|item| item.source.clone())
			.collect();
		for name in after.difference(before) {
			let Some(source) = draft.collection().sources.get(name) else {
				continue;
			};
			if !source.has_audio() {
				continue;
			}
			let audio = draft.collection().audio.get(name).cloned().unwrap_or_default();
			if !audio.heard {
				draft.set_audio(name, Some(Audio { heard: true, ..audio }))?;
			}
		}
		Ok(())
	}

	fn hear_sources(&mut self, before: BTreeSet<String>, after: BTreeSet<String>) {
		for name in after.difference(&before) {
			let Some(source) = self.collection.sources.get(name) else {
				continue;
			};
			if !source.has_audio() {
				continue;
			}
			let audio = self.collection.audio.get(name).cloned().unwrap_or_default();
			if audio.heard {
				continue;
			}
			let mut draft = self.collection.draft(format!("Hear `{name}` on program"));
			if draft.set_audio(name, Some(Audio { heard: true, ..audio })).is_ok()
				&& let Ok(edit) = draft.finish()
				&& !edit.changes.is_empty()
				&& self.collection.apply(&edit).is_ok()
			{
				self.dirty = true;
			}
		}
		let _ = self.sync_sources();
		self.sources.set_on_program(&after);
	}

	fn changed(&mut self, sync: bool) {
		if sync {
			let _ = self.sync_sources();
		}
		self.revision = self.revision.wrapping_add(1);
		self.publish();
		self.flush_autosave();
	}

	fn encode_audio(&mut self) {
		let opus = self.audio_demand.as_ref().is_some_and(moq_net::track::Demand::wanted);
		let aac = self.outputs.wants_audio();
		// An AAC listener can keep the bus moving through a gap in Opus demand.
		if !opus {
			self.opus_writing = false;
		}
		if !opus && !aac {
			let waiter = kio::Waiter::noop();
			while let Poll::Ready(Some(_)) = self.audio_reader.poll_read(&waiter) {}
			self.last_audio_position = None;
			return;
		}
		let Some(audio) = self.audio.as_mut() else { return };
		let waiter = kio::Waiter::noop();
		while let Poll::Ready(Some(block)) = self.audio_reader.poll_read(&waiter) {
			let mut reanchor = self.last_audio_position.is_none();
			if let Some(previous) = self.last_audio_position
				&& block.position > previous
			{
				// `Mixer::advance_to` skips old bus blocks after a suspend or a
				// long encoder stall. Reanchor the Host-clock encoder at the next
				// block instead of leaving it with a stale sample timeline.
				reanchor = true;
			}
			self.last_audio_position = Some(block.position.saturating_add(block.frames() as u64));
			let Ok(timestamp) = self
				.clock
				.capture_audio_block(self.start, block.position, self.bus_rate)
			else {
				continue;
			};
			if let Some(previous) = self.last_audio {
				let duration = block.frames() as u128 * 1_000_000 / u128::from(self.bus_rate);
				if timestamp.as_micros().is_ok_and(|now| {
					previous.as_micros().is_ok_and(|before| {
						now > before.saturating_add(duration).saturating_add(AUDIO_RESYNC.as_micros())
					})
				}) {
					reanchor = true;
				}
			}
			let data: Vec<u8> = block.data.iter().flat_map(|sample| sample.to_le_bytes()).collect();
			let frame = moq_audio::Frame::new(timestamp, bytes::Bytes::from(data));
			if aac {
				self.outputs.audio(&frame, reanchor);
			}
			if opus && (reanchor || !self.opus_writing) {
				audio.reanchor();
				self.opus_writing = true;
			}
			if opus && let Err(err) = audio.write(&frame) {
				tracing::error!(%err, "program audio encoder stopped");
				self.audio_failed = Some(err.to_string());
				self.recorder.stop();
				self.outputs.stop();
				self.health.render_error = Some(format!("program audio encoder: {err}"));
				self.output_failed = true;
				self.live = LiveState::Off;
				self.audio = None;
				self.audio_demand = None;
				break;
			}
			self.last_audio = Some(timestamp);
		}
		if self.audio_failed.is_some() {
			if let Some(watch) = self.relay_watch.take() {
				watch.abort();
			}
			if let Some(relay) = self.relay.take() {
				relay.abort(moq_net::Error::Session(moq_net::SessionError::Internal));
			}
			self.relay_connected = false;
			self.relay_requested = false;
			self.stop_video();
			self.video_finished.clear();
		}
	}

	fn finish_audio(&mut self) {
		if let Some(audio) = self.audio.take() {
			match audio.finish() {
				Ok(finished) => self.audio_finished = Some(finished),
				Err(err) => tracing::error!(%err, "program audio encoder did not finish cleanly"),
			}
		}
		if let Err(err) = self._catalog.finish() {
			tracing::error!(%err, "program catalog did not finish cleanly");
		}
	}

	fn frame(&mut self, tick: Instant) {
		let started = kio::clock::now();
		self.compositor.set_layout_revision(self.revision);
		self.compositor.set_thumbnails(self.thumbnails.shown(started));
		if let Err(err) = self.compositor.render(&self.collection, &self.sources, tick) {
			self.health.render_error = Some(err.to_string());
			self.thumbnails.fail(&err);
			self.publish();
			return;
		}
		if !self.output_failed && (self.relay_config.is_none() || self.relay_connected || !self.relay_requested) {
			self.health.render_error = None;
		}
		self.health.frame_time = Some(started.elapsed());
		self.answer_thumbnails();
		self.update_peaks();
		if let Ok(pts) = self.clock.capture_video(tick) {
			self.last_video = Some(pts);
			if let Some(video) = &mut self.video {
				video.send(
					self.compositor.program(),
					pts,
					self.compositor.program_revision(),
					self.recorder.active(),
				);
			}
			self.outputs.frame(
				self.compositor.program(),
				pts,
				self.compositor.program_revision(),
				self.collection.canvas.framerate,
			);
		}
		let video_failed = self.video.as_ref().and_then(VideoOutput::failure);
		let mut encoded = 0u64;
		for video in self.video.iter().chain(self.outputs.workers()) {
			self.health.gpu_copies = self
				.health
				.gpu_copies
				.saturating_add(video.copies.swap(0, Ordering::Relaxed));
			encoded = encoded.saturating_add(video.encoded.swap(0, Ordering::Relaxed));
		}
		let elapsed = started.saturating_duration_since(self.last_encoder_sample);
		self.health.encoder_load = encoded
			.saturating_mul(1_000_000_000)
			.checked_div(elapsed.as_nanos().min(u128::from(u64::MAX)) as u64)
			.unwrap_or(0);
		self.last_encoder_sample = started;
		if let Some(error) = video_failed {
			self.health.render_error = Some(format!("program video encoder: {error}"));
			self.output_failed = true;
			self.video_failed = true;
			self.recorder.stop();
			self.relay_requested = self.outputs.sending();
			self.live = if self.relay_requested {
				LiveState::Live
			} else {
				LiveState::Off
			};
			if let Some(watch) = self.relay_watch.take() {
				watch.abort();
			}
			if let Some(relay) = self.relay.take() {
				relay.abort(moq_net::Error::Session(moq_net::SessionError::Internal));
			}
			self.relay_connected = false;
			self.stop_video();
			self.video_finished.clear();
		}
		self.publish();
	}

	fn update_peaks(&mut self) {
		let now = kio::clock::now();
		if now.saturating_duration_since(self.peak_window_start) >= PEAK_WINDOW {
			self.peak_audio_levels.values_mut().for_each(|peak| *peak = 0.0);
			self.peak_window_start = now;
		}
		for (name, feed) in self.sources.iter() {
			let peak = feed.strip().map_or(0.0, |strip| strip.level().peak());
			self.peak_audio_levels
				.entry(name.to_owned())
				.and_modify(|held| *held = held.max(peak))
				.or_insert(peak);
		}
	}

	fn snapshot(&self) -> Arc<StateSnapshot> {
		self.published.borrow().clone()
	}

	fn publish(&mut self) {
		let mut sources = BTreeMap::new();
		for (name, feed) in self.sources.iter() {
			let audio = self.collection.audio.get(name).cloned().unwrap_or_default();
			let peak = self.peak_audio_levels.get(name).copied().unwrap_or(0.0);
			sources.insert(
				name.to_owned(),
				SourceSnapshot {
					status: feed.status(),
					heard: audio.heard,
					muted: audio.muted,
					peak,
					playback: self.media_playback(name, feed),
					size: self.compositor.picture_size(name).or_else(|| feed.source().size()),
				},
			);
		}
		let undo = self
			.history
			.position()
			.checked_sub(1)
			.and_then(|position| self.history.entries().nth(position).map(|entry| entry.label.clone()));
		let redo = self
			.history
			.entries()
			.nth(self.history.position())
			.map(|entry| entry.label.clone());
		let guests = self
			.guests
			.as_ref()
			.map(|room| room.publish(self.live, self._publication.broadcast()))
			.unwrap_or_default();
		let destinations = self.outputs.snapshot();
		let recording = self.recorder.status();
		// Guest renewals and async connection and file transitions reach
		// WebSocket state readers too.
		{
			let previous = self.published.borrow();
			if previous.revision == self.revision
				&& (guests != previous.guests
					|| destinations != previous.destinations
					|| recording != previous.recording)
			{
				self.revision = self.revision.wrapping_add(1);
			}
		}
		let snapshot = Arc::new(StateSnapshot {
			guests,
			#[cfg(test)]
			canvas_opens: self.video_generation,
			#[cfg(test)]
			destination_tracks: self.outputs.tracks(),
			destinations,
			recording,
			revision: self.revision,
			collection: Arc::new(self.collection.clone()),
			program_scene: self.compositor.program_scene(),
			off_air_scene: self.compositor.off_air(),
			undo,
			redo,
			sources,
			peak_audio_levels: self.peak_audio_levels.clone(),
			live: self.live,
			health: self.health.clone(),
			video_pts: self.last_video,
			audio_pts: self.last_audio,
		});
		let _ = self.published.send(snapshot);
	}

	fn flush_autosave(&mut self) {
		let Some(path) = self.scene_path.as_ref() else { return };
		if !self.dirty {
			return;
		}
		let Ok(text) = self.collection.to_toml() else { return };
		let bytes = text.as_bytes().to_vec();
		let already_persisted = self
			.autosave
			.as_ref()
			.is_some_and(|worker| worker.last_saved.lock().unwrap().as_deref() == Some(bytes.as_slice()));
		if self.last_requested.as_deref() == Some(bytes.as_slice()) && already_persisted {
			return;
		}
		if let Some(worker) = &self.autosave {
			worker.queue(AutosaveRequest {
				path: path.clone(),
				bytes: bytes.clone(),
			});
		} else if let Err(err) = autosave::write_file(path, &text) {
			tracing::error!(path = %path.display(), %err, "cannot autosave show");
			return;
		} else {
			self.dirty = false;
		}
		self.last_requested = Some(bytes);
	}
}

impl Drop for Program {
	fn drop(&mut self) {
		if !*self.stopped.borrow() {
			self.shutdown_lifecycle();
			self.stopped.send_replace(true);
			if let Some(relay) = self.relay.take() {
				relay.abort(moq_net::Error::Session(moq_net::SessionError::Cancel));
			}
		}
	}
}

#[cfg(test)]
pub(crate) mod tests {
	use super::*;
	#[cfg(feature = "openh264")]
	use moq_mux::catalog::Stream;
	use moq_scene::{Rect, Scene, Transition};

	pub(crate) fn lifecycle_collection() -> (Collection, SceneId, SceneId) {
		let mut collection = Collection::new();
		collection.canvas.width = 64;
		collection.canvas.height = 64;
		collection.transition = Transition::Fade {
			duration: Duration::from_secs(10),
		};
		collection.sources.insert(
			"guest".into(),
			Source::Broadcast {
				path: "guest/camera.hang".into(),
			},
		);
		collection.sources.insert(
			"caller".into(),
			Source::Broadcast {
				path: "caller/camera.hang".into(),
			},
		);
		collection.audio.insert("guest".into(), Audio::default());
		collection.audio.insert("caller".into(), Audio::default());
		let fill = Rect::fill(&collection.canvas);
		let first = Scene {
			items: vec![Item::new("guest", fill)],
			..Scene::new("A")
		};
		let second = Scene {
			items: vec![Item::new("caller", fill)],
			..Scene::new("B")
		};
		let first_id = first.id;
		let second_id = second.id;
		collection.scenes = vec![first, second];
		collection.top.push(Item::new("guest", fill));
		collection.validate().unwrap();
		(collection, first_id, second_id)
	}

	#[test]
	fn history_audio_alignment_handles_source_and_audio_edits() {
		let mut collection = Collection::new();
		let source = Source::Broadcast {
			path: "guest/camera.hang".into(),
		};
		let added = Edit {
			label: "Add guest with audio".into(),
			changes: vec![
				moq_scene::Change::Source {
					name: "guest".into(),
					before: None,
					after: Some(source),
				},
				moq_scene::Change::Audio {
					name: "guest".into(),
					before: None,
					after: Some(Audio {
						heard: true,
						..Audio::default()
					}),
				},
			],
		};
		let mut history = History::new();
		collection.apply(&added).unwrap();
		history.record(added.clone(), None);
		collection.audio.get_mut("guest").unwrap().heard = false;

		let preserved = align_history_audio(&mut collection, &added, false);
		history.undo(&mut collection).unwrap();
		restore_history_audio(&mut collection, &preserved);
		assert!(collection.validate().is_ok());
		assert!(collection.sources.is_empty());
		assert!(collection.audio.is_empty());

		collection.audio.insert("guest".into(), Audio::default());
		collection.audio.get_mut("guest").unwrap().heard = false;
		let preserved = align_history_audio(&mut collection, &added, true);
		history.redo(&mut collection).unwrap();
		restore_history_audio(&mut collection, &preserved);
		assert!(!collection.audio["guest"].heard);
		assert!(collection.validate().is_ok());
	}

	#[test]
	fn history_audio_alignment_removes_routed_defaults_before_redo() {
		let mut collection = Collection::new();
		collection.sources.insert(
			"guest".into(),
			Source::Broadcast {
				path: "guest/camera.hang".into(),
			},
		);
		let edit = Edit {
			label: "Set guest gain".into(),
			changes: vec![moq_scene::Change::Audio {
				name: "guest".into(),
				before: None,
				after: Some(Audio {
					gain: 0.5,
					..Audio::default()
				}),
			}],
		};
		let mut history = History::new();
		collection.apply(&edit).unwrap();
		history.record(edit.clone(), None);
		let preserved = align_history_audio(&mut collection, &edit, false);
		history.undo(&mut collection).unwrap();
		restore_history_audio(&mut collection, &preserved);
		assert!(collection.audio.is_empty());
		collection.audio.insert("guest".into(), Audio::default());
		let preserved = align_history_audio(&mut collection, &edit, true);
		history.redo(&mut collection).unwrap();
		restore_history_audio(&mut collection, &preserved);
		assert_eq!(collection.audio["guest"].gain, 0.5);
		assert!(collection.validate().is_ok());
	}

	#[test]
	fn history_audio_alignment_handles_source_deletion_with_audio() {
		let mut collection = Collection::new();
		collection.sources.insert(
			"guest".into(),
			Source::Broadcast {
				path: "guest/camera.hang".into(),
			},
		);
		collection.audio.insert(
			"guest".into(),
			Audio {
				heard: true,
				..Audio::default()
			},
		);
		let edit = Edit {
			label: "Remove guest".into(),
			changes: vec![
				moq_scene::Change::Audio {
					name: "guest".into(),
					before: collection.audio.get("guest").cloned(),
					after: None,
				},
				moq_scene::Change::Source {
					name: "guest".into(),
					before: collection.sources.get("guest").cloned(),
					after: None,
				},
			],
		};
		let mut history = History::new();
		collection.apply(&edit).unwrap();
		history.record(edit.clone(), None);
		let preserved = align_history_audio(&mut collection, &edit, false);
		history.undo(&mut collection).unwrap();
		restore_history_audio(&mut collection, &preserved);
		assert!(collection.validate().is_ok());
		assert!(collection.sources.contains_key("guest"));
		let preserved = align_history_audio(&mut collection, &edit, true);
		history.redo(&mut collection).unwrap();
		restore_history_audio(&mut collection, &preserved);
		assert!(collection.validate().is_ok());
		assert!(collection.sources.is_empty());
	}

	#[test]
	fn history_audio_alignment_does_not_cancel_user_heard_edits() {
		let mut collection = Collection::new();
		collection.sources.insert(
			"guest".into(),
			Source::Broadcast {
				path: "guest/camera.hang".into(),
			},
		);
		collection.audio.insert(
			"guest".into(),
			Audio {
				heard: false,
				..Audio::default()
			},
		);
		let hear_on = Edit {
			label: "Hear guest".into(),
			changes: vec![moq_scene::Change::Audio {
				name: "guest".into(),
				before: collection.audio.get("guest").cloned(),
				after: Some(Audio {
					heard: true,
					..Audio::default()
				}),
			}],
		};
		let mut history = History::new();
		collection.apply(&hear_on).unwrap();
		history.record(hear_on.clone(), None);
		let preserved = align_history_audio(&mut collection, &hear_on, false);
		history.undo(&mut collection).unwrap();
		restore_history_audio(&mut collection, &preserved);
		assert!(!collection.audio["guest"].heard);

		collection.audio.get_mut("guest").unwrap().heard = true;
		let panic = Edit {
			label: "Panic".into(),
			changes: vec![moq_scene::Change::Audio {
				name: "guest".into(),
				before: Some(Audio {
					heard: true,
					..Audio::default()
				}),
				after: Some(Audio {
					heard: false,
					muted: true,
					..Audio::default()
				}),
			}],
		};
		collection.apply(&panic).unwrap();
		history.record(panic.clone(), None);
		let preserved = align_history_audio(&mut collection, &panic, false);
		history.undo(&mut collection).unwrap();
		restore_history_audio(&mut collection, &preserved);
		assert!(collection.audio["guest"].heard);
		assert!(!collection.audio["guest"].muted);
	}

	#[test]
	fn video_timestamps_are_monotone_when_capture_is_same_tick() {
		let now = kio::clock::now();
		let mut clock = ProgramClock::from_clock(moq_mux::Clock::new());
		let first = clock.capture_video(now).unwrap();
		let second = clock.capture_video(now).unwrap();
		assert!(second.as_micros().unwrap() > first.as_micros().unwrap());
	}

	#[test]
	fn program_audio_uses_host_clock() {
		let bus = moq_audio::bus::Config::default();
		let input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
		assert_eq!(
			program_audio_options(&input).clock,
			Some(moq_audio::encode::Clock::Host)
		);
	}

	#[tokio::test]
	#[ignore = "requires software Vulkan; run by just render-sw"]
	async fn panic_during_fade_mutes_inputs_hides_top_and_cuts_blank() {
		let gpu = Gpu::new().await.unwrap();
		let (collection, _first, second) = lifecycle_collection();
		let engine = Engine::start(Launch::new(gpu, collection)).await.unwrap();
		engine.take(second).await.unwrap();
		let snapshot = engine.panic().await.unwrap();
		assert_eq!(snapshot.program_scene, None);
		assert!(!snapshot.collection.top[0].visible);
		let guest = &snapshot.sources["guest"];
		assert!(!guest.heard);
		assert!(guest.muted);
		let caller = &snapshot.sources["caller"];
		assert!(!caller.heard);
		assert!(caller.muted);
		engine.shutdown().await.unwrap();
	}

	#[tokio::test]
	#[ignore = "requires software Vulkan; run by just render-sw"]
	async fn hear_off_source_is_heard_again_when_retaken() {
		let gpu = Gpu::new().await.unwrap();
		let (mut collection, first, second) = lifecycle_collection();
		collection.top.clear();
		let engine = Engine::start(Launch::new(gpu, collection)).await.unwrap();
		let muted = Audio {
			heard: false,
			muted: true,
			..Audio::default()
		};
		engine
			.dispatch(Command::SetAudio {
				source: "guest".into(),
				audio: Some(muted),
			})
			.await
			.unwrap();
		let snapshot = engine.cut(Some(second)).await.unwrap();
		assert!(!snapshot.sources["guest"].heard);
		assert!(snapshot.sources["caller"].heard);
		let snapshot = engine.take(first).await.unwrap();
		assert!(snapshot.sources["guest"].heard);
		assert!(snapshot.sources["guest"].muted);
		engine.shutdown().await.unwrap();
	}

	#[kio::test]
	async fn program_clock_keeps_audio_and_video_together_across_drift_and_suspend() {
		kio::clock::sim::set_drift(100);
		let start = kio::clock::now();
		let mut clock = ProgramClock::new();
		let first_video = clock.capture_video(start).unwrap();
		kio::clock::sleep(Duration::from_secs(2 * 60 * 60)).await;
		kio::clock::sim::suspend(Duration::from_secs(10));
		let now = kio::clock::now();
		let video = clock.capture_video(now).unwrap();
		let position = now.saturating_duration_since(start).as_nanos() * 48_000 / 1_000_000_000;
		let audio = clock.capture_audio_block(start, position as u64, 48_000).unwrap();
		assert!(
			video.as_micros().unwrap().abs_diff(audio.as_micros().unwrap()) < 20_000,
			"video and audio PTS diverged across suspend"
		);
		if clock.clock().wall().is_some() {
			let zero = clock.clock().wall_clock(moq_net::Timestamp::ZERO).unwrap();
			let at_video = clock.clock().wall_clock(video).unwrap();
			assert!(at_video >= zero);
		}
		assert!(video.as_micros().unwrap() > first_video.as_micros().unwrap());
		kio::clock::sim::set_drift(0);
	}

	#[cfg(feature = "openh264")]
	#[tokio::test]
	#[ignore = "requires software Vulkan and the OpenH264 encoder; run by just render-sw"]
	async fn software_go_live_opens_the_program_encoder() {
		let gpu = Gpu::new().await.unwrap();
		let engine = Engine::start(Launch::new(gpu, Collection::new())).await.unwrap();
		engine.dispatch(Command::GoLive).await.unwrap();
		let mut snapshots = engine.subscribe();
		kio::clock::timeout(Duration::from_secs(30), async {
			loop {
				if snapshots.borrow().live == LiveState::Live {
					break;
				}
				snapshots.changed().await.unwrap();
			}
		})
		.await
		.unwrap();
		engine.shutdown().await.unwrap();
	}

	#[cfg(feature = "openh264")]
	#[tokio::test]
	#[ignore = "requires software Vulkan and the OpenH264 encoder; run by just render-sw"]
	async fn software_program_decodes_and_flushes_tail_on_shutdown() {
		let gpu = Gpu::new().await.unwrap();
		let engine = Engine::start(Launch::new(gpu, Collection::new())).await.unwrap();
		let broadcast = engine
			.program()
			.follow("program", None)
			.unwrap()
			.available()
			.await
			.unwrap()
			.expect("the local program publication");
		engine.dispatch(Command::GoLive).await.unwrap();
		let mut listings = moq_mux::catalog::Consumer::<()>::new(&broadcast, moq_mux::catalog::CatalogFormat::Hang)
			.await
			.unwrap();
		let catalog = kio::clock::timeout(Duration::from_secs(30), async {
			loop {
				let Some(listed) = listings.next().await? else {
					anyhow::bail!("program catalog ended before video opened")
				};
				if !listed.value.video.renditions.is_empty() {
					return anyhow::Ok(listed.value);
				}
			}
		})
		.await
		.unwrap()
		.unwrap();
		let (name, config) = catalog.video.renditions.iter().next().unwrap();
		let mut options = moq_video::decode::Options::new();
		options.start = moq_video::decode::Start::Latest;
		let mut decoder = moq_video::decode::Consumer::new(&broadcast, config, name.clone(), options)
			.await
			.unwrap();
		let mut snapshots = engine.subscribe();
		kio::clock::timeout(Duration::from_secs(30), async {
			loop {
				if snapshots.borrow().health.gpu_copies > 0 {
					break;
				}
				snapshots.changed().await.unwrap();
			}
		})
		.await
		.unwrap();
		engine.shutdown().await.unwrap();
		let mut frames = 0;
		while let Some(read) = kio::clock::timeout(Duration::from_secs(30), decoder.read())
			.await
			.unwrap()
			.unwrap()
		{
			if matches!(read, moq_video::decode::Read::Frame(_)) {
				frames += 1;
			}
		}
		assert!(frames > 0, "the program decoder saw no tail frames");
	}
}
