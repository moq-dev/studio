//! System-wide hotkeys through Carbon `RegisterEventHotKey`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Mutex, mpsc::Sender};

use objc2::MainThreadMarker;
use winit::keyboard::{KeyCode, NativeKeyCode, PhysicalKey};

use super::Binding;

type OSStatus = i32;
type UInt32 = u32;
type OptionBits = u32;
type ItemCount = usize;
type ByteCount = usize;
type EventKind = u32;
type EventParamName = u32;
type EventParamType = u32;
type EventHotKeyRef = *mut OpaqueEventHotKeyRef;
type EventRef = *mut OpaqueEventRef;
type EventHandlerRef = *mut OpaqueEventHandlerRef;
type EventTargetRef = *mut OpaqueEventTargetRef;
type EventHandlerCallRef = *mut OpaqueEventHandlerCallRef;

#[repr(C)]
struct OpaqueEventHotKeyRef {
	_unused: [u8; 0],
}
#[repr(C)]
struct OpaqueEventRef {
	_unused: [u8; 0],
}
#[repr(C)]
struct OpaqueEventHandlerRef {
	_unused: [u8; 0],
}
#[repr(C)]
struct OpaqueEventTargetRef {
	_unused: [u8; 0],
}
#[repr(C)]
struct OpaqueEventHandlerCallRef {
	_unused: [u8; 0],
}

type EventHandlerUPP = Option<unsafe extern "C" fn(EventHandlerCallRef, EventRef, *mut c_void) -> OSStatus>;

#[repr(C, packed(2))]
#[derive(Clone, Copy)]
struct EventHotKeyID {
	signature: UInt32,
	id: UInt32,
}

#[repr(C, packed(2))]
struct EventTypeSpec {
	event_class: UInt32,
	event_kind: EventKind,
}

const K_EVENT_CLASS_KEYBOARD: UInt32 = u32::from_be_bytes(*b"keyb");
const K_EVENT_HOT_KEY_PRESSED: EventKind = 5;
const K_EVENT_PARAM_DIRECT_OBJECT: EventParamName = u32::from_be_bytes(*b"----");
const TYPE_EVENT_HOT_KEY_ID: EventParamType = u32::from_be_bytes(*b"hkid");
const NO_ERR: OSStatus = 0;
const EVENT_NOT_HANDLED_ERR: OSStatus = -9874;
const EVENT_HOT_KEY_EXISTS_ERR: OSStatus = -9878;
const SIGNATURE: UInt32 = u32::from_be_bytes(*b"moqs");

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
	fn GetApplicationEventTarget() -> EventTargetRef;
	fn InstallEventHandler(
		target: EventTargetRef,
		handler: EventHandlerUPP,
		num_types: ItemCount,
		types: *const EventTypeSpec,
		user_data: *mut c_void,
		out_ref: *mut EventHandlerRef,
	) -> OSStatus;
	fn RemoveEventHandler(handler: EventHandlerRef) -> OSStatus;
	fn RegisterEventHotKey(
		key_code: UInt32,
		modifiers: UInt32,
		id: EventHotKeyID,
		target: EventTargetRef,
		options: OptionBits,
		out_ref: *mut EventHotKeyRef,
	) -> OSStatus;
	fn UnregisterEventHotKey(hotkey: EventHotKeyRef) -> OSStatus;
	fn GetEventParameter(
		event: EventRef,
		name: EventParamName,
		desired_type: EventParamType,
		actual_type: *mut EventParamType,
		buffer_size: ByteCount,
		actual_size: *mut ByteCount,
		data: *mut c_void,
	) -> OSStatus;
}

struct Route {
	registered: Mutex<HashMap<u32, Binding>>,
	fire: Sender<Binding>,
}

/// The system's hotkeys, with a Carbon event handler owned by this instance.
pub struct Native {
	handler: EventHandlerRef,
	// Only the main thread can install the handler or touch its registrations.
	_main: MainThreadMarker,
	route: *mut Route,
	held: Vec<(u32, EventHotKeyRef)>,
	next_id: u32,
}

impl Native {
	/// Install the Carbon handler and send each pressed key to `fire`.
	pub fn new(ctx: &egui::Context, runtime: &tokio::runtime::Handle, fire: Sender<Binding>) -> Result<Self, String> {
		let _ = (ctx, runtime);
		let main = MainThreadMarker::new().ok_or("Carbon hotkeys require the main thread")?;
		let route = Box::into_raw(Box::new(Route {
			registered: Mutex::new(HashMap::new()),
			fire,
		}));
		let event_type = EventTypeSpec {
			event_class: K_EVENT_CLASS_KEYBOARD,
			event_kind: K_EVENT_HOT_KEY_PRESSED,
		};
		let mut handler = ptr::null_mut();
		// SAFETY: Carbon copies the event specification and retains the route
		// pointer until the handler is removed in `Drop`.
		let status = unsafe {
			InstallEventHandler(
				GetApplicationEventTarget(),
				Some(deliver),
				1,
				&event_type,
				route.cast(),
				&mut handler,
			)
		};
		if status != NO_ERR {
			// SAFETY: the failed install did not retain the route.
			unsafe { drop(Box::from_raw(route)) };
			return Err(format!("Carbon InstallEventHandler failed with status {status}"));
		}
		Ok(Self {
			_main: main,
			handler,
			route,
			held: Vec::new(),
			next_id: 1,
		})
	}

	fn fresh_id(&mut self) -> u32 {
		loop {
			let id = self.next_id;
			self.next_id = self.next_id.wrapping_add(1).max(1);
			if !self.held.iter().any(|(held, _)| *held == id) {
				return id;
			}
		}
	}

	/// Register `keys` in place of the keys registered now, returning why the
	/// system refused each it would not hear.
	pub fn hear(&mut self, keys: &[Binding]) -> Vec<(Binding, String)> {
		for (_, hotkey) in self.held.drain(..) {
			// SAFETY: every reference was returned by Carbon for this handler.
			if unsafe { UnregisterEventHotKey(hotkey) } != NO_ERR {
				tracing::warn!("cannot unregister a macOS hotkey");
			}
		}
		// SAFETY: the allocation lives until removal in Drop. Both this
		// method and the callback only take shared references to it.
		let route = unsafe { &*self.route };
		route.registered.lock().unwrap().clear();

		let mut refused = Vec::new();
		for key in keys {
			let Some(key_code) = mac_key_code(key.key) else {
				refused.push((key.clone(), "this key cannot be heard outside the studio".into()));
				continue;
			};
			let id = self.fresh_id();
			let mut hotkey = ptr::null_mut();
			// SAFETY: Native is bound to the main thread and hotkey is a
			// writable out parameter for the application target.
			let status = unsafe {
				RegisterEventHotKey(
					key_code,
					modifiers(key.modifiers),
					EventHotKeyID {
						signature: SIGNATURE,
						id,
					},
					GetApplicationEventTarget(),
					0,
					&mut hotkey,
				)
			};
			if status != NO_ERR {
				refused.push((key.clone(), refusal(status)));
				continue;
			}
			route.registered.lock().unwrap().insert(id, key.clone());
			self.held.push((id, hotkey));
		}
		refused
	}
}

fn refusal(status: OSStatus) -> String {
	if status == EVENT_HOT_KEY_EXISTS_ERR {
		"another app holds this key".into()
	} else {
		format!("the platform refused this key: Carbon status {status}")
	}
}

impl Drop for Native {
	fn drop(&mut self) {
		for (_, hotkey) in self.held.drain(..) {
			// SAFETY: every reference was returned by Carbon for this handler.
			let _ = unsafe { UnregisterEventHotKey(hotkey) };
		}
		// SAFETY: this is the installed handler, still on the main thread.
		let status = unsafe { RemoveEventHandler(self.handler) };
		if status == NO_ERR {
			// SAFETY: Carbon can no longer call us. Reclaim the allocation once.
			unsafe { drop(Box::from_raw(self.route)) };
		} else {
			// Carbon may still hold the pointer. Leave it live but inert.
			// SAFETY: we have not reclaimed the allocation.
			let route = unsafe { &*self.route };
			route.registered.lock().unwrap_or_else(|err| err.into_inner()).clear();
			tracing::warn!(status, "cannot remove the macOS hotkey handler");
		}
	}
}

unsafe extern "C" fn deliver(
	_handler_call_ref: EventHandlerCallRef,
	event: EventRef,
	user_data: *mut c_void,
) -> OSStatus {
	if event.is_null() || user_data.is_null() || MainThreadMarker::new().is_none() {
		return EVENT_NOT_HANDLED_ERR;
	}
	let mut id = EventHotKeyID { signature: 0, id: 0 };
	let mut actual_type = 0;
	let mut actual_size = 0;
	// SAFETY: Carbon supplies the event and the output buffer is a valid
	// `EventHotKeyID` with the documented size and type.
	let status = unsafe {
		GetEventParameter(
			event,
			K_EVENT_PARAM_DIRECT_OBJECT,
			TYPE_EVENT_HOT_KEY_ID,
			&mut actual_type,
			std::mem::size_of::<EventHotKeyID>(),
			&mut actual_size,
			&mut id as *mut EventHotKeyID as *mut c_void,
		)
	};
	if status != NO_ERR || actual_type != TYPE_EVENT_HOT_KEY_ID || actual_size != std::mem::size_of::<EventHotKeyID>() {
		return EVENT_NOT_HANDLED_ERR;
	}
	// SAFETY: the allocation outlives the handler. Delivery and removal
	// are synchronous on the same main thread.
	unsafe { &*user_data.cast::<Route>() }.deliver(id)
}

impl Route {
	fn deliver(&self, id: EventHotKeyID) -> OSStatus {
		if id.signature != SIGNATURE {
			return EVENT_NOT_HANDLED_ERR;
		}
		let key_id = id.id;
		let Ok(registered) = self.registered.lock() else {
			return EVENT_NOT_HANDLED_ERR;
		};
		let Some(key) = registered.get(&key_id).cloned() else {
			return EVENT_NOT_HANDLED_ERR;
		};
		drop(registered);
		let _ = self.fire.send(key);
		NO_ERR
	}
}

fn modifiers(modifiers: egui::Modifiers) -> u32 {
	const SHIFT_KEY: u32 = 1 << 9;
	const OPTION_KEY: u32 = 1 << 11;
	const CONTROL_KEY: u32 = 1 << 12;
	const CMD_KEY: u32 = 1 << 8;
	(if modifiers.shift { SHIFT_KEY } else { 0 })
		| if modifiers.alt { OPTION_KEY } else { 0 }
		| if modifiers.ctrl { CONTROL_KEY } else { 0 }
		| if modifiers.mac_cmd { CMD_KEY } else { 0 }
}

/// The physical macOS keycode (`kVK_*`) for a winit physical key. This is the
/// Carbon table used by `RegisterEventHotKey`, independent of keyboard layout.
fn mac_key_code(key: PhysicalKey) -> Option<u32> {
	Some(match key {
		PhysicalKey::Code(KeyCode::KeyA) => 0x00,
		PhysicalKey::Code(KeyCode::KeyS) => 0x01,
		PhysicalKey::Code(KeyCode::KeyD) => 0x02,
		PhysicalKey::Code(KeyCode::KeyF) => 0x03,
		PhysicalKey::Code(KeyCode::KeyH) => 0x04,
		PhysicalKey::Code(KeyCode::KeyG) => 0x05,
		PhysicalKey::Code(KeyCode::KeyZ) => 0x06,
		PhysicalKey::Code(KeyCode::KeyX) => 0x07,
		PhysicalKey::Code(KeyCode::KeyC) => 0x08,
		PhysicalKey::Code(KeyCode::KeyV) => 0x09,
		PhysicalKey::Code(KeyCode::IntlBackslash) => 0x0a,
		PhysicalKey::Code(KeyCode::KeyB) => 0x0b,
		PhysicalKey::Code(KeyCode::KeyQ) => 0x0c,
		PhysicalKey::Code(KeyCode::KeyW) => 0x0d,
		PhysicalKey::Code(KeyCode::KeyE) => 0x0e,
		PhysicalKey::Code(KeyCode::KeyR) => 0x0f,
		PhysicalKey::Code(KeyCode::KeyY) => 0x10,
		PhysicalKey::Code(KeyCode::KeyT) => 0x11,
		PhysicalKey::Code(KeyCode::Digit1) => 0x12,
		PhysicalKey::Code(KeyCode::Digit2) => 0x13,
		PhysicalKey::Code(KeyCode::Digit3) => 0x14,
		PhysicalKey::Code(KeyCode::Digit4) => 0x15,
		PhysicalKey::Code(KeyCode::Digit6) => 0x16,
		PhysicalKey::Code(KeyCode::Digit5) => 0x17,
		PhysicalKey::Code(KeyCode::Equal) => 0x18,
		PhysicalKey::Code(KeyCode::Digit9) => 0x19,
		PhysicalKey::Code(KeyCode::Digit7) => 0x1a,
		PhysicalKey::Code(KeyCode::Minus) => 0x1b,
		PhysicalKey::Code(KeyCode::Digit8) => 0x1c,
		PhysicalKey::Code(KeyCode::Digit0) => 0x1d,
		PhysicalKey::Code(KeyCode::BracketRight) => 0x1e,
		PhysicalKey::Code(KeyCode::KeyO) => 0x1f,
		PhysicalKey::Code(KeyCode::KeyU) => 0x20,
		PhysicalKey::Code(KeyCode::BracketLeft) => 0x21,
		PhysicalKey::Code(KeyCode::KeyI) => 0x22,
		PhysicalKey::Code(KeyCode::KeyP) => 0x23,
		PhysicalKey::Code(KeyCode::Enter) => 0x24,
		PhysicalKey::Code(KeyCode::KeyL) => 0x25,
		PhysicalKey::Code(KeyCode::KeyJ) => 0x26,
		PhysicalKey::Code(KeyCode::Quote) => 0x27,
		PhysicalKey::Code(KeyCode::KeyK) => 0x28,
		PhysicalKey::Code(KeyCode::Semicolon) => 0x29,
		PhysicalKey::Code(KeyCode::Backslash) => 0x2a,
		PhysicalKey::Code(KeyCode::Comma) => 0x2b,
		PhysicalKey::Code(KeyCode::Slash) => 0x2c,
		PhysicalKey::Code(KeyCode::KeyN) => 0x2d,
		PhysicalKey::Code(KeyCode::KeyM) => 0x2e,
		PhysicalKey::Code(KeyCode::Period) => 0x2f,
		PhysicalKey::Code(KeyCode::Tab) => 0x30,
		PhysicalKey::Code(KeyCode::Space) => 0x31,
		PhysicalKey::Code(KeyCode::Backquote) => 0x32,
		PhysicalKey::Code(KeyCode::Backspace) => 0x33,
		PhysicalKey::Code(KeyCode::Escape) => 0x35,
		PhysicalKey::Code(KeyCode::F17) => 0x40,
		PhysicalKey::Code(KeyCode::NumpadDecimal) => 0x41,
		PhysicalKey::Code(KeyCode::NumpadMultiply) => 0x43,
		PhysicalKey::Code(KeyCode::NumpadAdd) => 0x45,
		PhysicalKey::Code(KeyCode::NumLock | KeyCode::NumpadClear) => 0x47,
		PhysicalKey::Code(KeyCode::AudioVolumeUp) => 0x48,
		PhysicalKey::Code(KeyCode::AudioVolumeDown) => 0x49,
		PhysicalKey::Code(KeyCode::AudioVolumeMute) => 0x4a,
		PhysicalKey::Code(KeyCode::NumpadDivide) => 0x4b,
		PhysicalKey::Code(KeyCode::NumpadEnter) => 0x4c,
		PhysicalKey::Code(KeyCode::NumpadSubtract) => 0x4e,
		PhysicalKey::Code(KeyCode::F18) => 0x4f,
		PhysicalKey::Code(KeyCode::F19) => 0x50,
		PhysicalKey::Code(KeyCode::NumpadEqual) => 0x51,
		PhysicalKey::Code(KeyCode::Numpad0) => 0x52,
		PhysicalKey::Code(KeyCode::Numpad1) => 0x53,
		PhysicalKey::Code(KeyCode::Numpad2) => 0x54,
		PhysicalKey::Code(KeyCode::Numpad3) => 0x55,
		PhysicalKey::Code(KeyCode::Numpad4) => 0x56,
		PhysicalKey::Code(KeyCode::Numpad5) => 0x57,
		PhysicalKey::Code(KeyCode::Numpad6) => 0x58,
		PhysicalKey::Code(KeyCode::Numpad7) => 0x59,
		PhysicalKey::Code(KeyCode::F20) => 0x5a,
		PhysicalKey::Code(KeyCode::Numpad8) => 0x5b,
		PhysicalKey::Code(KeyCode::Numpad9) => 0x5c,
		PhysicalKey::Code(KeyCode::IntlYen) => 0x5d,
		PhysicalKey::Code(KeyCode::IntlRo) => 0x5e,
		PhysicalKey::Code(KeyCode::NumpadComma) => 0x5f,
		PhysicalKey::Code(KeyCode::F5) => 0x60,
		PhysicalKey::Code(KeyCode::F6) => 0x61,
		PhysicalKey::Code(KeyCode::F7) => 0x62,
		PhysicalKey::Code(KeyCode::F3) => 0x63,
		PhysicalKey::Code(KeyCode::F8) => 0x64,
		PhysicalKey::Code(KeyCode::F9) => 0x65,
		PhysicalKey::Code(KeyCode::Lang1) => 0x68,
		PhysicalKey::Code(KeyCode::F13 | KeyCode::PrintScreen) => 0x69,
		PhysicalKey::Code(KeyCode::F16) => 0x6a,
		PhysicalKey::Code(KeyCode::F14) => 0x6b,
		PhysicalKey::Code(KeyCode::Lang2) => 0x66,
		PhysicalKey::Code(KeyCode::F11) => 0x67,
		PhysicalKey::Code(KeyCode::F10) => 0x6d,
		PhysicalKey::Code(KeyCode::ContextMenu) => 0x6e,
		PhysicalKey::Code(KeyCode::F12) => 0x6f,
		PhysicalKey::Code(KeyCode::F15) => 0x71,
		PhysicalKey::Code(KeyCode::Insert) => 0x72,
		PhysicalKey::Code(KeyCode::Help) => 0x72,
		PhysicalKey::Code(KeyCode::Home) => 0x73,
		PhysicalKey::Code(KeyCode::PageUp) => 0x74,
		PhysicalKey::Code(KeyCode::Delete) => 0x75,
		PhysicalKey::Code(KeyCode::F4) => 0x76,
		PhysicalKey::Code(KeyCode::End) => 0x77,
		PhysicalKey::Code(KeyCode::F2) => 0x78,
		PhysicalKey::Code(KeyCode::PageDown) => 0x79,
		PhysicalKey::Code(KeyCode::F1) => 0x7a,
		PhysicalKey::Code(KeyCode::ArrowLeft) => 0x7b,
		PhysicalKey::Code(KeyCode::ArrowRight) => 0x7c,
		PhysicalKey::Code(KeyCode::ArrowDown) => 0x7d,
		PhysicalKey::Code(KeyCode::ArrowUp) => 0x7e,
		PhysicalKey::Code(KeyCode::CapsLock) => 0x39,
		PhysicalKey::Unidentified(NativeKeyCode::MacOS(code)) => u32::from(code),
		_ => return None,
	})
}

#[cfg(test)]
mod test;
