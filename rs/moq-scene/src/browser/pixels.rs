//! Software paints. A mapping is private to one page layer and size. The
//! helper writes alternating halves and never gets more than one paint ahead
//! of the studio, so a slot is immutable from send through Painted.

#[cfg(unix)]
#[path = "pixels/unix.rs"]
mod mapping;
#[cfg(windows)]
#[path = "pixels/windows.rs"]
mod mapping;

pub(super) use mapping::Descriptor;
use mapping::Map;

use super::layers::Gpu;
use super::protocol::{Area, Pixels};

fn full(width: u32, height: u32) -> Area {
	Area {
		x: 0,
		y: 0,
		width,
		height,
	}
}

fn offset(width: u32, rect: Area) -> usize {
	((rect.y as usize * width as usize) + rect.x as usize) * 4
}

impl Pixels {
	/// Unix sockets duplicate descriptors at send time. A new Windows
	/// mapping must stay open until the studio has duplicated its handle.
	#[cfg(feature = "cef")]
	pub fn can_defer(&self) -> bool {
		#[cfg(windows)]
		{
			self.mapping.is_none()
		}
		#[cfg(unix)]
		{
			true
		}
	}

	fn bytes(&self) -> usize {
		self.width as usize * self.height as usize * 4
	}

	/// Bound both the rectangle count and the total work by a full frame.
	fn validate(&self) -> Result<(), String> {
		let mut remaining = self.width * self.height;
		if self.dirty.is_empty() {
			return Err("empty browser paint".into());
		}
		for &Area { x, y, width, height } in &self.dirty {
			if width == 0
				|| height == 0
				|| width > self.width
				|| height > self.height
				|| x as u32 > self.width - width
				|| y as u32 > self.height - height
				|| width * height > remaining
			{
				return Err("invalid browser damage".into());
			}
			remaining -= width * height;
		}
		Ok(())
	}
}

#[cfg(any(feature = "cef", test))]
mod write {
	use super::*;

	struct Slots {
		size: (u32, u32),
		map: Map,
		next: bool,
	}

	#[derive(Default)]
	pub(crate) struct Writer(Option<Slots>);

	impl Writer {
		/// CEF supplies the entire backing store, including on partial paints.
		pub fn write(
			&mut self,
			width: u32,
			height: u32,
			data: &[u8],
			dirty: Vec<Area>,
		) -> Result<(Pixels, Option<Descriptor>), String> {
			let mut pixels = Pixels {
				width,
				height,
				#[cfg(windows)]
				mapping: None,
				second: false,
				dirty,
			};
			if width == 0
				|| height == 0
				|| width > super::super::MAX_SIDE
				|| height > super::super::MAX_SIDE
				|| data.len() != pixels.bytes()
			{
				return Err(format!("invalid {width}x{height} browser paint"));
			}
			let mut descriptor = None;
			if self.0.as_ref().is_none_or(|slots| slots.size != (width, height)) {
				let len = pixels.bytes() * 2;
				let (fd, map) =
					mapping::create(len).map_err(|err| format!("cannot allocate browser shared memory: {err}"))?;
				#[cfg(windows)]
				{
					use std::os::windows::io::AsRawHandle;
					pixels.mapping = Some(fd.as_raw_handle() as u64);
				}
				self.0 = Some(Slots {
					size: (width, height),
					map,
					next: false,
				});
				descriptor = Some(fd);
			}
			// Empty rectangles carry no damage. A new texture or a paint
			// with no usable damage list needs a complete baseline.
			pixels.dirty.retain(|rect| rect.width != 0 && rect.height != 0);
			if descriptor.is_some() || pixels.dirty.is_empty() {
				pixels.dirty = vec![full(width, height)];
			}
			pixels.validate()?;
			let slots = self.0.as_mut().unwrap();
			pixels.second = slots.next;
			slots.next = !slots.next;
			let base = usize::from(pixels.second) * pixels.bytes();
			// SAFETY: the mapping is two images long. Only this half is
			// writable, after Painted for its last use, until we send it.
			let slot = unsafe { std::slice::from_raw_parts_mut(slots.map.as_mut_ptr().add(base), pixels.bytes()) };
			for &rect in &pixels.dirty {
				let start = offset(width, rect);
				let row = rect.width as usize * 4;
				let stride = width as usize * 4;
				if row == stride {
					let range = start..start + stride * rect.height as usize;
					slot[range.clone()].copy_from_slice(&data[range]);
				} else {
					for y in 0..rect.height as usize {
						let start = start + y * stride;
						slot[start..start + row].copy_from_slice(&data[start..start + row]);
					}
				}
			}
			Ok((pixels, descriptor))
		}
	}
}

#[cfg(any(feature = "cef", test))]
pub(super) use write::Writer;

pub(super) struct Reader {
	map: Map,
	pub texture: wgpu::Texture,
}

impl Reader {
	pub fn open(gpu: &Gpu, pixels: &Pixels, fd: Descriptor) -> Result<Self, String> {
		let (width, height) = (pixels.width, pixels.height);
		let size = gpu.size(width, height)?;
		if pixels.dirty != [full(width, height)] || pixels.second {
			return Err("missing initial browser paint".into());
		}
		let len = pixels.bytes() * 2;
		let map = mapping::open(&fd, len)?;
		Ok(Self {
			map,
			texture: gpu.allocate(size, wgpu::TextureFormat::Bgra8Unorm),
		})
	}

	pub fn upload(&self, queue: &wgpu::Queue, pixels: &Pixels) -> Result<(), String> {
		if (self.texture.width(), self.texture.height()) != (pixels.width, pixels.height) {
			return Err("browser resized without new shared memory".into());
		}
		pixels.validate()?;
		let base = usize::from(pixels.second) * pixels.bytes();
		// SAFETY: the trusted helper never truncates a shared mapping and
		// waits for Painted before rewriting this half. write_texture copies
		// into staging memory before returning. No borrow survives this call.
		let slot = unsafe { std::slice::from_raw_parts(self.map.as_ptr().add(base), pixels.bytes()) };
		for &rect in &pixels.dirty {
			let mut dst = self.texture.as_image_copy();
			dst.origin.x = rect.x as u32;
			dst.origin.y = rect.y as u32;
			queue.write_texture(
				dst,
				&slot[offset(pixels.width, rect)..],
				wgpu::TexelCopyBufferLayout {
					offset: 0,
					bytes_per_row: Some(pixels.width * 4),
					rows_per_image: None,
				},
				wgpu::Extent3d {
					width: rect.width,
					height: rect.height,
					depth_or_array_layers: 1,
				},
			);
		}
		Ok(())
	}
}
