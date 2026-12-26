use super::*;

/// macOS hides its window buttons in full screen, so the bar starts at the
/// window's edge there, and wherever it has none.
#[test]
fn only_window_buttons_shown_take_room() {
	assert_eq!(traffic_lights(true, false), TRAFFIC_LIGHTS);
	assert_eq!(traffic_lights(true, true), 0.0);
	assert_eq!(traffic_lights(false, false), 0.0);
	assert_eq!(traffic_lights(false, true), 0.0);
}
