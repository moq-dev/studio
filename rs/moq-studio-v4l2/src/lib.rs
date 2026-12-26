//! Studio writes I420 frames to an existing v4l2loopback device on Linux.
//!
//! v4l2loopback is a kernel module, so the studio never creates a device; it
//! takes the first one it finds that accepts the picture's size and that none
//! of its other cameras holds.

#![cfg(target_os = "linux")]

use std::collections::BTreeSet;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::Context;
use kodecs_v4l::video::Output;
use moq_video::{I420, Size};

/// The driver name v4l2loopback devices report.
const DRIVER: &str = "v4l2 loopback";

/// I420, which every V4L2 camera reader takes.
const FOURCC: &[u8; 4] = b"YU12";

/// The devices this process's cameras write to. The kernel lets a second
/// writer set the same format, which would show two cameras' pictures in turn.
static HELD: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// A v4l2loopback device held until the camera is dropped.
pub struct Loopback {
	device: kodecs_v4l::Device,
	path: PathBuf,
	size: Size,
}

impl Loopback {
	/// Open the first v4l2loopback device that takes `size` I420 frames and
	/// that no other camera holds.
	pub fn open(size: Size, framerate: u32) -> anyhow::Result<Self> {
		let mut refused = Vec::new();
		// Held across the search, so two cameras opening at once never pick
		// the same device.
		let mut held = HELD.lock().unwrap();
		for path in devices()? {
			let Ok(device) = kodecs_v4l::Device::with_path(&path) else {
				continue;
			};
			match device.query_caps() {
				Ok(caps) if caps.driver == DRIVER => {}
				_ => continue,
			}
			if held.contains(&path) {
				refused.push(format!("{}: another virtual camera holds it", path.display()));
				continue;
			}
			match configure(&device, size, framerate) {
				Ok(()) => {
					held.insert(path.clone());
					return Ok(Self { device, path, size });
				}
				Err(err) => refused.push(format!("{}: {err:#}", path.display())),
			}
		}
		match refused.is_empty() {
			true => anyhow::bail!("no device; load the v4l2loopback module to create one"),
			false => anyhow::bail!("no device takes the picture ({})", refused.join("; ")),
		}
	}

	/// The device path the studio displays and uses as its capture id.
	pub fn name(&self) -> String {
		self.path.display().to_string()
	}

	/// Convert and write one tightly packed RGBA frame to the loopback device.
	pub fn write(&mut self, rgba: &[u8]) -> anyhow::Result<()> {
		let i420 = moq_video::Surface::rgba(rgba, self.size)?.into_i420()?;
		// v4l2loopback takes one frame per write, so a short one would split it.
		let written = self
			.device
			.write(i420.data())
			.with_context(|| format!("writing to {}", self.path.display()))?;
		anyhow::ensure!(
			written == i420.data().len(),
			"{} took {written} of a frame's {} bytes",
			self.path.display(),
			i420.data().len()
		);
		Ok(())
	}
}

impl Drop for Loopback {
	fn drop(&mut self) {
		HELD.lock().unwrap().remove(&self.path);
	}
}

/// Every `/dev/videoN`, in number order.
fn devices() -> anyhow::Result<Vec<PathBuf>> {
	let mut devices: Vec<(u32, PathBuf)> = std::fs::read_dir("/dev")
		.context("listing /dev")?
		.filter_map(|entry| {
			let path = entry.ok()?.path();
			let number = path.file_name()?.to_str()?.strip_prefix("video")?.parse().ok()?;
			Some((number, path))
		})
		.collect();
	devices.sort();
	Ok(devices.into_iter().map(|(_, path)| path).collect())
}

/// Set `device` to take `size` I420 frames at `framerate`, refusing any other
/// layout it answers with.
fn configure(device: &kodecs_v4l::Device, size: Size, framerate: u32) -> anyhow::Result<()> {
	let fourcc = kodecs_v4l::FourCC::new(FOURCC);
	let mut want = kodecs_v4l::Format::new(size.width, size.height, fourcc);
	want.stride = size.width;
	let len = I420::len(size)?;
	want.size = len as u32;
	let set = device.set_format(&want).context("setting the format")?;
	anyhow::ensure!(
		set.width == size.width && set.height == size.height && set.fourcc == fourcc,
		"it took {}x{} {} rather than {size} {}",
		set.width,
		set.height,
		set.fourcc,
		fourcc
	);
	anyhow::ensure!(
		set.stride == size.width && set.size as usize == len,
		"it pads I420 rows to {} bytes",
		set.stride
	);
	device
		.set_params(&kodecs_v4l::video::output::Parameters::with_fps(framerate))
		.context("setting the frame rate")?;
	Ok(())
}

#[cfg(test)]
mod test;
