//! UAC entry point for the per-user Windows installer.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
	let action = std::env::args().nth(1).unwrap_or_default();
	if let Err(e) = moq_studio_vcam::setup(&action, option_env!("STUDIO_VCAM_SHA256")) {
		std::process::exit(e.code().0);
	}
}

#[cfg(not(windows))]
fn main() {}
