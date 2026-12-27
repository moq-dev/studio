use egui::{InputOptions, Rect, pos2};

use super::DoubleClick;

const IN: [f32; 2] = [50.0, 50.0];

/// Which of `clicks`, each a time and a place, end a pair on a 100-point
/// picture.
fn pairs(clicks: &[(f64, [f32; 2])]) -> Vec<bool> {
	let picture = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 100.0));
	let options = InputOptions::default();
	let mut state = DoubleClick::default();
	clicks
		.iter()
		.map(|&(now, [x, y])| state.second(egui::Id::NULL, pos2(x, y), now, picture, &options))
		.collect()
}

#[test]
fn a_double_click_pairs_soon_after_a_single() {
	assert_eq!(pairs(&[(0.0, IN), (0.4, IN), (0.5, IN)]), [false, false, true]);
}

#[test]
fn a_triple_click_pairs_once() {
	assert_eq!(pairs(&[(0.0, IN), (0.1, IN), (0.2, IN)]), [false, true, false]);
	// Two double-clicks are two pairs.
	assert_eq!(
		pairs(&[(0.0, IN), (0.1, IN), (0.2, IN), (0.3, IN)]),
		[false, true, false, true]
	);
}

#[test]
fn a_click_off_the_picture_pairs_with_none() {
	let (off, on) = ([50.0, -3.0], [50.0, 2.0]);
	assert_eq!(pairs(&[(0.0, off), (0.1, on)]), [false, false]);
	assert_eq!(pairs(&[(0.0, on), (0.1, off), (0.2, on)]), [false, false, false]);
}

#[test]
fn clicks_apart_in_time_or_place_do_not_pair() {
	assert_eq!(pairs(&[(0.0, IN), (0.3, IN)]), [false, false]);
	assert_eq!(pairs(&[(0.0, IN), (0.1, [56.0, 50.0])]), [false, false]);
	// Both in one slow frame, though, are no time apart.
	assert_eq!(pairs(&[(0.0, IN), (0.0, IN)]), [false, true]);
}

#[test]
fn a_replacement_control_cannot_complete_a_pair() {
	let rect = Rect::EVERYTHING;
	let mut clicks = DoubleClick::default();
	let options = InputOptions::default();
	for (i, (id, expected)) in [(1, false), (2, false), (2, true)].into_iter().enumerate() {
		assert_eq!(
			clicks.second(egui::Id::new(id), IN.into(), i as f64 * 0.05, rect, &options),
			expected
		);
	}
}

#[test]
fn a_drag_only_slider_pairs_its_own_clicks_after_an_unrelated_click() {
	use egui::{Event, Modifiers, PointerButton};
	use egui_kittest::{Harness, kittest::Queryable};

	let mut harness = Harness::new_ui_state(
		|ui, (clicks, pairs): &mut (DoubleClick, usize)| {
			let _ = ui.button("Other");
			let mut value = 0.5;
			let slider = ui.add(crate::kit::Slider::new(&mut value).width(140.0));
			*pairs += usize::from(clicks.response(&slider));
		},
		(DoubleClick::default(), 0),
	);
	let slider = harness.get_by_role(egui::accesskit::Role::Slider).rect().center();
	let other = harness.get_by_label("Other").rect().center();
	let now = harness.ctx.input(|input| input.time);
	for (i, (pos, pairs)) in [(other, 0), (slider, 0), (slider, 1), (slider, 1), (slider, 2)]
		.into_iter()
		.enumerate()
	{
		let input = harness.input_mut();
		input.time = Some(now + (i + 1) as f64 * 0.05);
		input.events.push(Event::PointerMoved(pos));
		for pressed in [true, false] {
			input.events.push(Event::PointerButton {
				pos,
				button: PointerButton::Primary,
				pressed,
				modifiers: Modifiers::NONE,
			});
		}
		harness.step();
		assert_eq!(harness.state().1, pairs, "click {i}");
	}
}
