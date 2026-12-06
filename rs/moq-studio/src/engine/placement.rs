//! Where a scene's layers are drawn and whether a new picture needs an inset.

use moq_scene::place::Placement;
use moq_scene::{Canvas, Collection, Format, Item, Layer, Rect, Source};

use super::{State, sizing::contain};

/// How much of the canvas's width a picture-in-picture takes.
const PIP: f32 = 0.3;
/// How far a picture-in-picture sits from the canvas's edges, as a part of
/// its width.
const MARGIN: f32 = 0.025;
/// How much of an area must be covered to hide what is behind it.
const COVERS: f32 = 0.9;

/// Where a new layer goes in one picture: among `items`, a layer's layers
/// where that picture draws them on `canvas`, under `pinned`, those always
/// on top, which hide a corner but take no part in the order.
#[derive(Clone, Copy)]
pub(crate) struct Among<'a> {
	pub(crate) items: &'a [Item],
	pub(crate) pinned: &'a [Item],
	pub(crate) canvas: Canvas,
}

/// Whether the visible layers above `rect` cover nearly all of it.
pub(crate) fn obscures(collection: &Collection, items: &[Item], rect: Rect) -> bool {
	let obscurers: Vec<_> = items
		.iter()
		.filter(|item| item.visible)
		.filter_map(|item| {
			// An overlay can be see-through anywhere in its bounds.
			let alpha = match collection.sources.get(collection.capture(&item.source)) {
				Some(Source::Overlay { .. } | Source::Role { source: None }) => return None,
				Some(Source::Color { color }) => f32::from(color.0[3]) / 255.0,
				_ => 1.0,
			};
			let opacity = collection.filters(item).fold(alpha, |opacity, filter| match filter {
				moq_scene::Filter::Opacity { amount } => opacity * amount,
				_ => opacity,
			});
			(opacity > 0.0).then_some((&item.rect, opacity))
		})
		.collect();
	covered(rect, &obscurers) >= COVERS
}

/// Whether `rect` covers nearly all of `canvas`.
fn covers(canvas: Canvas, rect: &Rect) -> bool {
	covered(Rect::fill(&canvas), &[(rect, 1.0)]) >= COVERS
}

/// The combined opacity of the layers over one point.
fn obscured(layers: &[(&Rect, f32)], x: f32, y: f32) -> f32 {
	let under = |rect: &Rect| rect.x <= x && x < rect.x + rect.width && rect.y <= y && y < rect.y + rect.height;
	1.0 - layers
		.iter()
		.filter(|(rect, _)| under(rect))
		.map(|(_, opacity)| 1.0 - opacity)
		.product::<f32>()
}

/// The fraction of `bounds` obscured by `layers`, weighting each cell by opacity.
fn covered(bounds: Rect, layers: &[(&Rect, f32)]) -> f32 {
	let cuts = |edges: &mut dyn Iterator<Item = f32>, start: f32, end: f32| {
		let mut cuts: Vec<f32> = edges.map(|edge| edge.clamp(start, end)).chain([start, end]).collect();
		cuts.sort_by(f32::total_cmp);
		cuts.dedup();
		cuts
	};
	let xs = cuts(
		&mut layers.iter().flat_map(|(rect, _)| [rect.x, rect.x + rect.width]),
		bounds.x,
		bounds.x + bounds.width,
	);
	let ys = cuts(
		&mut layers.iter().flat_map(|(rect, _)| [rect.y, rect.y + rect.height]),
		bounds.y,
		bounds.y + bounds.height,
	);
	let mut area = 0.0;
	for x in xs.windows(2) {
		for y in ys.windows(2) {
			let (cx, cy) = ((x[0] + x[1]) / 2.0, (y[0] + y[1]) / 2.0);
			area += obscured(layers, cx, cy) * (x[1] - x[0]) * (y[1] - y[0]);
		}
	}
	area / (bounds.width * bounds.height)
}

/// A picture-in-picture on the canvas `among` names, at the canvas's shape
/// unless `shape` gives one, in the first corner clear of its layers that
/// don't cover it and those always on top, the bottom right first, or else
/// the bottom right.
pub(crate) fn corner(among: &Among, shape: Option<f32>) -> Rect {
	let Among { items, pinned, canvas } = *among;
	let (width, height) = (canvas.width as f32, canvas.height as f32);
	let shape = shape.unwrap_or(width / height);
	let bounds = Rect {
		x: 0.0,
		y: 0.0,
		width: (width * PIP).round().max(1.0),
		height,
	};
	let fitted = contain(bounds, shape);
	let (w, h) = (fitted.width, fitted.height);
	// Each margin no larger than the room its axis leaves.
	let margin = (width * MARGIN).round();
	let (left, top) = (
		margin.min(((width - w) / 2.0).floor()),
		margin.min(((height - h) / 2.0).floor()),
	);
	let (right, bottom) = (width - left - w, height - top - h);
	let corners = [(right, bottom), (left, bottom), (right, top), (left, top)];
	let others: Vec<&Rect> = items
		.iter()
		.chain(pinned)
		.filter(|item| item.visible && !covers(canvas, &item.rect))
		.map(|item| &item.rect)
		.collect();
	let overlaps =
		|a: &Rect, b: &Rect| a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;
	let pip = |(x, y)| Rect {
		x,
		y,
		width: w,
		height: h,
	};
	corners
		.into_iter()
		.map(pip)
		.find(|rect| others.iter().all(|other| !overlaps(rect, other)))
		.unwrap_or_else(|| pip(corners[0]))
}

/// The scene's layers and any pinned layers above them, with only drawable
/// pictures visible, as `drew` says which captures have a picture.
pub(crate) fn drawings(
	state: &State,
	collection: &Collection,
	layer: &Layer,
	format: Format,
	canvas: Canvas,
	drew: &dyn Fn(&str) -> bool,
) -> (Vec<Item>, Vec<Item>) {
	let drawing = |layer| {
		let mut items = drawn_items(state, collection, layer, format);
		for item in items.iter_mut().filter(|item| item.visible) {
			item.visible = drawable(collection, collection.capture(&item.source), drew);
		}
		items
	};
	let items = drawing(layer);
	let pinned = if layer.scene.is_some() && canvas.size() == collection.canvas.size() {
		drawing(&Layer::top())
	} else {
		Vec::new()
	};
	(items, pinned)
}

/// Whether the source `capture` names has a picture to draw, as `drew` says
/// for a capture. Colors, nested scenes, and the program draw without one.
pub(crate) fn drawable(collection: &Collection, capture: &str, drew: &dyn Fn(&str) -> bool) -> bool {
	match collection.sources.get(capture) {
		Some(Source::Color { .. } | Source::Scene { .. } | Source::Program) => true,
		Some(_) => drew(capture),
		None => false,
	}
}

/// The layer's items at the places the selected format draws them.
pub(crate) fn placed(state: &State, layer: &Layer, format: Format) -> Vec<Item> {
	drawn_items(state, state.collection(), layer, format)
}

fn drawn_items(state: &State, collection: &Collection, layer: &Layer, format: Format) -> Vec<Item> {
	let format = collection.format_of(layer, format);
	let items = collection.items(layer).unwrap_or_default();
	let rendered_items = state.collection().items(layer).unwrap_or_default();
	let arranged = rendered(state, layer.scene.as_deref(), format, rendered_items);
	items
		.iter()
		.enumerate()
		.map(|(index, item)| {
			let mut drawn = at_rest(state, layer, &collection.portrayed(item, format), format);
			if item.slot.is_some()
				&& let Some(arranged) = arranged
			{
				// A first-frame fit can move a free layer to the front of the draft.
				let placed = arranged
					.get(index)
					.filter(|placed| placed.id == item.id)
					.or_else(|| arranged.iter().find(|placed| placed.id == item.id));
				if let Some(placed) = placed {
					drawn.rect = placed.rect;
					drawn.visible &= placed.visible;
				}
			}
			drawn
		})
		.collect()
}

/// How the last render placed `item`, one of `layer`, in `format`'s
/// picture while it keeps clear. Keeping clear places only the landscape
/// picture, so none in the portrait one.
pub(crate) fn held<'a>(state: &'a State, layer: &Layer, item: &Item, format: Format) -> Option<&'a Placement> {
	item.keep_clear?;
	layer.scene.as_ref()?;
	if state.collection().format_of(layer, format) != Format::Landscape {
		return None;
	}
	state.compositor.placement(item.id)
}

/// `item`, one of `layer`, resting where `format`'s picture draws it: a
/// layer keeping clear where it was placed.
pub(crate) fn at_rest(state: &State, layer: &Layer, item: &Item, format: Format) -> Item {
	match held(state, layer, item, format) {
		Some(placement) => Item {
			rect: placement.drawn(item.rect),
			..item.clone()
		},
		None => item.clone(),
	}
}

/// The items of the scene called `scene` as the last render arranged them in
/// `format`'s picture, if it rendered `items` in their order. An edit leaves
/// it a frame behind, when a reorder keeps the count but not which item is
/// where, so it pairs each by identity.
pub(crate) fn rendered<'a>(
	state: &'a State,
	scene: Option<&str>,
	format: Format,
	items: &[Item],
) -> Option<&'a [Item]> {
	let arranged = state.compositor.placed(format, scene?)?;
	same(arranged, items).then_some(arranged)
}

/// Whether `a` and `b` are the same layers in the same order.
fn same(a: &[Item], b: &[Item]) -> bool {
	a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.id == b.id)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A placement the last render left for other layers is never paired
	/// with these: a reorder or a reload keeps the count but not the layers.
	#[test]
	fn a_placement_pairs_only_with_the_layers_it_was_rendered_for() {
		let items: Vec<Item> = ["a", "b", "c"]
			.into_iter()
			.map(|source| Item::new(source, Rect::default()))
			.collect();
		assert!(same(&items, &items));
		let mut swapped = items.clone();
		swapped.swap(1, 2);
		assert!(!same(&items, &swapped), "reordered");
		let reloaded: Vec<Item> = items.iter().map(|item| Item::new(&item.source, item.rect)).collect();
		assert!(!same(&items, &reloaded), "each layer fresh");
		assert!(!same(&items, &items[..2]), "one fewer");
	}
}
