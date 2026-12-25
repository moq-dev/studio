use egui::{InputOptions, Rect, pos2};

use super::Clicks;

const IN: [f32; 2] = [50.0, 50.0];

/// Which of `clicks`, each a time and a place, end a pair on a 100-point
/// picture.
fn pairs(clicks: &[(f64, [f32; 2])]) -> Vec<bool> {
	let picture = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 100.0));
	let options = InputOptions::default();
	let mut state = Clicks::default();
	clicks
		.iter()
		.map(|&(now, [x, y])| state.second(pos2(x, y), now, picture, &options))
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
