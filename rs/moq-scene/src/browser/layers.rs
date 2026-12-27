//! Each layer owns its storage until it changes size or paint mode. A
//! compositor only needs the latest view and the visible part of its popup.

use super::pixels;
use super::protocol::{Area, Layer, Pixels};
use crate::source::{Picture, Popup};

pub(super) struct Gpu {
	pub device: wgpu::Device,
	pub queue: wgpu::Queue,
}

impl Gpu {
	pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
		Self {
			device: device.clone(),
			queue: queue.clone(),
		}
	}

	pub fn size(&self, width: u32, height: u32) -> Result<wgpu::Extent3d, String> {
		let limit = super::MAX_SIDE.min(self.device.limits().max_texture_dimension_2d);
		if width == 0 || height == 0 || width > limit || height > limit {
			return Err(format!("a {width}x{height} browser layer exceeds the {limit}px limit"));
		}
		Ok(wgpu::Extent3d {
			width,
			height,
			depth_or_array_layers: 1,
		})
	}

	pub fn allocate(&self, size: wgpu::Extent3d, format: wgpu::TextureFormat) -> wgpu::Texture {
		self.device.create_texture(&wgpu::TextureDescriptor {
			label: Some("moq-scene browser layer"),
			size,
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format,
			usage: wgpu::TextureUsages::TEXTURE_BINDING
				| wgpu::TextureUsages::COPY_SRC
				| wgpu::TextureUsages::COPY_DST
				| wgpu::TextureUsages::RENDER_ATTACHMENT,
			view_formats: &[],
		})
	}
}

#[derive(Default)]
pub(super) enum Surface {
	#[default]
	Empty,
	Cpu(pixels::Reader),
	#[cfg(any(feature = "cef", test))]
	Gpu([wgpu::Texture; 2]),
}

impl Surface {
	pub fn upload(&mut self, gpu: &Gpu, pixels: &Pixels, fds: Vec<pixels::Descriptor>) -> Result<(), String> {
		match fds.len() {
			0 => {}
			1 => *self = Self::Cpu(pixels::Reader::open(gpu, pixels, fds.into_iter().next().unwrap())?),
			_ => return Err("too many browser shared memory descriptors".into()),
		}
		let Self::Cpu(reader) = self else {
			return Err("missing browser shared memory".into());
		};
		reader.upload(&gpu.queue, pixels)?;
		// Flush staging even if no canvas is currently rendering.
		gpu.queue.submit([]);
		Ok(())
	}

	/// Each submitted copy and every compositor read are ordered on one
	/// queue. A slow canvas can skip pictures without pinning ring slots.
	#[cfg(any(feature = "cef", test))]
	pub fn next(
		&mut self,
		gpu: &Gpu,
		size: wgpu::Extent3d,
		format: wgpu::TextureFormat,
		encoder: &mut wgpu::CommandEncoder,
	) -> &wgpu::Texture {
		if !matches!(self, Self::Gpu(slots) if slots[0].size() == size && slots[0].format() == format) {
			*self = Self::Gpu(std::array::from_fn(|_| {
				let texture = gpu.allocate(size, format);
				// Raw HAL writes are invisible to wgpu's initialization
				// tracker. Initialize each slot once so its first sample
				// cannot clear the copy.
				let view = texture.create_view(&Default::default());
				encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
					color_attachments: &[Some(wgpu::RenderPassColorAttachment {
						view: &view,
						depth_slice: None,
						resolve_target: None,
						ops: wgpu::Operations {
							load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
							store: wgpu::StoreOp::Store,
						},
					})],
					..Default::default()
				});
				texture
			}));
		}
		let Self::Gpu(slots) = self else { unreachable!() };
		slots.swap(0, 1);
		encoder.transition_resources(
			std::iter::empty(),
			std::iter::once(wgpu::TextureTransition {
				texture: &slots[0],
				selector: None,
				state: wgpu::TextureUses::COPY_DST,
			}),
		);
		&slots[0]
	}

	fn texture(&self) -> Option<&wgpu::Texture> {
		match self {
			Self::Empty => None,
			Self::Cpu(reader) => Some(&reader.texture),
			#[cfg(any(feature = "cef", test))]
			Self::Gpu(slots) => Some(&slots[0]),
		}
	}
}

#[derive(Default)]
pub(super) struct Layers {
	view: Surface,
	// Keep storage separate from placement. A paint can precede the
	// popup's first bounds, including its only shared memory descriptor.
	popup: Surface,
	area: Option<Area>,
}

impl Layers {
	pub fn surface(&mut self, layer: Layer) -> &mut Surface {
		match layer {
			Layer::View => &mut self.view,
			Layer::Popup => &mut self.popup,
		}
	}

	pub fn place(&mut self, area: Option<Area>) {
		self.area = area;
		if area.is_none() {
			self.popup = Surface::Empty;
		}
	}

	pub fn waiting_for_popup(&self) -> bool {
		self.area.is_some_and(|area| area.width > 0 && area.height > 0) && self.popup.texture().is_none()
	}

	pub fn picture(&self) -> Option<Picture> {
		let view = self.view.texture()?;
		let popup = self.area.and_then(|area| {
			let texture = self.popup.texture()?;
			let (from, to, size) = clip(area, texture.size(), view.size())?;
			Some(Popup {
				texture: texture.clone(),
				from,
				to,
				size,
			})
		});
		Some(Picture::Texture {
			view: view.clone(),
			popup,
		})
	}
}

/// Where a `popup`-sized picture placed at `area` lands on a `view`-sized
/// one: the corner read from, the corner drawn to, and how much, or `None` if
/// none of it does. The area comes from the page, so it may reach past the
/// view, and the picture may not match it.
fn clip(
	area: Area,
	popup: wgpu::Extent3d,
	view: wgpu::Extent3d,
) -> Option<(wgpu::Origin3d, wgpu::Origin3d, wgpu::Extent3d)> {
	let (x, y) = (i64::from(area.x), i64::from(area.y));
	let (left, top) = (x.max(0), y.max(0));
	let right = (x + i64::from(area.width.min(popup.width))).min(view.width.into());
	let bottom = (y + i64::from(area.height.min(popup.height))).min(view.height.into());
	if left >= right || top >= bottom {
		return None;
	}
	let origin = |x: i64, y: i64| wgpu::Origin3d {
		x: x as u32,
		y: y as u32,
		z: 0,
	};
	let size = wgpu::Extent3d {
		width: (right - left) as u32,
		height: (bottom - top) as u32,
		depth_or_array_layers: 1,
	};
	Some((origin(left - x, top - y), origin(left, top), size))
}

#[cfg(test)]
mod tests;
