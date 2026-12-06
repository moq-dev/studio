//! Where each part of the window goes: one pure function of the window's size
//! and the picture's shape, so it is tested without a window.
//!
//! The picture is larger than any other part of the window but the title bar,
//! and as large as the window allows; the scenes and the panic key take
//! whichever side is left over, in one of the mock-ups' three
//! arrangements (`quest/m0/ux/mock/shell.html` and `overhaul.html`): `studio`,
//! `portrait`, and `compact`. Each part gives way in a small window, so the
//! picture stays the largest of them. The panic key's slot and the pages'
//! sidebar are there only while they hold something.

use egui::{Rect, Vec2, pos2, vec2};

/// The smallest window, at which every part still has room and the picture
/// is still the largest, whatever its shape.
pub const MIN: Vec2 = vec2(640.0, 600.0);

/// The title bar's height, and its height when the window stacks.
const TITLE: f32 = 48.0;
const TITLE_STACKED: f32 = 44.0;

/// The strip under the picture in the wide arrangement, and its panic slot's
/// width.
const STRIP: f32 = 112.0;
const PANIC: f32 = 112.0;

/// The tall arrangement's columns: the pages, and the scenes, two pads wide
/// at most and one at least, narrowing with the window.
const SIDEBAR: f32 = 64.0;
const SCENES_COLUMN: [f32; 2] = [120.0, 212.0];
/// The panic key and the buttons beside it, under the tall arrangement's
/// scenes.
const PANIC_TALL: f32 = 96.0;

/// The stacked arrangement's row of scenes and the panic key.
const SCENES_ROW: f32 = 112.0;

/// The narrowest the scenes get beside the panic key in the wide
/// arrangement: two pads and the one that adds a scene.
const SCENES_MIN: f32 = 2.0 * 124.0 + 10.0 + 52.0 + 32.0;

/// The narrowest window the wide arrangement's full title bar takes, so a
/// window snapped to half a laptop's screen stacks, with the compact one.
const WIDE_MIN: f32 = 874.0;

/// Room around the picture for its tally frame, its glow, and its tag.
const FRAME: f32 = 20.0;

/// The narrowest and shortest the stage gets before an arrangement is out.
const STAGE_MIN: f32 = 120.0;

/// What the window holds beside the picture, which its layout makes room for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holds {
	/// Whether more than one page is listed, which a portrait show's sidebar
	/// holds.
	pub pages: bool,
	/// Whether the panic key, or Replay & review's clip and marker, have a
	/// slot.
	pub panic: bool,
}

/// How the window is arranged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrangement {
	/// The pages in the title bar, and the scenes and the panic key in one
	/// strip under the picture: a landscape show.
	Wide,
	/// The pages in a sidebar, if there are several, the scenes in a column
	/// over the panic key beside it, then the picture: a portrait show.
	Tall,
	/// The picture, then the scenes beside the panic key, each as wide as the
	/// window: a window snapped to half a screen.
	Stacked,
}

impl Arrangement {
	/// Every arrangement, the one a tie goes to first.
	const ALL: [Self; 3] = [Self::Wide, Self::Tall, Self::Stacked];
}

/// Where each part of the window goes, in points from its top left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
	pub arrangement: Arrangement,
	pub title: Rect,
	/// The pages' sidebar, or `None` while they sit in the title bar or
	/// there is only one.
	pub sidebar: Option<Rect>,
	/// What holds the picture, on the stage's wash.
	pub stage: Rect,
	/// The picture itself, as large as the stage holds at its shape, with
	/// room around it for its frame.
	pub picture: Rect,
	pub scenes: Rect,
	/// The panic key's slot, while it holds anything.
	pub panic: Option<Rect>,
}

impl Layout {
	/// The arrangement of a window `window` large, at least [`MIN`], showing
	/// a picture of `shape` (width over height) beside what it `holds`, that
	/// gives the picture the most room while it is the largest part, or the
	/// most room at all if none keeps it the largest. The stacked one, the
	/// wide one with a compact title bar, only where the wide one does not
	/// keep the picture the largest.
	pub fn new(window: Vec2, shape: f32, holds: Holds) -> Self {
		let (window, shape) = clean(window, shape);
		let mut best: Option<Self> = None;
		for arrangement in Arrangement::ALL {
			let wide = best.filter(|best| best.arrangement == Arrangement::Wide);
			if arrangement == Arrangement::Stacked && wide.is_some_and(|wide| wide.largest()) {
				continue;
			}
			let Some(layout) = Self::arrange(arrangement, window, shape, holds) else {
				continue;
			};
			// Strictly better, so a tie keeps the earlier arrangement.
			let better = |best: Self| (layout.largest(), area(layout.picture)) > (best.largest(), area(best.picture));
			if best.is_none_or(better) {
				best = Some(layout);
			}
		}
		best.expect("the stacked arrangement fits any window of at least MIN")
	}

	/// The parts the picture shares the window with, beside the title bar,
	/// which spans the window's width whatever the picture's shape.
	pub fn parts(&self) -> impl Iterator<Item = Rect> {
		[self.scenes].into_iter().chain(self.panic).chain(self.sidebar)
	}

	/// Whether the picture is larger than every other part.
	fn largest(&self) -> bool {
		self.parts().all(|part| area(self.picture) >= area(part))
	}

	/// Every part moved `by`, such as to where the window's contents start.
	pub fn translate(self, by: Vec2) -> Self {
		Self {
			title: self.title.translate(by),
			sidebar: self.sidebar.map(|sidebar| sidebar.translate(by)),
			stage: self.stage.translate(by),
			picture: self.picture.translate(by),
			scenes: self.scenes.translate(by),
			panic: self.panic.map(|panic| panic.translate(by)),
			..self
		}
	}

	/// `arrangement` in `window`, or `None` if it leaves a part too little room.
	fn arrange(arrangement: Arrangement, window: Vec2, shape: f32, holds: Holds) -> Option<Self> {
		let at = |x: f32, y: f32, width: f32, height: f32| Rect::from_min_size(pos2(x, y), vec2(width, height));
		let (w, h) = (window.x, window.y);
		let panic = if holds.panic { PANIC } else { 0.0 };
		let layout = match arrangement {
			Arrangement::Wide => {
				let scenes = w - panic;
				let stage = h - TITLE - STRIP;
				if w < WIDE_MIN || scenes < SCENES_MIN || stage < STAGE_MIN {
					return None;
				}
				let strip = h - STRIP;
				Self {
					arrangement,
					title: at(0.0, 0.0, w, TITLE),
					sidebar: None,
					stage: at(0.0, TITLE, w, stage),
					picture: Rect::NOTHING,
					scenes: at(0.0, strip, scenes, STRIP),
					panic: holds.panic.then(|| at(scenes, strip, PANIC, STRIP)),
				}
			}
			Arrangement::Tall => {
				let sidebar = if holds.pages { SIDEBAR } else { 0.0 };
				let panic = if holds.panic { PANIC_TALL } else { 0.0 };
				let [least, most] = SCENES_COLUMN;
				let scenes = (w * 0.15).min(h * 0.3).clamp(least, most).round();
				let stage = w - sidebar - scenes;
				let body = h - TITLE;
				if stage < STAGE_MIN || body - panic < STAGE_MIN {
					return None;
				}
				Self {
					arrangement,
					title: at(0.0, 0.0, w, TITLE),
					sidebar: holds.pages.then(|| at(0.0, TITLE, SIDEBAR, body)),
					stage: at(sidebar + scenes, TITLE, stage, body),
					picture: Rect::NOTHING,
					scenes: at(sidebar, TITLE, scenes, body - panic),
					panic: holds.panic.then(|| at(sidebar, h - PANIC_TALL, scenes, PANIC_TALL)),
				}
			}
			Arrangement::Stacked => Self::stacked(window, shape, holds.panic)?,
		};
		Some(Self {
			picture: fit(layout.stage.shrink(FRAME), shape),
			..layout
		})
	}

	/// The stacked arrangement in `window`, with the panic key's slot if
	/// `panic`, or `None` if that leaves the stage too little room.
	fn stacked(window: Vec2, shape: f32, panic: bool) -> Option<Self> {
		let at = |x: f32, y: f32, width: f32, height: f32| Rect::from_min_size(pos2(x, y), vec2(width, height));
		let w = window.x;
		let stage = window.y - TITLE_STACKED - SCENES_ROW;
		if stage < STAGE_MIN {
			return None;
		}
		let row = TITLE_STACKED + stage;
		let stage = at(0.0, TITLE_STACKED, w, stage);
		let scenes = if panic { w - PANIC } else { w };
		Some(Self {
			arrangement: Arrangement::Stacked,
			title: at(0.0, 0.0, w, TITLE_STACKED),
			sidebar: None,
			stage,
			picture: fit(stage.shrink(FRAME), shape),
			scenes: at(0.0, row, scenes, SCENES_ROW),
			panic: panic.then(|| at(scenes, row, PANIC, SCENES_ROW)),
		})
	}
}

/// `window` at least [`MIN`], and `shape` a picture's, landscape if it is
/// none.
fn clean(window: Vec2, shape: f32) -> (Vec2, f32) {
	let shape = if shape.is_finite() && shape > 0.0 {
		shape
	} else {
		16.0 / 9.0
	};
	(window.max(MIN), shape)
}

/// The largest rectangle of `shape` (width over height) centered in `rect`.
pub fn fit(rect: Rect, shape: f32) -> Rect {
	let mut size = vec2(rect.width(), rect.width() / shape);
	if size.y > rect.height() {
		size = vec2(rect.height() * shape, rect.height());
	}
	Rect::from_center_size(rect.center(), size.max(Vec2::ZERO))
}

/// The landscape and portrait pictures of a show going out in both, of
/// `shapes` (width over height), side by side `gap` apart: as tall as fits
/// in `rect`, and centered in it.
pub fn pair(rect: Rect, shapes: [f32; 2], gap: f32) -> [Rect; 2] {
	let [landscape, portrait] = shapes;
	let tall = rect
		.height()
		.min((rect.width() - gap).max(0.0) / (landscape + portrait))
		.max(0.0);
	let wide = tall * (landscape + portrait) + gap;
	let min = pos2(rect.center().x - wide / 2.0, rect.center().y - tall / 2.0);
	let first = Rect::from_min_size(min, vec2(tall * landscape, tall));
	let second = Rect::from_min_size(pos2(first.right() + gap, min.y), vec2(tall * portrait, tall));
	[first, second]
}

/// The shape, width over height, of the pair [`pair`] places, with a gap
/// `gap` of their height between them.
pub fn pair_shape(shapes: [f32; 2], gap: f32) -> f32 {
	shapes[0] + shapes[1] + gap
}

fn area(rect: Rect) -> f32 {
	rect.width().max(0.0) * rect.height().max(0.0)
}

#[cfg(test)]
mod tests {
	use super::*;

	const LANDSCAPE: f32 = 16.0 / 9.0;
	const PORTRAIT: f32 = 9.0 / 16.0;

	/// One page, and the panic key's slot.
	fn holds() -> Holds {
		Holds {
			pages: false,
			panic: true,
		}
	}

	/// The mock-ups' three frames: a landscape show at 1440x900 has the strip
	/// under the picture, a portrait one the columns beside it, and a window
	/// snapped to half the screen stacks.
	#[test]
	fn the_mock_ups_arrangements() {
		let window = vec2(1440.0, 900.0);
		assert_eq!(Layout::new(window, LANDSCAPE, holds()).arrangement, Arrangement::Wide);
		let portrait = Layout::new(window, PORTRAIT, holds());
		assert_eq!(portrait.arrangement, Arrangement::Tall);
		assert!(portrait.sidebar.is_none(), "one page needs no sidebar");
		let pages = Layout::new(window, PORTRAIT, Holds { pages: true, ..holds() });
		assert!(pages.sidebar.is_some(), "a portrait show's pages are in a sidebar");
		assert_eq!(
			Layout::new(vec2(711.0, 872.0), LANDSCAPE, holds()).arrangement,
			Arrangement::Stacked
		);
	}

	/// Without a panic key, its slot goes to the scenes.
	#[test]
	fn no_panic_key_leaves_its_room_to_the_scenes() {
		let window = vec2(1440.0, 900.0);
		for shape in [LANDSCAPE, PORTRAIT] {
			let with = Layout::new(window, shape, holds());
			let without = Layout::new(
				window,
				shape,
				Holds {
					panic: false,
					..holds()
				},
			);
			assert!(with.panic.is_some() && without.panic.is_none());
			assert!(area(without.scenes) >= area(with.scenes));
		}
	}

	/// Both pictures of a show going out in both fit side by side, as tall
	/// as the room allows, with the gap between them.
	#[test]
	fn a_pair_fits_side_by_side() {
		let room = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 400.0));
		let [landscape, portrait] = pair(room, [LANDSCAPE, PORTRAIT], 20.0);
		assert!(room.contains_rect(landscape.union(portrait)));
		assert_eq!(landscape.height(), portrait.height());
		assert!((portrait.left() - landscape.right() - 20.0).abs() < 1e-3);
		assert!((landscape.width() / landscape.height() - LANDSCAPE).abs() < 1e-3);
		assert!((portrait.width() / portrait.height() - PORTRAIT).abs() < 1e-3);
		// Too narrow for the full height, the pair is as wide as the room.
		let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 400.0));
		let [landscape, portrait] = pair(narrow, [LANDSCAPE, PORTRAIT], 20.0);
		assert!((portrait.right() - landscape.left() - 600.0).abs() < 1e-3);
	}

	/// For every size from the smallest up, of every shape of picture: every
	/// part is inside the window, none overlaps another, the picture is
	/// inside its stage and larger than every part beside the title bar, and
	/// no other arrangement that keeps it so would give it more room.
	#[test]
	fn nothing_overlaps_and_the_picture_is_largest() {
		let shapes = [LANDSCAPE, PORTRAIT, 1.0, 4.0 / 3.0, 3.0 / 4.0, 21.0 / 9.0, 9.0 / 21.0];
		let mut width = MIN.x;
		while width <= 3840.0 {
			let mut height = MIN.y;
			while height <= 2160.0 {
				let window = vec2(width, height);
				let bounds = Rect::from_min_size(egui::Pos2::ZERO, window);
				for shape in shapes {
					// With the pages and the panic key, and without, which only
					// frees room.
					for (pages, panic) in [(true, true), (true, false), (false, true), (false, false)] {
						let holds = Holds { pages, panic };
						let layout = Layout::new(window, shape, holds);
						let case = format!("{window:?} {shape} {holds:?}: {layout:?}");
						fits(&layout, bounds, &case);
						assert!(layout.largest(), "the picture is not the largest, {case}");
						for arrangement in Arrangement::ALL {
							// The stacked one gives way to the wide one, whose
							// title bar is all it gives up.
							if arrangement == Arrangement::Stacked && layout.arrangement == Arrangement::Wide {
								continue;
							}
							let other = Layout::arrange(arrangement, window, shape, holds);
							if let Some(other) = other.filter(Layout::largest) {
								assert!(
									area(layout.picture) >= area(other.picture),
									"{arrangement:?} is larger, {case}"
								);
							}
						}
					}
				}
				height += 20.0;
			}
			width += 20.0;
		}
	}

	/// A window smaller than the smallest is laid out as the smallest, so
	/// nothing is cut off on a desktop that ignores the minimum.
	#[test]
	fn a_smaller_window_is_laid_out_as_the_smallest() {
		assert_eq!(
			Layout::new(vec2(100.0, 50.0), LANDSCAPE, holds()),
			Layout::new(MIN, LANDSCAPE, holds())
		);
	}

	/// Every part of `layout` inside `bounds`, none overlapping another, and
	/// the picture inside its stage.
	fn fits(layout: &Layout, bounds: Rect, case: &str) {
		let parts: Vec<Rect> = [layout.title, layout.stage, layout.scenes]
			.into_iter()
			.chain(layout.panic)
			.chain(layout.sidebar)
			.collect();
		for (index, part) in parts.iter().enumerate() {
			assert!(part.is_positive(), "an empty part, {case}");
			assert!(bounds.contains_rect(*part), "a part outside the window, {case}");
			for other in &parts[index + 1..] {
				assert!(!part.intersects(*other) || touching(*part, *other), "overlap, {case}");
			}
		}
		assert!(layout.stage.contains_rect(layout.picture), "{case}");
	}

	/// Whether `a` and `b` only share an edge.
	fn touching(a: Rect, b: Rect) -> bool {
		let overlap = a.intersect(b);
		overlap.width() <= 0.0 || overlap.height() <= 0.0
	}
}
