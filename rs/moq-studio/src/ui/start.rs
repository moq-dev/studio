//! The quick start on an empty picture: a camera, a screen, a media file, or
//! a web page or text, each the scene's first layer in one click.

use egui::{Align2, Rect, Sense, Stroke, Vec2, pos2, vec2};

use super::drop::Arrival;
use super::*;
use crate::task::Task;

/// A card's size at full scale, the mock-up's.
const CARD: Vec2 = vec2(168.0, 145.0);
/// Room between cards.
const GAP: f32 = 16.0;
/// The heading, the line under it, and the room around them, above the cards.
const HEAD: f32 = 120.0;

/// What a text starts as: a lower third to edit in the inspector.
pub(super) fn text() -> Pick {
	let text = Text {
		background: Some(moq_scene::Rgba([0, 0, 0, 0x99])),
		padding: 24,
		radius: 12,
		..Text::new("Your text")
	};
	Pick {
		name: "Text".into(),
		source: Source::Text(text),
		size: None,
	}
}

/// The quick start's own state, kept while the picture is empty.
#[derive(Default)]
pub(super) struct QuickStart {
	/// The system's file dialog for a media file, while open.
	pub(super) dialog: Option<Task<Option<std::path::PathBuf>>>,
	/// The web address typed so far.
	url: String,
}

/// What a card adds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Card {
	Camera,
	Screen,
	Media,
	Web,
}

impl Card {
	/// What macOS must allow for it.
	fn privacy(self) -> Option<Privacy> {
		match self {
			Self::Camera => Some(Privacy::Camera),
			Self::Screen => Some(Privacy::Screen),
			Self::Media | Self::Web => None,
		}
	}
}

impl Panels {
	/// Over `picture`, while the scene it shows has no layers, the picture is
	/// editable, and either the stream is off air or the scene is open off
	/// air, the quick start: four cards, each adding the scene's first layer,
	/// and a word that anything dropped or pasted on the picture lands there
	/// too.
	pub(super) fn quick_start(&mut self, ui: &mut Ui, picture: Rect) {
		let engine = self.engine.clone();
		let (layer, own) = {
			let state = engine.state.lock().unwrap();
			let Ok(layer) = self.scene(&state) else { return };
			let collection = state.collection();
			let empty = |layer: &Layer| collection.items(layer).is_none_or(<[Item]>::is_empty);
			// Never on the program on air or on its way there, where one click
			// would put a device straight on the stream.
			let live = self.engine.on_air() != crate::engine::OnAir::Off || self.controls.going();
			let shown = !self.locked && (!live || state.off_air().is_some());
			if !shown || !empty(&layer) || !empty(&Layer::top()) {
				return;
			}
			// Exclude the program camera to avoid a feedback loop.
			let own = state.camera().map(|camera| camera.id);
			(layer, own)
		};
		self.devices.poll(&self.runtime);
		self.devices.list(&self.runtime);
		self.devices.refocus(ui.ctx(), &self.runtime);
		if self.devices.pending.is_some() {
			ui.ctx().request_repaint_after(Duration::from_millis(100));
		}

		let room = picture.shrink(24.0);
		let wide = 4.0 * CARD.x + 3.0 * GAP;
		let scale = (room.width() / wide)
			.min((room.height() - HEAD) / CARD.y)
			.clamp(0.4, 1.0);
		let card = CARD * scale;
		let gap = GAP * scale;
		let row = 4.0 * card.x + 3.0 * gap;
		// The heading and its line, when they fit above the cards.
		let head = (room.height() >= HEAD + card.y).then_some(HEAD);
		let top = picture.center().y - (head.unwrap_or(0.0) + card.y) / 2.0;
		let painter = ui.painter_at(picture);
		if head.is_some() {
			painter.text(
				pos2(picture.center().x, top + 8.0),
				Align2::CENTER_TOP,
				"Start your scene in one click",
				kit::ui_strong(26.0),
				kit::TEXT,
			);
			// What to do about a refused screen, which its card has no room for.
			let refused = self.devices.blocked(Privacy::Screen).filter(|_| self.devices.asked);
			let line = match refused {
				Some((_, why)) => why,
				None => {
					"Your show is ready and saved as you go. Pick a source below, or drop any image, video, or web \
					 address onto the picture."
				}
			};
			let line = painter.layout(line.into(), kit::ui(14.0), kit::DIM, row.min(480.0));
			let at = pos2(picture.center().x - line.size().x / 2.0, top + 54.0);
			painter.galley(at, line, kit::DIM);
		}
		let cards_top = top + head.unwrap_or(0.0);
		let left = picture.center().x - row / 2.0;
		let cards = [Card::Camera, Card::Screen, Card::Media, Card::Web];
		for (index, kind) in cards.into_iter().enumerate() {
			let rect = Rect::from_min_size(pos2(left + index as f32 * (card.x + gap), cards_top), card);
			let (enabled, line, tip) = self.card_line(kind, own.as_deref());
			let response = draw_card(ui, rect, kind, &line, enabled, scale);
			let response = response.on_hover_text(tip.unwrap_or(line));
			match kind {
				Card::Web => self.web_popover(&response, &layer),
				_ if response.clicked() => self.quick_add(kind, &layer, own.as_deref()),
				_ => {}
			}
		}
	}

	/// Whether `card` can add anything now, the line under its name, and its
	/// hover when that says more: the device it adds, or why there is none.
	fn card_line(&self, card: Card, own: Option<&str>) -> (bool, String, Option<String>) {
		if let Some((button, why)) = card.privacy().and_then(|privacy| self.devices.blocked(privacy)) {
			return (true, button.to_string(), Some(why.to_string()));
		}
		let listing = self.devices.listing.as_ref();
		match card {
			Card::Camera => device_line(listing.map(|listing| &listing.cameras), own, None),
			Card::Screen => device_line(listing.map(|listing| &listing.displays), own, Some("Display or app")),
			Card::Media => (self.quick.dialog.is_none(), "Image or video".to_string(), None),
			Card::Web => (true, "Web page or text".to_string(), None),
		}
	}

	/// Add the first layer of the scene, excluding the program camera, or get
	/// back what macOS withholds from `card`.
	fn quick_add(&mut self, card: Card, layer: &Layer, own: Option<&str>) {
		if let Some(privacy) = card
			.privacy()
			.filter(|privacy| self.devices.blocked(*privacy).is_some())
		{
			let result = self.devices.unblock(&self.runtime, privacy);
			self.check(result);
			return;
		}
		let device = |devices: &Result<Vec<Pick>, String>| {
			devices.as_ref().ok().and_then(|devices| first(devices, own)).cloned()
		};
		let listing = self.devices.listing.as_ref();
		let pick = match card {
			Card::Camera => listing.and_then(|listing| device(&listing.cameras)),
			Card::Screen => listing.and_then(|listing| device(&listing.displays)),
			Card::Media => {
				self.quick.dialog = Some(media_dialog(&self.runtime));
				return;
			}
			Card::Web => return,
		};
		// A click on a card whose listing failed.
		let Some(pick) = pick else {
			self.devices.renew(&self.runtime);
			return;
		};
		self.quick_add_source(layer, pick);
	}

	/// Add `pick` under its name, numbered past any source called that, as a
	/// layer of `layer`, and select it.
	fn quick_add_source(&mut self, layer: &Layer, pick: Pick) {
		let mut state = self.engine.state.lock().unwrap();
		let name = state.collection().unused_name(&pick.name);
		let new = New {
			name,
			source: pick.source,
			layer: Some(layer.clone()),
			size: pick.size,
		};
		let result = add(&mut state, new);
		drop(state);
		match result {
			Ok(name) => self.added(Ok(name)),
			Err(err) => self.report(Err(err.context("cannot add the source"))),
		}
	}

	/// The Web / Text card's popover: a web address to show, or a text over
	/// the picture.
	fn web_popover(&mut self, response: &egui::Response, layer: &Layer) {
		// A page to add, or `None` for text.
		let mut asked: Option<Option<url::Url>> = None;
		kit::popover(response).align(egui::RectAlign::BOTTOM).show(|ui| {
			ui.set_width(280.0);
			ui.label(egui::RichText::new("A web page").color(kit::DIM));
			let field = ui.add(
				egui::TextEdit::singleline(&mut self.quick.url)
					.hint_text("https://")
					.desired_width(f32::INFINITY),
			);
			let entered = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
			let url = url::Url::parse(self.quick.url.trim())
				.ok()
				.filter(|url| matches!(url.scheme(), "http" | "https"));
			ui.add_space(6.0);
			ui.horizontal(|ui| {
				let add = ui.add_enabled(url.is_some(), kit::button(ui.ctx(), Icon::Web, "Add the page"));
				if let Some(url) = url.filter(|_| add.clicked() || entered) {
					asked = Some(Some(url));
				}
				if ui.add(kit::button(ui.ctx(), Icon::Text, "Add text")).clicked() {
					asked = Some(None);
				}
			});
		});
		// A page lands as one pasted on the picture does.
		match asked {
			Some(Some(url)) => {
				self.quick.url.clear();
				self.dropping.arrive(Arrival::Page(url), None);
			}
			Some(None) => self.quick_add_source(layer, text()),
			None => {}
		}
	}

	/// Land the media file the dialog picked on the picture, as a drop there,
	/// whatever the window shows by then.
	pub(super) fn follow_media_dialog(&mut self, ctx: &egui::Context) {
		let Some(dialog) = &mut self.quick.dialog else { return };
		let Some(picked) = dialog.poll() else {
			ctx.request_repaint_after(Duration::from_millis(100));
			return;
		};
		if let Some(path) = picked.clone() {
			self.dropping.arrive(Arrival::File(path), None);
		}
		self.quick.dialog = None;
	}
}

/// What [`Panels::card_line`] says of the card adding the first of `devices`,
/// calling it `named`, or else by its own name.
fn device_line(
	devices: Option<&Result<Vec<Pick>, String>>,
	own: Option<&str>,
	named: Option<&str>,
) -> (bool, String, Option<String>) {
	match devices {
		None => (false, "Looking…".to_string(), None),
		Some(Ok(devices)) => match first(devices, own) {
			Some(device) => (true, named.unwrap_or(&device.name).to_string(), None),
			None => (false, "None found".to_string(), None),
		},
		// An error is too long for the card, so it goes in the hover. A missing
		// build feature is not fixed by asking again.
		Some(Err(err)) => match err.contains("--features") {
			true => (false, "Unavailable".to_string(), Some(err.clone())),
			false => (true, "Try again".to_string(), Some(err.clone())),
		},
	}
}

/// The first device other than the program camera.
fn first<'a>(devices: &'a [Pick], own: Option<&str>) -> Option<&'a Pick> {
	devices
		.iter()
		.find(|pick| !matches!(&pick.source, Source::Camera { id: Some(id) } if own == Some(id.as_str())))
}

/// The system's dialog for an image or video file.
pub(super) fn media_dialog(runtime: &tokio::runtime::Handle) -> Task<Option<std::path::PathBuf>> {
	// Linux's file chooser portal matches each glob case-sensitively, so a
	// camera's `IMG_1234.JPG` needs its uppercase name listed too. Elsewhere
	// the dialog ignores case, and would show each name twice.
	let upper = cfg!(target_os = "linux");
	let extensions: Vec<String> = moq_scene::file::EXTENSIONS
		.iter()
		.flat_map(|extension| [Some(extension.to_string()), upper.then(|| extension.to_uppercase())])
		.flatten()
		.collect();
	let dialog = Task::spawn(runtime, || async move {
		let picked = rfd::AsyncFileDialog::new()
			.set_title("Add an image or video")
			.add_filter("Images and videos", &extensions)
			.pick_file()
			.await;
		picked.map(|file| file.path().to_path_buf())
	});
	dialog.unwrap_or_else(|err| {
		tracing::warn!(%err, "cannot open the file dialog");
		Task::Done(None)
	})
}

/// Draw `card` in `rect`: its icon, its name, and `line` under it, at
/// `scale`; dimmed unless `enabled`.
fn draw_card(ui: &mut Ui, rect: Rect, card: Card, line: &str, enabled: bool, scale: f32) -> egui::Response {
	let (icon, name) = match card {
		Card::Camera => (Icon::Camera, "Camera"),
		Card::Screen => (Icon::Display, "Screen"),
		Card::Media => (Icon::Image, "Media"),
		Card::Web => (Icon::Web, "Web / Text"),
	};
	let sense = match enabled {
		true => Sense::click(),
		false => Sense::hover(),
	};
	let response = ui.interact(rect, ui.id().with(("quick start", name)), sense);
	response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, name));
	// The camera is the first a broadcaster adds, so it leads.
	let lit = enabled && (response.hovered() || card == Card::Camera);
	let painter = ui.painter();
	let (fill, stroke) = match lit {
		true => (kit::ACCENT.gamma_multiply(0.12), kit::ACCENT.gamma_multiply(0.7)),
		false => (kit::P1, kit::LINE),
	};
	let radius = (12.0 * scale) as u8;
	painter.rect(rect, radius, fill, Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
	let ink = if enabled { kit::TEXT } else { kit::FAINT };
	let well = Rect::from_center_size(
		pos2(rect.center().x, rect.top() + 44.0 * scale),
		Vec2::splat(48.0 * scale),
	);
	let well_fill = if lit && card == Card::Camera {
		kit::ACCENT
	} else {
		kit::P3
	};
	painter.rect_filled(well, (10.0 * scale) as u8, well_fill);
	icon.paint(
		ui,
		Rect::from_center_size(well.center(), Vec2::splat(20.0 * scale)),
		20.0 * scale,
		ink,
	);
	let painter = ui.painter_at(rect.shrink(6.0));
	painter.text(
		pos2(rect.center().x, well.bottom() + 16.0 * scale),
		Align2::CENTER_TOP,
		name,
		kit::ui_strong(15.0 * scale.max(0.7)),
		ink,
	);
	painter.text(
		pos2(rect.center().x, well.bottom() + 42.0 * scale),
		Align2::CENTER_TOP,
		line,
		kit::ui(12.5 * scale.max(0.75)),
		kit::DIM,
	);
	response
}

#[cfg(test)]
mod test;
