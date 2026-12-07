//! The first frame can finish placing a layer added with an unknown size.

use std::collections::HashSet;

use moq_scene::source::Status;
use moq_scene::{Canvas, Change, Collection, Compositor, Crop, Edit, Format, Id, Item, Layer, Rect, Source};

use super::State;
use super::placement::{Among, corner, drawable, drawings, obscures};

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
	stage: Stage,
}

enum Stage {
	/// Waits for its first picture to take its shape. For an untouched click
	/// addition, `place` holds the captures above it that were starting at Add,
	/// and the first picture also decides an inset.
	Shaping { place: Option<HashSet<String>> },
	/// Shaped and untouched, it rechecks whether it is covered each time one
	/// of the `starting` captures above it draws. The captures that were
	/// `idle`, neither drawn nor starting, when the recheck began never count,
	/// such as a replay that plays later.
	Recheck {
		starting: HashSet<String>,
		idle: HashSet<String>,
	},
}

struct Fitted {
	item: Item,
	aspects: Option<(f32, Option<f32>)>,
}

impl Pending {
	/// Keep the user's placement, and whether it still waits to take its shape.
	fn keep(&mut self) -> bool {
		match &mut self.stage {
			Stage::Shaping { place } => {
				*place = None;
				true
			}
			Stage::Recheck { .. } => false,
		}
	}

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
		if item.slot.is_some() {
			return;
		}
		// A nested scene already knows its size, so only what starts above it waits.
		if matches!(capture, Source::Scene { .. } | Source::Program) {
			if matches!(first, FirstFrame::Place) {
				self.place_when_drawn(layer, index);
			}
			return;
		}
		if from_frame(capture) {
			let place = match first {
				FirstFrame::Place => Some(self.undrawn_above(layer, index, &|capture| self.has_picture(capture)).0),
				FirstFrame::Fit => None,
			};
			self.sizing.insert(
				item.id,
				Pending {
					item: item.clone(),
					capture: capture.clone(),
					stage: Stage::Shaping { place },
				},
			);
		}
	}

	/// Recheck a click addition placed at its known shape when a layer above
	/// it that is still starting draws its first picture.
	pub(crate) fn place_when_drawn(&mut self, layer: &Layer, index: usize) {
		let item = &self.collection.items(layer).expect("layer just inserted")[index];
		let (starting, idle) = self.undrawn_above(layer, index, &|capture| self.has_picture(capture));
		if item.slot.is_some() || starting.is_empty() {
			return;
		}
		let capture = self.collection.sources[self.collection.capture(&item.source)].clone();
		self.sizing.insert(
			item.id,
			Pending {
				item: item.clone(),
				capture,
				stage: Stage::Recheck { starting, idle },
			},
		);
	}

	fn has_picture(&self, capture: &str) -> bool {
		self.compositor.picture_size(capture).is_some()
	}

	/// The captures of the visible layers above `index` with nothing drawn, as
	/// `drew` says: those still starting, and the idle rest. A broadcast is
	/// live once announced, before its first picture; an idle replay is live
	/// with nothing to come.
	fn undrawn_above(
		&self,
		layer: &Layer,
		index: usize,
		drew: &dyn Fn(&str) -> bool,
	) -> (HashSet<String>, HashSet<String>) {
		let items = self.collection.items(layer).unwrap_or_default();
		items[index + 1..]
			.iter()
			.filter(|item| item.visible)
			.map(|item| self.collection.capture(&item.source))
			.filter(|capture| !drawable(&self.collection, capture, drew))
			.map(str::to_string)
			.partition(|capture| {
				self.sources.get(capture).is_some_and(|feed| match feed.status() {
					Status::Starting => true,
					Status::Live => matches!(feed.source(), Source::Broadcast { .. }),
					_ => false,
				})
			})
	}

	/// Keep the user's placement once they edit or start dragging the layer.
	pub(crate) fn keep_placement(&mut self, id: Id) {
		if let Some(pending) = self.sizing.get_mut(&id)
			&& !pending.keep()
		{
			self.sizing.remove(&id);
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
				let moved = &pending.item != item;
				if !pending.matches(&self.collection, item) || (moved && !pending.keep()) {
					self.sizing.remove(&item.id);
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

	fn inset_if_covered(
		&self,
		collection: &Collection,
		layer: &Layer,
		index: usize,
		fitted: &mut Fitted,
		drew: &dyn Fn(&str) -> bool,
	) -> bool {
		let Some((landscape, portrait)) = fitted.aspects else {
			return false;
		};
		let canvas = collection.canvas(layer.scene.as_deref()).unwrap_or(collection.canvas);
		let (items, pinned) = drawings(self, collection, layer, Format::Landscape, canvas, drew);
		let covered = obscures(collection, &items[index + 1..], fitted.item.rect);
		let tall = collection.canvas_of(Format::Portrait);
		let portrait = portrait.map(|aspect| {
			(
				aspect,
				drawings(self, collection, layer, Format::Portrait, canvas, drew),
			)
		});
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

	/// The shapes an already sized layer takes in each picture.
	fn shaped(&self, layer: &Layer, item: &Item) -> Fitted {
		let aspect = |rect: &Rect| rect.width / rect.height;
		let portrait = item
			.portrait
			.as_ref()
			.filter(|_| self.collection.dual(layer))
			.map(|place| aspect(&place.rect));
		Fitted {
			item: item.clone(),
			aspects: Some((aspect(&item.rect), portrait)),
		}
	}

	pub(crate) fn size_ready_layers(
		&mut self,
		picture_size: impl Fn(&Compositor, &str) -> Option<(u32, u32)>,
	) -> anyhow::Result<()> {
		// Recording a fit would otherwise discard unrelated redo entries.
		if self.sizing.is_empty() || self.can_redo() {
			return Ok(());
		}
		let picture = |capture: &str| picture_size(&self.compositor, capture).is_some();
		let sizing = &self.sizing;
		let ready: Vec<_> = self
			.collection
			.layers()
			.flat_map(|(layer, items)| {
				items.iter().enumerate().rev().filter_map(move |(index, item)| {
					sizing
						.get(&item.id)
						.map(|pending| (layer.clone(), index, item, pending))
				})
			})
			.filter_map(|(layer, index, item, pending)| {
				// What it rechecks against: the captures it still waits on, and
				// those that never count, or `None` to count all that drew.
				let (fitted, check) = match &pending.stage {
					Stage::Shaping { place } => {
						let size = picture_size(&self.compositor, self.collection.capture(&item.source));
						(
							self.fitted_item(&layer, item, size)?,
							place.as_ref().map(|starting| (starting, None)),
						)
					}
					Stage::Recheck { starting, idle } => {
						if !starting.iter().any(|capture| picture(capture)) {
							return None;
						}
						(self.shaped(&layer, item), Some((starting, Some(idle))))
					}
				};
				let check = check.map(|(starting, idle): (&HashSet<String>, Option<&HashSet<String>>)| {
					let starting: HashSet<String> =
						starting.iter().filter(|capture| !picture(capture)).cloned().collect();
					(starting, idle.cloned())
				});
				Some((layer, index, fitted, check))
			})
			.collect();
		if ready.is_empty() {
			return Ok(());
		}
		let mut draft = self.collection.draft("Fit newly added layers to their first pictures");
		let mut waiting = Vec::new();
		let mut changed = false;
		for (layer, index, mut fitted, check) in ready {
			let pending = self.sizing.remove(&fitted.item.id).expect("pending item");
			let inset = check.as_ref().is_some_and(|(_, idle)| {
				let drew = |capture: &str| idle.as_ref().is_none_or(|idle| !idle.contains(capture)) && picture(capture);
				self.inset_if_covered(draft.collection(), &layer, index, &mut fitted, &drew)
			});
			// Still behind layers that have yet to draw, it waits for them.
			if !inset
				&& let Some((starting, idle)) = check
				&& !starting.is_empty()
			{
				waiting.push((pending, starting, idle));
			}
			let items = draft.collection().items(&layer).expect("fitting an existing layer");
			let front = items.len() - 1;
			if fitted.item != items[index] {
				draft.set_item(&layer, index, fitted.item)?;
				changed = true;
			}
			// Work from front to back so a move leaves every earlier index valid.
			if inset && index != front {
				draft.move_item(&layer, index, front)?;
				changed = true;
			}
		}
		if changed {
			self.commit(draft, None)?;
		}
		// Its own fit is no touch, so it keeps waiting at its fitted place.
		for (mut pending, starting, idle) in waiting {
			let id = pending.item.id;
			let found = self.collection.layers().find_map(|(layer, items)| {
				let index = items.iter().position(|item| item.id == id)?;
				Some((layer.clone(), index, items[index].clone()))
			});
			if let Some((layer, index, item)) = found {
				// A recheck keeps the idle captures it began with; one that
				// begins now treats what has yet to draw and is not starting as idle.
				let idle = idle.unwrap_or_else(|| {
					let picture = |capture: &str| picture_size(&self.compositor, capture).is_some();
					let (_, idle) = self.undrawn_above(&layer, index, &picture);
					idle.into_iter().filter(|capture| !starting.contains(capture)).collect()
				});
				pending.stage = Stage::Recheck { starting, idle };
				pending.item = item;
				self.sizing.insert(id, pending);
			}
		}
		Ok(())
	}
}
