//! Assign the keyboard before any widget can turn Space or Enter into a click.

use egui::{Context, Event, Key, Modifiers, Response};

use super::{Page, Panels, palette};

#[cfg(test)]
mod test;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputOwner {
	Modal,
	WebInteract,
	TextEdit,
	/// The Studio page, including its editing keys.
	Canvas,
	/// The strip and shortcuts shared by every page.
	Global,
}

impl Panels {
	pub(super) fn begin_input(&mut self, ctx: &Context) {
		let text_focused = ctx.text_edit_focused();
		// egui remembers the modal layer from the preceding pass. Include
		// sheets about to draw for the first time, before they have a layer.
		let modal = self.palette.is_some()
			|| self.adding.open
			|| self.setting.is_some()
			|| self.restart.is_some()
			|| self.renaming_pad.is_some()
			|| self.removing_pad.is_some()
			|| self.renaming_audio.is_some()
			|| self.renaming_show.is_some();
		let web = self.page == Page::Studio && self.interact.has_keyboard();
		self.input_owner = InputOwner::resolve(ctx, modal, web, self.page);
		self.take_binding(ctx);
		if let Some(hotkeys) = &self.hotkeys {
			// Global hotkeys remain available in sheets and menus. A web page or
			// native text field is the only surface that owns the key itself.
			hotkeys.focused(text_focused || matches!(self.input_owner, InputOwner::WebInteract | InputOwner::TextEdit));
		}
	}
}

impl InputOwner {
	fn resolve(ctx: &Context, modal: bool, web: bool, page: Page) -> Self {
		let layer = ctx.memory(|memory| memory.top_modal_layer());
		if modal || layer.is_some() {
			if layer.is_none() {
				Self::release_focus(ctx);
			}
			Self::Modal
		} else if web {
			Self::release_focus(ctx);
			// Interact reads the original event stream in order, including
			// presses and releases on either side of a pointer event.
			Self::consume_keyboard(ctx);
			Self::WebInteract
		} else if ctx.text_edit_focused() {
			Self::TextEdit
		} else if page == Page::Studio {
			Self::Canvas
		} else {
			Self::Global
		}
	}

	fn release_focus(ctx: &Context) {
		// egui already turned Tab and arrows into a pending focus move at
		// begin_pass. Removing the key event alone cannot cancel that move.
		ctx.memory_mut(|memory| {
			memory.move_focus(egui::FocusDirection::None);
			memory.stop_text_input();
		});
	}

	fn consume_keyboard(ctx: &Context) {
		ctx.input_mut(|input| {
			input.events.retain(|event| {
				!matches!(
					event,
					Event::Key { .. } | Event::Text(_) | Event::Paste(_) | Event::Copy | Event::Cut | Event::Ime(_)
				)
			});
		});
	}

	/// Leave the native widgets their events while drawing, then consume
	/// what egui leaves behind, even on the frame a field or sheet closes.
	pub(super) fn finish(self, ctx: &Context) {
		if matches!(self, Self::Modal | Self::TextEdit) {
			Self::consume_keyboard(ctx);
		}
	}

	pub(super) fn workspace(self) -> bool {
		matches!(self, Self::Canvas | Self::Global)
	}

	pub(super) fn palette_key(self, ctx: &Context, open: bool) -> bool {
		(self.workspace() || open) && ctx.input_mut(|input| input.consume_shortcut(&palette::OPEN))
	}

	pub(super) fn web_escape(self, ctx: &Context) -> bool {
		self != Self::Modal
			&& ctx.input_mut(|input| {
				let escaped = input.raw.events.iter().any(|event| {
					matches!(
						event,
						Event::Key {
							key: Key::Escape,
							pressed: true,
							..
						}
					)
				});
				if escaped {
					input.consume_key(Modifiers::NONE, Key::Escape);
				}
				escaped
			})
	}

	pub(super) fn entered(self, field: &Response) -> bool {
		matches!(self, Self::Modal | Self::TextEdit)
			&& field.lost_focus()
			&& field
				.ctx
				.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter))
	}

	/// egui synthesizes a primary click on Space or Enter. Only a real
	/// pointer click may reach the strip while another surface owns keys.
	pub(super) fn pad_clicked(self, response: &Response, interacting: bool) -> bool {
		let clicked = if self == Self::Modal || interacting {
			response.clicked_by(egui::PointerButton::Primary)
		} else {
			response.clicked()
		};
		if (interacting || !self.workspace()) && response.has_focus() {
			response.surrender_focus();
		}
		clicked
	}

	/// Pads draw before the canvas handles Delete. Take repeats too, so
	/// holding the key neither deletes the next scene nor a selected layer.
	pub(super) fn remove_pad(self, response: &Response, interacting: bool) -> bool {
		if interacting || !self.workspace() || !response.has_focus() {
			return false;
		}
		response.ctx.input_mut(|input| {
			let mut remove = false;
			input.events.retain(|event| {
				if let Event::Key {
					key: Key::Delete | Key::Backspace,
					pressed: true,
					repeat,
					modifiers,
					..
				} = event
				{
					remove |= !repeat && modifiers.is_none();
					return false;
				}
				true
			});
			remove
		})
	}
}
