//! Browser sources: a web page, such as an overlay, alert box, or chat widget,
//! rendered offscreen by CEF (the Chromium Embedded Framework) and drawn by the
//! compositor.
//!
//! Every page runs in one helper process, CEF's browser process, so they
//! share one persistent profile: cookies and logins survive a restart of the
//! source or the studio, and CEF lets only one process hold a profile. Each
//! page still renders in a process of its own, so a page that crashes fails
//! only its own source. A crash of the helper itself fails every page, and the
//! next page to start starts a new helper. The helper is the studio's own
//! executable started again, which calls [`child`] first thing in `main` to
//! become one; CEF's own subprocesses start the same way. The helper paints
//! into a shared GPU texture the studio copies on its device, or into memory
//! the studio uploads when either side cannot share textures or there is no
//! display to paint them through ([`Paint`] says which, and why). Its popups, such as a
//! `<select>`'s list, arrive the same way apart from the page, and the studio
//! draws them over it. A page's sound joins the program bus at the bus's rate,
//! on the timeline its timestamps give.
//!
//! On macOS the helper is still the studio's executable, but only inside its
//! app bundle, which holds CEF's framework and the helper apps CEF's
//! subprocesses run from (the `moq-browser-helper` binary), and a page's
//! shared texture is an IOSurface sent ahead of its message as a Mach port. On
//! Windows it is a handle the studio duplicates out of the helper, and pages
//! render in Chromium's sandbox through CEF's bootstrap executable and DLL.
//!
//! Linux, macOS, and Windows only, and only with the `cef` feature: elsewhere
//! a browser source reports that it is unsupported.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
mod layers;
#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
mod outbox;
#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
mod pixels;
#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
mod protocol;
#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
mod run;
#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
mod sound;

#[cfg(all(any(target_os = "linux", target_os = "macos", windows), feature = "cef"))]
mod host;
#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
mod import;
#[cfg(all(feature = "cef", windows))]
mod job;
#[cfg(all(feature = "cef", target_os = "macos"))]
mod mach;
#[cfg(all(feature = "cef", windows))]
mod pipe;
#[cfg(all(target_os = "linux", feature = "cef"))]
mod sandbox;
#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos")))]
mod socket;

#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) use {protocol::Open, run::run, sound::Sound};

/// The longest side of a page, in pixels: room for a 4K canvas.
pub(crate) const MAX_SIDE: u32 = 4096;

pub(crate) const NO_BROWSER: &str = "This installation cannot render web pages.";

/// Why this build cannot render web pages, if it cannot.
pub const MISSING: Option<&str> = match cfg!(not(any(target_os = "linux", target_os = "macos", windows))) {
	true => Some("web pages run on Linux, macOS, and Windows only"),
	false => match cfg!(feature = "cef") {
		true => None,
		false => Some(NO_BROWSER),
	},
};

/// A page the size of `canvas`, scaled down evenly so neither
/// side passes the longest a page renders, as a 5K canvas's would.
pub fn page_size(canvas: crate::Canvas) -> (u32, u32) {
	let scale = (MAX_SIDE as f32 / canvas.width.max(canvas.height).max(1) as f32).min(1.0);
	let side = |side: u32| ((side as f32 * scale).round() as u32).clamp(1, MAX_SIDE);
	(side(canvas.width), side(canvas.height))
}

/// The argument that starts the studio's executable as a helper.
#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
const ARG: &str = "--moq-browser-helper";

/// Become a browser source's helper, or one of CEF's subprocesses, if this
/// process was started as one; `None` for any other process.
///
/// A binary that offers browser sources calls this before anything else in
/// `main`, and exits with the code it returns.
pub fn child() -> Option<ExitCode> {
	#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "cef"))]
	{
		if std::env::args_os().nth(1).is_some_and(|arg| arg == ARG) {
			return Some(ExitCode::from(host::run(std::ptr::null_mut()) as u8));
		}
		if std::env::args_os().any(|arg| arg.as_encoded_bytes().starts_with(b"--type=")) {
			return Some(ExitCode::from(
				host::subprocess(std::ptr::null_mut()).clamp(0, 255) as u8
			));
		}
	}
	None
}

/// Run CEF from its Windows bootstrap executable.
///
/// # Safety
/// `sandbox` must be the pointer passed by CEF to `RunWinMain`.
#[cfg(all(windows, feature = "cef"))]
pub unsafe fn bootstrap(sandbox: *mut std::ffi::c_void) -> i32 {
	if std::env::args_os().skip(1).eq([ARG]) {
		host::run(sandbox.cast())
	} else if std::env::args_os().any(|arg| arg.as_encoded_bytes().starts_with(b"--type=")) {
		host::subprocess(sandbox.cast())
	} else {
		eprintln!("expected the studio's browser helper or a Chromium subprocess");
		1
	}
}

/// What browser sources need from the studio: the executable that becomes
/// their helper, the profile they share, and the device their pictures are
/// copied to. Clones share one helper.
#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
#[derive(Clone)]
pub struct Helper {
	program: PathBuf,
	profile: PathBuf,
	device: wgpu::Device,
	queue: wgpu::Queue,
	/// Where pages paint.
	raster: protocol::Raster,
	/// Why a page that paints into memory does.
	fallback: Arc<str>,
	running: Arc<Mutex<Running>>,
	/// Where every helper sends its pages' IOSurfaces, on the GPU path.
	#[cfg(target_os = "macos")]
	surfaces: Option<Arc<mach::Receiver>>,
}

#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
#[derive(Default)]
struct Running {
	instance: Option<Arc<run::Instance>>,
	closed: bool,
}

#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
impl Running {
	// Keep the lock until the profile is free for the next helper.
	fn stop(&mut self) {
		if let Some(instance) = self.instance.take() {
			instance.stop();
		}
	}
}

#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
impl Helper {
	/// Start the helper from `program`, which calls [`child`] first thing in
	/// `main`, usually the running executable, keep every page's cookies and
	/// storage in the directory `profile`, created if missing, and copy their
	/// pictures to `device`, opened from `adapter`.
	///
	/// The profile holds the user's logins: keep it with their other state,
	/// not beside a scene file meant to be shared. One studio at a time may
	/// use it; a second's pages fail saying so.
	pub fn new(
		program: impl Into<PathBuf>,
		profile: impl Into<PathBuf>,
		adapter: &wgpu::Adapter,
		device: &wgpu::Device,
		queue: &wgpu::Queue,
	) -> Self {
		#[cfg(any(target_os = "linux", windows))]
		let gpu = gpu(adapter, device);
		#[cfg(target_os = "macos")]
		let (gpu, surfaces) = match gpu(adapter) {
			Ok((raster, receiver)) => (Ok(raster), Some(Arc::new(receiver))),
			Err(why) => (Err(why), None),
		};
		let (raster, fallback) = match gpu {
			Ok(raster) => (raster, "its GPU process cannot share textures".into()),
			Err(why) => (protocol::Raster::Cpu, why.into()),
		};
		let program = program.into();
		#[cfg(windows)]
		let program = program.with_file_name("moq_browser_helper.exe");
		Self {
			program,
			profile: profile.into(),
			device: device.clone(),
			queue: queue.clone(),
			raster,
			fallback,
			running: Default::default(),
			#[cfg(target_os = "macos")]
			surfaces,
		}
	}

	/// Take what a page last copied or cut, once, for the desktop's
	/// clipboard, which CEF reaches itself on macOS, Windows, and through an X
	/// display.
	pub fn copied(&self) -> Option<String> {
		let running = self.running.lock().unwrap();
		running.instance.as_ref()?.copied()
	}

	/// Whether a page's Copy and Cut come back through [`Helper::copied`],
	/// rather than reaching the desktop's clipboard through CEF itself.
	pub fn relays_copies(&self) -> bool {
		!self.raster.native_copy()
	}

	/// Stop the helper, failing every page, and wait for it to exit. Allow
	/// three seconds to save the profile before forcing it to quit. The next
	/// page starts a new helper unless [`close`](Self::close) was called.
	pub fn stop(&self) {
		self.running.lock().unwrap().stop();
	}

	/// Stop the helper as in [`stop`](Self::stop) and permanently prevent
	/// new pages from starting a helper through this or any of its clones.
	pub fn close(&self) {
		let mut running = self.running.lock().unwrap();
		running.closed = true;
		running.stop();
	}
}

/// A placeholder for builds without browser sources. Pages fail with [`MISSING`].
#[cfg(not(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows))))]
#[derive(Clone)]
pub struct Helper {}

#[cfg(not(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows))))]
impl Helper {
	pub fn new(
		_program: impl Into<PathBuf>,
		_profile: impl Into<PathBuf>,
		_adapter: &wgpu::Adapter,
		_device: &wgpu::Device,
		_queue: &wgpu::Queue,
	) -> Self {
		Self {}
	}

	pub fn copied(&self) -> Option<String> {
		None
	}

	pub fn relays_copies(&self) -> bool {
		false
	}

	pub fn stop(&self) {}

	pub fn close(&self) {}
}

/// The GPU path pages paint on, decided once from what the studio's device
/// and session offer, or why they cannot take it.
#[cfg(all(feature = "cef", target_os = "linux"))]
fn gpu(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Result<protocol::Raster, String> {
	use protocol::{Display, Raster};

	let info = adapter.get_info();
	// A software device holds a shared texture in memory anyway, so there the
	// page paints in software too.
	if info.device_type == wgpu::DeviceType::Cpu {
		return Err(format!("the studio's GPU, {}, renders in software", info.name));
	}
	if !device
		.features()
		.contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF)
	{
		return Err(format!(
			"the studio's GPU, {}, cannot import shared textures",
			info.name
		));
	}
	let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
	// Chromium waits in `initialize` until the Wayland display advertises an
	// output, forever on a session with no monitor, so such a display is
	// passed over for X11 or the CPU path.
	let wayland = set("WAYLAND_DISPLAY").then(wayland_output);
	let display = if let Some(Ok(())) = wayland {
		Display::Wayland
	} else if set("DISPLAY") {
		x11_gpu(&info)?;
		Display::X11
	} else if let Some(Err(why)) = wayland {
		return Err(why);
	} else {
		// CEF's GPU process cannot allocate shared textures without one.
		return Err("there is no display to paint through".into());
	};
	// A machine with two GPUs would otherwise paint on whichever CEF picks,
	// and the studio cannot import from another GPU.
	let render_node = (!info.device_pci_bus_id.is_empty())
		.then(|| std::fs::canonicalize(format!("/dev/dri/by-path/pci-{}-render", info.device_pci_bus_id)).ok())
		.flatten()
		.and_then(|node| node.into_os_string().into_string().ok());
	Ok(Raster::Gpu { render_node, display })
}

/// The GPU path pages paint on, decided once from the studio's device, or why
/// they cannot take it.
#[cfg(all(feature = "cef", windows))]
fn gpu(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Result<protocol::Raster, String> {
	let info = adapter.get_info();
	if info.device_type == wgpu::DeviceType::Cpu {
		return Err(format!("the studio's GPU, {}, renders in software", info.name));
	}
	// SAFETY: the device outlives the guard, which only reads its ID.
	let luid = unsafe {
		device
			.as_hal::<wgpu::hal::api::Dx12>()
			.map(|device| device.raw_device().GetAdapterLuid())
	};
	let luid = luid.ok_or_else(|| {
		format!(
			"the studio's GPU, {}, draws with {}, not Direct3D 12, so it cannot import shared textures",
			info.name, info.backend
		)
	})?;
	Ok(protocol::Raster::Gpu {
		adapter: (luid.HighPart, luid.LowPart),
	})
}

/// The GPU path pages paint on, and the service their surfaces arrive at,
/// decided once from the studio's device, or why they cannot take it.
#[cfg(all(feature = "cef", target_os = "macos"))]
fn gpu(adapter: &wgpu::Adapter) -> Result<(protocol::Raster, mach::Receiver), String> {
	let info = adapter.get_info();
	if info.device_type == wgpu::DeviceType::Cpu {
		return Err(format!("the studio's GPU, {}, renders in software", info.name));
	}
	// An IOSurface becomes a texture only through Metal.
	if info.backend != wgpu::Backend::Metal {
		return Err(format!(
			"the studio's GPU, {}, draws with {}, not Metal, so it cannot import shared textures",
			info.name, info.backend
		));
	}
	let receiver = mach::Receiver::new()?;
	let raster = protocol::Raster::Gpu {
		service: receiver.name().to_string(),
	};
	Ok((raster, receiver))
}

/// Check that the Wayland display in `$WAYLAND_DISPLAY` advertises an output,
/// which Chromium's Wayland platform waits for before CEF's `initialize`
/// returns.
#[cfg(all(feature = "cef", target_os = "linux"))]
fn wayland_output() -> Result<(), String> {
	use wayland_client::protocol::wl_registry;
	use wayland_client::{Connection, Dispatch, QueueHandle};

	struct Globals {
		output: bool,
	}

	impl Dispatch<wl_registry::WlRegistry, ()> for Globals {
		fn event(
			state: &mut Self,
			_: &wl_registry::WlRegistry,
			event: wl_registry::Event,
			_: &(),
			_: &Connection,
			_: &QueueHandle<Self>,
		) {
			if let wl_registry::Event::Global { interface, .. } = event {
				state.output |= interface == "wl_output";
			}
		}
	}

	let connection =
		Connection::connect_to_env().map_err(|err| format!("cannot connect to the Wayland display: {err}"))?;
	let mut queue = connection.new_event_queue();
	let _registry = connection.display().get_registry(&queue.handle(), ());
	let mut globals = Globals { output: false };
	queue
		.roundtrip(&mut globals)
		.map_err(|err| format!("the Wayland display: {err}"))?;
	if !globals.output {
		return Err("the Wayland display has no output, such as a monitor, to paint through".into());
	}
	Ok(())
}

/// Check that the X server in `$DISPLAY` runs on the studio's GPU, `info`.
/// On X11, CEF allocates shared textures on the device the X server hands out
/// over DRI3, whatever `--render-node-override` says, and another GPU's
/// tiling comes out scrambled on the studio's.
#[cfg(all(feature = "cef", target_os = "linux"))]
fn x11_gpu(info: &wgpu::AdapterInfo) -> Result<(), String> {
	use std::os::unix::fs::MetadataExt;

	use x11rb::connection::{Connection, RequestConnection};
	use x11rb::protocol::dri3::{self, ConnectionExt};

	let (connection, screen) = x11rb::connect(None).map_err(|err| format!("cannot connect to the X display: {err}"))?;
	let extension = connection
		.extension_information(dri3::X11_EXTENSION_NAME)
		.map_err(|err| format!("the X display: {err}"))?;
	if extension.is_none() {
		return Err("the X server offers no DRI3 device to share textures on".into());
	}
	let root = connection.setup().roots[screen].root;
	let device = connection
		.dri3_open(root, x11rb::NONE)
		.map_err(|err| format!("the X display: {err}"))?
		.reply()
		.map_err(|err| format!("the X server's DRI3 device: {err}"))?
		.device_fd;
	let rdev = std::fs::File::from(device)
		.metadata()
		.map_err(|err| format!("the X server's DRI3 device: {err}"))?
		.rdev();
	let sys = format!(
		"/sys/dev/char/{}:{}/device",
		rustix::fs::major(rdev),
		rustix::fs::minor(rdev)
	);
	let bus = std::fs::canonicalize(&sys)
		.ok()
		.and_then(|path| Some(path.file_name()?.to_str()?.to_owned()))
		.ok_or_else(|| format!("cannot tell which GPU the X server runs on from {sys}"))?;
	if info.device_pci_bus_id.is_empty() {
		return Err(format!(
			"cannot tell whether the studio's GPU, {}, is the one the X server runs on ({bus})",
			info.name
		));
	}
	if bus != info.device_pci_bus_id {
		return Err(format!(
			"the X server runs on another GPU ({bus}) than the studio's, {} ({}), and under X11 pages paint only on the X server's",
			info.name, info.device_pci_bus_id
		));
	}
	Ok(())
}

/// How a page's pictures reach the compositor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Paint {
	/// A shared texture, copied on the GPU.
	Gpu,
	/// Pixels in shared memory, and why the page uses this fallback. The
	/// studio uploads the whole first paint and then the changed rectangles.
	Cpu(Arc<str>),
}

/// A running browser source: how it paints, and the way to interact with it.
#[derive(Clone, Default)]
pub struct Page {
	state: Arc<Mutex<PageState>>,
}

#[derive(Default)]
struct PageState {
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	visibility: Visibility,
	/// The queue to the helper's channel, while the page is open.
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	commands: Option<outbox::Commands>,
	/// The page's number in the helper.
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	id: protocol::Id,
	/// Whether input is being dropped because the backlog is full.
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	backlogged: bool,
	/// The canvas's frame rate, which the page paints at.
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	framerate: u32,
	/// Whether the helper has yet to hear `framerate`.
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	retime: bool,
	paint: Option<Paint>,
}

#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
#[derive(Default)]
struct Visibility {
	/// Open starts sequence zero with a baseline due, even off air.
	sequence: protocol::Sequence,
	/// A short thumbnail request can end before the helper even sees it.
	wanted: bool,
	/// The mailbox has received a full picture since the last show.
	ready: bool,
}

#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
impl Visibility {
	fn accepts(&self, sequence: protocol::Sequence) -> bool {
		self.sequence == sequence && (self.wanted || !self.ready)
	}
}

#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
impl PageState {
	/// While awaiting a baseline only update demand. Even if the helper is
	/// slower than the thumbnails, repeated requests let this one finish.
	fn set_visible(&mut self, wanted: bool) {
		if self.visibility.wanted != wanted {
			self.visibility.wanted = wanted;
			if self.visibility.ready {
				self.change_visibility();
			}
		}
	}

	fn presented(&mut self) {
		if !self.visibility.ready {
			self.visibility.ready = true;
			if !self.visibility.wanted {
				self.change_visibility();
			}
		}
	}

	fn change_visibility(&mut self) {
		let visibility = &mut self.visibility;
		visibility.sequence = visibility.sequence.wrapping_add(1);
		visibility.ready = !visibility.wanted;
		if let Some(commands) = &self.commands {
			commands.visible(self.id, visibility.sequence, visibility.wanted);
		}
	}

	/// Queue `input`, which past the backlog drops, a release aside.
	fn send(&mut self, input: Input) {
		self.flush();
		let Some(commands) = &self.commands else { return };
		match commands.input(self.id, input) {
			Ok(()) => self.backlogged = false,
			Err(outbox::Refused::Full) => {
				if !std::mem::replace(&mut self.backlogged, true) {
					tracing::warn!("a browser source's helper is not reading input; dropping it");
				}
			}
			Err(outbox::Refused::Gone) => self.disconnect(),
		}
	}

	/// Queue a new frame rate.
	fn flush(&mut self) {
		let Some(commands) = &self.commands else { return };
		if self.retime {
			if !commands.rate(self.id, self.framerate) {
				return self.disconnect();
			}
			self.retime = false;
		}
	}

	/// The page closed, or the helper is gone, which its source reports.
	fn disconnect(&mut self) {
		self.commands = None;
	}
}

impl Page {
	/// Whether `other` is this page, rather than one restarted under the same
	/// name.
	pub fn same(&self, other: &Page) -> bool {
		Arc::ptr_eq(&self.state, &other.state)
	}

	/// How the newest picture arrived, while the page shows one.
	pub fn paint(&self) -> Option<Paint> {
		self.state.lock().unwrap().paint.clone()
	}

	/// Request paints while sampled. Return whether the requested baseline
	/// has already reached the mailbox, under the same lock as publication.
	pub(crate) fn set_visible(&self, visible: bool) -> bool {
		#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
		{
			let mut state = self.state.lock().unwrap();
			state.set_visible(visible);
			state.visibility.ready
		}
		#[cfg(not(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows))))]
		{
			let _ = visible;
			true
		}
	}

	/// Paint at `rate`, the canvas's frame rate, from now on, without waiting on
	/// the helper. One that is behind hears it once it catches up.
	pub(crate) fn set_framerate(&self, rate: u32) {
		#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
		{
			let mut state = self.state.lock().unwrap();
			if state.framerate != rate {
				state.framerate = rate;
				state.retime = true;
				state.flush();
			}
		}
		#[cfg(not(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows))))]
		let _ = rate;
	}

	/// Interact with the page, without waiting on its helper. Dropped while
	/// the page is starting or after it stopped, as a click on a window that is
	/// not there yet would be, and while the helper is too far behind to take
	/// more, as a hung window's would be, except that a release is delivered
	/// once the helper catches up.
	pub fn send(&self, input: Input) {
		#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
		self.state.lock().unwrap().send(input);
		#[cfg(not(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows))))]
		let _ = input;
	}
}

/// Interaction with a page. Positions are in page pixels from its top-left
/// corner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Input {
	/// The pointer moved over the page.
	Move { x: i32, y: i32, modifiers: Modifiers },
	/// The pointer left the page.
	Leave { modifiers: Modifiers },
	/// A mouse button went down or up; `clicks` counts a double or triple
	/// click.
	Button {
		x: i32,
		y: i32,
		button: Button,
		down: bool,
		clicks: u32,
		modifiers: Modifiers,
	},
	/// A scroll, in pixels.
	Wheel {
		x: i32,
		y: i32,
		dx: i32,
		dy: i32,
		modifiers: Modifiers,
	},
	/// A key went down or up. `code` is the Windows virtual-key code, which is
	/// what CEF takes on every platform.
	Key {
		code: i32,
		down: bool,
		modifiers: Modifiers,
	},
	/// Text typed, after the keyboard layout and any input method.
	Text(String),
	/// Copy the page's selection to the clipboard, through
	/// [`Helper::copied`] where [`Helper::relays_copies`].
	Copy,
	/// Cut the page's selection to the clipboard, through
	/// [`Helper::copied`] where [`Helper::relays_copies`].
	Cut,
	/// The page gained or lost keyboard focus.
	Focus(bool),
}

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Button {
	Left,
	Middle,
	Right,
}

/// The keys and buttons held during an [`Input`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
	pub shift: bool,
	pub ctrl: bool,
	pub alt: bool,
	/// Command on macOS, the Windows key elsewhere.
	pub meta: bool,
	pub left: bool,
	pub middle: bool,
	pub right: bool,
}

#[cfg(all(test, feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
mod tests {
	use super::*;

	/// A new canvas frame rate reaches the page once, the newest of those
	/// waiting, even past the backlog.
	#[test]
	fn a_new_frame_rate_reaches_the_page() {
		let commands = outbox::Commands::default();
		let page = Page::default();
		page.state.lock().unwrap().commands = Some(commands.clone());
		page.set_framerate(30);
		page.set_framerate(30);
		assert!(matches!(commands.take()[..], [protocol::Command::FrameRate(_, 30)]));
		assert!(commands.take().is_empty(), "an unchanged rate is not sent again");

		while !page.state.lock().unwrap().backlogged {
			page.send(Input::Text("x".into()));
		}
		page.set_framerate(60);
		page.set_framerate(90);
		let rates: Vec<_> = commands
			.take()
			.into_iter()
			.filter_map(|command| match command {
				protocol::Command::FrameRate(_, rate) => Some(rate),
				_ => None,
			})
			.collect();
		assert_eq!(rates, [90]);
	}
}
