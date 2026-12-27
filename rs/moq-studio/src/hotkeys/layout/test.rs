use super::*;

#[test]
fn loss_of_foreground_layout_never_drops_or_reverts_a_binding() {
	let mut layout = Foreground {
		seen: std::sync::Arc::new(0x0411.into()),
		used: 0x0411,
	};
	assert!(!observe(&layout.seen, 0));
	assert!(!layout.moved());
	assert!(observe(&layout.seen, 0x0409));
	assert!(!observe(&layout.seen, 0));
	assert!(layout.moved());
	layout.follow();
	assert_eq!(layout.used, 0x0409);
	assert!(!observe(&layout.seen, 0x0409));
	assert!(!layout.moved());
}

/// Some of Microsoft's German layout (kbdgr.h), by scancode: Z and Y
/// swap, `#` is VK_OEM_2, and ö is VK_OEM_3. The digit row keeps US
/// virtual keys.
fn german_vk(scancode: u32) -> u32 {
	match scancode {
		0x08 => 0x37,
		0x15 => 0x5a,
		0x2c => 0x59,
		0x2b => 0xbf,
		0x27 => 0xc0,
		other => panic!("no German virtual key for {other:#x} in this test"),
	}
}

#[test]
fn windows_registers_what_the_layout_puts_there() {
	let windows = german_vk;
	// Shift+7 types `/` on German, which is Shift and VK_7, not VK_OEM_2.
	assert_eq!(windows(0x08), 0x37);
	// The key a US keyboard has Y on.
	assert_eq!(windows(0x15), 0x5a);
	assert_eq!(windows(0x2b), 0xbf);
	assert_eq!(windows(0x27), 0xc0);
	// The keypad keeps its virtual keys whatever the layout.
	assert!(relabeled(KeyCode::Digit1));
	assert!(!relabeled(KeyCode::Numpad1));
}
