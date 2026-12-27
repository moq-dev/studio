//! A supervisor must not mistake the placeholder binary for a working mixer.
use std::process::Command;

#[test]
fn reports_the_retirement_without_opening_a_window() {
	let output = Command::new(env!("CARGO_BIN_EXE_moq-studio"))
		.args(["--control", "studio.sock"])
		.output()
		.unwrap();
	assert!(!output.status.success());
	assert!(String::from_utf8_lossy(&output.stderr).contains("headless mixer is not available yet"));
}
