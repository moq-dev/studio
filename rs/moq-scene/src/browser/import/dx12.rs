//! Open CEF's D3D11 shared NT handle on the studio's D3D12 device.
//! D3D11 hands the resource over in COMMON and expects it back in COMMON.

use std::os::windows::io::AsRawHandle;

use wgpu::hal::{self, CommandEncoder, api::Dx12};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};

use super::{Handle, Texture};
use crate::browser::protocol::Format;

pub(super) fn record(
	device: &wgpu::Device,
	encoder: &mut wgpu::CommandEncoder,
	texture: &Texture,
	handle: Handle,
	destination: &wgpu::Texture,
) -> Result<hal::dx12::Texture, String> {
	let format = match texture.format {
		Format::Rgba => DXGI_FORMAT_R8G8B8A8_UNORM,
		Format::Bgra => DXGI_FORMAT_B8G8R8A8_UNORM,
	};
	let mut resource: Option<ID3D12Resource> = None;
	// SAFETY: this is the studio's duplicate. Opening it takes a reference
	// independent of the handle. The callback retains that reference.
	unsafe {
		let hal = device.as_hal::<Dx12>().ok_or("browser requires Direct3D 12")?;
		hal.raw_device()
			.OpenSharedHandle(HANDLE(handle.as_raw_handle()), &mut resource)
			.map_err(|err| format!("cannot open browser shared texture: {err}"))?;
	}
	let resource = resource.ok_or("missing browser shared texture")?;
	// SAFETY: a live resource with no borrowed descriptors.
	let desc = unsafe { resource.GetDesc() };
	if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
		|| desc.Width != u64::from(texture.width)
		|| desc.Height != texture.height
		|| desc.DepthOrArraySize != 1
		|| desc.MipLevels != 1
		|| desc.SampleDesc.Count != 1
		|| desc.SampleDesc.Quality != 0
		|| desc.Format != format
	{
		return Err("browser D3D11 texture does not match the paint".into());
	}

	// SAFETY: the source matches the slot, which the tracked encoder
	// transitions to COPY_DST on this queue. PRESENT is COMMON in D3D12.
	// CEF cannot reuse the source until the second transition completes.
	unsafe {
		let source = hal::dx12::Device::texture_from_raw(
			resource,
			destination.format(),
			wgpu::TextureDimension::D2,
			destination.size(),
			1,
			1,
		);
		let dst = destination.as_hal::<Dx12>().ok_or("missing D3D12 ring slot")?;
		encoder.as_hal_mut::<Dx12, _, _>(|raw| {
			let encoder = raw.ok_or("missing D3D12 encoder")?;
			let transition = |from, to| {
				std::iter::once(hal::TextureBarrier {
					texture: &source,
					range: Default::default(),
					usage: hal::StateTransition { from, to },
				})
			};
			let common = wgpu::TextureUses::PRESENT;
			let read = wgpu::TextureUses::COPY_SRC;
			encoder.transition_textures(transition(common, read));
			encoder.copy_texture_to_texture(&source, read, &dst, super::region(destination));
			encoder.transition_textures(transition(read, common));
			Ok::<_, String>(())
		})?;
		Ok(source)
	}
}
