//! The helper process: CEF's browser process, rendering every page offscreen
//! in one profile and handing each picture and sound to the studio over the
//! channel it was started with.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
#[cfg(unix)]
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use cef::*;
#[cfg(unix)]
use rustix::process::{Resource, Rlimit, Signal, getpid, getrlimit, kill_process_group, setrlimit};

use super::outbox::Commands;
#[cfg(windows)]
use super::pipe::BorrowedFd;
use super::pixels::Writer;
use super::protocol::{Area, Channel, Command, Event, Format, Id, Layer, Open, Raster, Sequence, Start, Texture};
#[cfg(target_os = "linux")]
use super::protocol::{Display, Plane};
use super::{Button, Input, Modifiers};

/// What the helper asks of a page's focused frame: its selection, and whether
/// to cut it.
const COPY: &str = "moq-studio-copy";
/// What the frame's renderer answers: the text it copied.
const COPIED: &str = "moq-studio-copied";

/// Run one of CEF's subprocesses (renderer, GPU, utility, zygote).
pub(super) fn subprocess(sandbox: *mut u8) -> i32 {
	#[cfg(windows)]
	if sandbox.is_null() {
		eprintln!("browser source subprocess: CEF's Windows sandbox bootstrap did not provide sandbox information");
		return 1;
	}
	let args = args::Args::new();
	// On macOS each subprocess enters Chromium's sandbox for its kind itself,
	// before CEF's framework loads, as CEF's own helpers do, and leaves it
	// only as it exits. Every bundle holds the sandbox's library, so a helper
	// that cannot load it panics. On Linux the zygote CEF starts does this.
	#[cfg(target_os = "macos")]
	let _sandbox = {
		let mut sandbox = cef::sandbox::Sandbox::new();
		sandbox.initialize(args.as_main_args());
		sandbox
	};
	#[cfg(target_os = "macos")]
	let _framework = match mac::framework(true) {
		Ok(framework) => framework,
		Err(err) => {
			eprintln!("browser source helper: {err}");
			return 1;
		}
	};
	let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
	let mut app = RendererApp::new(RendererCopy::new());
	execute_process(Some(args.as_main_args()), Some(&mut app), sandbox)
}

/// Run the helper until the studio stops it or the page fails.
pub(super) fn run(sandbox: *mut u8) -> i32 {
	match serve(sandbox) {
		Ok(()) => 0,
		Err(err) => {
			eprintln!("browser source helper: {err}");
			1
		}
	}
}

/// What every page's handlers share.
struct Shared {
	/// Sends from the UI thread (pictures) and CEF's audio thread (sound).
	writer: Mutex<Channel>,
	/// Each [`Command::Painted`], which lets a painted picture go back to CEF.
	/// The command thread sends them for as long as the process lives.
	/// Pictures are painted on the UI thread, one at a time, so one answer is
	/// never another page's.
	painted: Mutex<Painted>,
	accelerated: bool,
	/// Whether CEF's own copy reaches the desktop's clipboard.
	native_copy: bool,
	/// The studio's service, which takes each shared texture's IOSurface, on
	/// the GPU path.
	#[cfg(target_os = "macos")]
	surfaces: Option<super::mach::Sender>,
}

struct Painted {
	answers: mpsc::Receiver<()>,
	/// At most the last software paint can still be in flight.
	pending: bool,
}

impl Painted {
	/// The answer to a preceding software paint never releases a GPU loan.
	fn wait(&mut self, software: bool) -> Result<(), mpsc::RecvError> {
		if self.pending {
			self.answers.recv()?;
		}
		self.pending = software;
		if !software {
			self.answers.recv()?;
		}
		Ok(())
	}
}

impl Shared {
	fn send(&self, event: &Event, fds: &[BorrowedFd<'_>]) -> bool {
		self.writer.lock().unwrap().send(event, fds).is_ok()
	}

	/// The UI thread sends all paints in order. A software paint can
	/// occupy the other slot while the studio stages the preceding one.
	/// An accelerated paint must wait for its own GPU completion as well.
	fn paint(&self, event: &Event, fds: &[BorrowedFd<'_>]) {
		if !self.send(event, fds) {
			exit_now();
		}
		if self
			.painted
			.lock()
			.unwrap()
			.wait(matches!(event, Event::Pixels(_, _, _, pixels) if pixels.can_defer()))
			.is_err()
		{
			exit_now();
		}
	}
}

/// One page's handlers' view of it.
struct Paged {
	shared: Arc<Shared>,
	id: Id,
	open: Open,
	paints: Mutex<Paints>,
	audio: AudioStream,
}

/// Visibility and CEF paint callbacks run on the UI thread. Reset both
/// writers even if a hide coalesced away. Keep the popup bounds because
/// CEF need not resend them.
#[derive(Default)]
struct Paints {
	sequence: Sequence,
	hidden: bool,
	view: Writer,
	popup: Writer,
	area: Option<Area>,
}

impl Paints {
	fn writer(&mut self, layer: Layer) -> &mut Writer {
		match layer {
			Layer::View => &mut self.view,
			Layer::Popup => &mut self.popup,
		}
	}

	fn visibility(&mut self, sequence: Sequence, visible: bool) {
		*self = Self {
			sequence,
			hidden: !visible,
			area: self.area,
			..Default::default()
		};
	}
}

impl Paged {
	fn place(&self, area: Option<Area>) {
		let mut paints = self.paints.lock().unwrap();
		paints.area = area;
		if area.is_none() {
			paints.popup = Writer::default();
		}
		if !paints.hidden {
			self.shared.send(&Event::Popup(self.id, paints.sequence, area), &[]);
		}
	}

	fn fail(&self, reason: String) {
		self.shared.send(&Event::Failed(self.id, reason), &[]);
	}
}

thread_local! {
	/// The open pages, on CEF's UI thread, where input is delivered.
	static PAGES: RefCell<HashMap<Id, (Browser, Arc<Paged>)>> = RefCell::new(HashMap::new());
	/// Whether the studio stopped the helper, so it quits once its last page
	/// closes.
	static QUITTING: Cell<bool> = const { Cell::new(false) };
	/// The number of the last copy asked of a renderer.
	static COPIES: Cell<i32> = const { Cell::new(0) };
	/// The copy whose answer the studio still wants. Only the newest is, so
	/// a slow renderer never overwrites a newer copy, nor answers unasked.
	static COPYING: Cell<Option<i32>> = const { Cell::new(None) };
}

fn serve(sandbox: *mut u8) -> Result<(), String> {
	let reader = Channel::inherited().map_err(|err| format!("the studio's channel: {err}"))?;
	let writer = reader
		.try_clone()
		.map_err(|err| format!("the studio's channel: {err}"))?;

	let start = match reader.recv::<Command>() {
		Ok(Some((Command::Start(start), _))) => start,
		Ok(Some((command, _))) => return Err(format!("expected Start, got {command:?}")),
		Ok(None) => return Ok(()),
		Err(err) => return Err(format!("the studio's channel: {err}")),
	};

	#[cfg(target_os = "macos")]
	let surfaces = match &start.raster {
		Raster::Gpu { service } => match super::mach::Sender::look_up(service) {
			Ok(sender) => Some(sender),
			Err(reason) => {
				_ = writer.send(&Event::Fatal(reason.clone()), &[]);
				return Err(reason);
			}
		},
		Raster::Cpu => None,
	};
	let (painted_tx, painted) = mpsc::channel();
	let shared = Arc::new(Shared {
		writer: Mutex::new(writer),
		painted: Mutex::new(Painted {
			answers: painted,
			pending: false,
		}),
		accelerated: matches!(start.raster, Raster::Gpu { .. }),
		native_copy: start.raster.native_copy(),
		#[cfg(target_os = "macos")]
		surfaces,
	});
	// The studio shows why, rather than only that the helper exited.
	browse(&shared, start, reader, painted_tx, sandbox)
		.inspect_err(|reason| _ = shared.send(&Event::Fatal(reason.clone()), &[]))
}

/// Run CEF on the profile `start` names, opening and closing pages as the
/// studio asks, until it stops the helper and the last page closes.
fn browse(
	shared: &Arc<Shared>,
	start: Start,
	reader: Channel,
	painted_tx: mpsc::Sender<()>,
	sandbox: *mut u8,
) -> Result<(), String> {
	// A crashed process is reported only once it is gone, and one dumping
	// core is not gone yet: systemd-coredump took 20 to 70 seconds over a
	// renderer, which left its page Starting meanwhile. CEF's subprocesses
	// inherit the limit. 1, not 0: the kernel ignores the limit for a pipe
	// core_pattern (systemd-coredump, Apport) except at 1, where it skips the
	// handler, and a core file needs a page. A socket core_pattern (`@`), or
	// a pipe under a hard limit of 0, which forbids 1, relies instead on the
	// handler honouring the limit, as systemd-coredump does.
	#[cfg(unix)]
	{
		let core = getrlimit(Resource::Core);
		setrlimit(
			Resource::Core,
			Rlimit {
				current: Some(core.maximum.map_or(1, |maximum| maximum.min(1))),
				maximum: core.maximum,
			},
		)
		.map_err(|err| format!("cannot turn off core dumps: {err}"))?;
	}

	// Chromium sandboxes every page's renderer on Linux, and would abort, not
	// run it unsandboxed, where it cannot.
	#[cfg(target_os = "linux")]
	super::sandbox::check()?;
	#[cfg(windows)]
	if sandbox.is_null() {
		return Err("CEF cannot start Chromium's Windows sandbox without bootstrap information".into());
	}

	// Read before CEF starts, which can block for good, as on a display that
	// never answers, so the studio's end is heard even then.
	let inbox = Arc::new(Inbox {
		pending: Commands::default(),
		posted: AtomicBool::new(true),
		up: AtomicBool::new(false),
	});
	{
		let (shared, inbox) = (shared.clone(), inbox.clone());
		std::thread::Builder::new()
			.name("browser-commands".into())
			.spawn(move || commands(shared, reader, painted_tx, inbox))
			.map_err(|err| format!("cannot start the helper's command thread: {err}"))?;
	}

	// CEF's framework first: the application CEF requires conforms to the
	// protocols it defines.
	#[cfg(target_os = "macos")]
	let _framework = mac::framework(false)?;
	#[cfg(target_os = "macos")]
	let _awake = mac::application()?;

	let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
	let args = args::Args::new();
	let mut app = HelperApp::new(HelperProcess::new(), start.raster);
	let profile = CefString::from(start.profile.as_str());
	let settings = Settings {
		#[cfg(target_os = "macos")]
		browser_subprocess_path: CefString::from(mac::subprocess_path()?.as_str()),
		windowless_rendering_enabled: 1,
		// The global profile, kept on disk: without a cache path CEF keeps
		// everything in memory.
		root_cache_path: profile.clone(),
		cache_path: profile,
		// A login that sets a cookie without an expiry survives a restart, as
		// it would in a browser left open.
		persist_session_cookies: 1,
		log_severity: LogSeverity::WARNING,
		// Transparent, so an overlay shows what is under it.
		background_color: 0,
		..Default::default()
	};
	if initialize(Some(args.as_main_args()), Some(&settings), Some(&mut app), sandbox) != 1 {
		let notified = sys::cef_resultcode_t::CEF_RESULT_CODE_NORMAL_EXIT_PROCESS_NOTIFIED as i32;
		return Err(match get_exit_code() == notified {
			true => format!(
				"another studio is using the browser profile {}; quit it, then reload the source",
				start.profile
			),
			false => "CEF failed to initialize".into(),
		});
	}

	if let Err(err) = no_spellcheck() {
		shutdown();
		return Err(err);
	}

	// Pages asked for meanwhile open now.
	inbox.up.store(true, Ordering::Release);
	inbox.post(shared);
	run_message_loop();
	PAGES.with_borrow_mut(HashMap::clear);
	// Saves the profile, such as cookies not yet written.
	shutdown();
	Ok(())
}

/// Spellcheck in no language. Chromium otherwise fetches the dictionary for
/// the profile's language from Google, which no switch stops.
fn no_spellcheck() -> Result<(), String> {
	let context = request_context_get_global_context().ok_or("CEF has no profile")?;
	let mut none = value_create().ok_or("CEF cannot create a value")?;
	none.set_list(list_value_create().as_mut());
	// CEF refuses to set anything without somewhere to say why it failed.
	let mut error = CefString::from("unknown");
	let name = CefString::from("spellcheck.dictionaries");
	match context.set_preference(Some(&name), Some(&mut none), Some(&mut error)) {
		1 => Ok(()),
		_ => Err(format!("cannot turn off spellcheck: {error}")),
	}
}

/// The studio's commands the UI thread has yet to apply.
///
/// They wait coalesced, as in the studio, with one task at a time posted to
/// apply them, so a stalled UI thread holds what the pages open need rather
/// than a task per command. Input past the backlog drops, as for a hung page.
struct Inbox {
	pending: Commands,
	/// Whether a task applying `pending` is posted, or CEF is not up to run
	/// one.
	posted: AtomicBool,
	/// Whether CEF is up.
	up: AtomicBool,
}

impl Inbox {
	/// Have the UI thread apply what is pending, unless a task already will.
	fn schedule(self: &Arc<Self>, shared: &Arc<Shared>) {
		if !self.posted.swap(true, Ordering::AcqRel) {
			self.post(shared);
		}
	}

	/// Post a task applying what is pending.
	fn post(self: &Arc<Self>, shared: &Arc<Shared>) {
		let (inbox, shared) = (self.clone(), shared.clone());
		post(move || {
			// Cleared first, so anything queued from here on posts again.
			inbox.posted.store(false, Ordering::Release);
			apply(&shared, inbox.pending.take());
		});
	}
}

/// Read the studio's commands until it stops the helper, then close every
/// page, which ends the message loop.
///
/// The studio holds its end of the channel until the helper has exited, so
/// the channel ends early only once the studio is gone, crashed or killed.
/// Nobody is left then to show a page to or to wait for the profile, so the
/// helper exits at once with every process CEF started, wherever CEF is.
fn commands(shared: Arc<Shared>, reader: Channel, painted: mpsc::Sender<()>, inbox: Arc<Inbox>) {
	loop {
		match recv(&reader) {
			Command::Painted => {
				let _ = painted.send(());
				continue;
			}
			Command::Open(id, open) => inbox.pending.open(id, open),
			Command::Close(id) => inbox.pending.close(id),
			Command::Input(id, input) => _ = inbox.pending.input(id, input),
			Command::FrameRate(id, rate) => _ = inbox.pending.rate(id, rate),
			Command::Visible(id, seq, visible) => _ = inbox.pending.visible(id, seq, visible),
			Command::Stop => break,
			Command::Start(_) => {
				eprintln!("browser source helper: a second Start");
				exit_now();
			}
		}
		inbox.schedule(&shared);
	}
	// No page opens before CEF is up, so nothing waits to be saved.
	if !inbox.up.load(Ordering::Acquire) {
		exit_now();
	}
	// The UI thread may be lending a surface to the GPU. Stop is not
	// permission to return it. Keep delivering answers until CEF exits.
	post(move || {
		apply(&shared, inbox.pending.take());
		let ids: Vec<Id> = PAGES.with_borrow(|pages| pages.keys().copied().collect());
		for id in ids {
			close(id);
		}
		QUITTING.set(true);
		if PAGES.with_borrow(HashMap::is_empty) {
			quit_message_loop();
		}
	});
	loop {
		match recv(&reader) {
			Command::Painted => _ = painted.send(()),
			command => {
				eprintln!("browser source helper: {command:?} after Stop");
				exit_now();
			}
		}
	}
}

/// The studio's next command, or [`exit_now`] once the channel ends.
fn recv(reader: &Channel) -> Command {
	use std::io::ErrorKind::*;

	match reader.recv::<Command>() {
		Ok(Some((command, _))) => return command,
		Ok(None) => {}
		Err(err) if matches!(err.kind(), BrokenPipe | ConnectionReset | UnexpectedEof) => {}
		Err(err) => eprintln!("browser source helper: the studio's channel: {err}"),
	}
	exit_now()
}

/// End the helper and every process CEF started, at once.
#[cfg(windows)]
fn exit_now() -> ! {
	use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

	// The rest of the job the studio started the helper in ends with the
	// studio, or once it reaps the helper.
	// SAFETY: ends this process without running CEF's exit handlers, which
	// wait on threads that may be stuck.
	unsafe { TerminateProcess(GetCurrentProcess(), 1) };
	std::process::abort()
}

/// End the helper and every process CEF started, at once.
#[cfg(unix)]
fn exit_now() -> ! {
	// The studio starts the helper leading a group of its own, which CEF's
	// processes join; a group with the helper's id is only ever that one.
	// The kill ends the helper too, before returning.
	let _ = kill_process_group(getpid(), Signal::KILL);
	std::process::abort()
}

/// Apply the studio's commands. Runs on the UI thread.
fn apply(shared: &Arc<Shared>, batch: Vec<Command>) {
	for command in batch {
		match command {
			Command::Open(id, open) => self::open(shared.clone(), id, open),
			Command::Close(id) => close(id),
			Command::Input(id, input) => deliver(id, input),
			Command::FrameRate(id, rate) => retime(id, rate),
			Command::Visible(id, seq, visible) => self::visible(id, seq, visible),
			Command::Start(_) | Command::Painted | Command::Stop => unreachable!("never pending"),
		}
	}
}

/// Open page `id`. Runs on the UI thread.
fn open(shared: Arc<Shared>, id: Id, open: Open) {
	let window = WindowInfo {
		windowless_rendering_enabled: 1,
		shared_texture_enabled: shared.accelerated.into(),
		..Default::default()
	};
	let browser_settings = BrowserSettings {
		windowless_frame_rate: open.framerate as _,
		background_color: 0,
		..Default::default()
	};
	let url = CefString::from(open.url.as_str());
	let paged = Arc::new(Paged {
		shared,
		id,
		open,
		paints: Default::default(),
		audio: Default::default(),
	});
	let mut client = HelperClient::new(
		paged.clone(),
		HelperRender::new(paged.clone()),
		HelperAudio::new(paged.clone()),
		HelperLoad::new(paged.clone()),
		HelperRequest::new(paged.clone()),
		HelperLife::new(paged.clone()),
	);
	match browser_host_create_browser_sync(
		Some(&window),
		Some(&mut client),
		Some(&url),
		Some(&browser_settings),
		None,
		None,
	) {
		Some(browser) => _ = PAGES.with_borrow_mut(|pages| pages.insert(id, (browser, paged))),
		None => paged.fail("CEF failed to create the page".into()),
	}
}

/// Close page `id`, which leaves [`PAGES`] once CEF has closed it. Runs on
/// the UI thread.
fn close(id: Id) {
	if let Some(host) = host(id) {
		host.close_browser(1);
	} else {
		// No host to close, so no on_before_close to wait for.
		PAGES.with_borrow_mut(|pages| pages.remove(&id));
	}
}

/// Page `id`'s host, if the page is open. Runs on the UI thread.
fn host(id: Id) -> Option<BrowserHost> {
	PAGES.with_borrow(|pages| pages.get(&id).and_then(|(browser, _)| browser.host()))
}

/// Paint page `id` `rate` times a second. Runs on the UI thread.
fn retime(id: Id, rate: u32) {
	if let Some(host) = host(id) {
		host.set_windowless_frame_rate(rate.try_into().unwrap_or(i32::MAX));
	}
}

/// Publish current bounds before asking for either paint. Even a static
/// popup may have changed while the studio was ignoring its paints.
fn visible(id: Id, sequence: Sequence, visible: bool) {
	let Some((browser, page)) = PAGES.with_borrow(|pages| pages.get(&id).cloned()) else {
		return;
	};
	let area = {
		let mut paints = page.paints.lock().unwrap();
		paints.visibility(sequence, visible);
		paints.area
	};
	if !visible {
		return;
	}
	// A popup can also have closed while hidden.
	page.shared.send(&Event::Popup(id, sequence, area), &[]);
	if let Some(host) = browser.host() {
		host.invalidate(PaintElementType::VIEW);
		host.invalidate(PaintElementType::POPUP);
	}
}

/// Hand one input event to page `id`. Runs on the UI thread.
fn deliver(id: Id, input: Input) {
	let Some((browser, page)) = PAGES.with_borrow(|pages| pages.get(&id).cloned()) else {
		return;
	};
	let Some(host) = browser.host() else {
		return;
	};
	let mouse = |x: i32, y: i32, modifiers: Modifiers| MouseEvent {
		x,
		y,
		modifiers: flags(modifiers),
	};
	match input {
		Input::Move { x, y, modifiers } => host.send_mouse_move_event(Some(&mouse(x, y, modifiers)), 0),
		Input::Leave { modifiers } => host.send_mouse_move_event(Some(&mouse(0, 0, modifiers)), 1),
		Input::Button {
			x,
			y,
			button,
			down,
			clicks,
			modifiers,
		} => {
			let button = match button {
				Button::Left => MouseButtonType::LEFT,
				Button::Middle => MouseButtonType::MIDDLE,
				Button::Right => MouseButtonType::RIGHT,
			};
			host.send_mouse_click_event(
				Some(&mouse(x, y, modifiers)),
				button,
				(!down).into(),
				clicks.min(3) as _,
			);
		}
		Input::Wheel {
			x,
			y,
			dx,
			dy,
			modifiers,
		} => host.send_mouse_wheel_event(Some(&mouse(x, y, modifiers)), dx, dy),
		Input::Key { code, down, modifiers } => {
			let event = KeyEvent {
				type_: if down {
					KeyEventType::RAWKEYDOWN
				} else {
					KeyEventType::KEYUP
				},
				modifiers: flags(modifiers),
				windows_key_code: code,
				..Default::default()
			};
			// On macOS CEF reads a key from a native event it builds from the
			// key's Mac code and characters, not from the Windows code.
			#[cfg(target_os = "macos")]
			let event = mac::key(event, code, modifiers.shift);
			host.send_key_event(Some(&event));
		}
		Input::Text(text) => {
			for unit in text.encode_utf16() {
				let event = KeyEvent {
					type_: KeyEventType::CHAR,
					windows_key_code: unit.into(),
					character: unit,
					unmodified_character: unit,
					..Default::default()
				};
				host.send_key_event(Some(&event));
			}
		}
		Input::Copy => copy(&browser, &page, false),
		Input::Cut => copy(&browser, &page, true),
		Input::Focus(focused) => host.set_focus(focused.into()),
	}
}

/// Copy, or cut if `cut`, the selection in the page's focused frame, which
/// may be an iframe, to the desktop's clipboard.
fn copy(browser: &Browser, page: &Paged, cut: bool) {
	let Some(frame) = browser.focused_frame() else { return };
	// On macOS, on Windows, and through an X display, CEF's clipboard is the
	// desktop's, and the page's copy and cut handlers decide what lands there.
	if page.shared.native_copy {
		match cut {
			true => frame.cut(),
			false => frame.copy(),
		}
		return;
	}
	// Elsewhere CEF's own copy reaches no desktop: headless Ozone, on the CPU
	// path, has no clipboard, and Wayland's takes a selection only with the
	// serial of an input event, which an offscreen page never receives. So
	// the frame's renderer answers with its selection, and the studio puts
	// that on the desktop's clipboard.
	let Some(mut message) = process_message_create(Some(&COPY.into())) else {
		return;
	};
	let number = COPIES.get().wrapping_add(1);
	COPIES.set(number);
	COPYING.set(Some(number));
	if let Some(args) = message.argument_list() {
		args.set_bool(0, cut.into());
		args.set_int(1, number);
	}
	frame.send_process_message(ProcessId::RENDERER, Some(&mut message));
}

fn flags(modifiers: Modifiers) -> u32 {
	use sys::cef_event_flags_t as F;
	// The bindings' flags are signed on Windows.
	let flags = [
		(modifiers.shift, F::EVENTFLAG_SHIFT_DOWN),
		(modifiers.ctrl, F::EVENTFLAG_CONTROL_DOWN),
		(modifiers.alt, F::EVENTFLAG_ALT_DOWN),
		(modifiers.meta, F::EVENTFLAG_COMMAND_DOWN),
		(modifiers.left, F::EVENTFLAG_LEFT_MOUSE_BUTTON),
		(modifiers.middle, F::EVENTFLAG_MIDDLE_MOUSE_BUTTON),
		(modifiers.right, F::EVENTFLAG_RIGHT_MOUSE_BUTTON),
	]
	.into_iter()
	.filter(|(held, _)| *held)
	.fold(0, |flags, (_, flag)| flags | flag.0);
	flags as _
}

/// Run `job` on CEF's UI thread.
fn post(job: impl FnOnce() + Send + 'static) {
	let job: Job = Arc::new(Mutex::new(Some(Box::new(job))));
	let mut task = HelperTask::new(job);
	post_task(ThreadId::UI, Some(&mut task));
}

type Job = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

wrap_task! {
	struct HelperTask {
		job: Job,
	}

	impl Task {
		fn execute(&self) {
			if let Some(job) = self.job.lock().unwrap().take() {
				job();
			}
		}
	}
}

wrap_app! {
	struct HelperApp {
		process: BrowserProcessHandler,
		raster: Raster,
	}

	impl App {
		fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
			Some(self.process.clone())
		}

		fn on_before_command_line_processing(
			&self,
			_process_type: Option<&CefString>,
			command_line: Option<&mut CommandLine>,
		) {
			let Some(command_line) = command_line else {
				return;
			};
			// An alert box plays its sound without anyone clicking the page.
			command_line.append_switch_with_value(
				Some(&"autoplay-policy".into()),
				Some(&"no-user-gesture-required".into()),
			);
			// Chromium otherwise reads the profile's cookies only once the
			// desktop's keyring hands over its key, which a locked keyring holds
			// behind an unlock prompt: every page that loads over the network
			// stays Starting until someone answers it, and forever where no one
			// can, as with no monitor attached. On macOS the keychain asks the
			// user, once per build the signature changes in.
			#[cfg(target_os = "linux")]
			command_line.append_switch_with_value(Some(&"password-store".into()), Some(&"basic".into()));
			#[cfg(target_os = "macos")]
			command_line.append_switch(Some(&"use-mock-keychain".into()));
			// The browser requests only what its pages load. Otherwise it asks
			// Google, unprompted, for the network time, for autofill's guesses
			// at each form a page shows, and for whether AI Mode is offered.
			// CEF disables features of its own, which ours join.
			let disable = CefString::from("disable-features");
			let theirs = CefString::from(&command_line.switch_value(Some(&disable))).to_string();
			let ours = "NetworkTimeServiceQuerying,AutofillServerCommunication,AimEnabled";
			let features = match theirs.is_empty() {
				true => ours.to_string(),
				false => format!("{theirs},{ours}"),
			};
			command_line.append_switch_with_value(Some(&disable), Some(&features.as_str().into()));
			// Nor does it install components from Google: the updater's server is
			// nowhere. `--disable-component-update` would leave the installers that
			// ask for themselves, such as the on-device AI model's.
			command_line.append_switch_with_value(Some(&"component-updater".into()), Some(&"url-source=data:".into()));
			// Nor does it install the extensions a distribution leaves for every
			// Chromium, such as Fedora's GNOME Shell integration in
			// `/usr/share/chromium/extensions`, each from the server its file
			// names.
			command_line.append_switch(Some(&"disable-extensions".into()));
			match &self.raster {
				// On macOS shared textures come from Metal, on whichever GPU the
				// studio's surface lands on, so there is nothing to pick.
				#[cfg(target_os = "macos")]
				Raster::Gpu { .. } => {}
				// Paint on the studio's GPU, the only one it imports from.
				#[cfg(windows)]
				Raster::Gpu { adapter: (high, low) } => command_line
					.append_switch_with_value(Some(&"use-adapter-luid".into()), Some(&format!("{high},{low}").as_str().into())),
				#[cfg(target_os = "linux")]
				Raster::Gpu { render_node, display } => {
					let platform = match display {
						Display::Wayland => "wayland",
						Display::X11 => "x11",
					};
					command_line.append_switch_with_value(Some(&"ozone-platform".into()), Some(&platform.into()));
					// On X11, ANGLE otherwise draws through GLX, which leaves
					// shared textures blank on Mesa, and on NVIDIA finds no GBM
					// device to allocate them. Wayland is always EGL.
					if *display == Display::X11 {
						command_line.append_switch_with_value(Some(&"use-angle".into()), Some(&"gl-egl".into()));
					}
					// Paint on the studio's GPU, which is the only one it
					// imports from.
					if let Some(node) = render_node {
						command_line
							.append_switch_with_value(Some(&"render-node-override".into()), Some(&node.as_str().into()));
					}
				}
				// The pictures come back in memory anyway. Left to find a GPU,
				// Chromium walks its fallbacks, and one can hang until its
				// watchdog kills it seconds later, delaying the first paint.
				// WebGL then needs SwiftShader, which Chromium runs only when
				// told to, since it JITs page shaders in the GPU process. A
				// browser source runs the pages its user picked, not the web.
				//
				// On Linux, painting offscreen in software needs no display
				// either, so none is opened, which lets the helper run with no
				// X server, as under Wayland without XWayland.
				Raster::Cpu => {
					command_line.append_switch(Some(&"disable-gpu".into()));
					command_line.append_switch(Some(&"enable-unsafe-swiftshader".into()));
					#[cfg(target_os = "linux")]
					command_line.append_switch_with_value(Some(&"ozone-platform".into()), Some(&"headless".into()));
				}
			}
		}
	}
}

wrap_browser_process_handler! {
	struct HelperProcess;

	impl BrowserProcessHandler {
		// A second studio starting on this profile is refused, and told so
		// by its own failure; this one opens no window for it.
		fn on_already_running_app_relaunch(
			&self,
			_command_line: Option<&mut CommandLine>,
			_current_directory: Option<&CefString>,
		) -> ::std::os::raw::c_int {
			1
		}
	}
}

wrap_app! {
	struct RendererApp {
		render: RenderProcessHandler,
	}

	impl App {
		fn render_process_handler(&self) -> Option<RenderProcessHandler> {
			Some(self.render.clone())
		}
	}
}

wrap_render_process_handler! {
	struct RendererCopy;

	impl RenderProcessHandler {
		fn on_process_message_received(
			&self,
			_browser: Option<&mut Browser>,
			frame: Option<&mut Frame>,
			source_process: ProcessId,
			message: Option<&mut ProcessMessage>,
		) -> ::std::os::raw::c_int {
			let (Some(frame), Some(message)) = (frame, message) else {
				return 0;
			};
			if source_process != ProcessId::BROWSER || CefString::from(&message.name()).to_string() != COPY {
				return 0;
			}
			let Some(args) = message.argument_list() else { return 1 };
			let (cut, number) = (args.bool(0) != 0, args.int(1));
			let copied = Arc::new(Mutex::new(String::new()));
			frame.visit_dom(Some(&mut SelectionReader::new(cut, copied.clone())));
			let Some(mut answer) = process_message_create(Some(&COPIED.into())) else {
				return 1;
			};
			if let Some(args) = answer.argument_list() {
				args.set_string(0, Some(&copied.lock().unwrap().as_str().into()));
				args.set_int(1, number);
			}
			frame.send_process_message(ProcessId::BROWSER, Some(&mut answer));
			// After reading the selection, which cutting removes.
			if cut {
				frame.cut();
			}
			1
		}
	}
}

wrap_domvisitor! {
	struct SelectionReader {
		cut: bool,
		text: Arc<Mutex<String>>,
	}

	impl Domvisitor {
		fn visit(&self, document: Option<&mut Domdocument>) {
			let Some(document) = document else { return };
			let focused = document.focused_node();
			// A browser never copies a password field's text, and cuts only
			// what it can delete.
			let password = focused.as_ref().is_some_and(|node| {
				node.is_form_control_element() != 0
					&& node.form_control_element_type() == DomFormControlType::INPUT_PASSWORD
			});
			let editable = focused.is_some_and(|node| node.is_editable() != 0);
			if !password && (editable || !self.cut) {
				*self.text.lock().unwrap() = CefString::from(&document.selection_as_text()).to_string();
			}
		}
	}
}

wrap_client! {
	struct HelperClient {
		page: Arc<Paged>,
		render: RenderHandler,
		audio: AudioHandler,
		load: LoadHandler,
		request: RequestHandler,
		life: LifeSpanHandler,
	}

	impl Client {
		fn render_handler(&self) -> Option<RenderHandler> {
			Some(self.render.clone())
		}

		fn audio_handler(&self) -> Option<AudioHandler> {
			Some(self.audio.clone())
		}

		fn load_handler(&self) -> Option<LoadHandler> {
			Some(self.load.clone())
		}

		fn request_handler(&self) -> Option<RequestHandler> {
			Some(self.request.clone())
		}

		fn life_span_handler(&self) -> Option<LifeSpanHandler> {
			Some(self.life.clone())
		}

		#[cfg(target_os = "macos")]
		fn keyboard_handler(&self) -> Option<KeyboardHandler> {
			Some(HelperKeys::new())
		}

		fn on_process_message_received(
			&self,
			_browser: Option<&mut Browser>,
			_frame: Option<&mut Frame>,
			source_process: ProcessId,
			message: Option<&mut ProcessMessage>,
		) -> ::std::os::raw::c_int {
			let Some(message) = message else { return 0 };
			if source_process != ProcessId::RENDERER || CefString::from(&message.name()).to_string() != COPIED {
				return 0;
			}
			let Some(args) = message.argument_list() else { return 1 };
			// Only the newest copy's answer, once.
			if COPYING.get() != Some(args.int(1)) {
				return 1;
			}
			COPYING.set(None);
			let text = CefString::from(&args.string(0)).to_string();
			if !text.is_empty() {
				self.page.shared.send(&Event::Copied(text), &[]);
			}
			1
		}
	}
}

wrap_render_handler! {
	struct HelperRender {
		page: Arc<Paged>,
	}

	impl RenderHandler {
		fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
			if let Some(rect) = rect {
				rect.width = self.page.open.width as _;
				rect.height = self.page.open.height as _;
			}
		}

		// The studio draws a popup widget over the page, and CEF hands input
		// over it to it, so the studio sends input as for the page alone.
		fn on_popup_show(&self, _browser: Option<&mut Browser>, show: ::std::os::raw::c_int) {
			if show == 0 {
				self.page.place(None);
			}
		}

		fn on_popup_size(&self, _browser: Option<&mut Browser>, rect: Option<&Rect>) {
			let Some(rect) = rect else { return };
			let area = Area {
				x: rect.x,
				y: rect.y,
				width: rect.width.max(0) as u32,
				height: rect.height.max(0) as u32,
			};
			self.page.place(Some(area));
		}

		fn on_paint(
			&self,
			_browser: Option<&mut Browser>,
			type_: PaintElementType,
			dirty_rects: Option<&[Rect]>,
			buffer: *const u8,
			width: ::std::os::raw::c_int,
			height: ::std::os::raw::c_int,
		) {
			let Some(layer) = layer(type_) else { return };
			let mut paints = self.page.paints.lock().unwrap();
			if paints.hidden || buffer.is_null() || width <= 0 || height <= 0 {
				return;
			}
			let (width, height) = (width as u32, height as u32);
			if width > super::MAX_SIDE || height > super::MAX_SIDE {
				self.page.fail(format!("oversized {width}x{height} browser paint"));
				return;
			}
			// SAFETY: CEF hands over width * height BGRA pixels for this call.
			let data = unsafe { std::slice::from_raw_parts(buffer, width as usize * height as usize * 4) };
			let dirty = dirty_rects.unwrap_or_default().iter().map(|rect| Area {
				x: rect.x,
				y: rect.y,
				width: rect.width as u32,
				height: rect.height as u32,
			}).collect();
			let sequence = paints.sequence;
			match paints.writer(layer).write(width, height, data, dirty) {
				Ok((pixels, fd)) => {
					#[cfg(unix)]
					let descriptor = fd.as_ref().map(AsFd::as_fd);
					#[cfg(windows)]
					let descriptor = None;
					self.page.shared.paint(&Event::Pixels(self.page.id, sequence, layer, pixels), descriptor.as_slice());
					// Keep a Windows mapping handle open until it has been duplicated.
					drop(fd);
				}
				Err(reason) => self.page.fail(reason),
			}
		}

		fn on_accelerated_paint(
			&self,
			_browser: Option<&mut Browser>,
			type_: PaintElementType,
			_dirty_rects: Option<&[Rect]>,
			info: Option<&AcceleratedPaintInfo>,
		) {
			let (Some(info), Some(layer)) = (info, layer(type_)) else {
				return;
			};
			let sequence = {
				let mut paints = self.page.paints.lock().unwrap();
				if paints.hidden {
					return;
				}
				// Returning to software later needs a fresh baseline.
				*paints.writer(layer) = Writer::default();
				paints.sequence
			};
			let format = match info.format {
				ColorType::RGBA_8888 => Format::Rgba,
				ColorType::BGRA_8888 => Format::Bgra,
				other => {
					self.page.fail(format!("CEF painted an unknown format {:?}", other.as_ref()));
					return;
				}
			};
			#[cfg(target_os = "linux")]
			{
				let count = (info.plane_count.max(0) as usize).min(info.planes.len());
				let planes = &info.planes[..count];
				let texture = Texture {
					width: info.extra.coded_size.width as u32,
					height: info.extra.coded_size.height as u32,
					format,
					modifier: info.modifier,
					planes: planes
						.iter()
						.map(|plane| Plane {
							stride: plane.stride,
							offset: plane.offset,
							size: plane.size,
						})
						.collect(),
				};
				// SAFETY: CEF owns these descriptors and keeps them open for
				// this call, which outlasts the send that duplicates them.
				let fds: Vec<_> = planes.iter().map(|plane| unsafe { BorrowedFd::borrow_raw(plane.fd) }).collect();
				self.page.shared.paint(&Event::Texture(self.page.id, sequence, layer, texture), &fds);
			}
			#[cfg(windows)]
			{
				if info.shared_texture_handle.is_null() {
					self.page.fail("CEF painted a shared texture with no handle".into());
					return;
				}
				// CEF keeps the handle open for this call, which outlasts the
				// studio's duplicating it and its copy.
				let texture = Texture {
					width: info.extra.coded_size.width as u32,
					height: info.extra.coded_size.height as u32,
					format,
					handle: info.shared_texture_handle as u64,
				};
				self.page.shared.paint(&Event::Texture(self.page.id, sequence, layer, texture), &[]);
			}
			#[cfg(target_os = "macos")]
			{
				let Some(surfaces) = &self.page.shared.surfaces else {
					self.page.fail("CEF painted a shared texture, though the page paints into memory".into());
					return;
				};
				let Some(surface) = std::ptr::NonNull::new(info.shared_texture_io_surface) else {
					self.page.fail("CEF painted a shared texture with no surface".into());
					return;
				};
				// SAFETY: CEF keeps the surface alive for this call, which
				// outlasts the send that hands the studio its own reference.
				let surface = unsafe { surface.cast::<objc2_io_surface::IOSurfaceRef>().as_ref() };
				// Ahead of the message, which the studio takes it with.
				if let Err(reason) = surfaces.send(surface) {
					self.page.fail(reason);
					return;
				}
				let texture = Texture {
					width: info.extra.coded_size.width as u32,
					height: info.extra.coded_size.height as u32,
					format,
				};
				self.page.shared.paint(&Event::Texture(self.page.id, sequence, layer, texture), &[]);
			}
		}
	}
}

/// The layer CEF painted, if it is one the studio shows.
fn layer(type_: PaintElementType) -> Option<Layer> {
	if type_ == PaintElementType::VIEW {
		Some(Layer::View)
	} else if type_ == PaintElementType::POPUP {
		Some(Layer::Popup)
	} else {
		None
	}
}

/// CEF starts and delivers packets on the audio thread, but stops on the UI
/// thread. A page can start another stream after a stop.
#[derive(Default)]
struct AudioStream {
	channels: Mutex<Option<usize>>,
}

impl AudioStream {
	fn start(&self, open: &Open, channels: i32, rate: Option<i32>) -> bool {
		let valid = channels > 0 && channels as u32 == open.channels && rate == Some(open.sample_rate as i32);
		// Reporting a failed start to the studio does not stop CEF's callbacks.
		*self.channels.lock().unwrap() = valid.then_some(channels as usize);
		valid
	}

	fn stop(&self) {
		*self.channels.lock().unwrap() = None;
	}

	/// Interleave one CEF packet for the program bus.
	///
	/// # Safety
	/// For an active stream and positive `frames`, non-null `data` must point
	/// to one readable plane of `frames` samples per channel CEF started.
	unsafe fn packet(&self, data: *const *const f32, frames: i32) -> Option<Vec<f32>> {
		let channels = (*self.channels.lock().unwrap())?;
		if data.is_null() || frames <= 0 {
			return None;
		}
		let frames = frames as usize;
		// SAFETY: Only a successful start supplies a count, so the packet
		// has exactly this many plane pointers, each valid for this call.
		let planes: Vec<&[f32]> = (0..channels)
			.map(|channel| unsafe { std::slice::from_raw_parts(*data.add(channel), frames) })
			.collect();
		Some(
			(0..frames)
				.flat_map(|frame| planes.iter().map(move |plane| plane[frame]))
				.collect(),
		)
	}
}

wrap_audio_handler! {
	struct HelperAudio {
		page: Arc<Paged>,
	}

	impl AudioHandler {
		fn audio_parameters(
			&self,
			_browser: Option<&mut Browser>,
			params: Option<&mut AudioParameters>,
		) -> ::std::os::raw::c_int {
			let Some(params) = params else { return 0 };
			params.channel_layout = match self.page.open.channels {
				1 => ChannelLayout::LAYOUT_MONO,
				2 => ChannelLayout::LAYOUT_STEREO,
				_ => return 0,
			};
			params.sample_rate = self.page.open.sample_rate as _;
			1
		}

		fn on_audio_stream_started(
			&self,
			_browser: Option<&mut Browser>,
			params: Option<&AudioParameters>,
			channels: ::std::os::raw::c_int,
		) {
			let rate = params.map(|params| params.sample_rate);
			if !self.page.audio.start(&self.page.open, channels, rate) {
				self.page.fail(format!(
					"the page's sound arrived as {channels} channels at {rate:?} Hz, not the bus's {} at {} Hz",
					self.page.open.channels, self.page.open.sample_rate
				));
			}
		}

		fn on_audio_stream_packet(
			&self,
			_browser: Option<&mut Browser>,
			data: *mut *const f32,
			frames: ::std::os::raw::c_int,
			pts: i64,
		) {
			// SAFETY: CEF supplies one plane per channel of this stream for
			// the duration of the callback.
			if let Some(samples) = unsafe { self.page.audio.packet(data, frames) } {
				self.page.shared.send(&Event::Audio(self.page.id, pts, samples), &[]);
			}
		}

		fn on_audio_stream_stopped(&self, _browser: Option<&mut Browser>) {
			self.page.audio.stop();
		}

		fn on_audio_stream_error(&self, _browser: Option<&mut Browser>, message: Option<&CefString>) {
			self.page.audio.stop();
			let message = message.map(|message| message.to_string()).unwrap_or_default();
			self.page.fail(format!("the page's sound failed: {message}"));
		}
	}
}

wrap_load_handler! {
	struct HelperLoad {
		page: Arc<Paged>,
	}

	impl LoadHandler {
		fn on_load_error(
			&self,
			_browser: Option<&mut Browser>,
			frame: Option<&mut Frame>,
			error_code: Errorcode,
			error_text: Option<&CefString>,
			failed_url: Option<&CefString>,
		) {
			// A subresource or an iframe failing leaves the page standing, and
			// ABORTED is a navigation replaced by another.
			if frame.is_none_or(|frame| frame.is_main() == 0) || error_code == Errorcode::ABORTED {
				return;
			}
			let url = failed_url.map(|url| url.to_string()).unwrap_or_default();
			let text = error_text.map(|text| text.to_string()).unwrap_or_default();
			self.page.fail(format!("cannot load {url}: {text}"));
		}
	}
}

wrap_request_handler! {
	struct HelperRequest {
		page: Arc<Paged>,
	}

	impl RequestHandler {
		fn on_render_process_terminated(
			&self,
			_browser: Option<&mut Browser>,
			_status: TerminationStatus,
			error_code: ::std::os::raw::c_int,
			error_string: Option<&CefString>,
		) {
			let reason = error_string.map(|reason| reason.to_string()).unwrap_or_default();
			self.page.fail(format!("the page's renderer stopped ({error_code}): {reason}"));
		}
	}
}

wrap_life_span_handler! {
	struct HelperLife {
		page: Arc<Paged>,
	}

	impl LifeSpanHandler {
		// A source shows one page, and nothing would show another window, so
		// `window.open` and `target="_blank"` open nothing. That also keeps
		// the studio's pages the only browsers, whose closing ends the helper.
		fn on_before_popup(
			&self,
			_browser: Option<&mut Browser>,
			_frame: Option<&mut Frame>,
			_popup_id: ::std::os::raw::c_int,
			_target_url: Option<&CefString>,
			_target_frame_name: Option<&CefString>,
			_target_disposition: WindowOpenDisposition,
			_user_gesture: ::std::os::raw::c_int,
			_popup_features: Option<&PopupFeatures>,
			_window_info: Option<&mut WindowInfo>,
			_client: Option<&mut Option<Client>>,
			_settings: Option<&mut BrowserSettings>,
			_extra_info: Option<&mut Option<DictionaryValue>>,
			_no_javascript_access: Option<&mut ::std::os::raw::c_int>,
		) -> ::std::os::raw::c_int {
			1
		}

		fn on_before_close(&self, _browser: Option<&mut Browser>) {
			// A page can close itself with `window.close()`, which its source
			// reports; one the studio closed has left it already.
			self.page.fail("the page closed itself".into());
			let last = PAGES.with_borrow_mut(|pages| {
				pages.remove(&self.page.id);
				pages.is_empty()
			});
			if last && QUITTING.get() {
				quit_message_loop();
			}
		}
	}
}

#[cfg(target_os = "macos")]
wrap_keyboard_handler! {
	struct HelperKeys;

	impl KeyboardHandler {
		// A Mac browser runs Select All, Undo, and Redo from its Edit menu,
		// which the helper has none of, for a key the page left unhandled, so
		// a page's own handler still comes first.
		fn on_key_event(
			&self,
			browser: Option<&mut Browser>,
			event: Option<&KeyEvent>,
			_os_event: *mut u8,
		) -> ::std::os::raw::c_int {
			let (Some(browser), Some(event)) = (browser, event) else { return 0 };
			if event.type_ != KeyEventType::RAWKEYDOWN {
				return 0;
			}
			let Some(command) = mac::command(event.windows_key_code, event.modifiers) else {
				return 0;
			};
			if let Some(frame) = browser.focused_frame() {
				command(&frame);
			}
			1
		}
	}
}

/// What CEF needs of a helper on macOS: its framework, loaded from the app
/// bundle rather than linked, the helper apps its subprocesses run from, and
/// an NSApplication that takes part in its event handling.
#[cfg(target_os = "macos")]
mod mac {
	use std::cell::Cell;
	use std::path::{Path, PathBuf};

	use cef::ImplFrame;
	use cef::application_mac::{CefAppProtocol, CrAppControlProtocol, CrAppProtocol};
	use cef::library_loader::LibraryLoader;
	use objc2::rc::Retained;
	use objc2::runtime::{Bool, NSObjectProtocol, ProtocolObject};
	use objc2::{ClassType, MainThreadMarker, MainThreadOnly, define_class, msg_send};
	use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSEvent, NSResponder};
	use objc2_foundation::{NSActivityOptions, NSObject, NSProcessInfo, NSString};

	/// The Edit menu's command a Mac browser runs for the key with the
	/// Windows code `code` pressed with CEF's event `flags`: Select All, Undo,
	/// and Redo. Copy, Cut, and Paste arrive as their own input.
	pub(super) fn command(code: i32, flags: u32) -> Option<fn(&super::Frame)> {
		use super::sys::cef_event_flags_t as F;
		let held = |flag: F| flags & flag.0 != 0;
		if !held(F::EVENTFLAG_COMMAND_DOWN) || held(F::EVENTFLAG_CONTROL_DOWN) || held(F::EVENTFLAG_ALT_DOWN) {
			return None;
		}
		match (u8::try_from(code).ok()?, held(F::EVENTFLAG_SHIFT_DOWN)) {
			(b'A', false) => Some(|frame| frame.select_all()),
			(b'Z', false) => Some(|frame| frame.undo()),
			(b'Z', true) => Some(|frame| frame.redo()),
			_ => None,
		}
	}

	/// `event` with the Mac key code and characters of the key with the
	/// Windows code `code`, on a US layout, which CEF builds its native event
	/// from. The page's text arrives apart, as typed characters.
	pub(super) fn key(mut event: super::KeyEvent, code: i32, shift: bool) -> super::KeyEvent {
		let Some((native, character)) = u8::try_from(code).ok().and_then(mac_key) else {
			return event;
		};
		event.native_key_code = native.into();
		event.unmodified_character = character;
		// Chromium takes a keydown's `key` from these characters.
		event.character = match u8::try_from(character) {
			Ok(byte) if shift => shifted(byte).into(),
			_ => character,
		};
		event
	}

	/// The character Shift turns the US layout's unshifted `byte` into.
	fn shifted(byte: u8) -> u8 {
		match byte {
			b'a'..=b'z' => byte.to_ascii_uppercase(),
			b'0'..=b'9' => b")!@#$%^&*("[usize::from(byte - b'0')],
			b';' => b':',
			b'=' => b'+',
			b',' => b'<',
			b'-' => b'_',
			b'.' => b'>',
			b'/' => b'?',
			b'`' => b'~',
			b'[' => b'{',
			b'\\' => b'|',
			b']' => b'}',
			b'\'' => b'"',
			_ => byte,
		}
	}

	/// The Mac key code (`kVK_*`) of the key with the Windows code `code`,
	/// and the character it types unshifted, AppKit's own for a function key,
	/// for every key the studio sends.
	fn mac_key(code: u8) -> Option<(u16, u16)> {
		const LETTERS: [u16; 26] = [
			0x00, 0x0b, 0x08, 0x02, 0x0e, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2e, 0x2d, 0x1f, 0x23, 0x0c, 0x0f,
			0x01, 0x11, 0x20, 0x09, 0x0d, 0x07, 0x10, 0x06,
		];
		const DIGITS: [u16; 10] = [0x1d, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1a, 0x1c, 0x19];
		const F_KEYS: [u16; 12] = [0x7a, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6d, 0x67, 0x6f];
		// AppKit's function-key characters, from NSUpArrowFunctionKey on.
		let function = |offset: u16| 0xf700 + offset;
		let ascii = |byte: u8| u16::from(byte);
		Some(match code {
			b'A'..=b'Z' => (LETTERS[usize::from(code - b'A')], ascii(code.to_ascii_lowercase())),
			b'0'..=b'9' => (DIGITS[usize::from(code - b'0')], ascii(code)),
			0x70..=0x7b => (F_KEYS[usize::from(code - 0x70)], function(4 + u16::from(code - 0x70))),
			// Backspace types DEL on a Mac.
			0x08 => (0x33, 0x7f),
			0x09 => (0x30, ascii(b'\t')),
			0x0d => (0x24, ascii(b'\r')),
			0x1b => (0x35, 0x1b),
			0x20 => (0x31, ascii(b' ')),
			0x21 => (0x74, function(0x2c)),
			0x22 => (0x79, function(0x2d)),
			0x23 => (0x77, function(0x2b)),
			0x24 => (0x73, function(0x29)),
			0x25 => (0x7b, function(0x02)),
			0x26 => (0x7e, function(0x00)),
			0x27 => (0x7c, function(0x03)),
			0x28 => (0x7d, function(0x01)),
			0x2d => (0x72, function(0x27)),
			0x2e => (0x75, function(0x28)),
			0xba => (0x29, ascii(b';')),
			0xbb => (0x18, ascii(b'=')),
			0xbc => (0x2b, ascii(b',')),
			0xbd => (0x1b, ascii(b'-')),
			0xbe => (0x2f, ascii(b'.')),
			0xbf => (0x2c, ascii(b'/')),
			0xc0 => (0x32, ascii(b'`')),
			0xdb => (0x21, ascii(b'[')),
			0xdc => (0x2a, ascii(b'\\')),
			0xdd => (0x1e, ascii(b']')),
			0xde => (0x27, ascii(b'\'')),
			_ => return None,
		})
	}

	/// CEF's library, within the app bundle's `Contents/Frameworks`.
	const FRAMEWORK: &str = "Chromium Embedded Framework.framework/Chromium Embedded Framework";

	/// Load CEF's framework from the app bundle this executable runs in: the
	/// helper, in `Contents/MacOS`, or a `subprocess` in a helper app of its
	/// own under `Contents/Frameworks`. Unloaded when dropped.
	pub(super) fn framework(subprocess: bool) -> Result<LibraryLoader, String> {
		let exe = std::env::current_exe().map_err(|err| format!("cannot find this executable: {err}"))?;
		let up = if subprocess { "../../.." } else { "../Frameworks" };
		let path = directory(&exe)?.join(up).join(FRAMEWORK);
		if !path.exists() {
			return Err(format!(
				"browser sources on macOS run only from the app bundle, which holds CEF at {}",
				path.display()
			));
		}
		let framework = LibraryLoader::new(&exe, subprocess);
		if !framework.load() {
			return Err(format!("cannot load CEF from {}", path.display()));
		}
		Ok(framework)
	}

	/// The helper app CEF starts its subprocesses from: `<name> Helper.app`
	/// beside the framework, whose `(GPU)`, `(Renderer)`, `(Plugin)`, and
	/// `(Alerts)` variants CEF finds by those suffixes.
	pub(super) fn subprocess_path() -> Result<String, String> {
		let exe = std::env::current_exe().map_err(|err| format!("cannot find this executable: {err}"))?;
		let name = exe
			.file_name()
			.and_then(|name| name.to_str())
			.ok_or("this executable has no name")?;
		let helper = format!("{name} Helper");
		let path = directory(&exe)?
			.join("../Frameworks")
			.join(format!("{helper}.app"))
			.join("Contents/MacOS")
			.join(&helper);
		let path = std::fs::canonicalize(&path)
			.map_err(|err| format!("the app bundle lacks CEF's helper app {}: {err}", path.display()))?;
		path.into_os_string()
			.into_string()
			.map_err(|path| format!("CEF's helper app {} is not UTF-8", PathBuf::from(path).display()))
	}

	fn directory(exe: &Path) -> Result<&Path, String> {
		exe.parent()
			.ok_or_else(|| format!("{} has no directory", exe.display()))
	}

	thread_local! {
		/// Whether the application is dispatching an event, which CEF asks.
		static HANDLING: Cell<bool> = const { Cell::new(false) };
	}

	define_class!(
		/// The helper's NSApplication, which says whether it is dispatching
		/// an event, as CEF requires of the application it runs in.
		#[unsafe(super(NSApplication, NSResponder, NSObject))]
		#[thread_kind = MainThreadOnly]
		#[name = "MoqBrowserApplication"]
		struct Application;

		unsafe impl NSObjectProtocol for Application {}

		unsafe impl CrAppProtocol for Application {
			#[unsafe(method(isHandlingSendEvent))]
			fn handling(&self) -> Bool {
				Bool::new(HANDLING.get())
			}
		}

		unsafe impl CrAppControlProtocol for Application {
			#[unsafe(method(setHandlingSendEvent:))]
			fn set_handling(&self, handling: Bool) {
				HANDLING.set(handling.as_bool());
			}
		}

		unsafe impl CefAppProtocol for Application {}

		impl Application {
			#[unsafe(method(sendEvent:))]
			fn send_event(&self, event: &NSEvent) {
				let was = HANDLING.replace(true);
				// SAFETY: NSApplication's own `sendEvent:`, with its event.
				let () = unsafe { msg_send![super(self), sendEvent: event] };
				HANDLING.set(was);
			}
		}
	);

	/// Make this process's NSApplication one CEF accepts, kept out of the
	/// Dock, as the studio's own icon already stands for it. The returned
	/// activity keeps it out of App Nap, which would slow its pages' painting
	/// with no window of its own on screen, for as long as it is held.
	pub(super) fn application() -> Result<Retained<ProtocolObject<dyn NSObjectProtocol>>, String> {
		MainThreadMarker::new().ok_or("the helper runs CEF off its main thread")?;
		// SAFETY: the first `sharedApplication` makes NSApp an instance of the
		// class it is sent to.
		let app: Retained<NSApplication> = unsafe { msg_send![Application::class(), sharedApplication] };
		if !app.isKindOfClass(Application::class()) {
			return Err("the helper's NSApplication was made before CEF's".into());
		}
		app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
		let reason = NSString::from_str("Browser sources paint into the studio's stream");
		let options = NSActivityOptions::UserInitiatedAllowingIdleSystemSleep | NSActivityOptions::LatencyCritical;
		Ok(NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason))
	}
}

#[cfg(test)]
mod test;
