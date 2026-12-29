//! Exercise the same plane bindings as a DMA-BUF or IOSurface on software Vulkan.

use moq_video::color::Range;
use moq_video::render::{Config, Imported, Layout, Renderer};
use moq_video::{Color, I420, Size, Surface};
use wgpu::util::DeviceExt;

use super::*;
use crate::source::test::show_frame;

fn video([y, u, v]: [u8; 3], color: Color) -> moq_video::Frame {
	let pixels = I420::new(Size::new(2, 2), vec![y, y, y, y, u, v])
		.unwrap()
		.with_color(color);
	moq_video::Frame::new(moq_net::Timestamp::ZERO, Surface::I420(pixels))
}

/// A grid of 16 independent CPU uploads. Refill the same planes in reverse
/// order on the next tick so sharing any one layer's storage is visible.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn simultaneous_cpu_layers_in_one_pass() {
	local(async {
		let mut grid = Collection::new();
		let mut draft = grid.draft("Camera grid");
		draft.set_canvas(Canvas::new(8, 8, 30).unwrap()).unwrap();
		draft.rename_scene(0, "grid").unwrap();
		for i in 0..16 {
			let name = format!("camera {i}");
			draft
				.set_source(&name, Some(Source::Color { color: Rgba(BLACK) }))
				.unwrap();
			let rect = Rect {
				x: (i % 4 * 2) as f32,
				y: (i / 4 * 2) as f32,
				width: 2.0,
				height: 2.0,
			};

			draft.push_item(0, Item::new(name, rect));
		}
		grid.apply(&draft.finish().unwrap()).unwrap();
		let mut studio = Studio::new(grid).await;
		studio.off_air_scene("grid");
		studio.cut();
		let full = Color {
			range: Range::Full,
			..Color::BT709
		};
		for reverse in [false, true] {
			let luma = |i: usize| (if reverse { 15 - i } else { i }) as u8 * 17;
			for (i, item) in studio.collection.scenes()[0].items.iter().enumerate() {
				let feed = studio.sources.get(&item.source).unwrap();
				show_frame(feed, video([luma(i), 128, 128], full));
			}
			studio.render(Instant::now());
			assert_eq!(studio.compositor.effects.ran, (1, 0), "one pass, no copies");
			assert_eq!(studio.compositor.effects.raster_count(), 0);
			let rgba = studio.program();
			for y in 0..8 {
				for x in 0..8 {
					let value = luma(y / 2 * 4 + x / 2);
					// Conversion centers chroma at 0.5. Code 128 is half a
					// step above it, rounding R and B up one code in BT.709.
					let high = value.saturating_add(1);
					assert_eq!(pixel(&rgba, x, y), [high, value, high, 255]);
				}
			}
		}
	})
	.await;
}

/// A single texel in a synthetic GPU plane.
fn plane(studio: &Studio, format: wgpu::TextureFormat, data: &[u8]) -> wgpu::TextureView {
	studio
		.device
		.create_texture_with_data(
			&studio.queue,
			&wgpu::TextureDescriptor {
				label: None,
				size: wgpu::Extent3d::default(),
				mip_level_count: 1,
				sample_count: 1,
				dimension: wgpu::TextureDimension::D2,
				format,
				usage: wgpu::TextureUsages::TEXTURE_BINDING,
				view_formats: &[],
			},
			Default::default(),
			data,
		)
		.create_view(&Default::default())
}

fn draw(studio: &mut Studio, imported: Imported) -> [u8; 4] {
	let canvas = studio.collection.canvas();
	let target = &studio.compositor.view.program.program;
	let effects = &mut studio.compositor.effects;
	let picture = effects.imported(imported).unwrap();
	let mut frame = effects.frame();
	frame.target(&target.picture, canvas, wgpu::Color::TRANSPARENT);
	let fill = Rect::fill(&canvas);
	let item = effects.place(&frame, &picture, fill, fill, 1.0).unwrap();
	effects.draw(&mut frame, &item);
	effects.submit(frame);
	pixel(&studio.program(), 3, 3)
}

/// Compare with the former standalone renderer at the same YUV codes, so
/// ignoring a range, inferring from size or swapping U/V changes the result.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn video_layouts_match_the_standalone_renderer() {
	local(async {
		let mut studio = Studio::new(collection()).await;
		let mut config = Config::default();
		config.usage = wgpu::TextureUsages::COPY_SRC;
		let mut reference = Renderer::new(&studio.device, &studio.queue, config).unwrap();
		let mut upload = Upload::new();
		let uv = plane(&studio, wgpu::TextureFormat::Rg8Unorm, &[74, 163]);
		let packed = plane(&studio, FORMAT, &[37, 52, 201, 0]);
		for matrix in [Color::BT601, Color::BT709] {
			for range in [Range::Limited, Range::Full] {
				let color = Color { range, ..matrix };
				let source = video([91, 74, 163], color);
				let texture = reference.render(&source).unwrap();
				let expected = pixel(&studio.read(&texture), 0, 0);
				let mut imported = studio.compositor.importer.import(&source, &mut upload).unwrap();
				assert_eq!(draw(&mut studio, imported.clone()), expected, "I420 {color:?}");
				imported.layout = Layout::Nv12;
				imported.planes[1] = uv.clone();
				imported.planes[2] = uv.clone();
				assert_eq!(draw(&mut studio, imported.clone()), expected, "NV12 {color:?}");
				imported.layout = Layout::Rgba;
				imported.color = None;
				imported.planes = [packed.clone(), packed.clone(), packed.clone()];
				assert_eq!(draw(&mut studio, imported), [37, 52, 201, 255], "ignore XRGB alpha");
			}
		}
	})
	.await;
}

/// The first raster of a blur must already have the keyed, converted pixels.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn video_is_converted_before_keying_and_blur() {
	local(async {
		let mut scene = collection();
		scene.edit_item(0, 1, |item| {
			item.filters = vec![
				Filter::raw(crate::FilterKind::ChromaKey {
					color: Rgba(GREEN),
					similarity: 0.1,
					smoothness: 0.1,
					spill: 0.0,
				}),
				Filter::raw(crate::FilterKind::Blur { radius: 0.5 }),
			]
		});
		let mut studio = Studio::new(scene).await;
		studio.off_air_scene("red");
		studio.cut();
		// Limited-range BT.601 green, then blue on the same layer.
		show_frame(studio.sources.get("blue").unwrap(), video([145, 54, 34], Color::BT601));
		studio.render(Instant::now());
		assert_eq!(pixel(&studio.program(), 6, 1), RED);
		show_frame(studio.sources.get("blue").unwrap(), video([41, 240, 110], Color::BT601));
		studio.render(Instant::now());
		assert!(near(pixel(&studio.program(), 6, 1), BLUE));
	})
	.await;
}

/// A 30 fps source is sampled on four 120 fps compositor ticks without a new
/// frame. The same imported picture remains valid until replacement.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn cached_video_survives_four_ticks() {
	local(async {
		let mut studio = Studio::new(collection()).await;
		studio.off_air_scene("blue");
		studio.cut();
		show_frame(
			studio.sources.get("blue").unwrap(),
			video([120, 128, 128], Color::BT709),
		);
		let start = Instant::now();
		for tick in 0..4 {
			studio.render(start.saturating_add(Duration::from_nanos(tick * 8_333_333)));
			assert!(near(pixel(&studio.program(), 1, 1), [122, 121, 122, 255]));
		}
	})
	.await;
}
