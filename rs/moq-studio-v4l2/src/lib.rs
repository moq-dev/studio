//! Studio writes I420 frames to an existing v4l2loopback device on Linux.
//!
//! v4l2loopback is a kernel module, so the studio never creates a device; it
//! takes the first one it finds that accepts the program's size.

#![cfg(target_os = "linux")]

use std::io::Write;
use std::path::PathBuf;

use anyhow::Context;
use kodecs_v4l::video::Output;
use kodecs_v4l::{sys, v4l2};
use moq_video::color::{Matrix, Range};
use moq_video::{Color, I420, Size};
use yuv::{BufferStoreMut, YuvConversionMode, YuvPlanarImageMut, YuvRange, YuvStandardMatrix};

/// The driver name v4l2loopback devices report.
const DRIVER: &str = "v4l2 loopback";

/// I420, which every V4L2 camera reader takes.
const FOURCC: &[u8; 4] = b"YU12";

/// A v4l2loopback device held until the camera is dropped.
pub struct Loopback {
	device: kodecs_v4l::Device,
	path: PathBuf,
	size: Size,
	/// Reused tightly packed I420 output. Conversion writes into this ring slot
	/// before the complete frame is handed to v4l2loopback.
	i420: Vec<u8>,
}

impl Loopback {
	/// Open the first v4l2loopback device that takes `size` I420 frames.
	pub fn open(size: Size, framerate: u32) -> anyhow::Result<Self> {
		let mut refused = Vec::new();
		for path in devices()? {
			let Ok(device) = kodecs_v4l::Device::with_path(&path) else {
				continue;
			};
			match device.query_caps() {
				Ok(caps) if caps.driver == DRIVER => {}
				_ => continue,
			}
			match configure(&device, size, framerate) {
				Ok(()) => {
					return Ok(Self {
						device,
						path,
						size,
						i420: vec![0; I420::len(size)?],
					});
				}
				Err(err) => refused.push(format!("{}: {err:#}", path.display())),
			}
		}
		match refused.is_empty() {
			true => anyhow::bail!("no device; load it with `sudo modprobe v4l2loopback exclusive_caps=1`"),
			false => anyhow::bail!("no device takes the picture ({})", refused.join("; ")),
		}
	}

	/// The device path the studio displays and uses as its capture id.
	pub fn name(&self) -> String {
		self.path.display().to_string()
	}

	/// Convert and write one tightly packed RGBA frame to the loopback device.
	pub fn write(&mut self, rgba: &[u8]) -> anyhow::Result<()> {
		convert_rgba_to_i420(rgba, self.size, &mut self.i420)?;
		// v4l2loopback takes one frame per write, so a short one would split it.
		let written = self
			.device
			.write(&self.i420)
			.with_context(|| format!("writing to {}", self.path.display()))?;
		anyhow::ensure!(
			written == self.i420.len(),
			"{} took {written} of a frame's {} bytes",
			self.path.display(),
			self.i420.len()
		);
		Ok(())
	}
}

/// Convert directly into the loopback's persistent I420 ring slot. This keeps
/// the SIMD conversion from allocating the temporary `Surface` and output
/// vector that the generic `Surface::rgba(...).into_i420()` path creates.
fn convert_rgba_to_i420(rgba: &[u8], size: Size, target: &mut [u8]) -> anyhow::Result<()> {
	let required = (size.width as usize)
		.checked_mul(size.height as usize)
		.and_then(|pixels| pixels.checked_mul(4))
		.context("RGBA picture is too large")?;
	anyhow::ensure!(
		rgba.len() >= required,
		"RGBA picture has {} bytes, need {required}",
		rgba.len()
	);
	anyhow::ensure!(target.len() == I420::len(size)?, "I420 ring has the wrong size");
	let color = Color::infer(size);
	let range = match color.range {
		Range::Limited => YuvRange::Limited,
		Range::Full => YuvRange::Full,
	};
	let matrix = match color.matrix {
		Matrix::Bt601 => YuvStandardMatrix::Bt601,
		Matrix::Bt709 => YuvStandardMatrix::Bt709,
		Matrix::Bt2020 => YuvStandardMatrix::Bt2020,
		matrix => anyhow::bail!("unsupported I420 matrix {matrix:?}"),
	};
	let luma = size.width as usize * size.height as usize;
	let (y, chroma) = target.split_at_mut(luma);
	let (u, v) = chroma.split_at_mut(luma / 4);
	let mut planar = YuvPlanarImageMut {
		y_plane: BufferStoreMut::Borrowed(y),
		y_stride: size.width,
		u_plane: BufferStoreMut::Borrowed(u),
		u_stride: size.width / 2,
		v_plane: BufferStoreMut::Borrowed(v),
		v_stride: size.width / 2,
		width: size.width,
		height: size.height,
	};
	yuv::rgba_to_yuv420(
		&mut planar,
		rgba,
		size.width * 4,
		range,
		matrix,
		YuvConversionMode::Balanced,
	)
	.map_err(|error| anyhow::anyhow!("RGBA to I420: {error}"))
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

/// Single-planar V4L2 needs PRIV_MAGIC for the extended fields, including
/// the YCbCr encoding that kodecs_v4l::Format leaves out. Surface::rgba
/// selects the same color description for this size.
fn format(size: Size) -> anyhow::Result<sys::v4l2_pix_format> {
	let (colorspace, encoding) = match Color::infer(size) {
		Color::BT601 => (
			sys::v4l2_colorspace_V4L2_COLORSPACE_SMPTE170M,
			sys::v4l2_ycbcr_encoding_V4L2_YCBCR_ENC_601,
		),
		Color::BT709 => (
			sys::v4l2_colorspace_V4L2_COLORSPACE_REC709,
			sys::v4l2_ycbcr_encoding_V4L2_YCBCR_ENC_709,
		),
		color => anyhow::bail!("unsupported I420 color {color:?}"),
	};
	let mut pix: sys::v4l2_pix_format =
		kodecs_v4l::Format::new(size.width, size.height, kodecs_v4l::FourCC::new(FOURCC)).into();
	pix.bytesperline = size.width;
	pix.sizeimage = I420::len(size)?.try_into()?;
	pix.colorspace = colorspace;
	pix.priv_ = sys::V4L2_PIX_FMT_PRIV_MAGIC;
	pix.__bindgen_anon_1.ycbcr_enc = encoding;
	pix.quantization = sys::v4l2_quantization_V4L2_QUANTIZATION_LIM_RANGE;
	pix.xfer_func = sys::v4l2_xfer_func_V4L2_XFER_FUNC_709;
	Ok(pix)
}

/// Whether `a` and `b` describe their colors alike.
fn same_color(a: &sys::v4l2_pix_format, b: &sys::v4l2_pix_format) -> bool {
	// SAFETY: every field of the union is a u32.
	let encoding = |pix: &sys::v4l2_pix_format| unsafe { pix.__bindgen_anon_1.ycbcr_enc };
	(a.colorspace, encoding(a), a.quantization, a.xfer_func) == (b.colorspace, encoding(b), b.quantization, b.xfer_func)
}

/// Pass `pix` through the format ioctl `request`, and return the driver's answer.
fn pixels(
	device: &kodecs_v4l::Device,
	request: v4l2::vidioc::_IOC_TYPE,
	kind: kodecs_v4l::buffer::Type,
	pix: sys::v4l2_pix_format,
) -> std::io::Result<sys::v4l2_pix_format> {
	// SAFETY: The integer fields and union accept zeros. Clear the unused
	// tail of fmt as required by V4L2 for the extended pixel format.
	let mut raw: sys::v4l2_format = unsafe { std::mem::zeroed() };
	raw.type_ = kind as u32;
	raw.fmt.pix = pix;
	// SAFETY: The device stays open and the format ioctls take a writable
	// v4l2_format, whose single-planar video types use pix.
	unsafe {
		v4l2::ioctl(
			device.handle().fd(),
			request,
			(&mut raw as *mut sys::v4l2_format).cast(),
		)?;
		Ok(raw.fmt.pix)
	}
}

/// Set `device` to take `size` I420 frames at `framerate` and to name their
/// color, refusing any other layout it answers with.
fn configure(device: &kodecs_v4l::Device, size: Size, framerate: u32) -> anyhow::Result<()> {
	let want = format(size)?;
	let set = pixels(
		device,
		v4l2::vidioc::VIDIOC_S_FMT,
		kodecs_v4l::buffer::Type::VideoOutput,
		want,
	)
	.context("setting the format")?;
	anyhow::ensure!(
		set.width == want.width && set.height == want.height && set.pixelformat == want.pixelformat,
		"it took {}x{} {} rather than {size} YU12",
		set.width,
		set.height,
		kodecs_v4l::FourCC::from(set.pixelformat)
	);
	anyhow::ensure!(
		set.bytesperline == want.bytesperline,
		"it pads I420 rows to {} bytes",
		set.bytesperline
	);
	// The size is the buffer's, which may be larger than a frame: before 0.13,
	// v4l2loopback rounds it up to whole pages. A write still fills one frame.
	anyhow::ensure!(
		set.sizeimage >= want.sizeimage,
		"its {} byte buffers cannot hold a {} byte frame",
		set.sizeimage,
		want.sizeimage
	);
	// The color only labels the picture, and some drivers replace it: before
	// 0.13, v4l2loopback says sRGB whatever is asked. Apps then guess, as they
	// do for any camera without a label.
	if !same_color(&set, &want) {
		tracing::warn!("v4l2loopback did not keep the color description, so apps may show slightly different colors");
	}
	device
		.set_params(&kodecs_v4l::video::output::Parameters::with_fps(framerate))
		.context("setting the frame rate")?;
	Ok(())
}

#[cfg(test)]
mod test;
