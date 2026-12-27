//! Blit the IOSurface on the compositor's Metal queue. The raw texture
//! retains its IOSurface until the submission callback drops it.

use objc2_metal::{MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureType};
use wgpu::hal::{self, CommandEncoder, api::Metal};

use super::{Handle, Texture};
use crate::browser::protocol::Format;

pub(super) fn record(
	device: &wgpu::Device,
	encoder: &mut wgpu::CommandEncoder,
	texture: &Texture,
	surface: Handle,
	destination: &wgpu::Texture,
) -> Result<hal::metal::Texture, String> {
	let (fourcc, format) = match texture.format {
		Format::Rgba => (*b"RGBA", MTLPixelFormat::RGBA8Unorm),
		Format::Bgra => (*b"BGRA", MTLPixelFormat::BGRA8Unorm),
	};
	if surface.pixel_format() != u32::from_be_bytes(fourcc)
		|| surface.width() < texture.width as usize
		|| surface.height() < texture.height as usize
	{
		return Err("browser IOSurface does not match the paint".into());
	}
	let descriptor = MTLTextureDescriptor::new();
	// SAFETY: the dimensions were checked against the nonempty paint.
	unsafe {
		descriptor.setWidth(surface.width());
		descriptor.setHeight(surface.height());
	}
	descriptor.setPixelFormat(format);
	descriptor.setTextureType(MTLTextureType::Type2D);
	descriptor.setStorageMode(MTLStorageMode::Managed);
	// SAFETY: both textures belong to this device, have the checked packed
	// format and cover the copied region. CEF keeps the loan immutable and
	// the preceding tracked encoder transitions the ring slot to COPY_DST.
	unsafe {
		let metal = device.as_hal::<Metal>().ok_or("browser requires Metal")?;
		let raw = metal
			.raw_device()
			.newTextureWithDescriptor_iosurface_plane(&descriptor, &surface, 0)
			.ok_or("cannot open browser IOSurface")?;
		let source = hal::metal::Device::texture_from_raw(
			raw,
			destination.format(),
			MTLTextureType::Type2D,
			1,
			1,
			hal::CopyExtent {
				width: surface.width() as u32,
				height: surface.height() as u32,
				depth: 1,
			},
			None,
		);
		let dst = destination.as_hal::<Metal>().ok_or("missing Metal ring slot")?;
		encoder.as_hal_mut::<Metal, _, _>(|encoder| {
			encoder.ok_or("missing Metal encoder")?.copy_texture_to_texture(
				&source,
				wgpu::TextureUses::COPY_SRC,
				&dst,
				super::region(destination),
			);
			Ok::<_, String>(())
		})?;
		Ok(source)
	}
}
