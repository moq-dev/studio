//! Pair a control's own primary clicks, including on drag-only sliders.

use egui::{Id, InputOptions, PointerButton, Pos2, Rect, Response};

#[cfg(test)]
mod test;

/// egui counts clicks anywhere in the window and reports a double-click
/// soon after a single as a triple. Keep just the last unpaired click.
#[derive(Default)]
pub struct DoubleClick(Option<(Id, Pos2, f64)>);

impl DoubleClick {
	/// Whether this release completes a pair on the same widget. An
	/// off-rect release breaks the sequence even within the click distance.
	pub fn second(&mut self, id: Id, at: Pos2, now: f64, rect: Rect, options: &InputOptions) -> bool {
		let first = self.0.take();
		if !rect.contains(at) {
			return false;
		}
		let paired = first.is_some_and(|(widget, pos, time)| {
			id == widget && now - time < options.max_double_click_delay && pos.distance(at) < options.max_click_dist
		});
		if !paired {
			self.0 = Some((id, at, now));
		}
		paired
	}

	/// A slider starts dragging on press, so has no clicked response.
	/// Require the pointer's release to qualify as a click even there.
	pub fn response(&mut self, response: &Response) -> bool {
		let primary = PointerButton::Primary;
		let clicked = if response.sense.senses_click() {
			response.clicked_by(primary)
		} else {
			response.enabled()
				&& response.contains_pointer()
				&& response.ctx.input(|i| i.pointer.button_clicked(primary))
		};
		if !clicked {
			return false;
		}
		let options = response.ctx.options(|options| options.input_options);
		response.ctx.input(|input| {
			// Process every release, even after a pair in a slow frame.
			let mut paired = false;
			for event in &input.events {
				if let egui::Event::PointerButton {
					pos,
					button: PointerButton::Primary,
					pressed: false,
					..
				} = *event
				{
					paired |= self.second(response.id, pos, input.time, response.interact_rect, &options);
				}
			}
			paired
		})
	}

	pub fn clear(&mut self) {
		self.0 = None;
	}
}
