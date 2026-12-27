use super::*;

#[test]
fn the_record_button_adds_hours_only_when_needed() {
	assert_eq!(recording_clock(Duration::from_secs(8)), "0:08");
	assert_eq!(recording_clock(Duration::from_secs(52 * 60 + 10)), "52:10");
	assert_eq!(recording_clock(Duration::from_secs(2 * 3600 + 10 * 60 + 44)), "2:10:44");
}

/// macOS hides its window buttons in full screen, so the bar starts at the
/// window's edge there, and wherever it has none.
#[test]
fn only_window_buttons_shown_take_room() {
	assert_eq!(traffic_lights(true, false), TRAFFIC_LIGHTS);
	assert_eq!(traffic_lights(true, true), 0.0);
	assert_eq!(traffic_lights(false, false), 0.0);
	assert_eq!(traffic_lights(false, true), 0.0);
}
