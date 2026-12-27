use super::*;

/// Every program rung converts and signals the canvas's BT.709 color, even
/// when its height would otherwise infer BT.601. This exercises the same
/// rendered canvas texture at both rung sizes, including Studio's scaler.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
async fn simulcast_rungs_keep_bt709_color() {
	let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
	let canvas = Canvas {
		width: 1920,
		height: 1080,
		framerate: 30,
	};
	let sizes = [
		moq_video::Size::new(canvas.width, canvas.height),
		moq_video::Size::new(960, 540),
	];
	let mut probe = Probe::open(&gpu, canvas, Purpose::Published)
		.await
		.expect("the simulcast encoders open");
	assert_eq!(probe.rungs.len(), sizes.len(), "both simulcast rungs open");

	for (rung, size) in probe.rungs.iter().zip(sizes) {
		assert_eq!(rung.exporter.size(), size);
		assert_eq!(rung.config.color, Some(moq_video::Color::BT709));
	}

	for (rgba, expected) in [
		([255, 0, 0, 255], [255, 0, 0]),
		([0, 255, 0, 255], [0, 255, 0]),
		([0, 0, 255, 255], [0, 0, 255]),
	] {
		let extent = wgpu::Extent3d {
			width: canvas.width,
			height: canvas.height,
			depth_or_array_layers: 1,
		};
		let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
			label: Some("BT.709 color test canvas"),
			size: extent,
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format: moq_scene::FORMAT,
			usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
			view_formats: if gpu
				.adapter
				.get_downlevel_capabilities()
				.flags
				.contains(wgpu::DownlevelFlags::VIEW_FORMATS)
			{
				&[wgpu::TextureFormat::Rgba8UnormSrgb]
			} else {
				&[]
			},
		});
		gpu.queue.write_texture(
			texture.as_image_copy(),
			&rgba.repeat(canvas.width as usize * canvas.height as usize),
			wgpu::TexelCopyBufferLayout {
				offset: 0,
				bytes_per_row: Some(canvas.width * 4),
				rows_per_image: Some(canvas.height),
			},
			extent,
		);

		let mut scaler = Scaler::new(&gpu.device, &gpu.queue, sizes[1]);
		for (index, rung) in probe.rungs.iter_mut().enumerate() {
			let size = sizes[index];
			let source = if index == 0 {
				&texture
			} else {
				scaler.scale(&texture, 0)
			};
			let frame = rung
				.exporter
				.copy(source, moq_net::Timestamp::ZERO)
				.expect("copy the rendered canvas")
				.expect("a free exporter slot")
				.wait()
				.expect("read back the rendered canvas");

			let mut encoder = moq_video::encode::Encoder::new(&rung.config).expect("open the rung encoder");
			encoder.encode(&frame).expect("encode the solid color");
			let mut encoded = Vec::new();
			while let Some(unit) = encoder.receive().expect("receive the encoded color") {
				encoded.push(unit);
			}
			encoder.flush().expect("flush the encoded color");
			while let Some(unit) = encoder.receive().expect("receive the flushed color") {
				encoded.push(unit);
			}
			let keyframe = encoded.iter().find(|unit| unit.keyframe).expect("a keyframe");

			let catalog = moq_mux::codec::h264::config(&keyframe.payload).expect("parse the H.264 SPS");
			let color = catalog.color.as_ref().expect("the SPS signals color");
			assert_eq!(
				(color.primaries, color.transfer, color.matrix, color.range),
				(Some(1), Some(1), Some(1), Some(hang::catalog::ColorRange::Limited),),
				"{size} SPS color description"
			);

			let mut decoder_config = moq_video::decode::Config::new();
			decoder_config.backend = moq_video::decode::Backend::Named("kodecs-h264".into());
			decoder_config.output = moq_video::Output::Cpu;
			let mut decoder =
				moq_video::decode::Decoder::new(&catalog, &decoder_config).expect("open the software decoder");
			let mut decoded = Vec::new();
			for unit in encoded {
				decoder
					.decode(&unit.payload, unit.timestamp, unit.keyframe)
					.expect("decode the solid color");
				while let Some(frame) = decoder.receive().expect("receive the decoded color") {
					decoded.push(frame);
				}
			}
			decoder.flush().expect("flush the decoded color");
			while let Some(frame) = decoder.receive().expect("receive the flushed color") {
				decoded.push(frame);
			}
			let frame = decoded.first().expect("a decoded color frame");
			assert_eq!(frame.surface.color(), Some(moq_video::Color::BT709));
			let actual = center(frame);
			for (channel, (actual, expected)) in actual.into_iter().zip(expected).enumerate() {
				assert!(
					actual.abs_diff(expected) <= 3,
					"{size} channel {channel}: {actual} vs {expected}"
				);
			}
		}
	}
}
