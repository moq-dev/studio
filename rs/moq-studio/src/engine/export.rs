//! The actor snapshots the program on first demand. Workers share that snapshot
//! and scale it only after their own frame rate and bandwidth gates pass.

use super::*;
use moq_scene::FrameTexture;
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
	slots: Vec<Arc<FrameTexture>>,
	current: Option<usize>,
	off_air: Option<usize>,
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
	pub off_air: Option<Frame>,
	pub capacity: usize,
}

#[derive(Clone)]
pub(super) struct Frame {
	source: Arc<FrameTexture>,
	slot: usize,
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

fn claim_slot(pool: &mut Pool, slot: usize, off_air: bool) {
	if off_air {
		if pool.current == Some(slot) {
			pool.current = None;
		}
		pool.off_air = Some(slot);
	} else {
		if pool.off_air == Some(slot) {
			pool.off_air = None;
		}
		pool.current = Some(slot);
	}
}

impl Tick<'_> {
	pub fn snapshot(&mut self) -> Result<Option<Frame>, moq_scene::Error> {
		let source = self.compositor.program_frame();
		self.snapshot_frame(source, false)
	}

	pub fn snapshot_off_air(&mut self) -> Result<Option<Frame>, moq_scene::Error> {
		let Some(source) = self.compositor.preview_frame() else {
			return Ok(None);
		};
		self.snapshot_frame(source, true)
	}

	fn snapshot_frame(
		&mut self,
		source: moq_scene::FrameRef<'_>,
		off_air: bool,
	) -> Result<Option<Frame>, moq_scene::Error> {
		let current = if off_air { &mut self.off_air } else { &mut self.current };
		if let Some(frame) = current
			&& frame.source.frame().texture().size() == source.texture().size()
			&& frame.source.frame().revision() == source.revision()
		{
			return Ok(Some(frame.clone()));
		}
		let extent = source.texture().size();
		let pool = &mut self.pool;
		if pool
			.slots
			.first()
			.is_some_and(|slot| slot.frame().texture().size() != extent)
		{
			pool.current = None;
			pool.off_air = None;
			pool.slots.clear();
			pool.scalers.shrink(0);
		}
		let active = self.capacity.max(SLOTS);
		while pool.slots.len() < active {
			pool.slots.push(Arc::new(FrameTexture::new(
				&self.gpu.device,
				Size::new(extent.width, extent.height),
			)?));
		}
		let last = if off_air { pool.off_air } else { pool.current };
		let slot = match last {
			Some(slot) if slot < active && pool.slots[slot].frame().revision() == source.revision() => slot,
			_ => {
				let next = last.map_or(0, |slot| (slot + 1) % active);
				let Some(slot) = reusable_slot(&pool.slots[..active], next) else {
					return Ok(None);
				};
				let mut encoder = self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
					label: Some("program video frame copy"),
				});
				Arc::get_mut(&mut pool.slots[slot])
					.expect("only the actor holds a reusable slot")
					.copy_from(&mut encoder, source)?;
				self.gpu.queue.submit([encoder.finish()]);
				*self.copies = self.copies.saturating_add(1);
				slot
			}
		};
		// Program and off-air snapshots share the pool, but a compositor redraw
		// gives both images the same revision. Never let one route reuse a slot
		// remembered by the other route without invalidating that remembered index.
		claim_slot(pool, slot, off_air);
		let frame = Frame {
			source: pool.slots[slot].clone(),
			slot,
		};
		*current = Some(frame.clone());
		Ok(Some(frame))
	}
}

impl Pool {
	pub fn shrink(&mut self, capacity: usize) {
		let target = capacity.max(SLOTS);
		while self.slots.len() > target {
			let Some(slot) = self.slots.last() else { break };
			if Arc::strong_count(slot) != 1 {
				break;
			}
			self.slots.pop();
		}
		if self.current.is_some_and(|slot| slot >= self.slots.len()) {
			self.current = None;
		}
		if self.off_air.is_some_and(|slot| slot >= self.slots.len()) {
			self.off_air = None;
		}
		self.scalers.shrink(self.slots.len());
	}
}

/// Only open rungs keep scaled textures alive. Openers run on separate
/// threads, and consult this registry once per rung.
#[derive(Clone)]
pub(super) struct Scalers {
	scales: Arc<Mutex<HashMap<Size, Weak<Scale>>>>,
	pipeline: Arc<Mutex<Option<Arc<moq_scene::ScalePipeline>>>>,
}

impl Default for Scalers {
	fn default() -> Self {
		Self {
			scales: Arc::new(Mutex::new(HashMap::new())),
			pipeline: Arc::new(Mutex::new(None)),
		}
	}
}

impl Scalers {
	pub fn shrink(&self, slots: usize) {
		let mut sizes = self.scales.lock().unwrap();
		sizes.retain(|_, scale| {
			let Some(scale) = scale.upgrade() else { return false };
			scale.slots.lock().unwrap().truncate(slots);
			true
		});
	}

	pub fn get(&self, gpu: &Gpu, canvas: Size, size: Size) -> Option<Arc<Scale>> {
		if size == canvas {
			return None;
		}
		let mut sizes = self.scales.lock().unwrap();
		sizes.retain(|_, scale| scale.strong_count() != 0);
		let entry = sizes.entry(size).or_default();
		if let Some(scale) = entry.upgrade() {
			return Some(scale);
		}
		let pipeline = self
			.pipeline
			.lock()
			.unwrap()
			.get_or_insert_with(|| Arc::new(moq_scene::ScalePipeline::new(&gpu.device)))
			.clone();
		let scale = Arc::new(Scale {
			gpu: gpu.clone(),
			size,
			pipeline,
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
	pipeline: Arc<moq_scene::ScalePipeline>,
	slots: Mutex<Vec<Option<Arc<Mutex<moq_scene::Scaler>>>>>,
}

impl Frame {
	pub fn copy(
		&self,
		scale: Option<&Scale>,
		exporter: &mut moq_video::render::export::Exporter,
		timestamp: moq_net::Timestamp,
	) -> Result<Option<moq_video::render::export::Pending>, moq_scene::Error> {
		let source = self.source.frame();
		let Some(scale) = scale else {
			return Ok(exporter.copy(source.texture(), timestamp)?);
		};
		// Keep the scaler locked through Exporter::copy. Queue submissions are
		// ordered, and releasing it earlier would let another worker overwrite
		// this scaled target before its copy was recorded.
		let mut slots = scale.slots.lock().unwrap();
		if slots.len() <= self.slot {
			slots.resize_with(self.slot + 1, || None);
		}
		let scaler = match &mut slots[self.slot] {
			Some(scaler) => scaler.clone(),
			slot => slot
				.insert(Arc::new(Mutex::new(moq_scene::Scaler::with_pipeline(
					&scale.gpu.device,
					&scale.gpu.queue,
					scale.size,
					scale.pipeline.clone(),
				)?)))
				.clone(),
		};
		drop(slots);
		let mut scaler = scaler.lock().unwrap();
		Ok(exporter.copy(scaler.scale(source), timestamp)?)
	}
}
