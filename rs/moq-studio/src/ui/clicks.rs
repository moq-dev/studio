//! Pairs the picture's own clicks into double-clicks.

use egui::{InputOptions, Pos2, Rect};

#[cfg(test)]
mod test;

/// The picture's last click, while a second can still pair with it. egui
/// counts clicks anywhere in the window, and calls a double-click soon after
/// another click a triple.
#[derive(Default)]
pub(super) struct Clicks(Option<(Pos2, f64)>);

impl Clicks {
	/// Whether a click released at `at`, `now` in egui's time, is the second
	/// of a pair on `picture`. A click is in at most one pair, and one off
	/// the picture is in none.
	pub(super) fn second(&mut self, at: Pos2, now: f64, picture: Rect, options: &InputOptions) -> bool {
		let first = self.0.take();
		if !picture.contains(at) {
			return false;
		}
		let paired = first.is_some_and(|(pos, time)| {
			now - time < options.max_double_click_delay && pos.distance(at) < options.max_click_dist
		});
		if !paired {
			self.0 = Some((at, now));
		}
		paired
	}

	/// Start over, so the next click is a first one.
	pub(super) fn clear(&mut self) {
		self.0 = None;
	}
}
