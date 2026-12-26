//! Check environment handling in a separate process, before GPU setup.
use std::process::Command;

#[test]
fn relay_variables_warn_by_name_and_studio_still_validates_its_own_flags() {
	let output = Command::new(env!("CARGO_BIN_EXE_moq-studio"))
		.env("RUST_LOG", "warn")
		.env("MOQ_LISTEN_TEST", "unrelated-value")
		.env("MOQ_FAILOVER_TOKEN", "private-value")
		.args(["--guest-expiry", "59s"])
		.output()
		.unwrap();
	assert!(!output.status.success());
	let stderr = String::from_utf8_lossy(&output.stderr);
	assert!(stderr.contains("MOQ_LISTEN_TEST") && stderr.contains("--guest-expiry"));
	assert!(!stderr.contains("MOQ_FAILOVER_TOKEN"));
	for bytes in [&output.stdout, &output.stderr] {
		let text = String::from_utf8_lossy(bytes);
		assert!(!text.contains("unrelated-value") && !text.contains("private-value"));
	}
}
