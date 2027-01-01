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
pub(crate) mod export;
mod live;
mod outputs;
mod program;
mod readback;
mod render;
#[cfg(test)]
pub(crate) mod tests;
mod thumbnails;
pub use audio::ProgramClock;
use audio::program_audio_options;
pub use outputs::Status as DestinationStatus;
use program::{Program, Publishers, preview_origin, program_origin};
use readback::{JpegEntry, JpegKey, PreviewStage, ReadCache};
use render::VideoOutput;

pub mod edit;
pub mod guests;

pub const AUDIO_BITRATE: moq_net::bandwidth::Rate = moq_net::bandwidth::Rate::from_kbps(128);
const COMMAND_CAPACITY: usize = 64;
// Existing WebSocket meter cadence, independent of canvas FPS.
const TELEMETRY_PERIOD: Duration = Duration::from_millis(60);
const PEAK_WINDOW: Duration = Duration::from_millis(100);
const ENCODER_WINDOW: Duration = Duration::from_secs(1);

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
	join: Arc<ShutdownGuard>,
	done: watch::Receiver<bool>,
}

#[derive(Debug)]
pub(crate) struct ProgramStopped;

impl std::fmt::Display for ProgramStopped {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter.write_str("the program actor is stopped")
	}
}

impl std::error::Error for ProgramStopped {}

struct ShutdownGuard {
	commands: mpsc::Sender<Envelope>,
	stop_flag: Arc<AtomicBool>,
	thread: Mutex<Option<JoinHandle<()>>>,
	done: watch::Sender<bool>,
}

impl Drop for ShutdownGuard {
	fn drop(&mut self) {
		let Some(thread) = self.thread.get_mut().unwrap().take() else {
			return;
		};
		let done = self.done.clone();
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
				done.send_replace(true);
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
		let (done, done_rx) = watch::channel(false);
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
		let shutdown_guard = Arc::new(ShutdownGuard {
			commands: commands.clone(),
			stop_flag: stop_flag.clone(),
			thread: Mutex::new(Some(thread)),
			done,
		});
		Ok(Self {
			commands,
			show,
			ops,
			telemetry,
			stopped: stopped_rx,
			program,
			preview,
			join: shutdown_guard,
			done: done_rx,
		})
	}

	/// Dispatch a command over the bounded actor channel.
	pub async fn dispatch(&self, command: Command) -> anyhow::Result<CommandResult> {
		let (reply, result) = oneshot::channel();
		self.commands
			.send(Envelope { command, reply })
			.await
			.map_err(|_| anyhow::Error::new(ProgramStopped))?;
		result.await.map_err(|_| anyhow::Error::new(ProgramStopped))?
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
		match self.dispatch(Command::Thumbnail(thumbnail)).await? {
			CommandResult::Thumbnail(jpeg) => Ok(jpeg),
			_ => anyhow::bail!("the program returned the wrong thumbnail result"),
		}
	}

	/// Stop the actor and join every program task. The actor drains its frame
	/// and audio state before acknowledging this command.
	pub async fn shutdown(&self) -> anyhow::Result<()> {
		let result = if self.stopped() {
			Ok(())
		} else {
			self.dispatch(Command::Shutdown).await.map(|_| ())
		};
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
		let thread = self.join.thread.lock().unwrap().take();
		if let Some(thread) = thread {
			let done = self.join.done.clone();
			tokio::task::spawn_blocking(move || {
				let result = thread.join();
				done.send_replace(true);
				result
			})
			.await
			.map_err(|_| anyhow::anyhow!("program join task panicked"))?
			.map_err(|_| anyhow::anyhow!("program thread panicked"))?;
		}
		if !*self.done.borrow() {
			let mut done = self.done.clone();
			done.changed()
				.await
				.map_err(|_| anyhow::anyhow!("program join completion was dropped"))?;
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
