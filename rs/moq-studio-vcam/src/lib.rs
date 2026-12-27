//! Windows 11 Media Foundation software-camera source.
//!
//! The crate is both the small native bridge Studio calls and a `cdylib` that
//! Windows Frame Server loads through COM. Frames cross that process boundary
//! as named DXGI textures. No camera frame is copied through a CPU buffer.

#[cfg(not(windows))]
pub fn available() -> bool {
	false
}

#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use windows::*;
