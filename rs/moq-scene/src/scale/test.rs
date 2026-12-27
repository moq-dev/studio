use moq_video::Size;
use moq_video::render::readback::Readback;
use wgpu::util::DeviceExt;

use super::*;

#[tokio::test]
#[ignore = "needs a GPU device; run by just render-sw"]
async fn downscales_checkerboard_in_linear_light() {
	let adapter = wgpu::Instance::default()
		.request_adapter(&Default::default())
		.await
		.expect("a GPU adapter");
	let (device, queue) = adapter.request_device(&Default::default()).await.expect("a GPU device");
	let size = Size::new(1, 1);
	let scaler = Scaler::new(&device, &queue, size);
	let mut readback = Readback::new(&device, &queue, size).unwrap();

	// The checkerboard averages to half the light (sRGB 187.5). A flat
	// mid-gray also checks the input decode, which leaves black and white alone.
	for (lo, hi, expected) in [(0, 255, 187), (128, 128, 128)] {
		let pixels = [lo, hi, hi, lo].map(|v| [v, v, v, 255]);
		let source = device.create_texture_with_data(
			&queue,
			&wgpu::TextureDescriptor {
				label: Some("test canvas"),
				size: wgpu::Extent3d {
					width: 2,
					height: 2,
					depth_or_array_layers: 1,
				},
				mip_level_count: 1,
				sample_count: 1,
				dimension: wgpu::TextureDimension::D2,
				format: FORMAT,
				usage: wgpu::TextureUsages::TEXTURE_BINDING,
				view_formats: view_formats(&device),
			},
			Default::default(),
			pixels.as_flattened(),
		);
		let pixel = readback.copy(scaler.scale(&source)).unwrap().unwrap().wait().unwrap();
		let rgba = pixel.data();
		assert!(
			rgba[..3].iter().all(|channel| channel.abs_diff(expected) <= 2),
			"{lo} and {hi} averaged to {rgba:?}, expected {expected} ± 2"
		);
		assert_eq!(rgba[3], 255);
	}
}
