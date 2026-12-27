//! Copy a loaned native image without ever registering it as a wgpu texture.
//! wgpu requires separate encoders for tracked and raw commands. Submit them
//! together so nothing can touch the destination between transition and copy.

use super::layers::{Gpu, Surface};
use super::outbox::Commands;
use super::protocol::Texture;

#[cfg(all(feature = "cef", target_os = "linux"))]
#[path = "import/vulkan.rs"]
mod native;
#[cfg(all(feature = "cef", target_os = "macos"))]
#[path = "import/metal.rs"]
mod native;

#[cfg(all(feature = "cef", windows))]
#[path = "import/dx12.rs"]
mod native;

#[cfg(windows)]
pub(super) type Handle = std::os::windows::io::OwnedHandle;
#[cfg(target_os = "linux")]
pub(super) type Handle = Vec<std::os::fd::OwnedFd>;
#[cfg(target_os = "macos")]
pub(super) type Handle = objc2_core_foundation::CFRetained<objc2_io_surface::IOSurfaceRef>;

/// On success only the callback may acknowledge this paint. On error no
/// work reading the loan has been submitted.
#[cfg(feature = "cef")]
pub(super) fn texture(
	gpu: &Gpu,
	commands: &Commands,
	surface: &mut Surface,
	texture: &Texture,
	handle: Handle,
) -> Result<wgpu::SubmissionIndex, String> {
	use super::protocol::Format;

	let size = gpu.size(texture.width, texture.height)?;
	let format = match texture.format {
		Format::Rgba => wgpu::TextureFormat::Rgba8Unorm,
		Format::Bgra => wgpu::TextureFormat::Bgra8Unorm,
	};
	let mut prepare = gpu.device.create_command_encoder(&Default::default());
	let destination = surface.next(gpu, size, format, &mut prepare);
	let mut copy = gpu.device.create_command_encoder(&Default::default());
	let loan = native::record(&gpu.device, &mut copy, texture, handle, destination)?;
	let index = gpu.queue.submit([prepare.finish(), copy.finish()]);
	complete(gpu, commands, loan);
	Ok(index)
}

#[cfg(any(feature = "cef", test))]
pub(super) fn complete(gpu: &Gpu, commands: &Commands, loan: impl Send + 'static) {
	let commands = commands.clone();
	commands.copying(&gpu.device);
	gpu.queue.on_submitted_work_done(move || {
		drop(loan);
		commands.painted();
	});
}

#[cfg(not(feature = "cef"))]
pub(super) fn texture(
	_: &Gpu,
	_: &Commands,
	_: &mut Surface,
	_: &Texture,
	_: Handle,
) -> Result<wgpu::SubmissionIndex, String> {
	Err("this build cannot import shared textures (enable the `cef` feature)".into())
}

#[cfg(all(feature = "cef", any(target_os = "macos", windows)))]
fn region(destination: &wgpu::Texture) -> std::iter::Once<wgpu::hal::TextureCopy> {
	let base = wgpu::hal::TextureCopyBase {
		mip_level: 0,
		array_layer: 0,
		origin: wgpu::Origin3d::ZERO,
		aspect: wgpu::hal::FormatAspects::COLOR,
	};
	std::iter::once(wgpu::hal::TextureCopy {
		src_base: base.clone(),
		dst_base: base,
		size: destination.size().into(),
	})
}
