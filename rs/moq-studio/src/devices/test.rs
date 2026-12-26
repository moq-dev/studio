use super::*;

/// Each pane as macOS names it, which opens System Settings nowhere useful if
/// misspelled.
#[test]
fn each_permission_opens_its_own_pane() {
	let pane = |name| format!("x-apple.systempreferences:com.apple.preference.security?Privacy_{name}");
	assert_eq!(Privacy::Screen.pane(), pane("ScreenCapture"));
	assert_eq!(Privacy::Camera.pane(), pane("Camera"));
	assert_eq!(Privacy::Microphone.pane(), pane("Microphone"));
}

/// Only Screen Recording is asked for from here, once; a refusal of any of
/// them is undone in System Settings, and Screen Recording's only takes
/// effect in a studio opened again.
#[test]
fn a_refusal_leads_to_system_settings() {
	assert_eq!(Privacy::Screen.remedy(false).0, "Allow Screen Recording");
	for privacy in [Privacy::Screen, Privacy::Camera, Privacy::Microphone] {
		let (button, why) = privacy.remedy(true);
		assert_eq!(button, "Open System Settings", "{privacy:?}");
		assert_eq!(why.contains("quit and reopen"), privacy == Privacy::Screen, "{why}");
	}
	assert_eq!(Privacy::Camera.remedy(false), Privacy::Camera.remedy(true));
}

/// Without Screen Recording, displays and windows fail without being listed,
/// which would have macOS ask for it.
#[cfg(all(target_os = "macos", feature = "capture"))]
#[test]
fn a_withheld_screen_is_never_listed() {
	let (displays, windows) = pollster::block_on(screens(&[Privacy::Screen]));
	assert_eq!(displays.unwrap_err(), "macOS has not allowed Screen Recording");
	assert_eq!(windows.unwrap_err(), "macOS has not allowed Screen Recording");
}
