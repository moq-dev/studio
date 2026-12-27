use super::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;

#[test]
fn cross_adapter_copy_is_selected_only_for_known_mismatches() {
	assert!(!needs_cross_adapter_copy(0, 7));
	assert!(!needs_cross_adapter_copy(7, 7));
	assert!(needs_cross_adapter_copy(7, 9));
	assert!(needs_cross_adapter_copy(7, 7 | (1 << 48)));
}

fn warp_device() -> Result<ID3D11Device> {
	let mut device = None;
	unsafe {
		D3D11CreateDevice(
			None,
			D3D_DRIVER_TYPE_WARP,
			HMODULE::default(),
			D3D11_CREATE_DEVICE_BGRA_SUPPORT,
			Some(&[D3D_FEATURE_LEVEL_11_0]),
			D3D11_SDK_VERSION,
			Some(&mut device),
			None,
			None,
		)?;
	}
	Ok(device.unwrap())
}

fn assert_pixels(device: &ID3D11Device, texture: &ID3D11Texture2D, expected: &[u32; 6]) -> Result<()> {
	let mut desc = D3D11_TEXTURE2D_DESC::default();
	unsafe { texture.GetDesc(&mut desc) };
	desc.Usage = D3D11_USAGE_STAGING;
	desc.BindFlags = 0;
	desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
	let mut readback = None;
	unsafe {
		device.CreateTexture2D(&desc, None, Some(&mut readback))?;
		let readback = readback.unwrap();
		let context = device.GetImmediateContext()?;
		context.CopyResource(&readback, texture);
		let mut mapped = Default::default();
		context.Map(&readback, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
		for y in 0..2 {
			let row = mapped.pData.byte_add(y * mapped.RowPitch as usize).cast::<u32>();
			assert_eq!(std::slice::from_raw_parts(row, 3), &expected[y * 3..][..3]);
		}
		context.Unmap(&readback, 0);
	}
	Ok(())
}

/// Use real D3D11 devices even in a remote session without two physical GPUs.
/// The odd width exercises row padding in the staging allocation.
#[test]
fn private_samples_survive_rewriting_source_and_reusing_staging() -> Result<()> {
	let studio = warp_device()?;
	let receiver = warp_device()?;
	let desc = D3D11_TEXTURE2D_DESC {
		Width: 3,
		Height: 2,
		MipLevels: 1,
		ArraySize: 1,
		Format: DXGI_FORMAT_B8G8R8A8_UNORM,
		SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
		Usage: D3D11_USAGE_DEFAULT,
		..Default::default()
	};
	let mut texture = None;
	unsafe {
		studio.CreateTexture2D(&desc, None, Some(&mut texture))?;
	}
	let texture = texture.unwrap();
	let context = unsafe { studio.GetImmediateContext()? };
	let write =
		|pixels: &[u32; 6]| unsafe { context.UpdateSubresource(&texture, 0, None, pixels.as_ptr().cast(), 12, 0) };
	let first = [1, 2, 3, 4, 5, 6];
	let next = [7, 8, 9, 10, 11, 12];
	let mut staging = None;
	write(&first);
	let local = copy_on_device(&studio, &texture)?;
	let remote = cross_adapter_copy(&studio, &receiver, &texture, &mut staging)?;
	let allocation = staging.clone();
	write(&next);
	let latest = cross_adapter_copy(&studio, &receiver, &texture, &mut staging)?;
	assert_eq!(allocation, staging);
	assert_pixels(&studio, &local, &first)?;
	assert_pixels(&receiver, &remote, &first)?;
	assert_pixels(&receiver, &latest, &next)
}
