//! The headless, actor-owned mixer engine.
//!
//! The public [`Engine`] is deliberately a small handle. The program thread
//! owns the collection, edit history, live sources and compositor. The caller's
//! runtime drives sources and audio on the same clock as video. Readers receive
//! immutable snapshots over a watch channel and never
//! take a lock used by the render loop.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context;
use kio::clock::Instant;
use kuic_sock::DialPolicy;
use moq_scene::source::{self, Sources, Status};
use moq_scene::{
	Audio, Collection, Compositor, Detail, Draft, History, Id, Item, Layer, LayerId, SceneId, Source, Thumbnail,
};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{autosave, destinations, record};

mod audio;
mod canvas;
mod export;
mod live;
mod outputs;
mod thumbnails;
pub use outputs::Status as DestinationStatus;

pub mod edit;
pub mod guests;

pub const AUDIO_BITRATE: moq_net::bandwidth::Rate = moq_net::bandwidth::Rate::from_kbps(128);
const COMMAND_CAPACITY: usize = 64;
// Existing WebSocket meter cadence, independent of canvas FPS.
const TELEMETRY_PERIOD: Duration = Duration::from_millis(60);
const PEAK_WINDOW: Duration = Duration::from_millis(100);

/// Headless device selection for the compositor and video encoders.
#[derive(Clone)]
pub struct Gpu {
	pub device: wgpu::Device,
	pub queue: wgpu::Queue,
}

impl Gpu {
	/// Validate GPU commands without an adapter. No pixels are rendered.
	#[cfg(test)]
	pub(crate) fn noop() -> Self {
		let (device, queue) = wgpu::Device::noop(&Default::default());
		Self { device, queue }
	}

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
	/// Encoded video frames per second across program, off-air and direct destinations.
	pub encoder_load: u64,
	pub render_error: Option<String>,
}

/// Durable show state, published only when the show revision changes.
#[derive(Clone, Debug)]
pub struct ShowState {
	pub revision: u64,
	pub collection: Arc<Collection>,
	pub program_scene: Option<SceneId>,
	pub off_air_scene: Option<SceneId>,
	pub undo: Option<String>,
	pub redo: Option<String>,
}

/// Operational status is published independently from the durable show
/// revision. Guest presence, destinations, and recording transitions do not
/// change the compare-and-set revision for show edits.
#[derive(Clone, Debug, PartialEq)]
pub struct OpsState {
	pub ops_revision: u64,
	pub guests: guests::Roster,
	pub destinations: Vec<DestinationStatus>,
	pub recording: Option<record::Status>,
}

/// A telemetry sample pins the exact immutable show it describes. This
/// lets HTTP readers and command replies take an atomic snapshot in one read.
#[derive(Debug)]
pub struct TelemetrySnapshot {
	pub show: Arc<ShowState>,
	pub ops: Arc<OpsState>,
	pub sources: BTreeMap<String, SourceSnapshot>,
	pub peak_audio_levels: BTreeMap<String, f32>,
	pub live: LiveState,
	pub health: HealthSnapshot,
	pub video_pts: Option<moq_net::Timestamp>,
	pub audio_pts: Option<moq_net::Timestamp>,
	#[cfg(test)]
	pub canvas_opens: u64,
	#[cfg(test)]
	pub preview_encoders: (bool, bool),
	#[cfg(test)]
	pub destination_tracks: usize,
	#[cfg(test)]
	pub source_tasks: usize,
	#[cfg(test)]
	pub peak_window_start: Instant,
}

fn initial_show(collection: Collection) -> ShowState {
	ShowState {
		revision: 0,
		collection: Arc::new(collection),
		program_scene: None,
		off_air_scene: None,
		undo: None,
		redo: None,
	}
}
fn initial_ops() -> OpsState {
	OpsState {
		ops_revision: 0,
		guests: Default::default(),
		destinations: Vec::new(),
		recording: None,
	}
}
fn initial_telemetry(show: Arc<ShowState>, ops: Arc<OpsState>) -> TelemetrySnapshot {
	TelemetrySnapshot {
		show,
		ops,
		#[cfg(test)]
		canvas_opens: 0,
		#[cfg(test)]
		preview_encoders: (false, false),
		#[cfg(test)]
		destination_tracks: 0,
		#[cfg(test)]
		source_tasks: 0,
		#[cfg(test)]
		peak_window_start: kio::clock::now(),
		sources: BTreeMap::new(),
		peak_audio_levels: BTreeMap::new(),
		live: LiveState::Off,
		health: HealthSnapshot::default(),
		video_pts: None,
		audio_pts: None,
	}
}
/// The typed operations accepted by the program actor.
#[derive(Debug)]
pub enum Command {
	/// Edits sharing a gesture, such as the steps of one drag, undo together.
	Edit {
		mutation: edit::Mutation,
		expected_revision: Option<u64>,
	},
	Undo,
	Redo,
	Take(SceneId),
	Cut(Option<SceneId>),
	SetOffAir(Option<SceneId>),
	Play(String),
	Stop(String),
	Panic,
	PreviewFrame,
	/// A small picture of one scene or source, drawn while someone keeps asking.
	Thumbnail(Thumbnail),
	GoLive,
	EndStream,
	Guest(guests::Action),
	/// Destination and recording controls.
	Extension(ExtensionCommand),
	#[cfg(test)]
	HoldRender(std_mpsc::Receiver<()>),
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
	Snapshot(Arc<TelemetrySnapshot>),
	Label(Option<String>, Arc<TelemetrySnapshot>),
	Invite(crate::guests::Invite, Arc<TelemetrySnapshot>),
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
	#[cfg(test)]
	manual_clock: Option<oneshot::Sender<kio::clock::Installed>>,
	/// Existing relay subscriptions. A local origin is used when absent.
	pub origin: Option<moq_net::origin::Consumer>,
	pub guests: Option<crate::guests::Joining>,
	/// Optional relay publisher. The client presents the local program origin
	/// and is kept alive for the duration of each live session.
	pub relay: Option<Relay>,
	/// Root under which local image and media assets may be opened.
	pub media_dir: Option<PathBuf>,
	/// Credential and state paths that local assets may never read.
	pub media_excluded: Vec<PathBuf>,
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
			#[cfg(test)]
			manual_clock: None,
			origin: None,
			guests: None,
			relay: None,
			media_dir: None,
			media_excluded: Vec::new(),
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
	show: watch::Receiver<Arc<ShowState>>,
	ops: watch::Receiver<Arc<OpsState>>,
	telemetry: watch::Receiver<Arc<TelemetrySnapshot>>,
	stopped: watch::Receiver<bool>,
	program: moq_net::origin::Consumer,
	preview: moq_net::origin::Consumer,
	read_cache: Arc<Mutex<ReadCache>>,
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
		let initial = Arc::new(initial_show(Collection::new()));
		let (show_published, show) = watch::channel(initial.clone());
		let initial_ops = Arc::new(initial_ops());
		let (ops_published, ops) = watch::channel(initial_ops.clone());
		let (telemetry_published, telemetry) = watch::channel(Arc::new(initial_telemetry(initial, initial_ops)));
		let (commands, receiver) = mpsc::channel(capacity);
		let (stopped, stopped_rx) = watch::channel(false);
		let stop_flag = Arc::new(AtomicBool::new(false));
		let actor_stop = stop_flag.clone();
		let read_cache = Arc::new(Mutex::new(ReadCache::default()));
		let actor_read_cache = read_cache.clone();
		let io = tokio::runtime::Handle::current();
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
					let actor = match Program::new(
						launch,
						Publishers {
							show: show_published,
							ops: ops_published,
							telemetry: telemetry_published,
						},
						stopped.clone(),
						actor_stop,
						io,
						actor_read_cache,
					) {
						Ok(actor) => {
							let program = program_origin(&actor.handles._local_origin);
							let preview = preview_origin(&actor.handles._local_origin);
							let _ = ready_tx.send(Ok((program, preview)));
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
		let (program, preview) = ready_rx.await.context("program thread stopped while starting")??;
		Ok(Self {
			commands,
			show,
			ops,
			telemetry,
			stopped: stopped_rx,
			program,
			preview,
			read_cache,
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

	pub fn snapshot(&self) -> Arc<TelemetrySnapshot> {
		self.telemetry.borrow().clone()
	}
	pub fn subscribe_show(&self) -> watch::Receiver<Arc<ShowState>> {
		let mut rx = self.show.clone();
		rx.mark_unchanged();
		rx
	}
	pub fn subscribe_ops(&self) -> watch::Receiver<Arc<OpsState>> {
		let mut rx = self.ops.clone();
		rx.mark_unchanged();
		rx
	}
	pub fn subscribe(&self) -> watch::Receiver<Arc<TelemetrySnapshot>> {
		let mut rx = self.telemetry.clone();
		rx.mark_unchanged();
		rx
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
	/// Subscribe to the producer preview routes. This consumer is read-only and scoped to
	/// the program and off-air publications.
	pub(crate) fn preview_origin(&self) -> moq_net::origin::Consumer {
		self.preview.clone()
	}

	pub async fn undo(&self) -> anyhow::Result<(Option<String>, Arc<TelemetrySnapshot>)> {
		result_label(self.dispatch(Command::Undo).await?)
	}
	pub async fn redo(&self) -> anyhow::Result<(Option<String>, Arc<TelemetrySnapshot>)> {
		result_label(self.dispatch(Command::Redo).await?)
	}
	pub async fn take(&self, scene: SceneId) -> anyhow::Result<Arc<TelemetrySnapshot>> {
		result_snapshot(self.dispatch(Command::Take(scene)).await?)
	}
	pub async fn cut(&self, scene: Option<SceneId>) -> anyhow::Result<Arc<TelemetrySnapshot>> {
		result_snapshot(self.dispatch(Command::Cut(scene)).await?)
	}
	pub async fn panic(&self) -> anyhow::Result<Arc<TelemetrySnapshot>> {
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
		if let Some(jpeg) = self.read_cache.lock().unwrap().thumbnail(&thumbnail) {
			return Ok(Some(jpeg));
		}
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

fn result_snapshot(result: CommandResult) -> anyhow::Result<Arc<TelemetrySnapshot>> {
	match result {
		CommandResult::Snapshot(snapshot) | CommandResult::Label(_, snapshot) | CommandResult::Invite(_, snapshot) => {
			Ok(snapshot)
		}
		CommandResult::PreviewFrame { .. } | CommandResult::Thumbnail(_) => {
			anyhow::bail!("the program returned a preview frame")
		}
	}
}

fn result_label(result: CommandResult) -> anyhow::Result<(Option<String>, Arc<TelemetrySnapshot>)> {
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
}

struct VideoInput {
	recording: bool,
	frame: export::Frame,
	timestamp: moq_net::Timestamp,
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
	scaler: Option<Arc<export::Scale>>,
}

enum ProgramEvent {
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

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum JpegKey {
	Preview(PreviewStage),
	Thumbnail(Thumbnail),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum PreviewStage {
	Program,
	OffAir,
}

struct JpegEntry {
	revision: u64,
	size: moq_video::Size,
	jpeg: bytes::Bytes,
}

#[derive(Default)]
struct ReadCache {
	entries: HashMap<JpegKey, JpegEntry>,
	revisions: HashMap<JpegKey, u64>,
	asked: BTreeMap<Thumbnail, Instant>,
}

impl ReadCache {
	fn get(&self, key: &JpegKey) -> Option<JpegEntry> {
		let entry = self.entries.get(key)?;
		(self.revisions.get(key) == Some(&entry.revision)).then(|| JpegEntry {
			revision: entry.revision,
			size: entry.size,
			jpeg: entry.jpeg.clone(),
		})
	}

	fn thumbnail(&mut self, thumbnail: &Thumbnail) -> Option<bytes::Bytes> {
		let jpeg = self.get(&JpegKey::Thumbnail(thumbnail.clone()))?.jpeg;
		self.asked.insert(thumbnail.clone(), kio::clock::now());
		Some(jpeg)
	}

	fn touch_thumbnail(&mut self, thumbnail: Thumbnail) {
		self.asked.insert(thumbnail, kio::clock::now());
	}

	fn set_revision(&mut self, key: JpegKey, revision: Option<u64>) {
		match revision {
			Some(revision) => {
				if self.revisions.insert(key.clone(), revision) != Some(revision) {
					self.entries.remove(&key);
				}
			}
			None => {
				self.revisions.remove(&key);
				self.entries.remove(&key);
			}
		}
	}

	fn insert(&mut self, key: JpegKey, entry: JpegEntry) {
		if self.revisions.get(&key) == Some(&entry.revision) {
			self.entries.insert(key, entry);
		}
	}

	fn shown(&mut self, now: Instant) -> Vec<Thumbnail> {
		let mut expired = Vec::new();
		self.asked.retain(|thumbnail, asked| {
			let shown = now.saturating_duration_since(*asked) < thumbnails::LINGER;
			if !shown {
				expired.push(thumbnail.clone());
			}
			shown
		});
		for thumbnail in expired {
			let key = JpegKey::Thumbnail(thumbnail);
			self.entries.remove(&key);
			self.revisions.remove(&key);
		}
		self.asked.keys().cloned().collect()
	}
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
		scalers: &export::Scalers,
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
				scaler: scalers.get(gpu, canvas.size(), size),
			});
		}
		rungs.reverse();
		Self::spawn(rungs)
	}

	fn spawn(rungs: Vec<VideoRung>) -> anyhow::Result<Self> {
		let encoded = Arc::new(AtomicU64::new(0));
		let worker_encoded = encoded.clone();
		let copies = Arc::new(AtomicU64::new(0));
		let worker_copies = copies.clone();
		let failed = Arc::new(Mutex::new(None));
		let worker_failed = failed.clone();
		let demands = rungs.iter().map(|rung| rung.producer.demand()).collect();
		let (sender, receiver) = std_mpsc::sync_channel(export::QUEUED);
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

	fn send(&mut self, tick: &mut export::Tick, recording: bool) {
		self.send_frame(tick, recording, false);
	}

	fn send_off_air(&mut self, tick: &mut export::Tick) {
		self.send_frame(tick, false, true);
	}

	fn send_frame(&mut self, tick: &mut export::Tick, recording: bool, off_air: bool) {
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
		let frame = match if off_air {
			tick.snapshot_off_air()
		} else {
			tick.snapshot()
		} {
			Ok(Some(frame)) => frame,
			Ok(None) => return,
			Err(error) => {
				*self.failed.lock().unwrap() = Some(error.to_string());
				return;
			}
		};
		// A full bounded queue is normal backpressure. The worker will encode
		// the next frame and the compositor remains responsive. A disconnected
		// queue means the worker exited and is a real output failure.
		match sender.try_send(VideoWorkerInput::Frame(VideoInput {
			recording,
			frame,
			timestamp: tick.timestamp,
		})) {
			Ok(()) | Err(std_mpsc::TrySendError::Full(_)) => {}
			Err(std_mpsc::TrySendError::Disconnected(_)) => {
				*self.failed.lock().unwrap() = Some("program video worker stopped".into());
			}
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

	fn flush_sender(sender: &std_mpsc::SyncSender<VideoWorkerInput>) {
		let (done, complete) = std_mpsc::sync_channel(0);
		if sender.send(VideoWorkerInput::Flush(done)).is_ok() {
			let _ = complete.recv();
		}
	}

	/// Release the actor immediately when an off-air viewer leaves. The worker
	/// still drains its bounded queue and finishes its producers on a joiner
	/// thread, so a control command never waits for codec teardown.
	fn stop_background(&mut self) {
		self.frames.take();
		let Some(thread) = self.thread.take() else { return };
		std::thread::Builder::new()
			.name("program-video-stop".into())
			.spawn(move || {
				if thread.join().is_err() {
					tracing::error!("program video worker panicked while stopping");
				}
			})
			.expect("cannot start program video stop thread");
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
			let pending = match input
				.frame
				.copy(rung.scaler.as_deref(), &mut rung.exporter, input.timestamp)
			{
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

struct ShowDoc {
	collection: Arc<Collection>,
	history: History,
	revision: u64,
	/// Ephemeral automatic program routing. Persistent `Audio::heard` remains
	/// producer-owned and is never rewritten by Take or Cut.
	live_heard: BTreeSet<String>,
	scene_path: Option<PathBuf>,
	last_requested: Option<Vec<u8>>,
	dirty: bool,
	autosave: Option<AutosaveWorker>,
}

struct RenderLoop {
	gpu: Gpu,
	sources: Sources,
	compositor: Compositor,
	io: tokio::runtime::Handle,
	start: Instant,
	clock: ProgramClock,
	last_video: Option<moq_net::Timestamp>,
	last_encoder_sample: Instant,
	peak_audio_levels: BTreeMap<String, f32>,
	peak_window_start: Instant,
	health: HealthSnapshot,
	source_tasks: tokio::task::JoinSet<()>,
	export: export::Pool,
	readbacks: HashMap<moq_video::Size, moq_video::render::readback::Readback>,
	readback_lru: VecDeque<moq_video::Size>,
	read_cache: Arc<Mutex<ReadCache>>,
	thumbnails: thumbnails::Thumbnails,
}

struct LiveHandles {
	outputs: outputs::Outputs,
	recorder: record::Recorder,
	/// The local publication is independent of any relay session. Every
	/// consumer can attach to it without taking the program actor's state.
	_local_origin: moq_net::origin::Producer,
	_publication: moq_net::origin::Route,
	_off_air: moq_net::origin::Route,
	_catalog: moq_mux::catalog::Producer,
	_off_air_catalog: moq_mux::catalog::Producer,
	publication_demand: moq_net::broadcast::Demand,
	audio: audio::Worker,
	off_air_demand: moq_net::broadcast::Demand,
	audio_finished: Option<moq_audio::encode::Finished>,
	video: Option<VideoOutput>,
	off_air_video: Option<VideoOutput>,
	off_air_video_opening: bool,
	off_air_video_failed: bool,
	off_air_video_generation: u64,
	video_stops: tokio::task::JoinSet<Vec<moq_video::encode::Finished>>,
	video_allocator: watch::Sender<moq_net::bandwidth::Allocator>,
	relay_config: Option<Relay>,
	relay: Option<moq_tokio::Connection>,
	relay_generation: u64,
	/// The dial in flight, or waiting out its backoff.
	relay_dial: Option<tokio::task::JoinHandle<()>>,
	relay_retry: crate::retry::Retry,
	relay_since: Option<Instant>,
	relay_watch: Option<tokio::task::JoinHandle<()>>,
	relay_close: Option<tokio::task::JoinHandle<()>>,
	video_generation: u64,
	video_open: Option<tokio::task::JoinHandle<()>>,
	ending: Option<tokio::task::JoinHandle<()>>,
}

struct Publishers {
	show: watch::Sender<Arc<ShowState>>,
	ops: watch::Sender<Arc<OpsState>>,
	telemetry: watch::Sender<Arc<TelemetrySnapshot>>,
}

struct Program {
	live_controller: live::LiveController,
	doc: ShowDoc,
	render: RenderLoop,
	handles: LiveHandles,
	guests: Option<guests::Guests>,
	show_published: watch::Sender<Arc<ShowState>>,
	ops_published: watch::Sender<Arc<OpsState>>,
	telemetry_published: watch::Sender<Arc<TelemetrySnapshot>>,
	stopped: watch::Sender<bool>,
	stop_flag: Arc<AtomicBool>,
	events: mpsc::UnboundedReceiver<ProgramEvent>,
	event_sender: mpsc::UnboundedSender<ProgramEvent>,
	pending_go_live: bool,
	preview_dirty: bool,
	preview_generation: u64,
	preview_inflight: bool,
	preview_retry: bool,
	preview_waiting: Vec<oneshot::Sender<anyhow::Result<CommandResult>>>,
}

fn program_origin(local: &moq_net::origin::Producer) -> moq_net::origin::Consumer {
	local
		.consume()
		.scope_exact("", &[moq_net::Path::new("program").unwrap()])
		.expect("the local program route")
}

fn preview_origin(local: &moq_net::origin::Producer) -> moq_net::origin::Consumer {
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
						// EndStream transfers the relay to its tracked drain task so
						// queued video reaches the producers before close begins.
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

	fn new(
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
		if let Some(destinations) = &destinations {
			media_excluded.push(destinations.clone());
		}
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
		let scene = scene_path.as_deref().unwrap_or(Path::new("show.toml"));
		let outputs = outputs::Outputs::new(
			destinations.unwrap_or_else(|| destinations::default_path(scene)),
			destination_policy,
		)?;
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
				last_encoder_sample: start,
				peak_audio_levels: BTreeMap::new(),
				peak_window_start: start,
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
				video_stops: tokio::task::JoinSet::new(),
				video_allocator: watch::Sender::new(video_allocator),
				relay_config,
				relay: None,
				relay_generation: 0,
				relay_dial: None,
				relay_retry: Default::default(),
				relay_since: None,
				relay_watch: None,
				relay_close: None,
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
			pending_go_live: false,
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

	async fn run(mut self, mut receiver: mpsc::Receiver<Envelope>) {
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
		if let Some(ending) = self.handles.ending.take() {
			let _ = ending.await;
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
		self.stopped.send_replace(true);
		if let Some(close) = self.handles.relay_close.take() {
			let _ = close.await;
		}
		if let Some(relay) = self.handles.relay.take()
			&& let Err(error) = relay.close().await
		{
			tracing::warn!(%error, "relay did not close cleanly during shutdown");
		}
	}

	fn shutdown_lifecycle(&mut self) {
		self.transition(live::Input::Shutdown);
		self.guests.take();
		self.render.sources.stop();
		self.render.source_tasks.abort_all();
		self.handles.audio.task.abort();
		// Drain the final frames before finishing the catalog that describes them.
		self.handles.off_air_video_generation = self.handles.off_air_video_generation.wrapping_add(1);
		self.handles.off_air_video_opening = false;
		self.handles.off_air_video_failed = false;
		if let Some(mut video) = self.handles.off_air_video.take() {
			let _ = video.stop();
		}
		self.doc.flush_autosave();
		self.doc.autosave.take();
		self.publish();
	}

	fn handle(&mut self, envelope: Envelope) {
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

	fn start_live(&mut self) -> anyhow::Result<CommandResult> {
		self.ensure_audio()?;
		self.handles.outputs.clear_errors();
		if self.live_controller.state() == LiveState::Ending {
			self.pending_go_live = true;
			return Ok(CommandResult::Snapshot(self.snapshot()));
		}
		self.transition(live::Input::GoLive);
		self.publish_ops();
		Ok(CommandResult::Snapshot(self.snapshot()))
	}

	fn ensure_audio(&mut self) -> anyhow::Result<()> {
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

	fn handle_event(&mut self, event: ProgramEvent) {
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
				drop(finished);
				self.transition(live::Input::Ended);
				self.publish_ops();
				if self.pending_go_live {
					self.pending_go_live = false;
					if let Err(error) = self.start_live() {
						tracing::error!(%error, "queued Go Live failed after End Stream");
					}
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
						if self.live_controller.shutting_down() {
							drop(video);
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
				} else if let Ok(mut video) = result {
					video.stop_background();
				}
				self.publish();
			}
			ProgramEvent::VideoReady {
				result: Ok(mut video), ..
			} => video.stop_background(),
			ProgramEvent::VideoReady { result: Err(_), .. } => {}
			ProgramEvent::OffAirVideoReady {
				result: Ok(mut video), ..
			} => video.stop_background(),
			ProgramEvent::OffAirVideoReady { result: Err(_), .. } => {}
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

	fn observe_demand(&mut self) {
		self.transition(live::Input::DemandChanged(self.handles.publication_demand.wanted()));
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

	fn spawn_relay_connect(&mut self, delay: Duration) {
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

	fn spawn_video_open(&mut self) {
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

	fn spawn_off_air_video_open(&mut self) {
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
		std::thread::Builder::new()
			.name("off-air-video-open".into())
			.spawn(move || {
				let runtime = tokio::runtime::Builder::new_current_thread()
					.enable_all()
					.build()
					.expect("off-air video runtime");
				let result = runtime
					.block_on(VideoOutput::new(
						&gpu, &scalers, &broadcast, catalog, canvas, allocator, generation,
					))
					.context("cannot open the off-air video encoder");
				let _ = events.send(ProgramEvent::OffAirVideoReady { generation, result });
			})
			.expect("off-air video opener thread");
	}

	fn spawn_relay_watch(&mut self) {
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

	fn end_live(&mut self) -> anyhow::Result<CommandResult> {
		self.observe_demand();
		if self.live_controller.state() == LiveState::Ending {
			self.pending_go_live = false;
			return Ok(CommandResult::Snapshot(self.snapshot()));
		}
		self.transition(live::Input::EndStream);
		self.handles.outputs.clear_errors();
		self.pending_go_live = false;
		let keep_video = self.handles.recorder.active() || self.handles.publication_demand.wanted();
		let opener = (!keep_video).then(|| self.handles.video_open.take()).flatten();
		if opener.is_some() {
			self.handles.video_generation = self.handles.video_generation.wrapping_add(1);
		}
		if !keep_video {
			self.transition(live::Input::VideoCancelled);
		}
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
		if let Some(watch) = self.handles.relay_watch.take() {
			watch.abort();
		}
		self.handles.relay_generation = self.handles.relay_generation.wrapping_add(1);
		let relay = self.handles.relay.take();
		let relay_close = self.handles.relay_close.take();
		let events = self.event_sender.clone();
		if let Some(ending) = self.handles.ending.take() {
			ending.abort();
		}
		self.handles.ending = Some(tokio::spawn(async move {
			if let Some(open) = opener {
				let _ = open.await;
			}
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
			if let Some(close) = relay_close {
				let _ = close.await;
			}
			let _ = events.send(ProgramEvent::Ended { finished: video });
		}));
		self.publish_ops();
		Ok(CommandResult::Snapshot(self.snapshot()))
	}

	fn handle_preview(&mut self, reply: oneshot::Sender<anyhow::Result<CommandResult>>) {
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

	fn preview_target(&self) -> Option<(JpegKey, u64)> {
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

	fn stop_video(&mut self) {
		if let Some(mut video) = self.handles.video.take() {
			self.handles.video_stops.spawn_blocking(move || video.stop());
		}
		self.render.health.encoder_load = 0;
	}

	fn drain_video_stops(&mut self) {
		while let Some(result) = self.handles.video_stops.try_join_next() {
			let _ = result;
		}
	}

	fn stop_off_air_video(&mut self) {
		self.handles.off_air_video_generation = self.handles.off_air_video_generation.wrapping_add(1);
		self.handles.off_air_video_opening = false;
		self.handles.off_air_video_failed = false;
		if let Some(mut video) = self.handles.off_air_video.take() {
			video.stop_background();
		}
	}

	fn apply(&mut self, command: Command) -> anyhow::Result<CommandResult> {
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
				self.pending_go_live = false;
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

	fn media(&mut self, name: &str, play: bool) -> anyhow::Result<()> {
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
	fn commit(&mut self, draft: Draft, gesture: Option<u64>, silence: impl Fn(&str) -> bool) -> anyhow::Result<bool> {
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

	fn prune_routes(&self, next: &Collection, heard: &mut BTreeSet<String>) {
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

	fn adopt_collection(&mut self, next: Collection) -> anyhow::Result<()> {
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

	fn sync_sources(&mut self) {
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

	fn media_playback(&self, name: &str, feed: &moq_scene::source::Feed) -> Option<PlaybackState> {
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

	fn visible_sources(&self) -> BTreeSet<String> {
		self.scene_sources(self.render.compositor.program_scene())
	}

	fn scene_sources(&self, scene: Option<SceneId>) -> BTreeSet<String> {
		Self::drawn_sources(&self.doc.collection, scene)
	}

	fn drawn_sources(show: &Collection, scene: Option<SceneId>) -> BTreeSet<String> {
		let layers = scene.into_iter().map(LayerId::Scene).chain([LayerId::Top]);
		show.drawn(layers).into_iter().map(|item| item.source.clone()).collect()
	}

	fn hear_sources(&mut self, before: BTreeSet<String>, after: BTreeSet<String>) {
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

	fn changed(&mut self) {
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

	fn finish_audio(&mut self) {
		if let Some(audio) = self.handles.audio.off_air.take() {
			let _ = audio.finish();
		}
		if let Some(audio) = self.handles.audio.opus.take() {
			match audio.finish() {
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

	fn frame(&mut self, tick: Instant) {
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
		if !self.preview_inflight && (!self.preview_waiting.is_empty() || self.preview_retry) {
			self.preview_retry = false;
			let replies = std::mem::take(&mut self.preview_waiting);
			for reply in replies {
				self.handle_preview(reply);
			}
		}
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
				capacity: (export::QUEUED + 1)
					.saturating_mul(
						(self.handles.video.is_some() as usize)
							+ (self.handles.off_air_video.is_some() as usize)
							+ self.handles.outputs.worker_count(),
					)
					.saturating_add(1)
					.max(export::SLOTS),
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
						+ self.handles.outputs.worker_count(),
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
		let elapsed = started.saturating_duration_since(self.render.last_encoder_sample);
		self.render.health.encoder_load = encoded
			.saturating_mul(1_000_000_000)
			.checked_div(elapsed.as_nanos().min(u128::from(u64::MAX)) as u64)
			.unwrap_or(0);
		self.render.last_encoder_sample = started;
		if let Some(error) = video_failed {
			self.transition(live::Input::VideoFailed(error));
			self.publish();
		}
	}

	fn snapshot(&self) -> Arc<TelemetrySnapshot> {
		self.telemetry_published.borrow().clone()
	}

	fn publish(&mut self) {
		self.publish_with_ops(false);
	}

	fn publish_ops(&mut self) {
		self.publish_with_ops(true);
	}

	fn publish_with_ops(&mut self, force_ops: bool) {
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

impl RenderLoop {
	fn preview_copy(
		&mut self,
		canvas: moq_scene::Canvas,
	) -> anyhow::Result<Option<(moq_video::Size, moq_video::render::readback::Pending)>> {
		let texture = self
			.compositor
			.preview()
			.unwrap_or_else(|| self.compositor.program_frame().texture())
			.clone();
		let canvas = self.compositor.preview_canvas().unwrap_or(canvas);
		let size = moq_video::Size::new(canvas.width(), canvas.height());
		let Some(pending) = self.readback(&texture)? else {
			return Ok(None);
		};
		Ok(Some((size, pending)))
	}

	fn readback(&mut self, texture: &wgpu::Texture) -> anyhow::Result<Option<moq_video::render::readback::Pending>> {
		let size = moq_video::Size::new(texture.width(), texture.height());
		const READBACK_POOL_LIMIT: usize = 8;
		if let Some(position) = self.readback_lru.iter().position(|cached| *cached == size) {
			self.readback_lru.remove(position);
		}
		self.readback_lru.push_back(size);
		if !self.readbacks.contains_key(&size)
			&& self.readbacks.len() >= READBACK_POOL_LIMIT
			&& let Some(oldest) = self.readback_lru.pop_front()
		{
			self.readbacks.remove(&oldest);
		}
		let readback = match self.readbacks.entry(size) {
			std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
			std::collections::hash_map::Entry::Vacant(entry) => entry.insert(
				moq_video::render::readback::Readback::new(&self.gpu.device, &self.gpu.queue, size)?,
			),
		};
		Ok(readback.copy(texture)?)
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
}

impl ShowDoc {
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

#[cfg(test)]
pub(crate) mod tests {
	use super::*;
	#[cfg(feature = "openh264")]
	use moq_mux::catalog::Stream;
	use moq_scene::{Canvas, Rect, Scene, Transition};

	/// Freeze both runtimes before either reads the clock. The program runs
	/// on its own thread, so pausing just the caller would leave it ticking.
	pub(crate) async fn start_manual(mut launch: Launch) -> (Engine, kio::clock::Installed) {
		kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
		let (send, clock) = oneshot::channel();
		launch.manual_clock = Some(send);
		let engine = Engine::start(launch).await.unwrap();
		(engine, clock.await.unwrap())
	}

	pub(crate) fn lifecycle_collection() -> (Collection, SceneId, SceneId) {
		let mut collection = Collection::new();
		let mut draft = collection.draft("Set up test");
		let canvas = Canvas::new(64, 64, collection.canvas().framerate_value()).unwrap();
		draft.set_canvas(canvas).unwrap();
		draft
			.set_transition(Transition::fade(Duration::from_secs(10)).unwrap())
			.unwrap();
		draft
			.set_source(
				"guest",
				Some(Source::Broadcast {
					path: "guest/camera.hang".parse().unwrap(),
				}),
			)
			.unwrap();
		draft
			.set_source(
				"caller",
				Some(Source::Broadcast {
					path: "caller/camera.hang".parse().unwrap(),
				}),
			)
			.unwrap();
		draft.set_audio("guest", Some(Audio::default())).unwrap();
		draft.set_audio("caller", Some(Audio::default())).unwrap();
		let fill = Rect::fill(&canvas);
		let mut first = Scene::new("A");
		first.items = vec![Item::new("guest", fill)];
		let mut second = Scene::new("B");
		second.items = vec![Item::new("caller", fill)];
		let first_id = first.id();
		let second_id = second.id();
		draft.remove_scene(0).unwrap();
		draft.insert_scene(0, first).unwrap();
		draft.insert_scene(1, second).unwrap();
		draft.insert_item(&Layer::top(), 0, Item::new("guest", fill)).unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		(collection, first_id, second_id)
	}

	#[tokio::test(start_paused = true)]
	async fn video_timestamps_are_monotone_when_capture_is_same_tick() {
		let now = kio::clock::now();
		let mut clock = ProgramClock::new();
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
	async fn panic_during_fade_mutes_inputs_hides_top_and_cuts_blank() {
		let (collection, _first, second) = lifecycle_collection();
		let (engine, _) = start_manual(Launch::new(Gpu::noop(), collection)).await;
		engine.take(second).await.unwrap();
		let snapshot = engine.panic().await.unwrap();
		assert_eq!(snapshot.show.program_scene, None);
		assert!(!snapshot.show.collection.top()[0].visible);
		let guest = &snapshot.sources["guest"];
		assert!(!guest.heard);
		assert!(guest.muted);
		let caller = &snapshot.sources["caller"];
		assert!(!caller.heard);
		assert!(caller.muted);
		engine.shutdown().await.unwrap();
	}

	#[tokio::test]
	async fn hear_off_source_is_heard_again_when_retaken() {
		let (mut collection, first, second) = lifecycle_collection();
		let mut draft = collection.draft("Clear overlay and caller audio");
		draft.remove_item(&Layer::top(), 0).unwrap();
		draft.set_audio("caller", None).unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		let (engine, clock) = start_manual(Launch::new(Gpu::noop(), collection)).await;
		engine
			.dispatch(Command::Edit {
				mutation: edit::Mutation::PatchAudio(
					"guest".into(),
					edit::AudioPatch {
						heard: Some(false),
						muted: Some(true),
						..Default::default()
					},
				),
				expected_revision: None,
			})
			.await
			.unwrap();
		let patch = |heard, gain| Command::Edit {
			mutation: edit::Mutation::PatchAudio(
				"caller".into(),
				edit::AudioPatch {
					heard,
					gain,
					..Default::default()
				},
			),
			expected_revision: None,
		};
		engine.dispatch(patch(Some(true), None)).await.unwrap();
		assert!(engine.snapshot().sources["caller"].heard);
		let (_, undone) = engine.undo().await.unwrap();
		assert!(!undone.sources["caller"].heard);
		engine.dispatch(patch(None, Some(0.5))).await.unwrap();
		let snapshot = engine.cut(Some(second)).await.unwrap();
		assert!(!snapshot.sources["guest"].heard);
		assert!(snapshot.sources["caller"].heard);
		assert!(!snapshot.show.collection.audio()["caller"].heard());
		let (_, undone) = engine.undo().await.unwrap();
		assert!(undone.sources["caller"].heard);
		assert!(!undone.show.collection.audio().contains_key("caller"));
		let (_, redone) = engine.redo().await.unwrap();
		assert!(redone.sources["caller"].heard);
		assert_eq!(redone.show.collection.audio()["caller"].gain(), 0.5);
		assert!(engine.dispatch(patch(Some(false), None)).await.is_err());
		let mut samples = engine.subscribe();
		clock.advance(TELEMETRY_PERIOD).unwrap();
		samples.changed().await.unwrap();
		assert!(samples.borrow().sources["caller"].heard);
		assert_eq!(samples.borrow().show.revision, redone.show.revision);
		// The caller is already live via Cut. Undoing a later explicit Hear
		// must leave that independent route in place.
		engine.dispatch(patch(Some(true), None)).await.unwrap();
		let (_, undone) = engine.undo().await.unwrap();
		assert!(undone.sources["caller"].heard, "undo must preserve the Cut route");
		let snapshot = engine.take(first).await.unwrap();
		assert!(snapshot.sources["guest"].heard);
		assert!(snapshot.sources["guest"].muted);
		engine.shutdown().await.unwrap();
	}

	#[tokio::test]
	async fn take_replace_silence_and_undo_preserve_live_audio() {
		let (mut collection, first, second) = lifecycle_collection();
		let fill = Rect::fill(&collection.canvas());
		let mut draft = collection.draft("Clear overlay and caller");
		draft.remove_item(&Layer::top(), 0).unwrap();
		draft.remove_item(&Layer::scene("B"), 0).unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		let (engine, _) = start_manual(Launch::new(Gpu::noop(), collection)).await;

		let taken = engine.take(second).await.unwrap();
		assert!(!taken.sources["caller"].heard);

		engine
			.dispatch(Command::Edit {
				mutation: edit::Mutation::AddItem(LayerId::Scene(second), Item::new("caller", fill), None, None),
				expected_revision: None,
			})
			.await
			.unwrap();
		assert!(engine.snapshot().sources["caller"].heard);
		engine.cut(Some(first)).await.unwrap();
		engine.cut(Some(second)).await.unwrap();
		let (_, undone) = engine.undo().await.unwrap();
		assert!(!undone.sources["caller"].heard);
		assert!(undone.sources["guest"].heard, "unrelated cut route was lost");
		let (_, redone) = engine.redo().await.unwrap();
		assert!(redone.sources["caller"].heard);

		engine
			.dispatch(Command::Edit {
				mutation: edit::Mutation::PutSource(
					"caller".into(),
					Source::Broadcast {
						path: "caller/replaced.hang".parse().unwrap(),
					},
					None,
				),
				expected_revision: None,
			})
			.await
			.unwrap();
		assert!(engine.snapshot().sources["caller"].heard);

		engine
			.dispatch(Command::Edit {
				mutation: edit::Mutation::PatchAudio(
					"caller".into(),
					edit::AudioPatch {
						heard: Some(false),
						muted: Some(true),
						..Default::default()
					},
				),
				expected_revision: None,
			})
			.await
			.unwrap();
		assert!(!engine.snapshot().sources["caller"].heard);

		let (_, undone) = engine.undo().await.unwrap();
		assert!(undone.sources["caller"].heard);
		assert!(!undone.sources["caller"].muted);
		let (_, redone) = engine.redo().await.unwrap();
		assert!(!redone.sources["caller"].heard);
		assert!(redone.sources["caller"].muted);
		engine.undo().await.unwrap();
		engine.panic().await.unwrap();
		let (_, undone) = engine.undo().await.unwrap();
		assert!(undone.sources["caller"].heard);
		assert!(undone.sources["guest"].heard);
		engine.shutdown().await.unwrap();
	}

	#[tokio::test]
	async fn undo_placement_preserves_route_in_another_program_scene() {
		let (collection, first, second) = lifecycle_collection();
		let fill = Rect::fill(&collection.canvas());
		let (engine, _) = start_manual(Launch::new(Gpu::noop(), collection)).await;

		engine.take(first).await.unwrap();
		engine
			.dispatch(Command::Edit {
				mutation: edit::Mutation::AddItem(LayerId::Scene(first), Item::new("caller", fill), None, None),
				expected_revision: None,
			})
			.await
			.unwrap();
		assert!(engine.snapshot().sources["caller"].heard);

		engine.take(second).await.unwrap();
		let (_, undone) = engine.undo().await.unwrap();
		assert!(
			undone.sources["caller"].heard,
			"the route from scene B must survive undoing scene A"
		);
		assert!(
			!undone.show.collection.scenes()[0]
				.items
				.iter()
				.any(|item| item.source == "caller")
		);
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

	#[test]
	fn read_cache_hits_refresh_interest_and_invalidate_revisions() {
		let thumbnail = Thumbnail::Source("camera".into());
		let key = JpegKey::Thumbnail(thumbnail.clone());
		let mut cache = ReadCache::default();
		cache.set_revision(key.clone(), Some(7));
		cache.insert(
			key.clone(),
			JpegEntry {
				revision: 7,
				size: moq_video::Size::new(16, 9),
				jpeg: bytes::Bytes::from_static(b"jpeg"),
			},
		);
		assert_eq!(cache.thumbnail(&thumbnail), Some(bytes::Bytes::from_static(b"jpeg")));
		let asked = *cache.asked.get(&thumbnail).unwrap();
		assert_eq!(
			cache
				.shown(asked.saturating_add(thumbnails::LINGER - Duration::from_millis(1)))
				.len(),
			1
		);
		cache.set_revision(key.clone(), Some(8));
		assert!(cache.get(&key).is_none());
		assert!(cache.shown(asked.saturating_add(thumbnails::LINGER)).is_empty());
	}
}
