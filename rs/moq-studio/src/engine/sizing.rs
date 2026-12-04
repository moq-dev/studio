//! The first frame can finish placing a layer added with an unknown size.

use std::collections::HashSet;

use moq_scene::{Canvas, Change, Collection, Compositor, Crop, Edit, Format, Id, Item, Layer, Rect, Source};

use super::State;
use super::placement::{Among, corner, drawings, obscures};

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

/// Whether the first frame fits a chosen placement or also chooses an inset.
pub(crate) enum FirstFrame {
	Fit,
	Place,
}

pub(super) struct Pending {
	item: Item,
	capture: Source,
	first: FirstFrame,
}

struct Fitted {
	item: Item,
	aspects: Option<(f32, Option<f32>)>,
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
	pub(crate) fn size_on_first_frame(&mut self, layer: &Layer, index: usize, first: FirstFrame) {
		let item = &self.collection.items(layer).expect("layer just inserted")[index];
		let capture = &self.collection.sources[self.collection.capture(&item.source)];
		if item.slot.is_none() && from_frame(capture) {
			self.sizing.insert(
				item.id,
				Pending {
					item: item.clone(),
					capture: capture.clone(),
					first,
				},
			);
		}
	}

	/// Keep the user's placement once they edit or start dragging the layer.
	pub(crate) fn keep_placement(&mut self, id: Id) {
		if let Some(pending) = self.sizing.get_mut(&id) {
			pending.first = FirstFrame::Fit;
		}
	}

	pub(super) fn keep_edited_placements(&mut self, edit: &Edit) {
		for change in &edit.changes {
			if let Change::Item { before: Some(item), .. } = change {
				self.keep_placement(item.id);
			}
		}
	}

	/// A resize, crop, slot, or source replacement cancels the fit.
	pub(super) fn retain_sizing(&mut self) {
		if self.sizing.is_empty() {
			return;
		}
		let mut absent: HashSet<_> = self.sizing.keys().copied().collect();
		for item in self.collection.layers().flat_map(|(_, items)| items) {
			if absent.remove(&item.id) {
				let pending = self.sizing.get_mut(&item.id).expect("pending item");
				if !pending.matches(&self.collection, item) {
					self.sizing.remove(&item.id);
				} else if &pending.item != item {
					pending.first = FirstFrame::Fit;
				}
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

	fn fitted_item(&self, layer: &Layer, item: &Item, size: Option<(u32, u32)>) -> Option<Fitted> {
		let capture = self.collection.capture(&item.source);
		let source = self.collection.sources.get(capture)?;
		if matches!(source, Source::Color { .. }) {
			return Some(Fitted {
				item: item.clone(),
				aspects: None,
			});
		}
		let source_crop = self
			.collection
			.video
			.get(self.collection.resolve(&item.source))
			.map_or_else(Crop::default, |video| video.crop);
		let shape = |crop, format| {
			let (width, height) = nested_canvas(&self.collection, source, format)
				.map(|canvas| (canvas.width, canvas.height))
				.or(size)?;
			let crop = source_crop.then(&crop);
			let width = width as f32 * (1.0 - crop.left - crop.right);
			let height = height as f32 * (1.0 - crop.top - crop.bottom);
			let aspect = width / height;
			(aspect.is_finite() && aspect > 0.0).then_some(aspect)
		};
		let mut item = item.clone();
		let landscape = shape(item.crop, Format::Landscape)?;
		item.rect = contain(item.rect, landscape);
		// An implicit portrait placement already follows the landscape shape.
		let portrait = if self.collection.dual(layer)
			&& let Some(placement) = &mut item.portrait
		{
			let aspect = shape(placement.crop, Format::Portrait)?;
			placement.rect = contain(placement.rect, aspect);
			Some(aspect)
		} else {
			None
		};
		Some(Fitted {
			item,
			aspects: Some((landscape, portrait)),
		})
	}

	fn inset_if_covered(&self, collection: &Collection, layer: &Layer, index: usize, fitted: &mut Fitted) -> bool {
		let Some((landscape, portrait)) = fitted.aspects else {
			return false;
		};
		let canvas = collection.canvas(layer.scene.as_deref()).unwrap_or(collection.canvas);
		let (items, pinned) = drawings(self, collection, layer, Format::Landscape, canvas);
		let covered = obscures(collection, &items[index + 1..], fitted.item.rect);
		let tall = collection.canvas_of(Format::Portrait);
		let portrait = portrait.map(|aspect| (aspect, drawings(self, collection, layer, Format::Portrait, canvas)));
		let covered_in_portrait = portrait.as_ref().is_some_and(|(_, (items, _))| {
			obscures(
				collection,
				&items[index + 1..],
				collection.placement(&fitted.item, Format::Portrait).rect,
			)
		});
		if !covered && !covered_in_portrait {
			return false;
		}
		let inset = |mut items: Vec<Item>, pinned: &[Item], canvas, aspect| {
			items.remove(index);
			corner(
				&Among {
					items: &items,
					pinned,
					canvas,
				},
				Some(aspect),
			)
		};
		fitted.item.rect = inset(items, &pinned, canvas, landscape);
		if let Some((aspect, (items, pinned))) = portrait {
			fitted.item.portrait.as_mut().expect("fitted portrait").rect = inset(items, &pinned, tall, aspect);
		}
		true
	}

	pub(crate) fn size_ready_layers(
		&mut self,
		picture_size: impl Fn(&Compositor, &str) -> Option<(u32, u32)>,
	) -> anyhow::Result<()> {
		// Recording a fit would otherwise discard unrelated redo entries.
		if self.sizing.is_empty() || self.can_redo() {
			return Ok(());
		}
		let sizing = &self.sizing;
		let ready: Vec<_> = self
			.collection
			.layers()
			.flat_map(|(layer, items)| {
				items.iter().enumerate().rev().filter_map(move |(index, item)| {
					sizing
						.get(&item.id)
						.map(|pending| (layer.clone(), index, item, &pending.first))
				})
			})
			.filter_map(|(layer, index, item, first)| {
				let size = picture_size(&self.compositor, self.collection.capture(&item.source));
				let fitted = self.fitted_item(&layer, item, size)?;
				Some((layer, index, fitted, matches!(first, FirstFrame::Place)))
			})
			.collect();
		if ready.is_empty() {
			return Ok(());
		}
		let mut draft = self.collection.draft("Fit newly added layers to their first pictures");
		let mut sized = Vec::with_capacity(ready.len());
		let mut shifted = HashSet::new();
		let mut changed = false;
		for (layer, index, mut fitted, place) in ready {
			sized.push(fitted.item.id);
			let inset = place && self.inset_if_covered(draft.collection(), &layer, index, &mut fitted);
			let items = draft.collection().items(&layer).expect("fitting an existing layer");
			let front = items.len() - 1;
			if fitted.item != items[index] {
				draft.set_item(&layer, index, fitted.item)?;
				changed = true;
			}
			// Work from front to back so a move leaves every earlier index valid.
			if inset && index != front {
				draft.move_item(&layer, index, front)?;
				shifted.extend(layer.scene);
				changed = true;
			}
		}
		if changed {
			self.commit(draft, None)?;
		}
		for scene in shifted {
			self.shifted(&scene);
		}
		for id in sized {
			self.sizing.remove(&id);
		}
		Ok(())
	}
}
