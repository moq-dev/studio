use super::*;

fn extent(width: u32, height: u32) -> wgpu::Extent3d {
	wgpu::Extent3d {
		width,
		height,
		depth_or_array_layers: 1,
	}
}

fn area(x: i32, y: i32, width: u32, height: u32) -> Area {
	Area { x, y, width, height }
}

/// A copy as `((from x, from y), (to x, to y), (width, height))`.
type Copied = ((u32, u32), (u32, u32), (u32, u32));

fn clipped(area: Area, popup: (u32, u32), view: (u32, u32)) -> Option<Copied> {
	clip(area, extent(popup.0, popup.1), extent(view.0, view.1))
		.map(|(from, to, size)| ((from.x, from.y), (to.x, to.y), (size.width, size.height)))
}

/// A popup reaching past any edge of the view, or a picture that does not
/// match its area, draws only what lands on the view, from the matching
/// part of the picture, and one entirely off the view draws nothing.
#[test]
fn a_popup_draws_only_what_lands_on_the_view() {
	let view = (320, 240);
	assert_eq!(
		clipped(area(10, 20, 100, 50), (100, 50), view),
		Some(((0, 0), (10, 20), (100, 50)))
	);
	assert_eq!(
		clipped(area(300, 200, 100, 100), (100, 100), view),
		Some(((0, 0), (300, 200), (20, 40)))
	);
	assert_eq!(
		clipped(area(-30, -40, 100, 100), (100, 100), view),
		Some(((30, 40), (0, 0), (70, 60)))
	);
	assert_eq!(
		clipped(area(i32::MIN, i32::MIN, u32::MAX, u32::MAX), (5000, 5000), view),
		None,
		"far off the view, however large"
	);
	assert_eq!(
		clipped(area(-10, 0, u32::MAX, u32::MAX), (4096, 4096), view),
		Some(((10, 0), (0, 0), (320, 240)))
	);
	assert_eq!(
		clipped(area(10, 10, 100, 100), (40, 300), view),
		Some(((0, 0), (10, 10), (40, 100))),
		"the smaller of the picture and its area"
	);
	assert_eq!(clipped(area(320, 0, 10, 10), (10, 10), view), None);
	assert_eq!(clipped(area(-10, 0, 10, 10), (10, 10), view), None);
	assert_eq!(clipped(area(0, 0, 0, 10), (10, 10), view), None);
}

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

/// A 4x4 texture of `format` holding `pixel(x, y)`, in RGBA.
fn texture(gpu: &Gpu, format: wgpu::TextureFormat, pixel: impl Fn(u32, u32) -> [u8; 4]) -> wgpu::Texture {
	let size = extent(4, 4);
	let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
		label: None,
		size,
		mip_level_count: 1,
		sample_count: 1,
		dimension: wgpu::TextureDimension::D2,
		format,
		usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
		view_formats: &[],
	});
	let data: Vec<u8> = (0..4)
		.flat_map(|y| (0..4).map(move |x| (x, y)))
		.flat_map(|(x, y)| {
			let [r, g, b, a] = pixel(x, y);
			match format {
				wgpu::TextureFormat::Bgra8Unorm => [b, g, r, a],
				_ => [r, g, b, a],
			}
		})
		.collect();
	gpu.queue.write_texture(
		texture.as_image_copy(),
		&data,
		wgpu::TexelCopyBufferLayout {
			offset: 0,
			bytes_per_row: Some(16),
			rows_per_image: None,
		},
		size,
	);
	texture
}

/// A 4x4 RGBA texture's pixels, row by row.
fn read(gpu: &Gpu, texture: &wgpu::Texture) -> Vec<[u8; 4]> {
	let row = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
	let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
		label: None,
		size: u64::from(row * 4),
		usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
		mapped_at_creation: false,
	});
	let mut encoder = gpu.device.create_command_encoder(&Default::default());
	encoder.copy_texture_to_buffer(
		texture.as_image_copy(),
		wgpu::TexelCopyBufferInfo {
			buffer: &buffer,
			layout: wgpu::TexelCopyBufferLayout {
				offset: 0,
				bytes_per_row: Some(row),
				rows_per_image: None,
			},
		},
		texture.size(),
	);
	gpu.queue.submit([encoder.finish()]);
	buffer.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
	gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
	let mapped = buffer.slice(..).get_mapped_range().unwrap();
	mapped
		.chunks_exact(row as usize)
		.flat_map(|row| row[..16].as_chunks::<4>().0.to_vec())
		.collect()
}

/// A popup hanging off the view's left edge draws its visible part where
/// the page placed it, premultiplied over the page: a transparent pixel
/// shows the page, a half-transparent one mixes with it. Its channel order
/// need not match the page's, and the page's own picture is untouched.
#[tokio::test]
#[ignore = "needs a GPU device; run by just render-sw"]
async fn a_popup_blends_over_the_page_where_placed() {
	let gpu = gpu().await;
	let view = texture(&gpu, wgpu::TextureFormat::Rgba8Unorm, |_, _| RED);
	// Column 2 transparent; column 3 half-transparent green on top, blue
	// below.
	let popup = texture(&gpu, wgpu::TextureFormat::Bgra8Unorm, |x, y| match (x, y) {
		(0..=2, _) => [0; 4],
		(_, 0) => [0, 128, 0, 128],
		_ => BLUE,
	});
	let mut layers = Layers {
		view: Surface::Gpu([view.clone(), view.clone()]),
		..Default::default()
	};
	layers.place(Some(area(-2, 1, 4, 4)));
	*layers.surface(Layer::Popup) = Surface::Gpu([popup.clone(), popup]);

	let Some(Picture::Texture { view: shown, popup }) = layers.picture() else {
		panic!("no page")
	};
	assert_eq!(shown, view, "no intermediate texture");
	let mut effects = crate::effect::Effects::new(&gpu.device, &gpu.queue);
	let canvas = crate::Canvas {
		width: 4,
		height: 4,
		framerate: 30,
	};
	let fill = crate::Rect::fill(&canvas);
	let page = effects.page_from_with_popup(effects.picture(&shown), &shown, popup.as_ref(), None);
	let shown = gpu.allocate(extent(4, 4), crate::compositor::FORMAT);
	let mut frame = effects.frame();
	frame.target(&effects.picture(&shown), canvas, wgpu::Color::TRANSPARENT);
	let placed = effects.place(&frame, &page, fill, fill, 1.0).unwrap();
	effects.draw(&mut frame, &placed);
	effects.submit(frame);
	assert_eq!(effects.ran, (1, 0), "a plain popup shares the page pass");
	let pixels = read(&gpu, &shown);
	let at = |x: usize, y: usize| pixels[y * 4 + x];
	assert_eq!(at(0, 1), RED, "transparent shows the page");
	let mixed = at(1, 1);
	assert!(
		mixed[0].abs_diff(127) <= 1 && mixed[1].abs_diff(128) <= 1 && mixed[2] == 0 && mixed[3] == 255,
		"half green over red: {mixed:?}"
	);
	assert_eq!(at(1, 2), BLUE);
	assert_eq!(at(1, 3), BLUE);
	for (x, y) in [(0, 0), (1, 0), (2, 1), (3, 3), (0, 3)] {
		assert_eq!(
			at(x, y),
			RED,
			"({x}, {y}) is off the popup, or under its transparent column"
		);
	}
	assert!(
		read(&gpu, &view).iter().all(|pixel| *pixel == RED),
		"the page stays clean"
	);

	// Crop a column from the left, then place the remaining three
	// columns one pixel to the right. Opacity must apply once to the
	// combined result, even at the translucent popup pixel.
	let mut frame = effects.frame();
	frame.target(&effects.picture(&shown), canvas, wgpu::Color::TRANSPARENT);
	let item = crate::effect::Item {
		picture: &page,
		rect: crate::Rect {
			x: 1.0,
			width: 3.0,
			..fill
		},
		crop: crate::Crop {
			left: 0.25,
			..Default::default()
		},
		filters: vec![&crate::Filter::Opacity { amount: 0.5 }],
		shape: Default::default(),
	};
	let prepared = effects.prepare(&mut frame, item).unwrap();
	effects.draw(&mut frame, &prepared);
	effects.submit(frame);
	assert_eq!(effects.ran, (2, 0), "one raster before opacity");
	let grouped = read(&gpu, &shown);
	assert_eq!(grouped[4], [0; 4]);
	for (actual, original) in grouped[5].into_iter().zip(mixed) {
		assert!(actual.abs_diff(original / 2) <= 1);
	}
	assert_eq!(grouped[9], [0, 0, 128, 128]);

	// A border alone must also cover the popup, including its opaque bottom row.
	let mut frame = effects.frame();
	frame.target(&effects.picture(&shown), canvas, wgpu::Color::TRANSPARENT);
	let item = crate::effect::Item {
		picture: &page,
		rect: fill,
		crop: Default::default(),
		filters: vec![],
		shape: crate::Shape {
			border: 1.0,
			..Default::default()
		},
	};
	let prepared = effects.prepare(&mut frame, item).unwrap();
	effects.draw(&mut frame, &prepared);
	effects.submit(frame);
	assert_eq!(effects.ran, (2, 0), "one raster before the border");
	let bordered = read(&gpu, &shown);
	assert_eq!(bordered[9], BLUE);
	assert_eq!(bordered[13], [255; 4]);

	layers.place(None);
	assert!(matches!(layers.picture(), Some(Picture::Texture { view: shown, popup: None }) if shown == view));
}

async fn gpu() -> Gpu {
	#[cfg(windows)]
	let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
		backends: wgpu::Backends::DX12,
		..wgpu::InstanceDescriptor::new_without_display_handle()
	});
	#[cfg(unix)]
	let instance = wgpu::Instance::default();
	let adapter = instance
		.request_adapter(&wgpu::RequestAdapterOptions::default())
		.await
		.expect("a GPU adapter");
	let (device, queue) = adapter
		.request_device(&wgpu::DeviceDescriptor::default())
		.await
		.expect("a GPU device");
	Gpu::new(&device, &queue)
}

/// Exercise real descriptor transfer, both halves (including reuse), row
/// stride, disjoint damage and preservation of untouched texels. The poison
/// outside each update must never appear on the GPU.
#[tokio::test]
#[ignore = "needs a GPU device; run by just render-sw"]
async fn software_updates_only_dirty_pixels() {
	use crate::browser::protocol::{Channel, Event};
	#[cfg(unix)]
	use std::os::fd::AsFd;

	let gpu = gpu().await;
	let (a, b) = Channel::pair().unwrap();
	let mut writer = pixels::Writer::default();
	let mut surface = Surface::default();
	let mut expected = [[0; 4]; 16];
	let mut initial = None;
	for (step, damage) in [
		vec![area(1, 1, 1, 1)],
		vec![area(1, 1, 2, 3), area(3, 0, 1, 1)],
		vec![area(0, 1, 1, 2), area(2, 1, 0, 2), area(3, 1, 1, 0)],
		vec![area(0, 0, 4, 1)],
	]
	.into_iter()
	.enumerate()
	{
		let pixel = [step as u8, 20, 30, 255];
		let mut data = [[255; 4]; 16];
		for y in 0..4 {
			for x in 0..4 {
				if step == 0
					|| damage
						.iter()
						.any(|r| (r.x..r.x + r.width as i32).contains(&x) && (r.y..r.y + r.height as i32).contains(&y))
				{
					let index = (y * 4 + x) as usize;
					data[index] = pixel;
					expected[index] = pixel;
				}
			}
		}
		let (pixels, fd) = writer.write(4, 4, bytemuck::cast_slice(&data), damage).unwrap();
		assert_eq!(pixels.second, step % 2 == 1);
		assert_eq!(fd.is_some(), step == 0);
		#[cfg(unix)]
		let descriptor = fd.as_ref().map(AsFd::as_fd);
		#[cfg(windows)]
		let descriptor = None;
		a.send(&Event::Pixels(1, 7, Layer::View, pixels), descriptor.as_slice())
			.unwrap();
		let (Event::Pixels(1, 7, Layer::View, update), fds) = b.recv::<Event>().unwrap().unwrap() else {
			panic!()
		};
		#[cfg(windows)]
		let fds: Vec<_> = {
			use std::os::windows::io::AsRawHandle;
			assert!(fds.is_empty());
			assert_eq!(update.mapping, fd.as_ref().map(|fd| fd.as_raw_handle() as u64));
			#[cfg(feature = "cef")]
			assert_eq!(update.can_defer(), step != 0);
			fd.into_iter().collect()
		};
		assert_eq!(fds.len(), usize::from(step == 0));
		#[cfg(unix)]
		for fd in &fds {
			assert!(
				rustix::io::fcntl_getfd(fd)
					.unwrap()
					.contains(rustix::io::FdFlags::CLOEXEC)
			);
		}
		surface.upload(&gpu, &update, fds).unwrap();
		let texture = surface.texture().unwrap();
		assert_eq!(initial.get_or_insert_with(|| texture.clone()), texture);
		assert_eq!(read(&gpu, texture), expected);
	}
	let (baseline, fd) = writer.write(4, 4, &[42; 64], vec![area(1, 1, 0, 0)]).unwrap();
	assert!(fd.is_none());
	assert_eq!(baseline.dirty, [area(0, 0, 4, 4)]);
	surface.upload(&gpu, &baseline, vec![]).unwrap();
	assert_eq!(read(&gpu, surface.texture().unwrap()), [[42; 4]; 16]);

	let (resized, fd) = writer.write(2, 4, &[0; 32], vec![area(1, 1, 1, 1)]).unwrap();
	assert_eq!(resized.dirty, [area(0, 0, 2, 4)]);
	assert!(surface.upload(&gpu, &resized, vec![]).is_err());
	surface.upload(&gpu, &resized, fd.into_iter().collect()).unwrap();
	assert_eq!(surface.texture().unwrap().size(), extent(2, 4));
	let bad = Pixels {
		dirty: vec![area(-1, 0, 1, 1)],
		..resized
	};
	assert!(surface.upload(&gpu, &bad, vec![]).is_err());
}

#[tokio::test]
#[ignore = "needs a GPU device; run by just render-sw"]
async fn ring_reuses_two_slots_and_acknowledges_only_after_completion() {
	use crate::browser::{import, outbox::Commands, protocol::Command};
	use std::sync::Arc;

	let gpu = gpu().await;
	let commands = Commands::default();
	let mut surface = Surface::default();
	let mut slots = Vec::new();
	#[cfg(windows)]
	use wgpu::hal::api::Dx12 as Api;
	#[cfg(target_os = "macos")]
	use wgpu::hal::api::Metal as Api;
	#[cfg(target_os = "linux")]
	use wgpu::hal::api::Vulkan as Api;
	use wgpu::hal::{self, CommandEncoder, Device};

	// Like an external paint, the source is outside wgpu's resource
	// tracking. Only the destination needs a wgpu HAL guard.
	let row = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
	let size = u64::from(4 * row);
	// SAFETY: this device owns the staging buffer through all eight copies.
	let device = unsafe { gpu.device.as_hal::<Api>().unwrap() };
	let source = unsafe {
		device
			.create_buffer(&hal::BufferDescriptor {
				label: None,
				size,
				usage: wgpu::BufferUses::MAP_WRITE | wgpu::BufferUses::COPY_SRC,
				memory_flags: hal::MemoryFlags::empty(),
			})
			.unwrap()
	};
	for i in 0..8 {
		let mut encoder = gpu.device.create_command_encoder(&Default::default());
		let slot = surface.next(&gpu, extent(4, 4), wgpu::TextureFormat::Rgba8Unorm, &mut encoder);
		if i < 2 {
			slots.push(slot.clone());
		}
		assert_eq!(*slot, slots[i % 2]);
		let mut raw = gpu.device.create_command_encoder(&Default::default());
		let byte = i as u8 + 1;
		// SAFETY: the preceding iteration retired before this mapping.
		// Initialize the entire buffer, then copy four rows into the
		// transitioned slot without informing the initialization tracker.
		unsafe {
			let map = device.map_buffer(&source, 0..size).unwrap();
			map.ptr.as_ptr().write_bytes(byte, size as usize);
			if !map.is_coherent {
				device.flush_mapped_ranges(&source, std::iter::once(0..size));
			}
			device.unmap_buffer(&source);
			let dst = slot.as_hal::<Api>().unwrap();
			raw.as_hal_mut::<Api, _, _>(|encoder| {
				encoder.unwrap().copy_buffer_to_texture(
					&source,
					&dst,
					std::iter::once(hal::BufferTextureCopy {
						buffer_layout: wgpu::TexelCopyBufferLayout {
							offset: 0,
							bytes_per_row: Some(row),
							rows_per_image: None,
						},
						texture_base: hal::TextureCopyBase {
							mip_level: 0,
							array_layer: 0,
							origin: wgpu::Origin3d::ZERO,
							aspect: hal::FormatAspects::COLOR,
						},
						size: slot.size().into(),
					}),
				)
			});
		}
		gpu.queue.submit([encoder.finish(), raw.finish()]);
		let loan = Arc::new(());
		let held = Arc::downgrade(&loan);
		import::complete(&gpu, &commands, loan);
		assert!(held.upgrade().is_some());
		assert!(commands.take().is_empty(), "submission does not release CEF's loan");
		if i == 7 {
			commands.quit();
			assert_eq!(commands.take(), [Command::Stop]);
		}
		// The writer alone must drive progress, even with no render loop.
		assert_eq!(commands.next().unwrap(), [Command::Painted]);
		assert!(held.upgrade().is_none());
		assert_eq!(read(&gpu, slot), [[byte; 4]; 16]);
		assert!(commands.take().is_empty());
	}
	// SAFETY: the last copy has completed.
	unsafe { device.destroy_buffer(source) };
	assert_ne!(slots[0], slots[1]);
	let mut encoder = gpu.device.create_command_encoder(&Default::default());
	let slot = surface.next(&gpu, extent(4, 2), wgpu::TextureFormat::Bgra8Unorm, &mut encoder);
	assert!(!slots.contains(slot));
	assert_eq!(slot.size(), extent(4, 2));
	assert_eq!(slot.format(), wgpu::TextureFormat::Bgra8Unorm);
}
