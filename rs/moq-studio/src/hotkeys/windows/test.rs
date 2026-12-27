use super::*;
use std::sync::mpsc;

fn binding(code: KeyCode) -> Binding {
	Binding {
		modifiers: egui::Modifiers {
			alt: true,
			ctrl: true,
			shift: true,
			mac_cmd: true,
			command: true,
		},
		key: PhysicalKey::Code(code),
		name: winit::keyboard::Key::Named(winit::keyboard::NamedKey::F24),
	}
}

unsafe extern "system" fn register_hotkey(
	_hwnd: windows_sys::Win32::Foundation::HWND,
	_id: i32,
	_modifiers: u32,
	_vk: u32,
) -> i32 {
	1
}

unsafe extern "system" fn unregister_hotkey(_hwnd: windows_sys::Win32::Foundation::HWND, _id: i32) -> i32 {
	1
}

fn test_api() -> HotkeyApi {
	HotkeyApi {
		register: register_hotkey,
		unregister: unregister_hotkey,
	}
}

fn post_hotkey(hwnd: usize, id: i32) -> i32 {
	unsafe {
		windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
			hwnd as _,
			windows_sys::Win32::UI::WindowsAndMessaging::WM_HOTKEY,
			id as _,
			0,
		)
	}
}

#[test]
fn fixed_keys_use_win32_virtual_keys() {
	assert_eq!(virtual_key(KeyCode::Numpad1, egui::Modifiers::NONE), Some(0x61));
	assert_eq!(virtual_key(KeyCode::NumpadEqual, egui::Modifiers::NONE), Some(0x92));
	assert_eq!(virtual_key(KeyCode::F12, egui::Modifiers::NONE), Some(0x7b));
	assert_eq!(virtual_key(KeyCode::Help, egui::Modifiers::NONE), Some(0x2f));
	assert_eq!(virtual_key(KeyCode::Pause, egui::Modifiers::CTRL), Some(0x03));
}

#[test]
fn ids_wrap_without_reusing_active_keys() {
	let mut next = MAX_HOTKEY_ID;
	let mut registered = HashMap::new();
	assert_eq!(fresh_id(&mut next, &registered), Some(MAX_HOTKEY_ID));
	registered.insert(MAX_HOTKEY_ID, binding(KeyCode::F24));
	assert_eq!(fresh_id(&mut next, &registered), Some(0));
}

#[test]
fn win32_delivers_current_ids_only() {
	let runtime = tokio::runtime::Runtime::new().unwrap();
	let (fire, incoming) = mpsc::channel();
	let context = egui::Context::default();
	let mut native = Native::with_api(&context, runtime.handle(), fire, test_api()).unwrap();
	let hwnd = native.hwnd;
	let first = binding(KeyCode::F24);
	let refused = native.hear(std::slice::from_ref(&first));
	assert!(refused.is_empty(), "{refused:?}");
	assert_ne!(post_hotkey(hwnd, 1), 0);
	assert_eq!(incoming.recv().unwrap(), first);

	let second = binding(KeyCode::F23);
	assert!(native.hear(std::slice::from_ref(&second)).is_empty());
	assert_ne!(post_hotkey(hwnd, 1), 0);
	assert_ne!(post_hotkey(hwnd, 2), 0);
	assert_eq!(incoming.recv().unwrap(), second);
	assert!(incoming.try_recv().is_err());

	drop(native);
	assert_eq!(incoming.try_recv(), Err(mpsc::TryRecvError::Disconnected));
}

#[test]
fn stopped_worker_refuses_replacement_and_closes() {
	use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

	let runtime = tokio::runtime::Runtime::new().unwrap();
	let (fire, _) = mpsc::channel();
	let mut native = Native::with_api(&egui::Context::default(), runtime.handle(), fire, test_api()).unwrap();
	// SAFETY: the worker has signalled it created the test window.
	assert_ne!(unsafe { PostMessageW(native.hwnd as _, WM_CLOSE, 0, 0) }, 0);
	native.thread.take().unwrap().join().unwrap();
	let key = binding(KeyCode::F23);
	assert_eq!(
		native.hear(std::slice::from_ref(&key)),
		[(key, "the hotkey thread stopped".into())]
	);
}
