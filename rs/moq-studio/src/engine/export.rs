//! The actor snapshots the program on first demand. Workers share that snapshot
//! and scale it only after their own frame rate and bandwidth gates pass.

use super::*;
use moq_video::Size;
use std::collections::HashMap;
use std::sync::Weak;

#[cfg(test)]
mod test;

// Room for one worker's queue, its in-progress frame, and another snapshot
// so one stalled output alone cannot exhaust the ring.
pub(super) const QUEUED: usize = 3;
pub(super) const SLOTS: usize = QUEUED + 2;

#[derive(Default)]
pub(super) struct Pool {
	slots: Vec<Arc<wgpu::Texture>>,
	current: Option<(u64, usize)>,
	pub scalers: Scalers,
}

/// One tick's lazy fan-out. Workers that start on this tick can participate
/// immediately, and an idle tick doesn't even allocate the ring.
pub(super) struct Tick<'a> {
	pub pool: &'a mut Pool,
	pub gpu: &'a Gpu,
	pub compositor: &'a Compositor,
	pub copies: &'a mut u64,
	pub timestamp: moq_net::Timestamp,
	pub current: Option<Frame>,
	pub capacity: usize,
}

#[derive(Clone)]
pub(super) struct Frame {
	source: Arc<wgpu::Texture>,
	slot: usize,
	revision: u64,
}

fn reusable_slot<T>(slots: &[Arc<T>], next: usize) -> Option<usize> {
	let len = slots.len();
	if len == 0 {
		return None;
	}
	(next..next + len)
		.map(|index| index % len)
		.find(|&index| Arc::strong_count(&slots[index]) == 1)
}

impl Tick<'_> {
	pub fn snapshot(&mut self) -> Option<Frame> {
		if let Some(frame) = &self.current {
			return Some(frame.clone());
		}
		let revision = self.compositor.program_revision();
		let source = self.compositor.program();
		let pool = &mut self.pool;
		if pool.slots.first().is_none_or(|texture| texture.size() != source.size()) {
			pool.current = None;
			pool.slots = (0..self.capacity.max(SLOTS))
				.map(|_| {
					Arc::new(self.gpu.device.create_texture(&wgpu::TextureDescriptor {
						label: Some("program video frame"),
						size: source.size(),
						mip_level_count: 1,
						sample_count: 1,
						dimension: wgpu::TextureDimension::D2,
						format: moq_scene::FORMAT,
						usage: wgpu::TextureUsages::COPY_SRC
							| wgpu::TextureUsages::COPY_DST
							| wgpu::TextureUsages::TEXTURE_BINDING,
						view_formats: moq_scene::view_formats(&self.gpu.device),
					}))
				})
				.collect();
		} else if pool.slots.len() < self.capacity {
			pool.slots.extend((pool.slots.len()..self.capacity).map(|_| {
				Arc::new(self.gpu.device.create_texture(&wgpu::TextureDescriptor {
					label: Some("program video frame"),
					size: source.size(),
					mip_level_count: 1,
					sample_count: 1,
					dimension: wgpu::TextureDimension::D2,
					format: moq_scene::FORMAT,
					usage: wgpu::TextureUsages::COPY_SRC
						| wgpu::TextureUsages::COPY_DST
						| wgpu::TextureUsages::TEXTURE_BINDING,
					view_formats: moq_scene::view_formats(&self.gpu.device),
				}))
			}));
		}
		let slot = match pool.current {
			Some((last, slot)) if last == revision => slot,
			_ => {
				// Only the actor gives out references. Once every worker has
				// submitted its export copies, queue order protects reuse.
				let next = pool.current.map_or(0, |(_, slot)| slot + 1);
				let slot = reusable_slot(&pool.slots, next)?;
				let mut encoder = self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
					label: Some("program video frame copy"),
				});
				encoder.copy_texture_to_texture(
					source.as_image_copy(),
					pool.slots[slot].as_image_copy(),
					source.size(),
				);
				self.gpu.queue.submit([encoder.finish()]);
				*self.copies = self.copies.saturating_add(1);
				pool.current = Some((revision, slot));
				slot
			}
		};
		let frame = Frame {
			source: pool.slots[slot].clone(),
			slot,
			revision,
		};
		self.current = Some(frame.clone());
		Some(frame)
	}
}

/// Only open rungs keep scaled textures alive. Openers run on separate
/// threads, and consult this registry once per rung.
#[derive(Clone, Default)]
pub(super) struct Scalers(Arc<Mutex<HashMap<Size, Weak<Scale>>>>);

impl Scalers {
	pub fn get(&self, gpu: &Gpu, canvas: Size, size: Size) -> Option<Arc<Scale>> {
		if size == canvas {
			return None;
		}
		let mut sizes = self.0.lock().unwrap();
		sizes.retain(|_, scale| scale.strong_count() != 0);
		let entry = sizes.entry(size).or_default();
		if let Some(scale) = entry.upgrade() {
			return Some(scale);
		}
		let scale = Arc::new(Scale {
			gpu: gpu.clone(),
			size,
			slots: Mutex::new(Vec::new()),
		});
		*entry = Arc::downgrade(&scale);
		Some(scale)
	}
}

/// Each slot always samples the same snapshot texture, keeping its source
/// binding warm. The frame lease protects the scaled result too.
pub(super) struct Scale {
	gpu: Gpu,
	size: Size,
	slots: Mutex<Vec<Option<moq_scene::Scaler>>>,
}

impl Frame {
	pub fn copy(
		&self,
		scale: Option<&Scale>,
		exporter: &mut moq_video::render::export::Exporter,
		timestamp: moq_net::Timestamp,
	) -> Result<Option<moq_video::render::export::Pending>, moq_video::Error> {
		let Some(scale) = scale else {
			return exporter.copy(&self.source, timestamp);
		};
		// Keep the scaler locked through Exporter::copy. Queue submissions are
		// ordered, and releasing it earlier would let another worker overwrite
		// this scaled target before its copy was recorded.
		let mut slots = scale.slots.lock().unwrap();
		if slots.len() <= self.slot {
			slots.resize_with(self.slot + 1, || None);
		}
		let scaler = slots[self.slot]
			.get_or_insert_with(|| moq_scene::Scaler::new(&scale.gpu.device, &scale.gpu.queue, scale.size));
		exporter.copy(scaler.scale(&self.source, self.revision), timestamp)
	}
}
