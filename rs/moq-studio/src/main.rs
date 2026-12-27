//! Headless MoQ Studio mixer.

// Keep compiling and testing the backend while the program actor and control
// API that drive it are under construction.
#![expect(dead_code, reason = "the headless entry point does not drive the backend yet")]

mod autosave;
mod destinations;
mod engine;
mod feed;
mod guests;
mod health;
mod ladder;
mod mix;
mod probe;
mod record;
mod recording_name;
mod sharing;
mod uplink;

fn main() -> anyhow::Result<()> {
	anyhow::bail!("The headless mixer is not available yet. The desktop app has been retired.")
}
