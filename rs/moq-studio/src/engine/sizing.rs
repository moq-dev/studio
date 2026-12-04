//! The first frame can finish placing a layer added with an unknown size.

use std::collections::HashSet;

use moq_scene::{Canvas, Collection, Crop, Format, Item, Layer, Rect, Source};

use super::State;

/// Keep the picture's center and fit its shape inside the placement.
pub(crate) fn contain(rect: Rect, aspect: f32) -> Rect {
	let width = rect
		.width
		.min(rect.height * aspect)
		.round()
		.clamp(1.0, rect.width.max(1.0));
	let height = rect
		.height
		.min(rect.width / aspect)
		.round()
		.clamp(1.0, rect.height.max(1.0));
	Rect {
		x: rect.x + (rect.width - width) / 2.0,
		y: rect.y + (rect.height - height) / 2.0,
		width,
		height,
	}
}

/// The size of a source drawn by the compositor in this format.
pub(crate) fn nested_canvas(collection: &Collection, source: &Source, format: Format) -> Option<Canvas> {
	let program = collection.canvas_of(format);
	match source {
		Source::Scene { scene } => Some(collection.scene(scene)?.canvas(program)),
		Source::Program => Some(program),
		_ => None,
	}
}

/// A source that reports the size used for placement with its frames.
fn from_frame(source: &Source) -> bool {
	matches!(
		source,
		Source::Camera { .. }
			| Source::Display { .. }
			| Source::Window { .. }
			| Source::PickedDisplay
			| Source::PickedWindow
			| Source::Image { .. }
			| Source::Media { .. }
			| Source::Broadcast { .. }
			| Source::Replay
			| Source::Role { source: None }
	)
}

pub(super) struct Pending {
	item: Item,
	capture: Source,
}

impl Pending {
	fn matches(&self, collection: &Collection, item: &Item) -> bool {
		let size = |rect: Rect| [rect.width, rect.height];
		let portrait = |item: &Item| item.portrait.as_ref().map(|place| (size(place.rect), place.crop));
		let same_capture = if self.capture.is_role() {
			// A role added while empty can take the size of its first picture.
			item.source == self.item.source && collection.sources.get(&item.source).is_some_and(Source::is_role)
		} else {
			collection.sources.get(collection.capture(&item.source)) == Some(&self.capture)
		};
		item.slot.is_none()
			&& item.format == self.item.format
			&& item.crop == self.item.crop
			&& size(item.rect) == size(self.item.rect)
			&& portrait(item) == portrait(&self.item)
			&& same_capture
	}
}

impl State {
	/// Finish the layer's placement when its source first supplies a size.
	pub(crate) fn size_on_first_frame(&mut self, layer: &Layer, index: usize) {
		let item = &self.collection.items(layer).expect("layer just inserted")[index];
		let capture = &self.collection.sources[self.collection.capture(&item.source)];
		if item.slot.is_none() && from_frame(capture) {
			self.sizing.insert(
				item.id,
				Pending {
					item: item.clone(),
					capture: capture.clone(),
				},
			);
		}
	}

	/// A resize, crop, slot, or source replacement cancels the fit.
	pub(super) fn retain_sizing(&mut self) {
		if self.sizing.is_empty() {
			return;
		}
		let mut absent: HashSet<_> = self.sizing.keys().copied().collect();
		for item in self.collection.layers().flat_map(|(_, items)| items) {
			if absent.remove(&item.id) && !self.sizing[&item.id].matches(&self.collection, item) {
				self.sizing.remove(&item.id);
			}
		}
		if self.can_redo() {
			// An undone addition can still restore the same item ID.
			for item in self.history.items() {
				absent.remove(&item.id);
			}
		}
		for id in absent {
			self.sizing.remove(&id);
		}
	}

	fn can_redo(&self) -> bool {
		self.history.position() < self.history.entries().len()
	}

	fn fitted_item(&self, layer: &Layer, item: &Item) -> Option<Item> {
		let capture = self.collection.capture(&item.source);
		let source = self.collection.sources.get(capture)?;
		if matches!(source, Source::Color { .. }) {
			return Some(item.clone());
		}
		let size = self.compositor.picture_size(capture);
		let source_crop = self
			.collection
			.video
			.get(self.collection.resolve(&item.source))
			.map_or_else(Crop::default, |video| video.crop);
		let fit = |rect, crop, format| {
			let (width, height) = nested_canvas(&self.collection, source, format)
				.map(|canvas| (canvas.width, canvas.height))
				.or(size)?;
			let crop = source_crop.then(&crop);
			let width = width as f32 * (1.0 - crop.left - crop.right);
			let height = height as f32 * (1.0 - crop.top - crop.bottom);
			let aspect = width / height;
			(aspect.is_finite() && aspect > 0.0).then(|| contain(rect, aspect))
		};
		let mut item = item.clone();
		item.rect = fit(item.rect, item.crop, Format::Landscape)?;
		// An implicit portrait placement already follows the landscape shape.
		if self.collection.dual(layer)
			&& let Some(placement) = &mut item.portrait
		{
			placement.rect = fit(placement.rect, placement.crop, Format::Portrait)?;
		}
		Some(item)
	}

	pub(super) fn size_ready_layers(&mut self) -> anyhow::Result<()> {
		// Recording a fit would otherwise discard unrelated redo entries.
		if self.sizing.is_empty() || self.can_redo() {
			return Ok(());
		}
		let sizing = &self.sizing;
		let ready: Vec<_> = self
			.collection
			.layers()
			.flat_map(|(layer, items)| {
				items.iter().enumerate().filter_map(move |(index, item)| {
					sizing.contains_key(&item.id).then_some((layer.clone(), index, item))
				})
			})
			.filter_map(|(layer, index, item)| {
				let fitted = self.fitted_item(&layer, item)?;
				let changed = fitted != *item;
				Some((layer, index, item.id, changed.then_some(fitted)))
			})
			.collect();
		if ready.is_empty() {
			return Ok(());
		}
		let mut draft = self.collection.draft("Fit newly added layers to their first pictures");
		let mut sized = Vec::with_capacity(ready.len());
		let mut changed = false;
		for (layer, index, id, item) in ready {
			sized.push(id);
			if let Some(item) = item {
				draft.set_item(&layer, index, item)?;
				changed = true;
			}
		}
		if changed {
			self.commit(draft, None)?;
		}
		for id in sized {
			self.sizing.remove(&id);
		}
		Ok(())
	}
}
