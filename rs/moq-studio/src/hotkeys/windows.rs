//! System-wide hotkeys through Win32 `RegisterHotKey`.

use std::collections::HashMap;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use winit::keyboard::{KeyCode, PhysicalKey};

use super::Binding;

const MAX_HOTKEY_ID: i32 = 0xBFFF;

type RegisterHotKeyFn = unsafe extern "system" fn(windows_sys::Win32::Foundation::HWND, i32, u32, u32) -> i32;
type UnregisterHotKeyFn = unsafe extern "system" fn(windows_sys::Win32::Foundation::HWND, i32) -> i32;

#[derive(Clone, Copy)]
struct HotkeyApi {
	register: RegisterHotKeyFn,
	unregister: UnregisterHotKeyFn,
}

impl HotkeyApi {
	fn real() -> Self {
		Self {
			register: windows_sys::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey,
			unregister: windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey,
		}
	}
}

struct Registration {
	binding: Binding,
	modifiers: u32,
	vk: u32,
}

enum Command {
	Replace {
		keys: Vec<Registration>,
		reply: Sender<Vec<(Binding, String)>>,
	},
	Quit,
}

/// The system's hotkeys, registered on a dedicated Win32 message thread.
pub struct Native {
	commands: Sender<Command>,
	wake: Arc<OwnedHandle>,
	#[cfg(test)]
	hwnd: usize,
	thread: Option<JoinHandle<()>>,
	layout: super::layout::Foreground,
}

impl Native {
	/// Hear registered keys from now on, sending each press to `fire`.
	/// Windows requires registration and delivery to happen on a thread with a
	/// message queue, so this owns one for the lifetime of the show.
	pub fn new(ctx: &egui::Context, runtime: &tokio::runtime::Handle, fire: Sender<Binding>) -> Result<Self, String> {
		Self::with_api(ctx, runtime, fire, HotkeyApi::real())
	}

	fn with_api(
		ctx: &egui::Context,
		runtime: &tokio::runtime::Handle,
		fire: Sender<Binding>,
		api: HotkeyApi,
	) -> Result<Self, String> {
		use windows_sys::Win32::System::Threading::CreateEventW;

		// SAFETY: unnamed, initially clear, auto-reset event with default security.
		let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
		if event.is_null() {
			return Err(last_error("cannot create the hotkey event"));
		}
		// SAFETY: take ownership once. The event outlives both the wait
		// and any wake, even when the message loop exits unexpectedly.
		let wake = Arc::new(unsafe { OwnedHandle::from_raw_handle(event) });
		let worker = wake.clone();
		let (commands, incoming) = mpsc::channel();
		let (ready, started) = mpsc::sync_channel(1);
		let thread = thread::Builder::new()
			.name("studio-global-hotkeys".into())
			.spawn(move || run(incoming, worker, ready, fire, api))
			.map_err(|err| format!("cannot start the hotkey thread: {err}"))?;
		let _hwnd = match started.recv() {
			Ok(Ok(hwnd)) => hwnd,
			Ok(Err(err)) => {
				let _ = thread.join();
				return Err(err);
			}
			Err(_) => {
				let _ = thread.join();
				return Err("the hotkey thread stopped during startup".into());
			}
		};
		Ok(Self {
			commands,
			wake,
			#[cfg(test)]
			hwnd: _hwnd,
			thread: Some(thread),
			layout: super::layout::Foreground::new(ctx.clone(), runtime),
		})
	}

	/// Whether the layout the keys are matched through changed since they
	/// were registered.
	pub fn relaid(&self) -> bool {
		self.layout.moved()
	}

	/// Register `keys` in place of the keys registered now, returning why the
	/// system refused each it would not hear.
	pub fn hear(&mut self, keys: &[Binding]) -> Vec<(Binding, String)> {
		self.layout.follow();
		let mut refused = Vec::new();
		let mut registrations = Vec::new();
		for key in keys {
			match self.registration(key) {
				Ok(registration) => registrations.push(registration),
				Err(why) => refused.push((key.clone(), why)),
			}
		}

		let (reply, result) = mpsc::channel();
		let replace = Command::Replace {
			keys: registrations,
			reply,
		};
		let response = self
			.send(replace)
			.and_then(|()| result.recv().map_err(|_| "the hotkey thread stopped".to_owned()));
		match response {
			Ok(mut registered) => refused.append(&mut registered),
			Err(why) => {
				for key in keys {
					if !refused.iter().any(|(refused, _)| refused.same(key)) {
						refused.push((key.clone(), why.clone()));
					}
				}
			}
		}
		refused
	}

	/// One command at a time: hear waits for its reply before another
	/// call or Drop. Wake first so a failed wake never queues a replacement.
	fn send(&mut self, command: Command) -> Result<(), String> {
		// SAFETY: the event remains owned for the entire call. No command
		// is posted to a window that the worker may already have destroyed.
		if unsafe { windows_sys::Win32::System::Threading::SetEvent(self.wake.as_raw_handle()) } == 0 {
			return Err(last_error("cannot wake the hotkey thread"));
		}
		self.commands
			.send(command)
			.map_err(|_| "the hotkey thread stopped".into())
	}

	fn registration(&self, key: &Binding) -> Result<Registration, String> {
		let PhysicalKey::Code(code) = key.key else {
			return Err("this key cannot be heard outside the studio".into());
		};
		if code == KeyCode::NumpadEnter {
			return Err("Windows cannot tell keypad Enter from Enter outside the studio".into());
		}
		let vk = if super::layout::relabeled(code) {
			self.layout.code(code)
		} else {
			virtual_key(code, key.modifiers)
		}
		.ok_or("this key cannot be heard outside the studio")?;
		Ok(Registration {
			binding: key.clone(),
			modifiers: modifiers(key.modifiers),
			vk,
		})
	}
}

impl Drop for Native {
	fn drop(&mut self) {
		if let Err(why) = self.send(Command::Quit) {
			tracing::warn!(%why, "cannot stop the hotkey thread");
			return;
		}
		if let Some(thread) = self.thread.take() {
			let _ = thread.join();
		}
	}
}

fn run(
	incoming: Receiver<Command>,
	wake: Arc<OwnedHandle>,
	ready: mpsc::SyncSender<Result<usize, String>>,
	fire: Sender<Binding>,
	api: HotkeyApi,
) {
	use windows_sys::Win32::Foundation::{WAIT_FAILED, WAIT_OBJECT_0};
	use windows_sys::Win32::System::Threading::INFINITE;
	use windows_sys::Win32::UI::WindowsAndMessaging::{
		CreateWindowExW, DispatchMessageW, HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
		PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage, WM_CLOSE, WM_HOTKEY, WM_QUIT, WS_OVERLAPPED,
	};

	let class = [
		b'S' as u16,
		b'T' as u16,
		b'A' as u16,
		b'T' as u16,
		b'I' as u16,
		b'C' as u16,
		0,
	];
	// SAFETY: the built-in STATIC class and a message-only parent create no
	// visible window. The returned handle stays on this thread.
	let hwnd = unsafe {
		CreateWindowExW(
			0,
			class.as_ptr(),
			std::ptr::null(),
			WS_OVERLAPPED,
			0,
			0,
			0,
			0,
			HWND_MESSAGE,
			std::ptr::null_mut(),
			std::ptr::null_mut(),
			std::ptr::null(),
		)
	};
	if hwnd.is_null() {
		let _ = ready.send(Err(last_error("cannot create the hotkey window")));
		return;
	}
	let _ = ready.send(Ok(hwnd as usize));
	let mut registered = HashMap::<i32, Binding>::new();
	let mut next_id = 1;
	let mut message = MSG::default();
	let event = wake.as_raw_handle();
	loop {
		// SAFETY: the single event remains live throughout this wait.
		let result = unsafe { MsgWaitForMultipleObjectsEx(1, &event, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
		match result {
			WAIT_OBJECT_0 => match incoming.recv() {
				Ok(Command::Replace { keys, reply }) => {
					let refused = replace(hwnd, &mut registered, &mut next_id, keys, api);
					let _ = reply.send(refused);
					continue;
				}
				Ok(Command::Quit) | Err(_) => break,
			},
			WAIT_FAILED => {
				tracing::warn!(error = %last_error("MsgWaitForMultipleObjectsEx failed"), "hotkey message loop stopped");
				break;
			}
			_ => {}
		}
		// A system wake need not leave a queued message. Take at most
		// one so commands (including shutdown) cannot be starved.
		// SAFETY: message is valid storage for this thread's queue.
		if unsafe { PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_REMOVE) } == 0 {
			continue;
		}
		// PeekMessageW returns WM_QUIT as an ordinary message. Keep
		// destruction of our window after the unregistration below.
		if message.message == WM_QUIT || (message.hwnd == hwnd && message.message == WM_CLOSE) {
			break;
		}
		match message.message {
			WM_HOTKEY => {
				if let Some(key) = registered.get(&(message.wParam as i32)) {
					let _ = fire.send(key.clone());
				}
			}
			_ => {
				// SAFETY: messages came from this thread's queue.
				unsafe {
					TranslateMessage(&message);
					DispatchMessageW(&message);
				}
			}
		}
	}
	for id in registered.keys().copied() {
		// SAFETY: all IDs were registered on this thread and window.
		let _ = unsafe { (api.unregister)(hwnd, id) };
	}
	// SAFETY: this thread owns the message-only window.
	unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd) };
}

fn replace(
	hwnd: windows_sys::Win32::Foundation::HWND,
	registered: &mut HashMap<i32, Binding>,
	next_id: &mut i32,
	keys: Vec<Registration>,
	api: HotkeyApi,
) -> Vec<(Binding, String)> {
	for id in registered.keys().copied() {
		// SAFETY: each ID belongs to this window and thread.
		if unsafe { (api.unregister)(hwnd, id) } == 0 {
			tracing::warn!(id, error = %last_error("UnregisterHotKey failed"), "cannot unregister a hotkey");
		}
	}
	registered.clear();

	let mut refused = Vec::new();
	for key in keys {
		let Some(id) = fresh_id(next_id, registered) else {
			refused.push((key.binding, "no hotkey IDs available".into()));
			continue;
		};
		// SAFETY: the window, ID, modifiers, and virtual key are all owned by
		// this registration thread and use Win32's documented value ranges.
		if unsafe { (api.register)(hwnd, id, key.modifiers, key.vk) } == 0 {
			let why = if unsafe { windows_sys::Win32::Foundation::GetLastError() }
				== windows_sys::Win32::Foundation::ERROR_HOTKEY_ALREADY_REGISTERED
			{
				"another app holds this key".into()
			} else {
				last_error("RegisterHotKey failed")
			};
			refused.push((key.binding, why));
		} else {
			registered.insert(id, key.binding);
		}
	}
	refused
}

fn fresh_id(next_id: &mut i32, registered: &HashMap<i32, Binding>) -> Option<i32> {
	let start = *next_id;
	loop {
		let id = *next_id;
		*next_id = if id >= MAX_HOTKEY_ID { 0 } else { id + 1 };
		if !registered.contains_key(&id) {
			return Some(id);
		}
		if *next_id == start {
			return None;
		}
	}
}

fn last_error(operation: &str) -> String {
	let error = unsafe { windows_sys::Win32::Foundation::GetLastError() };
	format!("{operation}: {}", io::Error::from_raw_os_error(error as i32))
}

fn modifiers(modifiers: egui::Modifiers) -> u32 {
	use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN};
	MOD_NOREPEAT
		| if modifiers.alt { MOD_ALT } else { 0 }
		| if modifiers.ctrl { MOD_CONTROL } else { 0 }
		| if modifiers.shift { MOD_SHIFT } else { 0 }
		| if modifiers.mac_cmd { MOD_WIN } else { 0 }
}

/// The fixed Win32 virtual key for a physical key whose layout does not
/// relabel it. Letters, digits, and punctuation are resolved through the
/// foreground layout in `layout.rs` instead.
fn virtual_key(key: KeyCode, modifiers: egui::Modifiers) -> Option<u32> {
	Some(match key {
		KeyCode::Backspace => 0x08,
		KeyCode::Tab => 0x09,
		KeyCode::Enter => 0x0d,
		KeyCode::Pause if modifiers.ctrl => 0x03,
		KeyCode::Pause => 0x13,
		KeyCode::CapsLock => 0x14,
		KeyCode::KanaMode => 0x15,
		KeyCode::Convert => 0x1c,
		KeyCode::NonConvert => 0x1d,
		KeyCode::Escape => 0x1b,
		KeyCode::Space => 0x20,
		KeyCode::PageUp => 0x21,
		KeyCode::PageDown => 0x22,
		KeyCode::End => 0x23,
		KeyCode::Home => 0x24,
		KeyCode::Help => 0x2f,
		KeyCode::ArrowLeft => 0x25,
		KeyCode::ArrowUp => 0x26,
		KeyCode::ArrowRight => 0x27,
		KeyCode::ArrowDown => 0x28,
		KeyCode::Select => 0x29,
		KeyCode::PrintScreen => 0x2c,
		KeyCode::Insert => 0x2d,
		KeyCode::Delete => 0x2e,
		KeyCode::ContextMenu => 0x5d,
		KeyCode::Sleep => 0x5f,
		KeyCode::Numpad0 => 0x60,
		KeyCode::Numpad1 => 0x61,
		KeyCode::Numpad2 => 0x62,
		KeyCode::Numpad3 => 0x63,
		KeyCode::Numpad4 => 0x64,
		KeyCode::Numpad5 => 0x65,
		KeyCode::Numpad6 => 0x66,
		KeyCode::Numpad7 => 0x67,
		KeyCode::Numpad8 => 0x68,
		KeyCode::Numpad9 => 0x69,
		KeyCode::NumpadMultiply => 0x6a,
		KeyCode::NumpadAdd => 0x6b,
		KeyCode::NumpadComma => 0x6c,
		KeyCode::NumpadClear => 0x0c,
		KeyCode::NumpadSubtract => 0x6d,
		KeyCode::NumpadDecimal => 0x6e,
		KeyCode::NumpadDivide => 0x6f,
		KeyCode::NumpadEqual => 0x92,
		KeyCode::F1 => 0x70,
		KeyCode::F2 => 0x71,
		KeyCode::F3 => 0x72,
		KeyCode::F4 => 0x73,
		KeyCode::F5 => 0x74,
		KeyCode::F6 => 0x75,
		KeyCode::F7 => 0x76,
		KeyCode::F8 => 0x77,
		KeyCode::F9 => 0x78,
		KeyCode::F10 => 0x79,
		KeyCode::F11 => 0x7a,
		KeyCode::F12 => 0x7b,
		KeyCode::F13 => 0x7c,
		KeyCode::F14 => 0x7d,
		KeyCode::F15 => 0x7e,
		KeyCode::F16 => 0x7f,
		KeyCode::F17 => 0x80,
		KeyCode::F18 => 0x81,
		KeyCode::F19 => 0x82,
		KeyCode::F20 => 0x83,
		KeyCode::F21 => 0x84,
		KeyCode::F22 => 0x85,
		KeyCode::F23 => 0x86,
		KeyCode::F24 => 0x87,
		KeyCode::NumLock => 0x90,
		KeyCode::ScrollLock => 0x91,
		KeyCode::BrowserBack => 0xa6,
		KeyCode::BrowserForward => 0xa7,
		KeyCode::BrowserRefresh => 0xa8,
		KeyCode::BrowserStop => 0xa9,
		KeyCode::BrowserSearch => 0xaa,
		KeyCode::BrowserFavorites => 0xab,
		KeyCode::BrowserHome => 0xac,
		KeyCode::AudioVolumeMute => 0xad,
		KeyCode::AudioVolumeDown => 0xae,
		KeyCode::AudioVolumeUp => 0xaf,
		KeyCode::MediaTrackNext => 0xb0,
		KeyCode::MediaTrackPrevious => 0xb1,
		KeyCode::MediaStop => 0xb2,
		KeyCode::MediaPlayPause => 0xb3,
		KeyCode::LaunchMail => 0xb4,
		KeyCode::MediaSelect => 0xb5,
		KeyCode::LaunchApp1 => 0xb6,
		KeyCode::LaunchApp2 => 0xb7,
		_ => return None,
	})
}

#[cfg(test)]
mod test;
