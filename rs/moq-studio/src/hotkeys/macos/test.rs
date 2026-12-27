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
		name: winit::keyboard::Key::Named(winit::keyboard::NamedKey::F14),
	}
}

#[test]
fn mac_keycodes_are_physical() {
	assert_eq!(mac_key_code(PhysicalKey::Code(KeyCode::KeyA)), Some(0x00));
	assert_eq!(mac_key_code(PhysicalKey::Code(KeyCode::Enter)), Some(0x24));
	assert_eq!(mac_key_code(PhysicalKey::Code(KeyCode::Numpad1)), Some(0x53));
	assert_eq!(mac_key_code(PhysicalKey::Code(KeyCode::CapsLock)), Some(0x39));
	assert_eq!(mac_key_code(PhysicalKey::Code(KeyCode::PrintScreen)), Some(0x69));
	assert_eq!(mac_key_code(PhysicalKey::Code(KeyCode::ContextMenu)), Some(0x6e));
	assert_eq!(mac_key_code(PhysicalKey::Code(KeyCode::NumpadClear)), Some(0x47));
	assert_eq!(
		mac_key_code(PhysicalKey::Unidentified(NativeKeyCode::MacOS(0x3f))),
		Some(0x3f)
	);
	assert_eq!(
		mac_key_code(PhysicalKey::Unidentified(NativeKeyCode::Windows(0x3f))),
		None
	);
	assert_eq!(mac_key_code(PhysicalKey::Code(KeyCode::AudioVolumeUp)), Some(0x48));
	assert_eq!(mac_key_code(PhysicalKey::Code(KeyCode::NumpadComma)), Some(0x5f));
	assert_eq!(mac_key_code(PhysicalKey::Code(KeyCode::F14)), Some(0x6b));
}

#[test]
fn carbon_delivers_current_ids_only() {
	// The test harness runs on worker threads. Exercise the dispatch used
	// by the callback without installing process-wide Carbon handlers.
	let (fire, incoming) = mpsc::channel();
	let first = binding(KeyCode::F14);
	let second = binding(KeyCode::F15);
	let route = Route {
		registered: Mutex::new(HashMap::from([(1, first.clone())])),
		fire,
	};
	let id = |id| EventHotKeyID {
		signature: SIGNATURE,
		id,
	};
	assert_eq!(
		route.deliver(EventHotKeyID { signature: 0, id: 1 }),
		EVENT_NOT_HANDLED_ERR
	);
	assert_eq!(route.deliver(id(1)), NO_ERR);
	assert_eq!(incoming.try_recv().unwrap(), first);
	*route.registered.lock().unwrap() = HashMap::from([(2, second.clone())]);
	assert_eq!(route.deliver(id(1)), EVENT_NOT_HANDLED_ERR);
	assert_eq!(route.deliver(id(2)), NO_ERR);
	assert_eq!(incoming.try_recv().unwrap(), second);
	assert!(incoming.try_recv().is_err());

	let _ = std::panic::catch_unwind(|| {
		let _guard = route.registered.lock().unwrap();
		panic!("poison the registration map");
	});
	assert_eq!(route.deliver(id(2)), EVENT_NOT_HANDLED_ERR);
	assert!(incoming.try_recv().is_err());
}

#[tokio::test]
async fn workers_cannot_install_carbon_handlers() {
	let (fire, _) = mpsc::channel();
	let runtime = tokio::runtime::Handle::current();
	std::thread::spawn(move || {
		assert!(Native::new(&egui::Context::default(), &runtime, fire).is_err());
	})
	.join()
	.unwrap();
}

#[test]
fn carbon_refusal_names_existing_hotkeys() {
	assert_eq!(refusal(EVENT_HOT_KEY_EXISTS_ERR), "another app holds this key");
	assert_eq!(refusal(-1), "the platform refused this key: Carbon status -1");
}
