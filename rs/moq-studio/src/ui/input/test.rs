use egui::{Key, Modifiers};
use egui_kittest::{Harness, kittest::Queryable};

use super::{InputOwner, Page};
use crate::kit;

#[derive(Default)]
struct Window {
	ready: bool,
	modal: bool,
	web: bool,
	interacting: bool,
	activated: bool,
	removed: bool,
	layer_deleted: bool,
	palette: bool,
	web_keys: Vec<Key>,
}

fn pads() -> Harness<'static, Window> {
	let mut harness = Harness::new_ui_state(
		|ui, window: &mut Window| {
			if !std::mem::replace(&mut window.ready, true) {
				kit::install(ui.ctx());
				ui.ctx().request_repaint();
				return;
			}
			let owner = InputOwner::resolve(ui.ctx(), window.modal, window.web, Page::Studio);
			window.palette |= owner.palette_key(ui.ctx(), false);
			for name in ["Main", "Other"] {
				let response = ui.add(kit::Pad::new(name));
				window.activated |= owner.pad_clicked(&response, window.interacting);
				window.removed |= owner.remove_pad(&response, window.interacting);
			}
			if owner == InputOwner::Canvas && !window.interacting {
				window.layer_deleted |= ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Delete));
			}
			if owner == InputOwner::WebInteract {
				ui.input(|input| {
					for event in &input.raw.events {
						if let egui::Event::Key { key, pressed: true, .. } = event {
							window.web_keys.push(*key);
						}
					}
					assert!(
						!input
							.events
							.iter()
							.any(|event| matches!(event, egui::Event::Key { .. }))
					);
				});
			}
			if window.modal {
				egui::Modal::new(egui::Id::new("sheet")).show(ui.ctx(), |ui| {
					let _ = ui.button("Inside");
				});
			}
			owner.finish(ui.ctx());
		},
		Window::default(),
	);
	harness.run();
	harness.get_by_label("Main").focus();
	harness.run();
	assert!(harness.get_by_label("Main").is_focused());
	harness
}

#[test]
fn a_web_page_or_modal_owns_the_keys_even_when_a_pad_had_focus() {
	for modal in [false, true] {
		let mut harness = pads();
		harness.state_mut().web = true;
		harness.state_mut().modal = modal;
		for key in [Key::Space, Key::Delete, Key::Backspace, Key::Tab, Key::Enter] {
			harness.key_press(key);
			harness.run();
			assert!(!harness.get_by_label("Main").is_focused());
			assert!(!harness.get_by_label("Other").is_focused());
			assert!(!harness.state().activated && !harness.state().removed);
		}
		harness.key_press_modifiers(Modifiers::COMMAND, Key::K);
		harness.run();
		assert!(!harness.state().palette);
		if modal {
			assert!(harness.state().web_keys.is_empty());
		} else {
			assert_eq!(
				harness.state().web_keys,
				[Key::Space, Key::Delete, Key::Backspace, Key::Tab, Key::Enter, Key::K]
			);
		}
	}
}

#[test]
fn a_focused_pad_takes_its_own_keys_once() {
	let mut harness = pads();
	harness.key_press(Key::Space);
	harness.run();
	assert!(harness.state().activated);
	harness.key_press_modifiers(Modifiers::SHIFT, Key::Delete);
	harness.run();
	assert!(!harness.state().layer_deleted);
	harness.key_press(Key::Delete);
	harness.run();
	assert!(harness.state().removed);
	assert!(!harness.state().layer_deleted);
}

#[test]
fn a_field_keeps_delete_and_shortcuts_until_it_finishes() {
	let mut harness = Harness::new_ui_state(
		|ui, text: &mut String| {
			let field = ui.text_edit_singleline(text);
			let owner = InputOwner::resolve(ui.ctx(), false, false, Page::Studio);
			assert!(!owner.palette_key(ui.ctx(), false));
			if field.has_focus() {
				assert_eq!(owner, InputOwner::TextEdit);
			}
			owner.finish(ui.ctx());
			assert!(!ui.input(|input| input.key_pressed(Key::Delete)));
		},
		"abc".to_string(),
	);
	harness.get_by_role(egui::accesskit::Role::TextInput).focus();
	harness.run();
	harness.key_press_modifiers(Modifiers::COMMAND, Key::K);
	harness.run();
	harness.key_press(Key::Home);
	harness.run();
	harness.key_press(Key::Delete);
	harness.run();
	assert_eq!(harness.state(), "bc");
}

#[test]
fn a_field_inside_a_modal_keeps_its_text_input() {
	let mut harness = Harness::new_ui_state(
		|ui, text: &mut String| {
			egui::Modal::new(egui::Id::new("sheet")).show(ui.ctx(), |ui| {
				let field = ui.text_edit_singleline(text);
				let owner = InputOwner::resolve(ui.ctx(), true, false, Page::Studio);
				assert_eq!(owner, InputOwner::Modal);
				let _ = field;
				owner.finish(ui.ctx());
			});
		},
		"abc".to_string(),
	);
	harness.get_by_role(egui::accesskit::Role::TextInput).focus();
	harness.run();
	harness.key_press(Key::Home);
	harness.run();
	harness.key_press(Key::Delete);
	harness.run();
	assert_eq!(harness.state(), "bc");
}

#[test]
fn interacting_without_page_focus_holds_canvas_keys_and_escape() {
	let mut harness = pads();
	harness.state_mut().interacting = true;
	harness.get_by_label("Main").focus();
	harness.run();
	harness.key_press(Key::Delete);
	harness.run();
	assert!(!harness.state().removed && !harness.state().layer_deleted);
	harness.key_press(Key::Escape);
	harness.run();
	assert!(!harness.state().layer_deleted);
}
