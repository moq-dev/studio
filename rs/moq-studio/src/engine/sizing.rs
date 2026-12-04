//! The first frame can finish placing a layer added with an unknown size.

use moq_scene::{Collection, Id, Item, Layer, Rect, Source};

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
		item.slot.is_none()
			&& item.format == self.item.format
			&& item.crop == self.item.crop
			&& size(item.rect) == size(self.item.rect)
			&& portrait(item) == portrait(&self.item)
			&& collection.sources.get(collection.capture(&item.source)) == Some(&self.capture)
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

	/// A resize, crop, slot, source replacement or removal cancels the fit.
	pub(super) fn retain_sizing(&mut self) {
		if self.sizing.is_empty() {
			return;
		}
		let collection = &self.collection;
		let kept: std::collections::HashSet<Id> = collection
			.layers()
			.flat_map(|(_, items)| items)
			.filter(|item| {
				self.sizing
					.get(&item.id)
					.is_some_and(|fit| fit.matches(collection, item))
			})
			.map(|item| item.id)
			.collect();
		self.sizing.retain(|id, _| kept.contains(id));
	}

	pub(super) fn size_ready_layers(&mut self) -> anyhow::Result<()> {
		if self.sizing.is_empty() {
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
				let capture = self.collection.capture(&item.source);
				let (width, height) = self.compositor.picture_size(capture)?;
				let crop = self.collection.crop(item);
				let width = width as f32 * (1.0 - crop.left - crop.right);
				let height = height as f32 * (1.0 - crop.top - crop.bottom);
				let aspect = width / height;
				(aspect.is_finite() && aspect > 0.0).then_some((layer, index, item.clone(), aspect))
			})
			.collect();
		if ready.is_empty() {
			return Ok(());
		}
		let mut draft = self.collection.draft("Fit newly added layers to their first pictures");
		let mut sized = Vec::new();
		let mut changed = false;
		for (layer, index, mut item, aspect) in ready {
			sized.push(item.id);
			let before = item.clone();
			item.rect = contain(item.rect, aspect);
			// An implicit portrait placement already follows the landscape shape.
			if self.collection.dual(&layer)
				&& let Some(placement) = &mut item.portrait
			{
				placement.rect = contain(placement.rect, aspect);
			}
			if item != before {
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
