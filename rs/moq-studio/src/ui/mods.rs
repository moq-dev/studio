//! The MODS page: a card for each feature most streamers never use, with
//! its switch. Switching one off turns its feature off, through undo where it
//! edits the show; a show that uses one switches it back on, so a mod's UI is
//! never hidden while its feature changes what goes out.

use std::collections::BTreeSet;

use moq_scene::{Arrangement, AudioScene, Placement, Portrait};

use egui::{Align, Layout, Rect, RichText, Sense, Stroke, pos2, vec2};

use super::settings::Restart;
use super::*;

/// What a press on a mod's card asks.
enum Asked {
	Switch(Mod, bool),
	ShowMe(Mod),
}

/// The mods `collection` uses: those whose feature changes what it sends.
fn uses(collection: &moq_scene::Collection) -> Vec<Mod> {
	let mut used = Vec::new();
	if collection.audio_scenes.len() > 1 {
		used.push(Mod::Audio);
	}
	let items = || collection.scenes.iter().flat_map(|scene| &scene.items);
	if items().any(|item| item.slot.is_some() || item.keep_clear.is_some()) {
		used.push(Mod::Layout);
	}
	if collection.portrait || collection.canvas.height > collection.canvas.width {
		used.push(Mod::Formats);
	}
	let published = |scene: &Scene| scene.published || scene.size.is_some();
	if !collection.published.is_empty() || collection.scenes.iter().any(published) {
		used.push(Mod::Published);
	}
	used
}

/// The mods `state`'s show uses: as [`uses`] finds them, and Audio scenes &
/// routes while a source making a sound is left out of the stream's mix,
/// where only MIX reaches it.
fn used(state: &State) -> Vec<Mod> {
	let mut used = uses(state.collection());
	if !used.contains(&Mod::Audio) && !unheard(state).is_empty() {
		used.push(Mod::Audio);
	}
	used
}

/// The sources the stream's mix leaves out: each sent only to another audio
/// scene, or making a sound and sent to none. A source with a picture that
/// nothing draws, such as a guest waiting to be placed, is not left out:
/// Add places it and hears it.
fn unheard(state: &State) -> BTreeSet<String> {
	let collection = state.collection();
	let heard = collection
		.program_audio()
		.map(|program| collection.heard(program))
		.unwrap_or_default();
	let sent = collection.audio_scenes.iter().flat_map(|scene| &scene.sounds);
	let waiting = |name: &str| {
		collection.sources.get(name).is_some_and(Source::has_video) && super::layers::unplaced(collection, name)
	};
	let sounding = collection
		.sources
		.keys()
		.filter(|name| crate::controls::sounds(state, name) && !waiting(name));
	sent.chain(sounding)
		.filter(|name| !heard.contains(name.as_str()) && collection.sources.contains_key(*name))
		.cloned()
		.collect()
}

/// The widest a card on the MODS page grows, before another column fits.
const CARD: f32 = 360.0;

/// The room between cards.
const GAP: f32 = 18.0;

/// The inspector's rows Show me scrolls to and lights: Smart layout's slot,
/// and Linked layers' places. The inspector's column lights too, which
/// stands for a row the selected layer has none of.
pub(super) const SLOT: &str = "Slot";
pub(super) const LINKED: &str = "Linked";

/// The scenes' strip, as Studio mode's Show me lights it.
pub(super) const SCENES: &str = "Scenes";

impl Panels {
	/// The MODS page: a card for each mod, its picture, name, and who it is
	/// for, with its switch, and Show me while on.
	pub(super) fn mods_page(&mut self, ui: &mut Ui, stage: Rect) {
		kit::wash(ui.painter(), stage);
		let room = stage.shrink2(vec2(36.0, 0.0));
		let builder = egui::UiBuilder::new().max_rect(room);
		let mut asked = None;
		ui.scope_builder(builder, |ui| {
			egui::ScrollArea::vertical()
				.id_salt("mods page")
				.auto_shrink([false, false])
				.show(ui, |ui| {
					ui.add_space(28.0);
					ui.label(kit::caps("Mods", kit::display_bold(30.0)).color(kit::TEXT));
					ui.add_space(4.0);
					ui.label(
						RichText::new(
							"Built in, and hidden until you switch one on. Each is for a kind of show; most streamers \
							 need none. Kept on this computer, not in the show.",
						)
						.font(kit::ui(13.0))
						.color(kit::DIM),
					);
					ui.add_space(22.0);
					let width = ui.available_width();
					let columns = ((width + GAP) / (CARD + GAP)).ceil().max(1.0) as usize;
					let card = (width - GAP * (columns - 1) as f32) / columns as f32;
					let height = card * 0.625 + 128.0;
					let rows = Mod::ALL.len().div_ceil(columns);
					let total = vec2(width, rows as f32 * (height + GAP));
					let (grid, _) = ui.allocate_exact_size(total, Sense::hover());
					for (index, each) in Mod::ALL.into_iter().enumerate() {
						let (row, column) = (index / columns, index % columns);
						let min = grid.min + vec2(column as f32 * (card + GAP), row as f32 * (height + GAP));
						let at = Rect::from_min_size(min, vec2(card, height));
						if let Some(ask) = self.mod_card(ui, at, each) {
							asked = Some(ask);
						}
					}
					ui.add_space(28.0);
				});
		});
		match asked {
			Some(Asked::Switch(each, on)) => self.switch(each, on),
			Some(Asked::ShowMe(each)) => self.show_me(ui.ctx(), each),
			None => {}
		}
	}

	/// The card of `each` at `at`, and what a press on it asks.
	fn mod_card(&mut self, ui: &mut Ui, at: Rect, each: Mod) -> Option<Asked> {
		let on = self.controls.mods.on(each);
		let painter = ui.painter();
		painter.rect_filled(at, 14, kit::P1);
		let edge = if on { kit::ACCENT } else { kit::LINE };
		painter.rect_stroke(at, 14, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
		let inner = at.shrink(10.0);
		let picture = Rect::from_min_size(inner.min, vec2(inner.width(), inner.width() * 0.625));
		let texture = self.picture(ui.ctx(), each);
		let image = egui::Image::new(egui::load::SizedTexture::new(texture.id(), picture.size()))
			.corner_radius(9)
			.tint(if on {
				egui::Color32::WHITE
			} else {
				egui::Color32::from_gray(0xc8)
			});
		image.paint_at(ui, picture);
		ui.painter()
			.rect_stroke(picture, 9, Stroke::new(1.0, kit::LINE), egui::StrokeKind::Inside);
		ui.interact(picture, ui.id().with(("mod picture", each.name())), Sense::hover())
			.on_hover_text(each.help());

		let text = Rect::from_min_max(
			pos2(inner.left() + 4.0, picture.bottom() + 12.0),
			inner.max - vec2(4.0, 2.0),
		);
		let mut asked = None;
		ui.scope_builder(egui::UiBuilder::new().max_rect(text), |ui| {
			// The switch first, so a long name in a narrow card is cut short
			// rather than drawn under it.
			let row = vec2(ui.available_width(), 26.0);
			ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
				let mut switched = on;
				if ui.add(kit::Toggle::new(&mut switched).named(each.name())).changed() {
					asked = Some(Asked::Switch(each, switched));
				}
				ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
					let name = RichText::new(each.name())
						.font(kit::display_bold(18.0))
						.color(kit::TEXT);
					ui.add(egui::Label::new(name).truncate());
				});
			});
			ui.add_space(4.0);
			ui.add(egui::Label::new(RichText::new(each.who()).font(kit::ui(12.5)).color(kit::DIM)).wrap());
		});
		if on {
			let button = Rect::from_min_size(pos2(text.left(), text.bottom() - 30.0), vec2(120.0, 30.0));
			let builder = egui::UiBuilder::new().max_rect(button);
			ui.scope_builder(builder, |ui| {
				let shown = kit::button(Icon::Detach, "Show me").min_size(vec2(0.0, 30.0));
				let label = format!("Show me {}", each.name());
				if kit::named(ui.add(shown), &label).clicked() {
					asked = Some(Asked::ShowMe(each));
				}
			});
		}
		super::settings::sought(ui, each.name(), at);
		asked
	}

	/// The picture of `each`, decoded the first time it shows.
	fn picture(&mut self, ctx: &egui::Context, each: Mod) -> egui::TextureHandle {
		self.pictures
			.entry(each)
			.or_insert_with(|| {
				// Built in and checked by `each_mod_has_a_picture`.
				let decoded = image::load_from_memory_with_format(each.picture(), image::ImageFormat::WebP)
					.expect("a mod's built-in picture decodes")
					.to_rgba8();
				let size = [decoded.width() as usize, decoded.height() as usize];
				let image = egui::ColorImage::from_rgba_unmultiplied(size, decoded.as_raw());
				ctx.load_texture(format!("mod {}", each.name()), image, egui::TextureOptions::LINEAR)
			})
			.clone()
	}

	/// Go where `each` shows, and light what it added for a moment.
	pub(super) fn show_me(&mut self, ctx: &egui::Context, each: Mod) {
		let (page, setting, lit) = match each {
			Mod::Audio => (Some(Page::Mix), None, Page::Mix.name()),
			Mod::Review => (Some(Page::Review), None, Page::Review.name()),
			Mod::Graph => (Some(Page::Graph), None, Page::Graph.name()),
			Mod::Studio => (Some(Page::Studio), None, SCENES),
			Mod::Layout => (Some(Page::Studio), None, SLOT),
			Mod::Linked => (Some(Page::Studio), None, LINKED),
			Mod::Formats => (None, Some(Setting::Show), "Format"),
			Mod::Remote => (None, Some(Setting::Remote), Setting::Remote.name()),
			Mod::Guests => (None, Some(Setting::Guests), Setting::Guests.name()),
			Mod::Published => (None, Some(Setting::Destinations), super::settings::PUBLISH),
			Mod::Multiview => {
				self.multiview.set_open(true);
				return;
			}
		};
		if let Some(page) = page {
			self.page = page;
		}
		// What these add shows under More in the inspector of a layer, so the
		// front layer of the scene Studio edits is selected if none is, and
		// the rail opens on the inspector for a window too narrow for its
		// column.
		if matches!(each, Mod::Layout | Mod::Linked) {
			self.inspect = Inspect::Layer;
			self.more = true;
			self.rail = true;
			self.side = Side::Inspect;
			if self.selection.is_none() {
				let engine = self.engine.clone();
				let state = engine.state.lock().unwrap();
				let layer = self.scene(&state).ok();
				let count = layer
					.as_ref()
					.and_then(|layer| state.collection().items(layer))
					.map_or(0, <[Item]>::len);
				let picked = layer.filter(|_| count > 0).map(|layer| Picked {
					layer,
					index: count - 1,
				});
				drop(state);
				self.select(picked);
			}
		}
		if setting.is_some() {
			self.setting = setting;
		}
		super::settings::seek(ctx, lit);
	}

	/// Switch `each` on, or off along with its feature.
	pub(super) fn switch(&mut self, each: Mod, on: bool) {
		if on {
			self.controls.mods.set(each, true);
			return;
		}
		// The room is a setting, not an edit undo takes back, so it is
		// cleared by hand rather than lost to a switch.
		if each == Mod::Guests && self.room_set() {
			self.say(Err(format!(
				"{} stays on while the show has a room: clear the room in Settings, Guests first",
				each.name()
			)));
			return;
		}
		let engine = self.engine.clone();
		let mut state = engine.state.lock().unwrap();
		let used = used(&state).contains(&each);
		let canvas = state.collection().canvas;
		// A portrait show turns to landscape, which restarts the video, so on
		// air it asks first and the mod waits for the answer.
		if each == Mod::Formats && canvas.height > canvas.width {
			drop(state);
			let turned = Restart::Landscape(canvas.turned());
			match self.engine.on_air() != crate::engine::OnAir::Off {
				true => self.restart = Some(turned),
				false => self.apply_restart(turned),
			}
			return;
		}
		let label = format!("Switch off {}", each.name());
		let result = match each {
			Mod::Audio if used => self.audio_off(&mut state, label),
			Mod::Layout if used => layout_off(&mut state, label),
			Mod::Published if used => published_off(&mut state, label),
			Mod::Formats if used => edit(&mut state, label, None, |draft| draft.set_portrait(false)),
			Mod::Studio => {
				// A scene open off air stays cued, for its banner to take live.
				if self.editing.is_none() {
					state.uncue();
				}
				self.controls.set_studio(false);
				Ok(())
			}
			_ => Ok(()),
		};
		drop(state);
		if result.is_ok() {
			self.controls.mods.set(each, false);
			self.leave(each);
		}
		self.check(result);
	}

	/// Close what `each` showed, now that it is off.
	fn leave(&mut self, each: Mod) {
		match each {
			Mod::Multiview => self.multiview.set_open(false),
			Mod::Layout | Mod::Formats | Mod::Published => self.deselect_item(),
			_ => {}
		}
	}

	/// Switch on each mod the show uses, saying so if `say`, and turn from a
	/// page or pane whose mod is off. Run as the show opens, and before each
	/// frame draws, so an undo, a reload, or an outside edit that brings a
	/// feature back brings its UI.
	pub(super) fn follow_mods(&mut self, say: bool) {
		let mut used = used(&self.engine.state.lock().unwrap());
		if self.room_set() {
			used.push(Mod::Guests);
		}
		let mods = &self.controls.mods;
		let switched: Vec<&str> = used
			.into_iter()
			.filter(|each| !mods.on(*each))
			.inspect(|each| mods.set(*each, true))
			.map(Mod::name)
			.collect();
		if say && !switched.is_empty() {
			let names = switched.join(", ");
			self.say(Ok(format!("switched on {names} in MODS, since the show uses it")));
		}
		let off = |needs: Option<Mod>| needs.is_some_and(|needs| !self.controls.mods.on(needs));
		if off(self.page.needs()) {
			self.page = Page::Studio;
		}
		if self.setting.is_some_and(|setting| off(setting.needs())) {
			self.setting = Some(Setting::Show);
		}
		if off(Some(Mod::Multiview)) && self.multiview.open() {
			self.multiview.set_open(false);
		}
		self.controls.follow_mods();
	}

	/// Whether the show has a guests' room set, joined or failing.
	pub(super) fn room_set(&self) -> bool {
		self.engine.room().is_some() || self.controls.room_failure().is_some()
	}

	/// One mix: the audio scene on program, holding what it plays now and
	/// every other sound, muted, so the stream sounds as it did and no
	/// sound is left where only MIX could reach it.
	fn audio_off(&self, state: &mut State, label: String) -> anyhow::Result<()> {
		let collection = state.collection();
		let program = collection.program_audio().context("no audio scene is on program")?;
		let heard: BTreeSet<String> = collection.heard(program).into_iter().map(String::from).collect();
		let elsewhere = unheard(state);
		let collection = state.collection();
		let one = AudioScene {
			program: true,
			sounds: heard.union(&elsewhere).cloned().collect(),
			..AudioScene::new(program)
		};
		// Listening to an audio scene that goes, listen to the stream.
		let listened = self.engine.listening().is_some_and(|(heard, _)| heard != program);
		let carrying: Vec<(usize, Scene)> = collection
			.scenes
			.iter()
			.enumerate()
			.filter(|(_, scene)| scene.audio.is_some())
			.map(|(index, scene)| {
				(
					index,
					Scene {
						audio: None,
						..scene.clone()
					},
				)
			})
			.collect();
		let muted: Vec<(String, moq_scene::Audio)> = elsewhere
			.iter()
			.map(|sound| {
				let audio = collection.audio.get(sound).cloned().unwrap_or_default();
				(sound.clone(), moq_scene::Audio { muted: true, ..audio })
			})
			.collect();
		let program = program.to_string();
		edit(state, label, None, |draft| {
			for (index, scene) in carrying {
				draft.set_scene(index, scene)?;
			}
			for (sound, audio) in muted {
				draft.set_audio(&sound, Some(audio))?;
			}
			draft.set_audio_scenes(vec![one])
		})?;
		if listened {
			self.listen(state, Some(&program))?;
		}
		Ok(())
	}
}

/// No scene published or of its own size, and no source published
/// independently. The engine closes the virtual camera of each scene no
/// longer published.
fn published_off(state: &mut State, label: String) -> anyhow::Result<()> {
	let collection = state.collection();
	let scenes: Vec<usize> = collection
		.scenes
		.iter()
		.enumerate()
		.filter(|(_, scene)| scene.published || scene.size.is_some())
		.map(|(index, _)| index)
		.collect();
	let sources: Vec<String> = collection.published.keys().cloned().collect();
	edit(state, label, None, |draft| {
		for index in scenes {
			let scene = draft.collection().scenes[index].clone();
			draft.set_scene(
				index,
				Scene {
					published: false,
					..scene
				},
			)?;
			draft.set_size(index, None)?;
		}
		for name in sources {
			draft.set_published(&name, None)?;
		}
		Ok(())
	})
}

/// Every layer set free where it is drawn now, in each picture, and kept
/// there rather than out of the way.
pub(crate) fn layout_off(state: &mut State, label: String) -> anyhow::Result<()> {
	let collection = state.collection();
	let mut freed = Vec::new();
	let mut arranged = Vec::new();
	for (number, scene) in collection.scenes.iter().enumerate() {
		let layer = Layer::scene(&scene.name);
		let dual = collection.dual(&layer);
		for (index, item) in scene.items.iter().enumerate() {
			let (rect, crop, portrait) = match (item.slot, item.keep_clear) {
				(None, None) => continue,
				(Some(_), _) => {
					let drawn = |format| {
						// A frame behind an edit, where the slot is drawn is not
						// known yet, and a guess would be saved.
						anyhow::ensure!(
							super::slots::arranged(state, &layer, index, format).is_some(),
							"the layout is still settling; switch {} off again",
							Mod::Layout.name()
						);
						let (rect, crop) =
							super::slots::drawn(state, &layer, index, format).unwrap_or((item.rect, item.crop));
						Ok(Placement { rect, crop })
					};
					let Placement { rect, crop } = drawn(Format::Landscape)?;
					let portrait = (dual && item.shown_in(Format::Portrait))
						.then(|| drawn(Format::Portrait))
						.transpose()?;
					(rect, crop, portrait)
				}
				// Keeping clear moves only the landscape picture, so the
				// portrait one keeps the place it has from the layer's own.
				(None, Some(_)) => {
					let placed = super::keep::placed(state, &layer, item, Format::Landscape);
					let portrait = match dual && item.shown_in(Format::Portrait) {
						true => Some(collection.placement(item, Format::Portrait)),
						false => item.portrait,
					};
					(placed.rect, item.crop, portrait)
				}
			};
			// A slot closed now, as while its source is offline, shows
			// nothing, so its layer stays hidden rather than filling the
			// picture when the source returns.
			let closed = super::slots::closed(state, &layer, index);
			let free = Item {
				slot: None,
				keep_clear: None,
				rect,
				crop,
				portrait,
				visible: item.visible && !closed,
				..item.clone()
			};
			freed.push((layer.clone(), index, free));
		}
		if scene.arrangement != Arrangement::default() || scene.portrait != Portrait::default() {
			arranged.push(number);
		}
	}
	edit(state, label, None, |draft| {
		for (layer, index, item) in freed {
			draft.set_item(&layer, index, item)?;
		}
		for number in arranged {
			let scene = draft.collection().scenes[number].clone();
			let scene = Scene {
				arrangement: Arrangement::default(),
				portrait: Portrait::default(),
				..scene
			};
			draft.set_scene(number, scene)?;
		}
		Ok(())
	})
}

#[cfg(test)]
mod tests {
	use moq_scene::{Collection, KeepClear, Published, Slot};

	use super::*;

	/// A landscape show with one scene holding one layer, and one audio scene.
	fn plain() -> Collection {
		let mut collection = Collection::new();
		collection.canvas = Canvas {
			width: 1920,
			height: 1080,
			framerate: 30,
		};
		let mut scene = Scene::new("Main");
		scene.items.push(Item::new("cam", moq_scene::Rect::default()));
		collection.scenes = vec![scene];
		collection
	}

	#[test]
	fn each_feature_is_found_alone() {
		assert_eq!(uses(&plain()), [], "a plain show");
		type Case = (fn(&mut Collection), Mod);
		let cases: [Case; 8] = [
			(|c| c.audio_scenes.push(AudioScene::new("Phones")), Mod::Audio),
			(|c| c.scenes[0].items[0].slot = Some(Slot::Main), Mod::Layout),
			(
				|c| c.scenes[0].items[0].keep_clear = Some(KeepClear::default()),
				Mod::Layout,
			),
			(|c| c.portrait = true, Mod::Formats),
			(|c| c.canvas = c.canvas.turned(), Mod::Formats),
			(|c| c.scenes[0].published = true, Mod::Published),
			(
				|c| {
					c.scenes[0].size = Some(moq_scene::Size {
						width: 640,
						height: 360,
					})
				},
				Mod::Published,
			),
			(
				|c| _ = c.published.insert("cam".into(), Published::default()),
				Mod::Published,
			),
		];
		for (index, (change, which)) in cases.into_iter().enumerate() {
			let mut collection = plain();
			change(&mut collection);
			assert_eq!(uses(&collection), [which], "case {index}");
		}
	}
}
