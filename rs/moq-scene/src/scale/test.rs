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
	let mut scaler = Scaler::new(&device, &queue, size).unwrap();
	let mut snapshot = FrameTexture::new(&device, Size::new(2, 2)).unwrap();
	let mut readback = Readback::new(&device, &queue, size).unwrap();

	// The checkerboard averages to half the light (sRGB 187.5). A flat
	// mid-gray also checks the input decode, which leaves black and white alone.
	// Reuse the same snapshot, including a write from a different source
	// at the same program revision.
	for (revision, lo, hi, expected) in [(1, 0, 255, 187), (2, 128, 128, 128), (2, 255, 255, 255)] {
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
				usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
				view_formats: view_formats(&device),
			},
			Default::default(),
			pixels.as_flattened(),
		);
		let mut encoder = device.create_command_encoder(&Default::default());
		snapshot
			.copy_from(&mut encoder, FrameRef::program(&source, revision))
			.unwrap();
		queue.submit([encoder.finish()]);
		assert_eq!(snapshot.frame().revision(), revision);
		let pixel = readback
			.copy(scaler.scale(snapshot.frame()))
			.unwrap()
			.unwrap()
			.wait()
			.unwrap();
		let rgba = pixel.data();
		assert!(
			rgba[..3].iter().all(|channel| channel.abs_diff(expected) <= 2),
			"{lo} and {hi} averaged to {rgba:?}, expected {expected} ± 2"
		);
		assert_eq!(rgba[3], 255);
	}
}

#[tokio::test]
#[ignore = "needs a GPU device; run by just render-sw"]
async fn invalid_frame_sizes_fail_before_gpu_work() {
	let adapter = wgpu::Instance::default()
		.request_adapter(&Default::default())
		.await
		.unwrap();
	let (device, queue) = adapter.request_device(&Default::default()).await.unwrap();
	let oversized = device.limits().max_texture_dimension_2d + 1;
	for (width, height) in [(0, 1), (1, 0), (oversized, 1), (1, oversized)] {
		let size = Size::new(width, height);
		assert!(Scaler::new(&device, &queue, size).is_err());
		assert!(FrameTexture::new(&device, size).is_err());
	}
	let mut dest = FrameTexture::new(&device, Size::new(2, 1)).unwrap();
	let src = FrameTexture::new(&device, Size::new(1, 2)).unwrap();
	let mut encoder = device.create_command_encoder(&Default::default());
	assert!(dest.copy_from(&mut encoder, src.frame()).is_err());
	queue.submit([encoder.finish()]);
}

fn fit(source: (u32, u32), target: (u32, u32)) -> [u32; 4] {
	fitted(
		moq_video::Size::new(source.0, source.1),
		moq_video::Size::new(target.0, target.1),
	)
}

#[test]
fn a_picture_keeps_its_shape_between_bars() {
	assert_eq!(fit((1920, 1080), (1280, 720)), [0, 0, 1280, 720], "the same shape");
	assert_eq!(fit((1366, 768), (1920, 1080)), [0, 0, 1920, 1080], "a rounding's bar");
	assert_eq!(fit((1440, 1080), (1920, 1080)), [240, 0, 1440, 1080], "narrower");
	assert_eq!(fit((2560, 1080), (1920, 1080)), [0, 134, 1920, 812], "wider");
	assert_eq!(fit((1920, 1080), (1080, 1920)), [0, 656, 1080, 608], "turned");
}

/// Whatever the sizes, the picture lands inside the target, on even pixels,
/// centered, and touching both of its edges one way.
#[test]
fn a_fit_stays_inside_the_target() {
	let sides = [
		2, 16, 144, 360, 480, 720, 768, 854, 1080, 1366, 1440, 1920, 2160, 3840, 16384,
	];
	for source in sides.iter().flat_map(|w| sides.map(|h| (*w, h))) {
		for target in sides.iter().flat_map(|w| sides.map(|h| (*w, h))) {
			let [x, y, width, height] = fit(source, target);
			assert_eq!((2 * x + width, 2 * y + height), target, "{source:?} in {target:?}");
			assert!(width > 0 && height > 0 && x % 2 == 0 && y % 2 == 0);
			assert!(x == 0 || y == 0, "{source:?} in {target:?}");
		}
	}
}

fn noop() -> (wgpu::Device, wgpu::Queue, Scaler, SubmissionCounter) {
	let (device, queue) = wgpu::Device::noop(&Default::default());
	let counter = SubmissionCounter::default();
	let pipeline = std::sync::Arc::new(ScalePipeline::new(&device));
	let scaler =
		Scaler::with_pipeline_and_counter(&device, &queue, Size::new(64, 32), pipeline, Some(counter.clone())).unwrap();
	(device, queue, scaler, counter)
}

/// A rectangle outside the output is refused before wgpu would panic on it.
#[test]
fn a_rect_outside_the_output_is_refused() {
	let (device, queue, mut scaler, _) = noop();
	let source = FrameTexture::new(&device, Size::new(8, 8)).unwrap();
	let mut encoder = device.create_command_encoder(&Default::default());
	for rect in [
		[0, 0, 0, 32],
		[0, 0, 64, 0],
		[1, 0, 64, 32],
		[0, 1, 64, 32],
		[64, 0, 1, 1],
		[u32::MAX, 0, 1, 32],
		[0, 2, 64, u32::MAX],
	] {
		assert!(
			scaler.encode_into(&mut encoder, source.frame(), rect).is_err(),
			"{rect:?}"
		);
	}
	for rect in [[0, 0, 64, 32], [63, 31, 1, 1]] {
		scaler.encode_into(&mut encoder, source.frame(), rect).unwrap();
	}
	queue.submit([encoder.finish()]);
}

/// A pass recorded into an encoder that is dropped leaves the output as it
/// was, so the next scale of the same frame draws it.
#[test]
fn a_dropped_encoder_is_not_cached() {
	let (device, _queue, mut scaler, counter) = noop();
	let source = FrameTexture::new(&device, Size::new(8, 8)).unwrap();
	let mut encoder = device.create_command_encoder(&Default::default());
	scaler
		.encode_into(&mut encoder, source.frame(), [0, 0, 64, 32])
		.unwrap();
	drop(encoder);
	scaler.scale(source.frame());
	assert_eq!(counter.get(), 1, "drawn after the encoder was dropped");
	scaler.scale(source.frame());
	assert_eq!(counter.get(), 1, "then cached");
}
