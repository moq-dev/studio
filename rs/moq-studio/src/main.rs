//! kixel.live Studio: compose scenes from cameras, screens, images, and other
//! broadcasts on the GPU, and go live over MoQ.
//!
//! The scenes, sources, and compositor live in `moq-scene`; this binary is the
//! window around them and the program clock that publishes the result.

// So Windows opens no console window beside the studio's. A debug build keeps
// the console, and with it a shell that waits for it to exit.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use tokio::sync::watch as watched;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

mod autosave;
#[cfg(unix)]
mod control;
mod controls;
mod destinations;
mod devices;
mod engine;
mod feed;
mod guests;
mod health;
mod hotkeys;
mod interact;
mod inuse;
mod kit;
mod ladder;
mod mix;
mod mods;
mod open;
mod pointer;
mod probe;
mod recent;
mod record;
mod recording_name;
mod sharing;
#[cfg(test)]
mod shots;
mod show;
mod snap;
mod stream;
mod task;
mod ui;
// Fixture microphones, cameras and displays must never open real devices.
#[cfg(all(test, not(feature = "capture")))]
mod ui_tests;
mod uplink;
mod vcam;

const FAILOVER_TOKEN: &str = "MOQ_FAILOVER_TOKEN";

/// Compose scenes, record, and go live over MoQ.
///
/// Drive a running studio on Unix with `moq-studio ctl --socket <path> <command>`.
/// Run `moq-studio ctl --help` for commands.
#[derive(usage_rs::Cli, Clone)]
#[usage(unknown_flags = "error", args_override_self = false)]
#[usage(name = "moq-studio")]
#[usage(completion, settings)]
pub struct Config {
	/// The show to open: its scene file, saved as it changes, and created as
	/// a new show if it does not exist. Without one, the window reopens the
	/// last show, or creates one in the app's storage.
	#[usage(value_hint = usage_rs::ValueHint::FilePath, extensions("toml"))]
	pub scenes: Option<PathBuf>,

	/// The broadcast path the program goes live at, for this run, over the
	/// show's own (Settings, Destinations), which is `studio` until set.
	#[usage(long)]
	pub broadcast: Option<String>,

	/// Copy and encode the program video at the canvas size only while someone
	/// watches it, as the half size always is, for this run. This saves the
	/// work while nobody does, but leaves a late viewer nothing from before
	/// they arrived. Audio is always encoded, and a recording has an encoder
	/// of its own. Use `--on-demand=false` to turn it off for this run.
	#[usage(long, require_equals, default_missing = "true", choices("true", "false"))]
	pub on_demand: Option<bool>,

	/// Override the show's recording folder for this run. New shows
	/// in app storage default to Videos/Movies (or your home folder if unavailable).
	/// Standalone shows save beside the scene file by default.
	#[usage(long, value_hint = usage_rs::ValueHint::DirPath)]
	pub recordings: Option<PathBuf>,

	/// Guests who join from a web page, appearing as sources.
	#[usage(flatten)]
	pub guests: guests::Config,

	/// The MoQ client configuration. `--connect` names the relay to go live
	/// on for this run, over the show's own, and `--connect-token` goes to it
	/// alone. Nothing is published until you go live.
	#[usage(flatten)]
	pub client: moq_tokio::connect::Peer,

	/// A second relay to publish the same broadcast to, for this run, so a
	/// viewer linked to both resumes from it when the first fails. Set
	/// `MOQ_FAILOVER_TOKEN` to override the stored token for the failover
	/// address in effect at startup without putting it on the command line.
	#[usage(long)]
	pub failover: Option<url::Url>,

	/// QUIC transport tuning (`--quic-*`).
	#[usage(flatten)]
	pub quic: moq_tokio::quic::Config,

	/// Take requests that drive the window, as `moq-studio ctl` sends them,
	/// on a Unix socket made at this path, for this user alone. Off unless
	/// given.
	#[usage(long, value_hint = usage_rs::ValueHint::FilePath)]
	pub control: Option<PathBuf>,

	/// Run with no window, drawn off-screen and driven only through
	/// `--control`, until `moq-studio ctl quit`.
	#[usage(long)]
	pub headless: bool,

	/// The log configuration.
	#[usage(flatten)]
	pub log: moq_tokio::Log,
}

impl Config {
	/// Refuse guest flags that can be checked before a show or window opens.
	fn check_guests(&self) -> anyhow::Result<()> {
		if let Some(expiry) = self.guests.guest_expiry.map(std::time::Duration::from) {
			anyhow::ensure!(expiry >= guests::MIN_EXPIRY, "--guest-expiry must be at least a minute");
		}
		if let Some(page) = &self.guests.join_page {
			anyhow::ensure!(
				guests::join_page_is_secure(page),
				"--join-page must use https://, or http:// on localhost"
			);
		}
		if let Some(path) = &self.guests.room_key {
			anyhow::ensure!(path.is_file(), "--room-key must name a file: {}", path.display());
			std::fs::File::open(path).with_context(|| format!("cannot read --room-key {}", path.display()))?;
		}
		Ok(())
	}

	/// Warn about `MOQ_*` settings owned by another command, while allowing a
	/// relay and the studio to share a shell.
	fn warn_unknown_env() {
		let names: Vec<_> = std::env::vars_os().map(|(name, _)| name).collect();
		for name in usage_rs::argv::env::unknown(
			Self::spec().root,
			"MOQ_",
			&[FAILOVER_TOKEN],
			names.iter().map(|name| name.as_os_str()),
		) {
			tracing::warn!(name, "unknown MOQ_* environment variable");
		}
	}

	/// Refuse `--headless` without a socket to drive it through, and
	/// `--control` where the control socket isn't supported.
	fn check_control(&self) -> anyhow::Result<()> {
		#[cfg(not(unix))]
		if let Some(path) = &self.control {
			anyhow::bail!(
				"--control {}: the control socket isn't supported on this system",
				path.display()
			);
		}
		anyhow::ensure!(
			!self.headless || self.control.is_some(),
			"--headless has no window, so it needs --control to be driven"
		);
		Ok(())
	}

	/// Refuse a config parsed from released spellings, naming what replaced each.
	fn check_deprecated(&self) -> anyhow::Result<()> {
		let mut deprecated = self.client.deprecated();
		deprecated.extend(self.quic.deprecated());
		anyhow::ensure!(deprecated.is_empty(), "{deprecated}");
		Ok(())
	}

	/// What the flags set for every show this run opens.
	fn flags(&self, failover_token: Option<std::ffi::OsString>) -> anyhow::Result<stream::Flags> {
		let failover_token = failover_token
			.map(|value| {
				let value = value
					.into_string()
					.map_err(|_| anyhow::anyhow!("MOQ_FAILOVER_TOKEN must be UTF-8"))?;
				moq_net::auth::Token::try_from(value).context("invalid MOQ_FAILOVER_TOKEN")
			})
			.transpose()?;
		Ok(stream::Flags {
			relay: self.client.target.url.clone(),
			tokens: self.client.target.tokens.clone(),
			failover: self.failover.clone(),
			failover_token,
			initial_failover: Default::default(),
			broadcast: self.broadcast.clone(),
			on_demand: self.on_demand,
			recordings: self.recordings.clone(),
			guests: self.guests.clone(),
		})
	}

	/// Every other client flag, which each relay is dialed with: the relay and
	/// its tokens come from the show, or the flags over it.
	fn client(&self) -> moq_tokio::connect::Config {
		self.client.config.clone()
	}
}

/// Where the studio keeps its own files, such as the window's settings.
fn data_dir() -> Option<PathBuf> {
	eframe::storage_dir("moq-studio")
}

/// Write to the terminal a release build was started from, since Windows gives
/// it no console of its own. There is none when it was opened from Explorer.
#[cfg(windows)]
fn attach_console() {
	use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
	use windows_sys::Win32::System::Console::{
		ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
		SetStdHandle,
	};

	let ids = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
	// SAFETY: no call takes a pointer to our memory, and `GetFileType` refuses
	// a handle that is not open. Nothing else runs yet to use the handles.
	unsafe {
		let given = ids.map(|id| GetStdHandle(id));
		if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
			return;
		}
		// Attaching points all three at the terminal, even one that `cmd`
		// redirected to a file.
		for (id, handle) in ids.into_iter().zip(given) {
			if GetFileType(handle) != FILE_TYPE_UNKNOWN {
				SetStdHandle(id, handle);
			}
		}
	}
}

/// Hold the mutex the installer and uninstaller look for (`AppMutex` in
/// `packaging/windows/moq-studio.iss`), so neither replaces nor removes the
/// studio under a stream. Windows releases it when the process ends.
#[cfg(windows)]
fn hold_mutex() {
	use windows_sys::Win32::System::Threading::CreateMutexW;
	use windows_sys::w;

	// It fails when a studio run as administrator made it, which holds it for
	// both, so the result says nothing to act on.
	// SAFETY: the name is a static, null-terminated string.
	unsafe { CreateMutexW(std::ptr::null(), 0, w!("moq-studio-running")) };
}

fn main() -> anyhow::Result<ExitCode> {
	#[cfg(windows)]
	attach_console();

	// On Linux and macOS the browser helper is this executable started
	// again. Windows runs CEF's sandbox bootstrap instead.
	if let Some(code) = moq_scene::browser::child() {
		return Ok(code);
	}

	// A show file called `ctl` is opened as `./ctl`.
	if std::env::args_os().nth(1).is_some_and(|arg| arg == "ctl") {
		#[cfg(unix)]
		return control::ctl::Driver::run().map(|()| ExitCode::SUCCESS);
		#[cfg(not(unix))]
		anyhow::bail!("`ctl`: the control socket isn't supported on this system");
	}

	let config = Config::parse();
	let mut opened = false;
	let result = start(&config, &mut opened);
	if let Err(err) = &result
		&& startup_dialog_allowed(&config, opened, std::io::stderr().is_terminal() || stderr_redirected())
	{
		rfd::MessageDialog::new()
			.set_title("kixel.live Studio could not start")
			.set_description(format!("{err:#}"))
			.set_level(rfd::MessageLevel::Error)
			.show();
	}
	// Returning the original error prints the full chain and exits unsuccessfully.
	result
}

/// Run the launch after the command has been parsed, so failures can be
/// reported by the platform's native alert when this is an interactive GUI.
fn start(config: &Config, opened: &mut bool) -> anyhow::Result<ExitCode> {
	config.log.init()?;
	Config::warn_unknown_env();
	config.check_deprecated()?;
	config.check_control()?;
	config.check_guests()?;
	let flags = config.flags(std::env::var_os(FAILOVER_TOKEN))?;

	#[cfg(windows)]
	hold_mutex();

	let runtime = tokio::runtime::Runtime::new()?;
	let result = launch(&runtime, config, flags, opened);
	// Both entry points have already waited for saving, recording and
	// connection teardown. A source read on an unavailable filesystem can
	// outlive cancellation. Never wait for the blocking pool at process exit.
	runtime.shutdown_background();
	result
}

fn launch(
	runtime: &tokio::runtime::Runtime,
	config: &Config,
	flags: stream::Flags,
	opened: &mut bool,
) -> anyhow::Result<ExitCode> {
	// Before anything opens, so a socket in use fails the launch.
	#[cfg(unix)]
	let socket = {
		let _runtime = runtime.enter();
		config.control.as_deref().map(control::Socket::bind).transpose()?
	};
	#[cfg(target_os = "linux")]
	let gpu_backends = if config.headless {
		engine::Gpu::BACKENDS
	} else {
		wgpu::Backends::VULKAN
	};
	#[cfg(not(target_os = "linux"))]
	let gpu_backends = engine::Gpu::BACKENDS;
	let gpu = runtime.block_on(engine::Gpu::new(gpu_backends))?;
	// The QUIC client binds its socket on the current runtime.
	let _runtime = runtime.enter();
	let opener = show::Opener {
		gpu: gpu.clone(),
		runtime: runtime.handle().clone(),
		flags,
		client: config.client(),
		quic: config.quic.clone(),
		credentials: stream::Credentials::system(),
		windowed: true,
	};
	#[cfg(unix)]
	if config.headless {
		let socket = socket.expect("--headless is checked to have --control");
		control::headless::run(config.scenes.clone(), opener, socket)?;
		return Ok(ExitCode::SUCCESS);
	}
	run(
		config.scenes.clone(),
		opener,
		opened,
		#[cfg(unix)]
		socket,
	)?;
	Ok(ExitCode::SUCCESS)
}

/// The ctl client and browser helpers return before starting the GUI.
fn startup_dialog_allowed(config: &Config, opened: bool, has_stderr: bool) -> bool {
	cfg!(any(target_os = "macos", windows)) && !config.headless && config.control.is_none() && !opened && !has_stderr
}

#[cfg(windows)]
fn stderr_redirected() -> bool {
	use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType};
	use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
	// The installer smoke test redirects stderr to a file. Explorer normally
	// gives a GUI process no handle. SAFETY: GetFileType accepts a missing handle.
	matches!(
		unsafe { GetFileType(GetStdHandle(STD_ERROR_HANDLE)) },
		FILE_TYPE_DISK | FILE_TYPE_PIPE
	)
}

#[cfg(target_os = "macos")]
fn stderr_redirected() -> bool {
	use std::os::fd::AsFd;
	use std::os::unix::fs::FileTypeExt;
	// A Dock launch can have /dev/null here. The bundle smoke test uses a log file.
	std::io::stderr()
		.as_fd()
		.try_clone_to_owned()
		.and_then(|fd| std::fs::File::from(fd).metadata())
		.is_ok_and(|meta| {
			let file_type = meta.file_type();
			file_type.is_file() || file_type.is_fifo() || file_type.is_socket()
		})
}

#[cfg(not(any(windows, target_os = "macos")))]
fn stderr_redirected() -> bool {
	false
}

/// End the studio on the way out: finish recordings, save the edits since
/// the last autosave, and close each relay session.
fn shutdown(engine: &engine::Engine, runtime: &tokio::runtime::Handle) -> anyhow::Result<()> {
	// A recording still running reads the program until stopping ends its
	// tracks, so it holds what the encoders publish on the way out, and then
	// finishes as a regular MP4.
	engine.recorder.close();
	let saved = engine.save();
	engine.stop();
	// Before the runtime goes, which would drop each relay session with the
	// tail of the broadcast still on its way.
	runtime.block_on(async { tokio::join!(engine.close(), engine.recorder.done()) });
	// Its autosave stopped with the engine, so another studio may open the show
	// now, or this one rename it.
	engine.autosave.close();
	saved
}

/// End the studio as [`shutdown`] does on the way out of the process, and
/// wait for its last reference to drop.
fn quit(engine: Arc<engine::Engine>, runtime: &tokio::runtime::Handle) -> anyhow::Result<()> {
	let saved = shutdown(&engine, runtime);
	if let Err(err) = runtime.block_on(engine.release()) {
		tracing::warn!(error = format!("{err:#}"), "quitting with the studio still held");
	}
	saved
}

/// Shared with the event loop, which must end the show even if eframe
/// drops the window before it polls the opening task.
#[derive(Default)]
struct Started {
	opening: Mutex<Option<task::Task<OpenedResult>>>,
	engine: Mutex<Option<Arc<engine::Engine>>>,
}

impl Started {
	fn get(&self) -> Option<Arc<engine::Engine>> {
		self.engine.lock().unwrap().clone()
	}

	fn set(&self, engine: Arc<engine::Engine>) {
		*self.engine.lock().unwrap() = Some(engine);
	}

	fn open<F: Future<Output = Opened>>(
		&self,
		runtime: &tokio::runtime::Handle,
		open: impl FnOnce() -> F + Send + 'static,
	) {
		let handle = runtime.clone();
		let task = task::Task::spawn(runtime, move || async move { OpenedResult::new(open().await, handle) })
			.unwrap_or_else(|err| {
				let err = anyhow::Error::new(err).context("cannot open the show");
				task::Task::Done(OpenedResult::new((None, Err(err)), runtime.clone()))
			});
		*self.opening.lock().unwrap() = Some(task);
	}

	/// Only the window polls, on the same thread that handles exit.
	fn poll(&self) -> Option<Opened> {
		let mut opening = self.opening.lock().unwrap();
		opening.as_mut().expect("a show is opening").poll()?;
		let Some(task::Task::Done(opened)) = opening.take() else {
			unreachable!("polled done")
		};
		Some(opened.take())
	}

	/// Take the engine, so a quit after it is closed ends nothing twice.
	fn take(&self) -> Option<Arc<engine::Engine>> {
		if let Some(engine) = self.engine.lock().unwrap().take() {
			return Some(engine);
		}
		self.finish_opening(engine::CLOSE)
	}

	fn finish_opening(&self, timeout: std::time::Duration) -> Option<Arc<engine::Engine>> {
		// Quit can land during an open or after its result arrived. Wait
		// here, outside the opening thread's block_on, before calling quit.
		let task = self.opening.lock().unwrap().take()?;
		let (_, opened) = match task {
			task::Task::Done(done) => done.take(),
			task::Task::Running(recv) => match recv.recv_timeout(timeout) {
				Ok(done) => done.take(),
				Err(err) => {
					tracing::warn!(%err, "could not finish opening the show on quit");
					return None;
				}
			},
		};
		match opened {
			Ok((engine, _)) => Some(engine),
			Err(err) => {
				tracing::warn!(error = format!("{err:#}"), "the show failed to open on quit");
				None
			}
		}
	}
}

/// A show to open.
#[derive(Clone, Debug)]
enum Target {
	/// The scene file at this path, which must be there.
	Open(PathBuf),
	/// The same for the last show open, here or before this launch: once no
	/// other studio has it open, rather than another show in its place.
	Last(PathBuf),
	/// The scene file at this path, created as a new show if it is not there.
	Create(PathBuf),
	/// A new show in the app's storage.
	New,
	/// The closed show at `from`, renamed to `name` first, as
	/// [`show::rename`] does.
	Rename { from: PathBuf, name: String },
}

/// What opening a show ends with: where a rename moved it, once it did, and
/// the show opened.
type Opened = (Option<PathBuf>, anyhow::Result<(Arc<engine::Engine>, stream::Stream)>);

/// If exit times out, the result drops either in the channel or on the
/// opening thread after `Task::spawn` returns from `block_on`. Both can quit.
struct OpenedResult {
	value: Option<Opened>,
	runtime: tokio::runtime::Handle,
}

impl OpenedResult {
	fn new(value: Opened, runtime: tokio::runtime::Handle) -> Self {
		Self {
			value: Some(value),
			runtime,
		}
	}

	fn take(mut self) -> Opened {
		self.value.take().expect("an opening result is taken once")
	}
}

impl Drop for OpenedResult {
	fn drop(&mut self) {
		let Some((_, Ok((engine, _)))) = self.value.take() else {
			return;
		};
		if let Err(err) = quit(engine, &self.runtime) {
			tracing::error!(error = format!("{err:#}"), "cannot save an abandoned show opening");
		}
	}
}

/// A show being opened off the window's thread.
struct Opening {
	/// Its name, while it opens.
	name: String,
	/// Whether it waits for another studio to close the show, until this drops.
	held: watched::Receiver<bool>,
	/// The [last](Target::Last) show, if that is what opens.
	last: Option<PathBuf>,
	/// What to open if it cannot be, saying why in the studio; with none, the
	/// window shows the error.
	instead: Option<Target>,
	/// Where a rename moves the show from, for the recent list.
	renamed: Option<PathBuf>,
}

/// What the window shows.
enum App {
	/// A show opening, before its engine starts.
	Opening(Box<Opening>),
	/// An engine whose studio is built at the window's next draw, as a test
	/// hands the window one; a show that opens builds its studio at once.
	#[cfg(test)]
	Starting(Arc<engine::Engine>, Box<stream::Stream>),
	Studio(Box<ui::Studio>),
	/// A show could not open and the error stays visible until the user quits.
	Failed(String),
	/// Between two of the above, within the frame that moves from one to the
	/// next.
	Moving,
}

/// The window's contents, and what building the studio takes.
struct Window {
	app: App,
	render: eframe::egui_wgpu::RenderState,
	opener: show::Opener,
	/// The show from the start of opening until it is closed.
	started: Arc<Started>,
	/// The shows this user has opened.
	recent: recent::Recent,
	/// Where a new show is kept, if the system has app storage.
	shows: Option<PathBuf>,
	/// The open show's last stream off air that [`Self::recent`] has noted.
	aired: Option<engine::Aired>,
	keyboard: hotkeys::Keyboard,
	/// Why the show that opens next is not the one asked for, to say in its
	/// studio.
	notice: Option<anyhow::Error>,
	/// Kept for the exit status and stderr even after the window goes away.
	failed: Arc<Mutex<Option<anyhow::Error>>>,
	/// Set once the window is asked to close, as [`Events::closed`] is.
	closed: Arc<AtomicBool>,
	/// Set once the event loop ends, for any reason, as [`Events::exiting`] is.
	exiting: Arc<AtomicBool>,
	/// Set once the native window has received its platform capture exclusion.
	protected: bool,
	/// The control socket's window side, with `--control`.
	#[cfg(unix)]
	control: Option<control::Control>,
}

impl eframe::App for Window {
	fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
		// winit maps this to WDA_EXCLUDEFROMCAPTURE on Windows and
		// NSWindowSharingNone on macOS. X11 and Wayland have no window exclusion
		// primitive, so they never receive this command.
		if !self.protected && cfg!(any(target_os = "macos", windows)) && frame.winit_window().is_some() {
			ctx.send_viewport_cmd(egui::ViewportCommand::ContentProtected(true));
			self.protected = true;
		}
		// The title bar's Close asks egui rather than the desktop, so no
		// window event says so.
		if ctx.input(|input| input.viewport().close_requested()) {
			self.closed.store(true, Ordering::Relaxed);
		}
		self.follow_air();
		if let App::Studio(studio) = &mut self.app {
			studio.logic(ctx, frame);
		}
		#[cfg(unix)]
		if let Some(control) = &self.control {
			control.logic(ctx, || self.describe());
		}
	}

	fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
		self.show(ui, frame);
	}

	fn save(&mut self, storage: &mut dyn eframe::Storage) {
		if let App::Studio(studio) = &mut self.app {
			// On the way out, a settings edit still being typed saves too.
			if (self.closed.load(Ordering::Relaxed) || self.exiting.load(Ordering::Relaxed))
				&& let Err(err) = studio.flush_settings()
			{
				tracing::error!(error = format!("{err:#}"), "cannot save the settings on quit");
			}
			studio.save(storage);
		}
		self.follow_air();
		if let Some(engine) = self.started.get() {
			let path = engine.autosave.path();
			// Its time on air so far, in case the window closes while live.
			if let Some(live) = engine.on_air().live() {
				let lasted = live.since.elapsed().as_secs();
				let at = recent::now().saturating_sub(lasted);
				self.recent.aired(path, recent::Aired { at, lasted });
			}
		}
		self.recent.save(storage);
	}
}

impl Window {
	/// What `--control` reports of the window: which page of the app it
	/// shows, and the studio's state once a show is open.
	#[cfg(unix)]
	fn describe(&self) -> serde_json::Value {
		match &self.app {
			App::Opening(opening) => serde_json::json!({
				"app": "opening",
				"show": opening.name,
				"held": *opening.held.borrow(),
			}),
			#[cfg(test)]
			App::Starting(..) => serde_json::json!({ "app": "starting" }),
			App::Moving => serde_json::json!({ "app": "starting" }),
			App::Studio(studio) => serde_json::json!({ "app": "studio", "studio": studio.describe() }),
			App::Failed(_) => serde_json::json!({ "app": "closing" }),
		}
	}

	/// Draw the show opening or the studio, building the studio once its
	/// engine starts.
	fn show(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
		match std::mem::replace(&mut self.app, App::Moving) {
			App::Studio(mut studio) => {
				studio.ui(ui, frame);
				match studio.leaving() {
					Some(leave) => self.leave(studio, leave, ui.ctx(), frame),
					None => self.app = App::Studio(studio),
				}
			}
			App::Opening(opening) => self.opening(ui, frame, opening),
			App::Failed(error) => {
				draw_failure(ui, &error);
				self.app = App::Failed(error);
			}
			#[cfg(test)]
			App::Starting(engine, stream) => self.start(ui, frame, engine, stream),
			App::Moving => unreachable!("the window moves between pages within a frame"),
		}
	}

	/// Release the previous show before opening `target`, off the window's
	/// thread so a lingering reference cannot stall drawing the opening screen.
	fn open(&mut self, target: Target, instead: Option<Target>, previous: Option<Arc<engine::Engine>>) {
		let (name, renamed) = match &target {
			Target::Open(path) | Target::Last(path) | Target::Create(path) => (show::name(path), None),
			Target::New => ("a new show".to_string(), None),
			Target::Rename { from, name } => (name.trim().to_string(), Some(from.clone())),
		};
		let opener = self.opener.clone();
		let shows = self.shows.clone();
		let (waiting, held) = watched::channel(false);
		let last = match &target {
			Target::Last(path) => Some(path.clone()),
			_ => None,
		};
		// Where a new show's recordings would go: this run's folder, and Videos,
		// which its stream settings name for the runs after.
		let recordings: Vec<PathBuf> = self
			.opener
			.flags
			.recordings
			.iter()
			.cloned()
			.chain(show::videos())
			.collect();
		// Naming a new show, or renaming one, reads its folders too.
		self.started.open(&self.opener.runtime, move || async move {
			if let Some(engine) = previous
				&& let Err(err) = engine.release().await
			{
				tracing::warn!(error = format!("{err:#}"), "closing with the studio still held");
			}
			let mut moved = None;
			let opened = async {
				anyhow::ensure!(!waiting.is_closed(), "the window closed");
				match target {
					Target::Open(path) => opener.open(path).await,
					Target::Last(path) => opener.reopen(path, &waiting).await,
					Target::Create(path) => opener.open_new(show::New::At(path)).await,
					Target::New => {
						let dir = shows.context("this system has no app storage to keep a show in")?;
						opener.open_new(show::New::In { dir, recordings }).await
					}
					Target::Rename { from, name } => {
						let to = show::rename(&from, &name).context("cannot rename the show")?;
						moved = Some(to.clone());
						opener.open(to).await
					}
				}
			}
			.await;
			(moved, opened)
		});
		self.app = App::Opening(Box::new(Opening {
			name,
			held,
			last,
			instead,
			renamed,
		}));
	}

	/// Wait for the show opening, then build its studio; if it cannot open,
	/// open what it names instead and say why there, or show the error here.
	fn opening(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame, opening: Box<Opening>) {
		ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
		let Some((moved, opened)) = self.started.poll() else {
			draw_opening(ui, &opening.name, *opening.held.borrow());
			self.app = App::Opening(opening);
			return;
		};
		ui.ctx().request_repaint();
		// A rename that moved the files stands, whether or not the show opens.
		if let (Some(from), Some(to)) = (&opening.renamed, &moved) {
			self.recent.moved(from, to);
		}
		match opened {
			// Built now, so the engine is the one a quit ends from here on.
			Ok((engine, stream)) => self.start(ui, frame, engine, Box::new(stream)),
			Err(err) => {
				let err = err.context(format!("cannot open {}", opening.name));
				tracing::error!(error = format!("{err:#}"), "cannot open the show");
				// The show's old name is gone once a rename moved it.
				let instead = match moved {
					Some(_) => opening.instead.map(|_| Target::New),
					// The studio it waited for moved or deleted it, so a new show
					// would open in place of one that is only elsewhere.
					None if (opening.last).is_some_and(|last| !last.try_exists().unwrap_or(true)) => None,
					None => opening.instead,
				};
				match instead {
					Some(instead) => {
						// A new show is the last alternative.
						let then = match instead {
							Target::New => None,
							_ => Some(Target::New),
						};
						// Why the show asked for did not open, rather than why
						// what was tried instead did not either.
						self.notice.get_or_insert(err);
						self.open(instead, then, None);
					}
					None => {
						self.app = App::Failed(format!("{err:#}"));
						*self.failed.lock().unwrap() = Some(err);
						// A script driving the window must still get the failure immediately.
						#[cfg(unix)]
						if self.control.is_some() {
							ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
						}
					}
				}
			}
		}
	}

	/// Build the studio around `engine`, now that the window can draw it.
	fn start(
		&mut self,
		ui: &mut egui::Ui,
		frame: &mut eframe::Frame,
		engine: Arc<engine::Engine>,
		stream: Box<stream::Stream>,
	) {
		self.started.set(engine.clone());
		self.recent.opened(engine.autosave.path(), recent::now());
		// Asked for now rather than at eframe's next save, so a crash soon
		// after likely still reopens this show; the write finishes on its own
		// thread, and a show in app storage is found without it.
		if let Some(storage) = frame.storage_mut() {
			self.recent.save(storage);
			storage.flush();
		}
		let runtime = self.opener.runtime.clone();
		let mut studio = ui::Studio::new(&self.render, engine, *stream, runtime, true);
		studio.load(hotkeys::Window {
			frame,
			ctx: ui.ctx(),
			keyboard: self.keyboard.clone(),
		});
		studio.list(&self.recent);
		if let Some(notice) = self.notice.take() {
			studio.refuse(notice);
		}
		self.app = App::Studio(Box::new(studio));
		ui.ctx().request_repaint();
	}

	/// End the open show as quitting does, and open what the Show menu asked
	/// for. The show stays open if it cannot be saved, or went live since the
	/// click, rather than lose an edit or cut a stream; a show that cannot
	/// open brings it back.
	fn leave(&mut self, mut studio: Box<ui::Studio>, leave: ui::Leave, ctx: &egui::Context, frame: &mut eframe::Frame) {
		let engine = studio.engine().clone();
		// Claimed against a go-live first, which the engine being off air
		// alone would not refuse while it reads tokens or checks encoders.
		let ready = studio.flush_settings().and_then(|()| {
			studio
				.reserve_close()
				.and_then(|()| engine.save().inspect_err(|_| studio.release_close()))
		});
		if let Err(err) = ready {
			studio.refuse(err.context("cannot close the show"));
			self.app = App::Studio(studio);
			return;
		}
		self.follow_air();
		if let Some(storage) = frame.storage_mut() {
			studio.save(storage);
		}
		self.started.take();
		self.aired = None;
		// The studio goes first, with its hotkeys, which would otherwise fire
		// on the show while it closes, and its encoder check.
		studio.release(&self.render);
		if let Err(err) = shutdown(&engine, &self.opener.runtime) {
			tracing::error!(error = format!("{err:#}"), "cannot save on close");
		}
		let path = engine.autosave.path().to_path_buf();
		let target = match leave {
			ui::Leave::Open(path) => Target::Open(path),
			ui::Leave::New => Target::New,
			ui::Leave::Rename(name) => Target::Rename {
				from: path.clone(),
				name,
			},
		};
		// Itself again, unless that is what failed. After a rename that moved
		// it, its old path is gone, and a new show opens instead.
		let instead = match &target {
			Target::Open(opened) if *opened == path => Some(Target::New),
			_ => Some(Target::Last(path)),
		};
		self.open(target, instead, Some(engine));
		ctx.request_repaint();
	}

	/// Note when the open show's last stream went live, and how long it
	/// stayed, once it ends.
	fn follow_air(&mut self) {
		let Some(engine) = self.started.get() else { return };
		let Some(aired) = engine.aired() else { return };
		if self.aired == Some(aired) {
			return;
		}
		self.aired = Some(aired);
		let at = recent::now().saturating_sub(aired.since.elapsed().as_secs());
		let lasted = aired.lasted.as_secs();
		self.recent.aired(engine.autosave.path(), recent::Aired { at, lasted });
	}
}

/// The draggable backdrop and title bar buttons shared by the launch screens.
fn backdrop(ui: &mut egui::Ui) {
	let window = ui.max_rect();
	kit::wash(ui.painter(), window);
	let drag = ui.interact(window, ui.id().with("opening"), egui::Sense::drag());
	if drag.drag_started_by(egui::PointerButton::Primary) {
		ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
	}
	// Where the title bar's are, so a show slow to open can still be closed;
	// macOS draws its own.
	if ui.ctx().os() != egui::os::OperatingSystem::Mac {
		let bar =
			egui::Rect::from_min_size(window.min, egui::vec2(window.width(), 48.0)).shrink2(egui::vec2(14.0, 0.0));
		let builder = egui::UiBuilder::new()
			.max_rect(bar)
			.layout(egui::Layout::right_to_left(egui::Align::Center));
		ui.scope_builder(builder, ui::window_buttons);
	}
}

/// The show opening or waiting for another studio to close it.
fn draw_opening(ui: &mut egui::Ui, name: &str, held: bool) {
	backdrop(ui);
	let window = ui.max_rect();
	let builder = egui::UiBuilder::new()
		.max_rect(egui::Rect::from_center_size(
			window.center(),
			egui::vec2(window.width(), 40.0),
		))
		.layout(egui::Layout::left_to_right(egui::Align::Center));
	ui.scope_builder(builder, |ui| {
		let text = match held {
			true => format!("{name} is open in another window. It opens here once closed there."),
			false => format!("Opening {name}…"),
		};
		let text = egui::RichText::new(text).font(kit::ui(14.0)).color(kit::DIM);
		let width = 16.0
			+ 10.0 + ui
			.painter()
			.layout_no_wrap(text.text().to_string(), kit::ui(14.0), kit::DIM)
			.size()
			.x;
		ui.add_space((ui.available_width() - width).max(0.0) / 2.0);
		ui.spinner();
		ui.label(text);
	});
}

/// Even a long parse error must leave both actions in reach.
fn draw_failure(ui: &mut egui::Ui, error: &str) {
	backdrop(ui);
	egui::Area::new("show failed".into())
		.anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
		.show(ui.ctx(), |ui| {
			egui::Frame::new()
				.fill(kit::P1)
				.stroke(egui::Stroke::new(1.0, kit::LINE))
				.corner_radius(kit::RADIUS)
				.inner_margin(24)
				.show(ui, |ui| {
					ui.set_width(480.0);
					ui.horizontal(|ui| {
						ui.add(kit::Icon::Warning.image(ui.ctx(), 22.0, kit::ERR));
						ui.label(egui::RichText::new("Studio couldn’t open the show").font(kit::ui_strong(20.0)));
					});
					ui.add_space(10.0);
					egui::ScrollArea::vertical()
						.max_height(ui::MIN_SIZE.y / 2.0)
						.show(ui, |ui| {
							ui.add(egui::Label::new(error).wrap().selectable(true));
						});
					ui.add_space(16.0);
					ui.horizontal(|ui| {
						if ui.add(kit::button(ui.ctx(), kit::Icon::Copy, "Copy error")).clicked() {
							ui.ctx().copy_text(error.to_owned());
						}
						if ui.button("Quit").clicked() {
							ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
						}
					});
				});
		});
}

/// eframe's handler for the window's events, which hears keys before egui,
/// so a hotkey is the key where it sits.
struct Events<'a> {
	eframe: eframe::EframeWinitApplication<'a>,
	keyboard: hotkeys::Keyboard,
	/// Whether the window was asked to close, by the desktop or the studio's
	/// own title bar, since eframe only logs the error that stops it otherwise.
	closed: Arc<AtomicBool>,
	/// Set once the loop ends, which the window's last save reads.
	exiting: Arc<AtomicBool>,
	/// The show to end on the way out, even while it's still opening.
	started: Arc<Started>,
	runtime: tokio::runtime::Handle,
	/// Whether ending the studio could not save it.
	unsaved: bool,
}

impl winit::application::ApplicationHandler<eframe::UserEvent> for Events<'_> {
	fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: winit::event::StartCause) {
		self.eframe.new_events(event_loop, cause);
	}

	fn resumed(&mut self, event_loop: &ActiveEventLoop) {
		self.eframe.resumed(event_loop);
	}

	fn user_event(&mut self, event_loop: &ActiveEventLoop, event: eframe::UserEvent) {
		self.eframe.user_event(event_loop, event);
	}

	fn window_event(&mut self, event_loop: &ActiveEventLoop, id: winit::window::WindowId, event: WindowEvent) {
		match &event {
			// A synthetic press is a key held as the window gained focus.
			WindowEvent::KeyboardInput {
				event,
				is_synthetic: false,
				..
			} if event.state.is_pressed() => {
				let name = event.key_without_modifiers();
				if !self.keyboard.pressed(event.physical_key, name, event.repeat) {
					return;
				}
			}
			WindowEvent::ModifiersChanged(modifiers) => self.keyboard.modifiers(modifiers.state()),
			WindowEvent::CloseRequested => self.closed.store(true, Ordering::Relaxed),
			_ => {}
		}
		self.eframe.window_event(event_loop, id, event);
	}

	fn device_event(
		&mut self,
		event_loop: &ActiveEventLoop,
		id: winit::event::DeviceId,
		event: winit::event::DeviceEvent,
	) {
		self.eframe.device_event(event_loop, id, event);
	}

	fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
		self.eframe.about_to_wait(event_loop);
	}

	fn suspended(&mut self, event_loop: &ActiveEventLoop) {
		self.eframe.suspended(event_loop);
	}

	fn exiting(&mut self, event_loop: &ActiveEventLoop) {
		// Quitting from the macOS app menu asks no window to close first, and
		// the window's last save flushes the settings only on the way out.
		self.exiting.store(true, Ordering::Relaxed);
		self.eframe.exiting(event_loop);
		// Here rather than once the loop returns: quitting from the macOS app
		// menu or Dock, or logging out, ends the process as this returns.
		// The window went with eframe's exit, and with it its references.
		if let Some(engine) = self.started.take()
			&& let Err(err) = quit(engine, &self.runtime)
		{
			tracing::error!(error = format!("{err:#}"), "cannot save on quit");
			self.unsaved = true;
		}
		show::settle();
	}

	fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
		self.eframe.memory_warning(event_loop);
	}
}

/// The app icon, which the build rasterizes from its SVG, for the systems
/// that take it from the window rather than the desktop entry or bundle.
fn icon() -> egui::IconData {
	let size = env!("ICON_SIZE").parse().expect("the build sets a numeric icon size");
	egui::IconData {
		rgba: include_bytes!(concat!(env!("OUT_DIR"), "/icon.rgba")).to_vec(),
		width: size,
		height: size,
	}
}

/// What a launch opens, and what to open instead if it cannot be: the show
/// at `scenes`, created if it is not there, and the only one; else the
/// newest show in `recent` still there, or the last one saved in `shows`,
/// waiting while another studio has it open, with a new show if it cannot be
/// opened; else a new show.
fn first(scenes: Option<PathBuf>, recent: &recent::Recent, shows: Option<&Path>) -> (Target, Option<Target>) {
	let last = recent
		.last()
		.map(Path::to_path_buf)
		.or_else(|| shows.and_then(show::latest));
	match (scenes, last) {
		(Some(scenes), _) => (Target::Create(scenes), None),
		(None, Some(last)) => (Target::Last(last), Some(Target::New)),
		(None, None) => (Target::New, None),
	}
}

/// Show the window on the show at `scenes`, created if it is not there, or
/// else on the last show opened or a new one, serving `socket` if given,
/// until it is closed, then end the studio.
fn run(
	scenes: Option<PathBuf>,
	opener: show::Opener,
	opened: &mut bool,
	#[cfg(unix)] socket: Option<control::Socket>,
) -> anyhow::Result<()> {
	let started = Arc::<Started>::default();
	let viewport = egui::ViewportBuilder::default()
		.with_title("kixel.live Studio")
		// The Wayland app id and X11 class, which the desktop finds the
		// app's entry and icon by: the entry's file name, without `.desktop`.
		.with_app_id("live.kixel.studio")
		.with_icon(icon())
		.with_inner_size([1440.0, 900.0])
		.with_min_inner_size(ui::MIN_SIZE);
	// The studio's title bar is the window's: the desktop draws no frame, and
	// macOS draws its buttons over the studio's bar.
	let viewport = match cfg!(target_os = "macos") {
		true => viewport
			.with_fullsize_content_view(true)
			.with_titlebar_shown(false)
			.with_title_shown(false),
		false => viewport.with_decorations(false),
	};
	let options = eframe::NativeOptions {
		viewport,
		wgpu_options: opener.gpu.egui(),
		// eframe would otherwise name the settings directory after the app id;
		// keep it beside the browser profile, under the app's name.
		persistence_path: data_dir().map(|dir| dir.join("app.ron")),
		..Default::default()
	};
	let event_loop = EventLoop::<eframe::UserEvent>::with_user_event()
		.build()
		.context("cannot open the window")?;
	let keyboard = hotkeys::Keyboard::default();
	let window_keyboard = keyboard.clone();
	let window_started = started.clone();
	let runtime = opener.runtime.clone();
	let closed = Arc::new(AtomicBool::new(false));
	let window_closed = closed.clone();
	let failed = Arc::new(Mutex::new(None));
	let window_failed = failed.clone();
	let exiting = Arc::new(AtomicBool::new(false));
	let window_exiting = exiting.clone();
	let eframe = eframe::create_native(
		"moq-studio",
		options,
		Box::new(move |cc| {
			let Some(render) = cc.wgpu_render_state.clone() else {
				// The external event loop logs creation errors but never returns them.
				let reason = "Studio could not start the graphics renderer";
				*window_failed.lock().unwrap() = Some(anyhow::anyhow!(reason));
				return Err(reason.into());
			};
			kit::install(&cc.egui_ctx);
			let recent = recent::Recent::load(cc.storage);
			let shows = show::dir();
			let (target, instead) = first(scenes, &recent, shows.as_deref());
			#[cfg(unix)]
			let control = socket.map(|socket| socket.serve(&cc.egui_ctx, &opener.runtime, window_keyboard.clone()));
			let mut window = Window {
				app: App::Moving,
				render,
				opener,
				started: window_started,
				recent,
				shows,
				aired: None,
				keyboard: window_keyboard,
				notice: None,
				failed: window_failed,
				closed: window_closed,
				exiting: window_exiting,
				protected: false,
				#[cfg(unix)]
				control,
			};
			*opened = true;
			window.open(target, instead, None);
			Ok(Box::new(window))
		}),
		&event_loop,
	);
	let mut events = Events {
		eframe,
		keyboard,
		closed: closed.clone(),
		exiting,
		started,
		runtime,
		unsaved: false,
	};
	let result = event_loop.run_app(&mut events);
	if let Some(err) = failed.lock().unwrap().take() {
		return Err(err);
	}
	result.context("the window failed")?;
	anyhow::ensure!(
		closed.load(Ordering::Relaxed),
		"Studio could not display its window. Check your graphics driver and try again."
	);
	anyhow::ensure!(!events.unsaved, "cannot save on quit; the error is logged above");
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The manifest is embedded: Cargo links this test as it does the studio.
	#[cfg(windows)]
	#[test]
	fn the_manifest_is_embedded() {
		use windows_sys::Win32::Globalization::{CP_UTF8, GetACP};
		use windows_sys::Win32::System::LibraryLoader::{FindResourceW, LoadResource, LockResource, SizeofResource};
		use windows_sys::Win32::UI::WindowsAndMessaging::RT_MANIFEST;

		// Over SSH the thread's DPI context can differ without a desktop.
		// Read the settings the linker embedded in the executable itself.
		// SAFETY: a null module selects this executable and 1 is a resource id.
		// LockResource exposes SizeofResource bytes until the executable unloads.
		let bytes = unsafe {
			assert_eq!(GetACP(), CP_UTF8);
			let module = std::ptr::null_mut();
			let resource = FindResourceW(module, std::ptr::without_provenance(1), RT_MANIFEST);
			assert!(!resource.is_null());
			let data = LoadResource(module, resource);
			assert!(!data.is_null());
			let size = SizeofResource(module, resource);
			assert_ne!(size, 0);
			let ptr = LockResource(data);
			assert!(!ptr.is_null());
			std::slice::from_raw_parts(ptr.cast::<u8>(), size as usize)
		};
		let manifest = std::str::from_utf8(bytes).unwrap();
		assert!(manifest.contains(">PerMonitorV2</dpiAwareness>"));
		assert!(manifest.contains(">UTF-8</activeCodePage>"));
		assert!(manifest.contains(">true</longPathAware>"));
	}

	/// The icon is embedded under the id build.rs gives it.
	#[cfg(windows)]
	#[test]
	fn the_icon_is_embedded() {
		use windows_sys::Win32::System::LibraryLoader::FindResourceW;
		use windows_sys::Win32::UI::WindowsAndMessaging::RT_GROUP_ICON;

		// SAFETY: a null module is this executable, and a name below 65536 is
		// an id rather than a pointer.
		let icon = unsafe { FindResourceW(std::ptr::null_mut(), std::ptr::without_provenance(1), RT_GROUP_ICON) };
		assert!(!icon.is_null());
	}

	fn parse(args: &[&str]) -> Config {
		let args: Vec<_> = args.iter().map(std::ffi::OsStr::new).collect();
		Config::parse_from(&args).unwrap()
	}

	/// A launch waits for the last show rather than making another in its
	/// place while a studio still has it open, and makes one if there is none.
	#[test]
	fn a_launch_reopens_the_last_show() {
		let dir = tempfile::tempdir().unwrap();
		let recent = recent::Recent::default();
		let none = first(None, &recent, Some(dir.path()));
		assert!(matches!(none, (Target::New, None)), "{none:?}");
		let last = dir.path().join("My Show.toml");
		std::fs::write(&last, "").unwrap();
		let again = first(None, &recent, Some(dir.path()));
		assert!(
			matches!(&again, (Target::Last(path), Some(Target::New)) if *path == last),
			"{again:?}"
		);
		let named = first(Some("show.toml".into()), &recent, Some(dir.path()));
		assert!(matches!(named, (Target::Create(_), None)), "{named:?}");
	}

	/// A scene file and a relay parse as flags over the show's own settings,
	/// with the relay and its tokens taken out of the client every relay is
	/// dialed with.
	#[test]
	fn parses_a_scene_file_and_a_relay() {
		let config = parse(&[
			"show.toml",
			"--connect",
			"http://localhost:4443",
			"--connect-token",
			"secret",
		]);
		config.check_deprecated().unwrap();
		assert_eq!(config.scenes.as_deref(), Some(std::path::Path::new("show.toml")));
		let flags = config.flags(None).unwrap();
		assert_eq!(flags.broadcast, None, "the show's broadcast name stands");
		assert!(flags.on_demand.is_none(), "the show's on-demand setting stands");
		assert!(flags.guests.room.is_none(), "guests are opt-in");
		assert_eq!(flags.relay.unwrap().port(), Some(4443));
		assert_eq!(flags.tokens.len(), 1);
		let serialized = serde_json::to_value(config.client()).unwrap();
		assert!(serialized.get("url").is_none());
		assert!(serialized.get("tokens").is_none());
	}

	#[test]
	fn on_demand_overrides_the_show_in_both_directions() {
		let dir = tempfile::tempdir().unwrap();
		let scene = dir.path().join("show.toml");
		std::fs::write(stream::path(&scene), "on_demand = true\n").unwrap();
		let config = parse(&["--on-demand", "show.toml"]);
		assert_eq!(config.scenes.as_deref(), Some(Path::new("show.toml")));
		assert_eq!(config.on_demand, Some(true));
		for (args, expected) in [(&[][..], true), (&["--on-demand=false"][..], false)] {
			let config = parse(args);
			let stream = stream::Stream::load(
				&scene,
				config.flags(None).unwrap(),
				config.client(),
				config.quic,
				stream::Credentials::memory(),
			)
			.unwrap();
			assert_eq!(stream.on_demand(), expected);
			assert_eq!(stream.on_demand_layered().overridden, !args.is_empty());
			assert!(stream.saved().on_demand);
		}
	}

	#[test]
	fn failover_token_is_parsed_without_argv() {
		let config = parse(&[
			"--failover",
			"https://backup.example/",
			"--connect-token",
			"primary-fixture",
		]);
		let flags = config.flags(Some("fixture".into())).unwrap();
		assert_eq!(flags.failover_token.unwrap().as_str(), "fixture");
		assert_eq!(flags.tokens.len(), 1, "the explicit primary token remains separate");
		assert_eq!(flags.tokens[0].as_str(), "primary-fixture");
		assert!(Config::parse_from(&[std::ffi::OsStr::new("--failover-token")]).is_err());
	}

	#[test]
	fn guest_flags_fail_before_opening_a_window() {
		let dir = tempfile::tempdir().unwrap();
		let key = dir.path().join("room.jwk");
		for (flag, value) in [
			("--guest-expiry", "59s"),
			("--join-page", "http://example.com/"),
			("--room-key", key.to_str().unwrap()),
			("--room-key", dir.path().to_str().unwrap()),
		] {
			let err = parse(&[flag, value]).check_guests().unwrap_err();
			assert!(err.to_string().contains(flag));
		}
		std::fs::File::create(&key).unwrap();
		parse(&["--room-key", key.to_str().unwrap()]).check_guests().unwrap();
		parse(&["--guest-expiry", "1m", "--join-page", "http://localhost/"])
			.check_guests()
			.unwrap();
	}

	#[test]
	fn help_mentions_ctl_and_recording_defaults() {
		let help = Config::render_help_styled(Config::command(), true, usage_rs::argv::help::Style::PLAIN).unwrap();
		let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
		assert!(help.contains("moq-studio ctl --help"));
		assert!(help.contains("Videos/Movies") && help.contains("Standalone shows"));
		assert!(help.contains(FAILOVER_TOKEN) && !help.contains("--failover-token"));
	}

	/// With no arguments the studio opens the last show, or a new one.
	#[test]
	fn opens_with_no_arguments() {
		let config = parse(&[]);
		assert!(config.scenes.is_none());
	}

	#[test]
	fn a_long_show_error_can_be_copied_and_closed() {
		use egui_kittest::kittest::Queryable;
		let error = format!("cannot open Show.toml: {}invalid canvas", "bad line\n".repeat(100));
		let mut ready = false;
		let mut harness = egui_kittest::Harness::builder().with_size(ui::MIN_SIZE).build_ui(|ui| {
			if !std::mem::replace(&mut ready, true) {
				kit::install(ui.ctx());
				return;
			}
			draw_failure(ui, &error);
		});
		harness.run();
		let close = |output: &egui::FullOutput| {
			output.viewport_output[&egui::ViewportId::ROOT]
				.commands
				.contains(&egui::ViewportCommand::Close)
		};
		assert!(!close(harness.output()));
		harness.get_by_label("Copy error").click();
		harness.step();
		assert!(
			harness
				.output()
				.platform_output
				.commands
				.iter()
				.any(|command| matches!(command, egui::OutputCommand::CopyText(text) if text == &error))
		);
		assert!(!close(harness.output()));
		harness.get_by_label("Quit").click();
		harness.step();
		assert!(close(harness.output()));
	}

	#[test]
	fn startup_alert_is_only_for_an_interactive_gui() {
		let gui = parse(&["show.toml"]);
		assert_eq!(
			startup_dialog_allowed(&gui, false, false),
			cfg!(any(target_os = "macos", windows))
		);
		assert!(!startup_dialog_allowed(&gui, true, false), "the window already opened");
		assert!(
			!startup_dialog_allowed(&gui, false, true),
			"a terminal or redirected log"
		);
		for args in [
			&["--headless"][..],
			&["--control", "studio.sock"],
			&["--headless", "--control=s"],
		] {
			assert!(!startup_dialog_allowed(&parse(args), false, false), "{args:?}");
		}
	}
}
