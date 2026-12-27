use egui::{Button, Key, Rect, ScrollArea};
use egui_kittest::{Harness, kittest::Queryable};

use super::{header_with_action, scroll_row};

#[test]
fn tab_reveals_the_focused_row() {
	let mut harness = Harness::new_ui_state(
		|ui, viewport: &mut Rect| {
			*viewport = ScrollArea::vertical()
				.max_height(48.0)
				.animated(false)
				.show(ui, |ui| {
					for i in 0..8 {
						scroll_row(ui, i, |ui| ui.button(format!("Row {i}")));
					}
				})
				.inner_rect;
		},
		Rect::NOTHING,
	);
	assert!(harness.get_by_label("Row 7").rect().top() > harness.state().bottom());
	harness.get_by_label("Row 6").focus();
	harness.run();
	harness.key_press(Key::Tab);
	harness.run();
	let last = harness.get_by_label("Row 7");
	assert!(last.is_focused());
	assert!(
		harness.state().contains_rect(last.rect()),
		"{:?} in {:?}",
		last.rect(),
		harness.state()
	);
}

#[test]
fn a_long_title_leaves_the_action_in_reach() {
	let title = "A long scene name ".repeat(30);
	let mut harness = Harness::new_ui_state(
		|ui, clicked: &mut bool| {
			ui.set_width(140.0);
			let right = ui.max_rect().right();
			let action = header_with_action(ui, &title, Button::new("Close"));
			assert!(action.rect.right() <= right);
			*clicked |= action.clicked();
		},
		false,
	);
	let action = harness.get_by_label("Close");
	assert!(harness.get_by_label(&title).rect().right() < action.rect().left());
	action.click();
	harness.run();
	assert!(*harness.state());
}
