//! The Studio page: the live picture, or a scene open off air, edited where
//! it shows unless locked, with the scene's layers in a rail on the left,
//! while it is open, and the inspector on the right.

use super::dark::Mend;
use super::shell::Snapshot;
use super::*;

/// The inspector's width, and the layers' column's.
const SIDE: std::ops::RangeInclusive<f32> = 260.0..=320.0;

/// Room between the selected layer and its toolbar.
const TOOLBAR_GAP: f32 = 8.0;

/// Why nothing goes always on top, or comes off it, while a scene is open
/// off air.
pub(super) const OFF_AIR_TOP: &str = "Always on top is drawn on program; go back to live to change it";

/// The least room the off-air banner's words get beside the live picture
/// before it moves under it.
const MIN_TEXT: f32 = 160.0;

/// The scene open off air, as a frame shows it.
pub(super) struct OffAir {
	pub(super) name: String,
	/// Why it cannot go on air, if it cannot.
	pub(super) refused: Option<String>,
	/// Its size, which its picture is drawn at.
	pub(super) canvas: Canvas,
	/// Why viewers see it anyway, if they do, such as being published.
	pub(super) live: Option<String>,
	/// The show's transition, which Take it live takes it by, in words.
	pub(super) transition: String,
}

impl Panels {
	/// The Studio page: the layers on the left while the rail is open, the
	/// live picture, or the scene open off air under its banner, in the
	/// middle, and the inspector on the right, or among the rail's tabs when
	/// the window is narrow. The inspector stays whether or not a layer is
	/// selected, so selecting one never resizes the picture. Returns the
	/// middle, which messages keep to so they cover neither column.
	pub(super) fn build(&mut self, ui: &mut Ui, fx: &mut Fx, stage: egui::Rect, snapshot: &Snapshot) -> egui::Rect {
		let side = (stage.width() * 0.22).clamp(*SIDE.start(), *SIDE.end());
		let wide = stage.width() >= side * 2.0 + 360.0;
		let left = self.rail.then(|| stage.with_max_x(stage.left() + side));
		let right = wide.then(|| stage.with_min_x(stage.right() - side));
		let middle = stage
			.with_min_x(left.map_or(stage.left(), |left| left.right()))
			.with_max_x(right.map_or(stage.right(), |right| right.left()));
		let line = egui::Stroke::new(1.0, kit::LINE);
		if let Some(left) = left {
			super::shell::bar(ui, fx, left);
			ui.painter().vline(left.right() - 0.5, left.y_range(), line);
		}
		if let Some(right) = right {
			super::shell::bar(ui, fx, right);
			ui.painter().vline(right.left() + 0.5, right.y_range(), line);
		}
		if let Some(left) = left {
			self.side_column(ui, left, !wide);
		}
		if let Some(right) = right {
			self.inspector(ui, right);
		}
		// Where a mod's Show me lights the inspector: its column, or the rail
		// it is a tab of when narrow.
		if let Some(column) = right.or(left) {
			for row in [super::mods::SLOT, super::mods::LINKED] {
				super::settings::sought(ui, row, column);
			}
		}
		kit::wash(ui.painter(), middle);
		let mut room = middle.shrink(28.0);
		let mut shape = snapshot.shape;
		let off_air = snapshot.off_air.as_ref();
		if let Some(scene) = off_air {
			room.min.y = self.off_air_header(ui, scene, room, snapshot.shape);
			shape = super::shell::shape(scene.canvas);
		}
		// A scene drawn in both: the picture edited large, the other small
		// beside it, and under them which is edited and where the selected
		// layer is shown.
		let dual = {
			let state = self.engine.state.lock().unwrap();
			self.edits_both(&state)
		};
		let pictures = match (dual, off_air) {
			(Some(portrait), Some(scene)) => self.portrait_preview.as_ref().map(|portrait_preview| {
				let landscape = (self.preview.id, scene.canvas);
				(landscape, (portrait_preview.id, portrait))
			}),
			(Some(_), None) => self
				.portrait
				.as_ref()
				.zip(self.portrait_drawn)
				.map(|(registered, portrait)| ((self.program.id, self.program_drawn), (registered.id, portrait))),
			(None, _) => None,
		};
		// A drag that selects a layer keeping clear leaves the picture where
		// it was until let go, so the pointer stays over what it moves.
		if self.drag.is_none() {
			self.legend = self.keeping_clear();
		}
		let keeping = self.legend;
		if keeping {
			room.max.y -= keep::LEGEND;
		}
		let Some((landscape, portrait)) = pictures else {
			self.format = Format::Landscape;
			let at = super::layout::fit(room, shape);
			self.stage(ui, fx, at);
			if keeping {
				keep::legend(ui, at);
			}
			self.build_keys(ui);
			self.add_modal(ui, middle);
			return middle;
		};
		let (edited, other) = match self.format {
			Format::Landscape => (landscape, portrait),
			Format::Portrait => (portrait, landscape),
		};
		let gap = super::formats::GAP;
		room.max.y -= super::formats::UNDER;
		// The other picture a third as tall as the edited one.
		let shapes = [super::shell::shape(edited.1), super::shell::shape(other.1) / 3.0];
		let [main, beside] = super::layout::pair(room, shapes, gap);
		let small = egui::Rect::from_min_size(
			beside.min,
			egui::vec2(beside.width(), beside.width() / super::shell::shape(other.1)),
		);
		self.stage(ui, fx, main);
		self.other_picture(ui, small, other.0, other.1);
		// Under both pictures: the legend of what a layer keeping clear saw,
		// then the tabs at the left and the chip at the right.
		let mut top = main.bottom();
		if keeping {
			keep::legend(ui, main);
			top += keep::LEGEND;
		}
		let under = egui::Rect::from_min_max(
			egui::pos2(main.left(), top + 18.0),
			egui::pos2(main.right().max(small.right()), top + 48.0),
		);
		let tabs = self.format_tabs(ui, under);
		self.shown_in(ui, under.with_min_x(tabs.right() + 12.0), None);
		self.build_keys(ui);
		self.add_modal(ui, middle);
		middle
	}

	/// Over the picture of a scene open off air, in `room`'s top: the banner
	/// saying so, with Back to live and Take it live, and the live picture
	/// small at its right. Where the room left for the picture starts.
	pub(super) fn off_air_header(&mut self, ui: &mut Ui, scene: &OffAir, room: egui::Rect, shape: f32) -> f32 {
		// No taller than a fifth of the room, so a portrait show's picture
		// leaves the scene open off air most of it.
		let width = (room.width() * 0.24).clamp(140.0, 240.0);
		let size = egui::vec2(width, width / shape.max(0.1));
		let size = size * (room.height() * 0.2 / size.y).min(1.0);
		let live = egui::Rect::from_min_size(egui::pos2(room.right() - size.x, room.top()), size);
		self.on_air(ui, None, live);

		let painter = ui.painter();
		let font = kit::display_bold(14.0);
		let back = kit::caps_galley(painter, "Back to live", kit::ui_strong(12.5), kit::CUE, None);
		let take = kit::caps_galley(painter, "Take it live", kit::ui_strong(12.5), Color32::WHITE, None);
		let buttons = back.size().x + take.size().x + 2.0 * 20.0 + 8.0;
		// One row beside the live picture where it fits; or else under it, the
		// words over the buttons, as in a narrow window.
		let beside = egui::Rect::from_min_max(room.left_top(), egui::pos2(live.left() - 24.0, live.bottom()));
		let one_row = beside.width() >= 12.0 + MIN_TEXT + 12.0 + buttons + 6.0;
		let area = match one_row {
			true => beside,
			false => egui::Rect::from_min_size(
				egui::pos2(room.left(), live.bottom() + 18.0),
				egui::vec2(room.width(), 68.0),
			),
		};
		let room_for_text = match one_row {
			true => area.width() - buttons - 12.0 - 12.0 - 6.0,
			false => area.width() - 24.0,
		};
		let text = match scene.live {
			None => format!("Editing {}, not on air", scene.name),
			Some(_) => format!("Editing {}, not on program", scene.name),
		};
		let text = kit::caps_galley(painter, &text, font, kit::ON_CUE, Some(room_for_text.max(40.0)));
		let width = match one_row {
			true => 12.0 + text.size().x + 12.0 + buttons + 6.0,
			false => (12.0 + text.size().x + 12.0).max(buttons + 12.0),
		};
		let height = if one_row { 38.0 } else { 68.0 };
		let banner = egui::Rect::from_center_size(area.center(), egui::vec2(width.min(area.width()), height));
		painter.rect_filled(banner, 8, kit::CUE);
		// An edit here reaches viewers anyway, so say how.
		let mut bottom = banner.bottom().max(live.bottom());
		if let Some(why) = &scene.live {
			let why = painter.layout(
				format!("Viewers still see it: {why}."),
				kit::ui(12.0),
				kit::CUE,
				area.width(),
			);
			let at = egui::pos2(banner.center().x - why.size().x / 2.0, banner.bottom() + 6.0);
			bottom = bottom.max(at.y + why.size().y);
			painter.galley(at, why, kit::CUE);
		}
		let (text_at, buttons_right, buttons_top) = match one_row {
			true => (
				egui::pos2(banner.left() + 12.0, banner.center().y - text.size().y / 2.0),
				banner.right() - 6.0,
				banner.top() + 6.0,
			),
			false => (
				egui::pos2(
					banner.center().x - text.size().x / 2.0,
					banner.top() + 15.0 - text.size().y / 2.0,
				),
				banner.center().x + buttons / 2.0,
				banner.top() + 32.0,
			),
		};
		painter.galley(text_at, text, kit::ON_CUE);
		let mut take_live = None;
		let take_at = egui::Rect::from_min_size(
			egui::pos2(buttons_right - take.size().x - 20.0, buttons_top),
			egui::vec2(take.size().x + 20.0, 26.0),
		);
		let back_at = egui::Rect::from_min_size(
			egui::pos2(take_at.left() - 8.0 - back.size().x - 20.0, take_at.top()),
			egui::vec2(back.size().x + 20.0, take_at.height()),
		);
		let enabled = scene.refused.is_none();
		let (fill, ink) = match enabled {
			true => (kit::ACCENT, Color32::WHITE),
			false => (kit::ACCENT.gamma_multiply(0.4), Color32::from_white_alpha(0x99)),
		};
		for (at, galley, label, fill, ink) in [
			(back_at, back, "Back to live", kit::ON_CUE, kit::CUE),
			(take_at, take, "Take it live", fill, ink),
		] {
			let live = label == "Take it live";
			let sense = if live && !enabled {
				egui::Sense::hover()
			} else {
				egui::Sense::click()
			};
			let response = ui.interact(at, ui.id().with(("off air", label)), sense);
			response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, !live || enabled, label));
			let note = match (live, scene.refused.as_deref()) {
				(true, Some(why)) => why.to_string(),
				(true, None) => format!("Put it on air by the show's transition: {}", scene.transition),
				(false, _) => "Stop editing it and edit the scene on air".to_string(),
			};
			let response = kit::tip(response, &note, None);
			let fill = if response.hovered() {
				fill.gamma_multiply(0.85)
			} else {
				fill
			};
			ui.painter().rect_filled(at, 6, fill);
			ui.painter().galley(at.center() - galley.size() / 2.0, galley, ink);
			if response.clicked() {
				take_live = Some(live);
			}
		}
		match take_live {
			Some(true) => {
				let result = crate::controls::take(&mut self.engine.state.lock().unwrap(), &scene.name);
				self.say(result.map_err(|err| format!("{err:#}")));
			}
			Some(false) => self.engine.state.lock().unwrap().back_to_live(),
			None => {}
		}
		bottom + 22.0
	}

	/// The portrait picture's canvas while Studio edits a scene drawn in both,
	/// the one open off air or else the one on program.
	pub(super) fn edits_both(&self, state: &State) -> Option<Canvas> {
		let collection = state.collection();
		let scene = self.edited(state)?;
		collection
			.portrait_canvas()
			.filter(|_| collection.dual(&Layer::scene(scene)))
	}

	/// The page's keys, unless a field, a page, or a modal such as Settings
	/// has the keyboard: A opens Add, Escape leaves
	/// cropping, then the selection, and Delete or Backspace removes the
	/// selected layer unless the picture or the layer is locked, or a scene
	/// pad has the keyboard's focus, which they remove instead.
	fn build_keys(&mut self, ui: &Ui) {
		let ctx = ui.ctx();
		// Add first, since it is a modal layer itself.
		if self.add_keys(ui) {
			return;
		}
		let modal = ctx.memory(|memory| memory.top_modal_layer()).is_some();
		if modal || ctx.text_edit_focused() || self.interact.has_keyboard() || self.interacting {
			return;
		}
		// A focused scene pad takes them to remove its scene instead.
		let pad = std::mem::take(&mut self.pad_focused);
		let (add, escape, delete, backspace) = ui.input_mut(|input| {
			(
				input.consume_key(egui::Modifiers::NONE, egui::Key::A),
				input.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
				!pad && input.consume_key(egui::Modifiers::NONE, egui::Key::Delete),
				!pad && input.consume_key(egui::Modifiers::NONE, egui::Key::Backspace),
			)
		});
		if add {
			self.open_add();
		}
		if escape {
			match self.cropping {
				true => self.cropping = false,
				false => self.select(None),
			}
		}
		if (delete || backspace) && !self.locked {
			let engine = self.engine.clone();
			let mut state = engine.state.lock().unwrap();
			// A guest appearing since the picture drew may have moved the
			// selection's index, which this lets go of.
			self.follow_reloads(&state);
			let Some(picked) = self.selection.clone() else { return };
			// Removing it shifts the layers after it, which a drag, a row's
			// drag, or a crop under way would then hold the wrong one of.
			self.drag = None;
			self.moving = None;
			self.cropping = false;
			let (spot, result) = match picked.item(state.collection()) {
				None => (None, Ok(())),
				Some(item) if item.locked => (
					Some(Spot::Layer(picked.layer.clone(), item.source.clone())),
					Err(anyhow::anyhow!("`{}` is locked; unlock it to remove it", item.source)),
				),
				Some(_) => self.act(&mut state, &picked, LayerAction::Remove),
			};
			drop(state);
			if let Some(spot) = spot {
				self.fail(spot, result);
			}
		}
	}

	/// The live picture at `at`, or the scene open off air: unless locked, a
	/// click selects the layer under it, a double-click starts or ends
	/// cropping it, a drag moves, resizes, or crops it,
	/// and a right click offers what applies there. While interacting, the
	/// pointer and keyboard pass to the selected layer's web page instead,
	/// until Escape.
	fn stage(&mut self, ui: &mut Ui, fx: &mut Fx, at: egui::Rect) {
		self.staged = true;
		let engine = self.engine.clone();
		let mut state = engine.state.lock().unwrap();
		self.follow_reloads(&state);
		// Decided under this lock, as the edits below are, so the picture
		// shown is the one they edit even if a key took a scene since the
		// snapshot.
		let off_air = state.off_air().map(|scene| {
			let collection = state.collection();
			let canvas = collection.canvas(Some(scene)).unwrap_or(collection.canvas);
			// Viewers may see it anyway, such as a published scene.
			let tag = match state.seen(scene) {
				Some(_) => "Not on program",
				None => "Off air",
			};
			(canvas, tag)
		});
		// The portrait picture, while Studio edits it: on program, at the size
		// it was drawn at, as the landscape one is.
		let portrait = match self.format {
			Format::Portrait => self.edits_both(&state).and_then(|canvas| match off_air {
				Some(_) => Some(canvas).zip(self.portrait_preview.as_ref().map(|registered| registered.id)),
				None => self
					.portrait_drawn
					.zip(self.portrait.as_ref().map(|registered| registered.id)),
			}),
			Format::Landscape => None,
		};
		if portrait.is_none() {
			self.format = Format::Landscape;
		}
		let (canvas, id, frame) = match (off_air, portrait) {
			(Some((_, tag)), Some((canvas, id))) => (canvas, id, TallyFrame::new(Tally::Cue).tag(tag)),
			(Some((canvas, tag)), None) => (canvas, self.preview.id, TallyFrame::new(Tally::Cue).tag(tag)),
			// It is the live picture, so its frame says whether it is on air.
			(None, Some((canvas, id))) => (canvas, id, self.program_frame()),
			(None, None) => (self.program_drawn, self.program.id, self.program_frame()),
		};
		// Its own id, so the picture keeps its menu and keyboard focus,
		// which egui keys by id, as what is around it changes.
		let builder = egui::UiBuilder::new()
			.id(ui.id().with("canvas"))
			.max_rect(at.expand(10.0));
		if self.interacting {
			let page = self.interacted(&state);
			let escape = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
			if let Some(page) = page.filter(|_| !escape) {
				let image = ui
					.scope_builder(builder, |ui| {
						frame.show(ui, Some(fx), |ui| picture(ui, id, canvas, egui::Sense::hover()))
					})
					.inner
					.rect;
				if self.locked {
					self.drops_on_locked(ui, image);
				}
				let (scene, since) = self.edited_since(&state);
				let scene = scene.map(|scene| (scene, since));
				self.rebind(&state.sources);
				// `interacted` found the page through the selection, so one is.
				let picked = self.selection.clone().expect("interacting with the selected layer");
				let only = Some((&picked.layer, picked.index));
				let staged = super::slots::staged(&state, scene.map(|(scene, _)| scene), self.format);
				// A layer keeping clear takes the pointer where it is drawn.
				let staged = keep::drawn(&state, staged, self.format);
				let delivered = self.interact.update(ui, image, &staged, scene, only);
				drop(staged);
				deliver(&state.sources, delivered);
				self.rebind(&state.sources);
				let stop = interacting_banner(ui, image, &page);
				if stop {
					self.stop_interacting(&state);
				}
				return;
			}
			self.stop_interacting(&state);
		}
		let sense = match self.locked {
			true => egui::Sense::hover(),
			false => egui::Sense::click_and_drag(),
		};
		let response = ui
			.scope_builder(builder, |ui| {
				frame.show(ui, Some(fx), |ui| kit::named(picture(ui, id, canvas, sense), "Canvas"))
			})
			.inner;
		// A card dragged out of Add, let go here. Taken before a layer's row
		// dropped on a slot is, since taking a drag's payload of any kind
		// drops it.
		let card = match self.locked {
			true => None,
			false => self.card_on_picture(ui, &state, &response, canvas),
		};
		let (spot, result) = match self.locked {
			true => {
				self.drops_on_locked(ui, response.rect);
				(None, Ok(()))
			}
			false => {
				let arranged = self.arrange(ui, &mut state, &response, canvas);
				let acted = self.on_picture(ui, &mut state, &response, canvas);
				self.drops_on_picture(ui, &mut state, response.rect, canvas);
				acted.unwrap_or(arranged)
			}
		};
		let (width, height) = (canvas.width.max(1) as f32, canvas.height.max(1) as f32);
		let now = kio::clock::now();
		let scale = response.rect.size() / egui::vec2(width, height);
		for (_, item) in self.shown(&state) {
			if item.visible
				&& let Some(lost) = state.lost(&item.source, now)
			{
				let at = egui::Rect::from_min_size(
					response.rect.min + egui::vec2(item.rect.x, item.rect.y) * scale,
					egui::vec2(item.rect.width, item.rect.height) * scale,
				);
				super::dark::on_picture(ui, at.intersect(response.rect), &item.source, lost);
			}
		}

		drop(state);
		if let Some(spot) = spot {
			self.fail(spot, result);
		}
		if let Some((card, landing)) = card {
			self.take_card(&card, Some(landing));
		}
		self.quick_start(ui, response.rect);
	}

	/// Whether the selected layer keeps out of the way, so the stage explains
	/// what it saw under the picture.
	fn keeping_clear(&self) -> bool {
		let Some(picked) = &self.selection else {
			return false;
		};
		let state = self.engine.state.lock().unwrap();
		let item = picked.item(state.collection());
		item.is_some_and(|item| {
			self.drawn(&state, picked, item) && keep::placement(&state, &picked.layer, item, self.format).is_some()
		})
	}

	/// Whether `item`, `picked`, is drawn in the picture Studio edits.
	fn drawn(&self, state: &State, picked: &Picked, item: &Item) -> bool {
		let format = state.collection().format_of(&picked.layer, self.format);
		item.visible && item.shown_in(format)
	}

	/// The web page the selected layer shows, while it is a layer drawn in
	/// the picture edited that shows one.
	fn interacted(&self, state: &State) -> Option<String> {
		let picked = self.selection.as_ref()?;
		let collection = state.collection();
		let item = picked.item(collection).filter(|item| self.drawn(state, picked, item))?;
		let shown = match &picked.layer.scene {
			Some(scene) => self.edited(state) == Some(scene.as_str()),
			None => state.off_air().is_none(),
		};
		let page = collection.capture(&item.source);
		let web = matches!(collection.sources.get(page), Some(Source::Browser { .. }));
		(shown && web).then(|| page.to_string())
	}

	/// Stop passing input to a page, letting go of what it holds.
	pub(super) fn stop_interacting(&mut self, state: &State) {
		self.interacting = false;
		self.rebind(&state.sources);
		deliver(&state.sources, self.interact.release());
	}

	/// The layers the picture edits, front last, each with its place: the
	/// scene's, then the always-on-top ones over it, unless the scene is open
	/// off air, as they are drawn on program, each in its slot where the
	/// scene's arrangement put it, and each keeping clear where it was
	/// placed.
	pub(super) fn shown(&self, state: &State) -> Vec<(Picked, Item)> {
		let (_, since) = self.edited_since(state);
		let top = state.off_air().is_none().then(Layer::top);
		let layers = self.scene(state).ok().into_iter().chain(top);
		layers
			.flat_map(|layer| {
				let items = super::slots::placed(state, &layer, self.format);
				let posed = items.into_iter().map(move |item| item.posed(since).into_owned());
				posed.enumerate().map(move |(index, item)| {
					let picked = Picked {
						layer: layer.clone(),
						index,
					};
					(picked, item)
				})
			})
			.collect()
	}

	/// Select, move, resize, and crop the layers by dragging them on the live
	/// picture, snapping as they go. A layer is grabbed where its keyframes
	/// have it on the picture, and a drag moves where it rests, which carries
	/// its keyframes along. Where a failure shows, and the result.
	pub(super) fn arrange(
		&mut self,
		ui: &Ui,
		state: &mut State,
		response: &egui::Response,
		canvas: Canvas,
	) -> (Option<Spot>, anyhow::Result<()>) {
		let gesture = self.gestures.of(response);
		// The release still moves the layer to where the pointer let go.
		if !response.dragged() && !response.drag_stopped() {
			self.drag = None;
		}
		// A panel squeezed to nothing has no picture to map the pointer onto.
		if !response.rect.is_positive() {
			return (None, Ok(()));
		}
		let view = View::new(response.rect, canvas);
		let painter = ui.painter_at(response.rect);
		if self.snapping.grid {
			view.grid(&painter, self.snapping.spacing as f32);
		}

		let shown = self.shown(state);
		let items: Vec<Item> = shown.iter().map(|(_, item)| item.clone()).collect();
		let selected = shown
			.iter()
			.position(|(picked, _)| Some(picked) == self.selection.as_ref());
		let reach = view.canvas(REACH);
		let hit = |pos: egui::Pos2| snap::hit(&items, selected, view.point(pos), reach);

		// Focused, the picture takes the arrow keys, which nudge.
		if response.clicked() || response.drag_started() || response.secondary_clicked() {
			response.request_focus();
		}
		if response.secondary_clicked() {
			// A right click on the selected layer keeps it, even where the
			// pointer would pass through to one behind.
			let pos = response.interact_pointer_pos();
			let held = selected.is_some_and(|index| {
				pos.is_some_and(|pos| snap::Grab::at(&items[index].rect, view.point(pos), reach).is_some())
			});
			if !held {
				self.select(pos.and_then(hit).map(|(index, _)| shown[index].0.clone()));
			}
			self.clicks.clear();
		}
		if response.clicked() {
			let now = ui.input(|input| input.time);
			let options = ui.ctx().options(|options| options.input_options);
			// A slow frame can hold several.
			let released: Vec<egui::Pos2> = ui.input(|input| {
				let released = |event: &egui::Event| match *event {
					egui::Event::PointerButton {
						pos,
						button: egui::PointerButton::Primary,
						pressed: false,
						..
					} => Some(pos),
					_ => None,
				};
				input.events.iter().filter_map(released).collect()
			});
			for pos in released {
				// A double-click starts or ends cropping what its first click
				// selected, as the toolbar's Crop does, without hitting again:
				// that selection may have moved the picture under the pointer,
				// as Smart layout's room for a legend does.
				if self.clicks.second(pos, now, response.rect, &options) && self.selection.is_some() {
					self.cropping = !self.cropping;
					continue;
				}
				self.select(hit(pos).map(|(index, _)| shown[index].0.clone()));
				// A click on nothing starts no pair.
				if self.selection.is_none() {
					self.clicks.clear();
				}
			}
		}
		if response.drag_started()
			&& let Some(origin) = ui.input(|input| input.pointer.press_origin())
			&& let Some((index, grab)) = hit(origin)
		{
			let picked = shown[index].0.clone();
			self.select(Some(picked.clone()));
			let collection = state.collection();
			// A layer keeping clear moves from where it was placed.
			let resting = picked
				.rest(collection, self.format)
				.map(|item| keep::placed(state, &picked.layer, &item, self.format));
			if let Some(resting) = resting {
				let drawn = match resting.slot {
					Some(_) => super::slots::drawn(state, &picked.layer, picked.index, self.format),
					None => None,
				};
				let drawn = drawn.unwrap_or((resting.rect, resting.crop));
				let collection = state.collection();
				let source = collection.sources.get(collection.capture(&resting.source));
				self.drag = Some(Drag {
					picked,
					// A layer in a slot moves only to another slot.
					grab: if resting.slot.is_some() && !self.cropping {
						Grab::Move
					} else {
						grab
					},
					slotted: resting.slot.is_some(),
					// A layer in a slot is cropped in the slot it is drawn in,
					// from what it shows there; that crop already fits the
					// slot, so its arrangement crops no further.
					rect: drawn.0,
					crop: drawn.1,
					origin: view.point(origin),
					fixed: fixed_shape(source),
					gesture,
					hints: None,
				});
			}
		}

		let mut spot = None;
		let mut result = Ok(());
		let (scene, since) = self.edited_since(state);
		let scene = scene.map(str::to_string);
		// A layer dragged onto a slot, from the picture or from Layers, swaps
		// places with the layer in it.
		let mut target = None;
		let pointer = response.hover_pos().or(response.interact_pointer_pos());
		let dropping = response.dnd_hover_payload::<Picked>().is_some();
		if dropping || self.drag.as_ref().is_some_and(|drag| drag.slotted && !self.cropping) {
			let dragged = self.drag.as_ref().map(|drag| &drag.picked);
			target = pointer
				.and_then(|pos| super::slots::slot_at(&shown, view.point(pos)))
				.filter(|&at| Some(&shown[at].0) != dragged);
		}
		if let Some(dropped) = response.dnd_release_payload::<Picked>() {
			// Only while the row dropped is still the one picked: an edit of
			// the engine's own shifting its scene, such as a guest appearing,
			// let go of it, as its index may now be another layer's.
			if let Some(at) = target.filter(|_| self.selection.as_ref() == Some(&*dropped)) {
				let held = shown[at].0.clone();
				spot = Some(Spot::Layer(held.layer.clone(), shown[at].1.source.clone()));
				result = super::slots::assign(state, &dropped, &held);
				if result.is_ok() {
					self.select(Some(held));
				}
			}
			target = None;
		}
		if let Some(drag) = self.drag.as_ref().filter(|drag| drag.slotted && !self.cropping) {
			if response.drag_stopped()
				&& let Some(at) = target
			{
				let held = shown[at].0.clone();
				spot = Some(Spot::Layer(held.layer.clone(), shown[at].1.source.clone()));
				result = super::slots::assign(state, &drag.picked.clone(), &held);
				if result.is_ok() {
					self.select(Some(held));
				}
			}
		} else if let Some(drag) = &mut self.drag
			&& let Some(pos) = response.interact_pointer_pos()
		{
			let point = view.point(pos);
			// Whole canvas pixels, so an unsnapped drag saves round numbers.
			let delta = [(point[0] - drag.origin[0]).round(), (point[1] - drag.origin[1]).round()];
			let item = drag.picked.rest(state.collection(), self.format);
			let held = ui.input(|input| input.modifiers);
			let (rect, crop) = match self.cropping {
				true => {
					drag.hints = None;
					drag.grab.crop(drag.rect, drag.crop, delta)
				}
				false => {
					// Shift flips whether a resize keeps the layer's shape.
					let aspect = (drag.fixed != held.shift).then(|| snap::aspect(&drag.rect)).flatten();
					let rect = drag.grab.drag(drag.rect, delta, aspect);
					drag.hints = (self.snapping.on && !held.command).then(|| {
						// How far the keyframes have the layer from where it rests.
						let shown = item.as_ref().map_or(drag.rect, |item| item.posed(since).rect);
						let rest = item.as_ref().map_or(drag.rect, |item| item.rect);
						let snap = Snap {
							reach,
							grid: self.snapping.grid.then_some(self.snapping.spacing as f32),
							aspect,
							posed: Rect {
								x: shown.x - rest.x,
								y: shown.y - rest.y,
								width: shown.width - rest.width,
								height: shown.height - rest.height,
							},
						};
						let others = others(state, scene.as_deref(), &drag.picked, since, self.format);
						snap.apply(drag.grab, rect, &others, &canvas)
					});
					let rect = drag.hints.as_ref().map_or(rect, |snapped| snapped.rect);
					(rect, drag.crop)
				}
			};
			// Its slot keeps placing a layer in one.
			let rect = match (&item, drag.slotted) {
				(Some(item), true) => item.rect,
				_ => rect,
			};
			if let Some(item) = item
				&& (item.rect != rect || item.crop != crop)
			{
				let verb = match (self.cropping, drag.grab) {
					(true, _) => "Crop",
					(false, Grab::Move) => "Move",
					(false, _) => "Resize",
				};
				let label = format!("{verb} `{}`", item.source);
				spot = Some(Spot::Layer(drag.picked.layer.clone(), item.source.clone()));
				let picked = &drag.picked;
				// A move by hand holds a layer keeping clear where it is put;
				// a resize or a crop leaves it where it rests.
				let rect = match verb {
					"Move" => {
						keep::hold(state, &picked.layer, &item, self.format);
						rect
					}
					_ => keep::resized(state, &picked.layer, &item, rect, self.format),
				};
				if let Some(placed) = picked.placed(state.collection(), self.format, rect, crop) {
					result = edit(state, label, drag.gesture, |draft| {
						draft.set_item(&picked.layer, picked.index, placed)
					});
				}
			}
		}
		if !response.dragged() {
			self.drag = None;
		}
		// A layer keeping clear stays put while in hand, which each frame
		// says again, at least four times a lease, whatever the canvas rate.
		keep::grab(state, self.drag.as_ref().map(|drag| &drag.picked), self.format);
		if self.drag.is_some() {
			ui.ctx().request_repaint_after(moq_scene::place::GRAB / 4);
		}
		// Add over the picture holds its keys back.
		if response.has_focus() && self.drag.is_none() && result.is_ok() && !self.adding.open {
			(spot, result) = self.nudge(ui, state, response.id);
		}

		// Drawn from the collection and selection as this frame left them.
		let shown = self.shown(state);
		let room = self.engine.room();
		let room = room.as_ref().map(|room| room.path());
		super::slots::outlines(&painter, &view, state, room, &shown, target);
		let selected = shown.iter().find(|(picked, _)| Some(picked) == self.selection.as_ref());
		let accent = ui.visuals().selection.stroke.color;
		// What a layer keeping clear saw, under its handles, unless it is
		// being dragged, which holds it where it is put.
		if let Some((picked, item)) = selected.filter(|(_, item)| item.visible && self.drag.is_none())
			&& let Some(resting) = picked.item(state.collection())
			&& let Some(placement) = keep::placement(state, &picked.layer, resting, self.format)
			&& let Some(keep) = resting.keep_clear
		{
			keep::overlay(&painter, &view, placement, &item.shape, keep.glide);
		}
		// A hidden layer has no handles, as the picture cannot grab it, and a
		// locked one only its outline.
		if let Some((picked, item)) = selected.filter(|(_, item)| item.visible) {
			if self.cropping {
				let collection = state.collection();
				let resting = picked.rest(collection, self.format).map_or(item.crop, |item| item.crop);
				view.whole(&painter, &item.rect, &resting);
			}
			// A layer in a slot has no size of its own to drag.
			match item.locked || (item.slot.is_some() && !self.cropping) {
				true => view.hovered(&painter, &item.rect, accent),
				false => view.selected(&painter, &item.rect, accent, self.cropping),
			}
		}
		let items: Vec<Item> = shown.iter().map(|(_, item)| item.clone()).collect();
		let selected = shown
			.iter()
			.position(|(picked, _)| Some(picked) == self.selection.as_ref());
		let grab = match &self.drag {
			Some(drag) => {
				if let Some(snapped) = &drag.hints {
					view.hints(&painter, snapped);
				}
				Some(drag.grab)
			}
			None => response
				.hover_pos()
				.and_then(|pos| snap::hit(&items, selected, view.point(pos), reach))
				.map(|(index, grab)| {
					if selected != Some(index) {
						view.hovered(&painter, &items[index].rect, accent);
					}
					grab
				}),
		};
		let slotted = |index: usize| items[index].slot.is_some() && !self.cropping;
		let hovered_slot = response
			.hover_pos()
			.and_then(|pos| snap::hit(&items, selected, view.point(pos), reach))
			.is_some_and(|(index, _)| slotted(index));
		if let Some(grab) = grab {
			let slot = self
				.drag
				.as_ref()
				.map_or(hovered_slot, |drag| drag.slotted && !self.cropping);
			ui.ctx()
				.set_cursor_icon(match (self.cropping && grab == Grab::Move) || slot {
					true => egui::CursorIcon::Grab,
					false => cursor(grab),
				});
		}
		(spot, result)
	}

	/// Move the selected layer a canvas pixel for each arrow key pressed
	/// while the picture, `id`, has focus, or ten with Shift held. A held key
	/// undoes as one move. A locked layer stays.
	pub(super) fn nudge(&mut self, ui: &Ui, state: &mut State, id: egui::Id) -> (Option<Spot>, anyhow::Result<()>) {
		let arrows = egui::EventFilter {
			horizontal_arrows: true,
			vertical_arrows: true,
			..Default::default()
		};
		ui.memory_mut(|memory| memory.set_focus_lock_filter(id, arrows));
		let Some(picked) = self.selection.clone() else {
			return (None, Ok(()));
		};
		let mut delta = [0.0_f32; 2];
		let mut fresh = false;
		ui.input(|input| {
			for event in &input.events {
				let egui::Event::Key {
					key,
					pressed: true,
					repeat,
					modifiers,
					..
				} = event
				else {
					continue;
				};
				let step = if modifiers.shift { 10.0 } else { 1.0 };
				let [x, y] = match key {
					egui::Key::ArrowLeft => [-step, 0.0],
					egui::Key::ArrowRight => [step, 0.0],
					egui::Key::ArrowUp => [0.0, -step],
					egui::Key::ArrowDown => [0.0, step],
					_ => continue,
				};
				delta = [delta[0] + x, delta[1] + y];
				fresh |= !repeat;
			}
		});
		let Some(item) = picked
			.rest(state.collection(), self.format)
			.filter(|item| !item.locked && item.slot.is_none())
		else {
			return (None, Ok(()));
		};
		// A layer keeping clear moves from where it was placed.
		let item = keep::placed(state, &picked.layer, &item, self.format);
		if delta == [0.0; 2] {
			return (None, Ok(()));
		}
		let gesture = match fresh {
			true => self.gestures.next(),
			false => self.gestures.0,
		};
		let rect = Rect {
			x: item.rect.x + delta[0],
			y: item.rect.y + delta[1],
			..item.rect
		};
		let label = format!("Move `{}`", item.source);
		let spot = Spot::Layer(picked.layer.clone(), item.source.clone());
		let Some(moved) = picked.placed(state.collection(), self.format, rect, item.crop) else {
			return (None, Ok(()));
		};
		keep::hold(state, &picked.layer, &item, self.format);
		let result = edit(state, label, Some(gesture), |draft| {
			draft.set_item(&picked.layer, picked.index, moved)
		});
		(Some(spot), result)
	}

	/// The selected layer's toolbar over the picture, and what a right click
	/// on the picture offers: the layer under it's actions, or the picture's
	/// own. Where a failure shows and the result, if either acted.
	fn on_picture(
		&mut self,
		ui: &mut Ui,
		state: &mut State,
		response: &egui::Response,
		canvas: Canvas,
	) -> Option<(Option<Spot>, anyhow::Result<()>)> {
		let view = View::new(response.rect, canvas);
		let shown = self.shown(state);
		let selected = shown
			.iter()
			.find(|(picked, item)| Some(picked) == self.selection.as_ref() && item.visible);
		let mut action = None;
		if let Some((picked, item)) = selected
			&& self.drag.is_none()
			&& response.rect.is_positive()
			&& let Some(menu) = self.menu(state, picked)
		{
			let at = view.screen(&item.rect).intersect(response.rect);
			let cropping = self.cropping;
			action = toolbar(ui, response.rect, at, &menu, cropping);
		}
		let context = self
			.selection
			.as_ref()
			.filter(|selected| shown.iter().any(|(shown, _)| shown == *selected))
			.and_then(|selected| self.menu(state, selected));
		let mut picture = None;
		response.context_menu(|ui| match &context {
			Some(menu) => {
				if let Some(chosen) = layer_menu(ui, menu) {
					action = Some(chosen);
					ui.close();
				}
			}
			None => {
				picture = self.picture_menu(ui, canvas);
				if picture.is_some() {
					ui.close();
				}
			}
		});
		match picture {
			Some(PictureAction::Paste) => {
				// The text arrives next frame; without any, the picture is pasted.
				ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
				self.dropping.paste_from_menu();
			}
			Some(PictureAction::Add) => self.open_add(),
			None => {}
		}
		let action = action?;
		let picked = self.selection.clone()?;
		Some(self.act(state, &picked, action))
	}

	/// What a right click on the picture away from every layer offers.
	fn picture_menu(&mut self, ui: &mut Ui, canvas: Canvas) -> Option<PictureAction> {
		let mut action = None;
		if ui.add(kit::button(ui.ctx(), Icon::Add, "Add a layer")).clicked() {
			action = Some(PictureAction::Add);
		}
		if ui.button("Paste").clicked() {
			action = Some(PictureAction::Paste);
		}
		ui.separator();
		let free = ui.ctx().format_modifiers(egui::Modifiers::COMMAND);
		let flip = ui.ctx().format_modifiers(egui::Modifiers::SHIFT);
		ui.add(kit::Toggle::new(&mut self.snapping.on).label("Snap"))
			.on_hover_text(format!(
				"Snap a dragged layer to the canvas, other layers, and the grid. Hold {free} to drag freely.\n\
				 Resizing keeps the shape of a camera, screen, image, or video, but not of other sources; hold \
				 {flip} to flip that. With the picture focused, arrow keys nudge the selected layer, ten pixels \
				 with {flip}."
			));
		ui.horizontal(|ui| {
			ui.add(kit::Toggle::new(&mut self.snapping.grid).label("Grid"));
			let largest = canvas.width.max(canvas.height);
			ui.add_enabled(
				self.snapping.grid,
				egui::DragValue::new(&mut self.snapping.spacing)
					.range(2..=largest)
					.suffix(" px"),
			);
		});
		action
	}

	/// Do what a layer's toolbar, menu, or row asked of `picked`; where a
	/// failure shows, and the result.
	pub(super) fn act(
		&mut self,
		state: &mut State,
		picked: &Picked,
		action: LayerAction,
	) -> (Option<Spot>, anyhow::Result<()>) {
		let collection = state.collection();
		let Some(item) = picked.item(collection).cloned() else {
			return (None, Ok(()));
		};
		let layer = &picked.layer;
		let index = picked.index;
		let spot = Some(Spot::Layer(layer.clone(), item.source.clone()));
		let name = item.source.clone();
		let set = |state: &mut State, label: String, item: Item| {
			edit(state, label, None, |draft| draft.set_item(layer, index, item))
		};
		let result = match action {
			LayerAction::Show(visible) => {
				let verb = if visible { "Show" } else { "Hide" };
				set(state, format!("{verb} `{name}`"), Item { visible, ..item })
			}
			LayerAction::Lock(locked) => {
				let verb = if locked { "Lock" } else { "Unlock" };
				if locked {
					self.cropping = false;
				}
				set(state, format!("{verb} `{name}`"), Item { locked, ..item })
			}
			LayerAction::Crop => {
				self.cropping = !self.cropping;
				Ok(())
			}
			LayerAction::Fit | LayerAction::Fill if item.slot.is_some() => Err(anyhow::anyhow!(
				"`{name}` is in a slot, which places it; set it free to place it yourself"
			)),
			LayerAction::Slot(slot) => super::slots::set_slot(state, picked, slot),
			LayerAction::Fit | LayerAction::Fill => {
				// In the picture Studio edits.
				let format = collection.format_of(layer, self.format);
				let canvas = match collection.dual(layer) {
					true => collection.canvas_of(format),
					false => collection.canvas(layer.scene.as_deref()).unwrap_or(collection.canvas),
				};
				if !item.shown_in(format) {
					let why = format!("`{name}` is not shown in the {} picture", format.name().to_lowercase());
					return (spot, Err(anyhow::anyhow!(why)));
				}
				let rest = collection.portrayed(&item, format);
				let (label, rect, crop) = match action {
					LayerAction::Fit => {
						let rect = match aspect(state, &rest, true, format) {
							Some(aspect) => snap::fit(aspect, &canvas),
							None => Rect::fill(&canvas),
						};
						(format!("Fit `{name}`"), rect, rest.crop)
					}
					_ => {
						let crop = match aspect(state, &rest, false, format) {
							Some(aspect) => snap::fill(aspect, &canvas),
							None => Crop::default(),
						};
						(format!("Fill with `{name}`"), Rect::fill(&canvas), crop)
					}
				};
				match picked.placed(collection, format, rect, crop) {
					Some(placed) => set(state, label, placed),
					None => Ok(()),
				}
			}
			LayerAction::Shape(corners) => {
				let shape = moq_scene::Shape { corners, ..item.shape };
				set(state, format!("Shape `{name}`"), Item { shape, ..item })
			}
			LayerAction::CutOut(removed) => {
				let selection = Selection::Source(name.clone());
				match selection.look(collection) {
					Some(look) if look.background.is_some() => {
						let background = Some(match removed {
							true => Background::Remove,
							false => Background::Keep,
						});
						let verb = if removed { "Cut out" } else { "Stop cutting out" };
						edit(state, format!("{verb} `{name}`"), None, |draft| {
							selection.set_look(draft, Look { background, ..look })
						})
					}
					_ => Err(anyhow::anyhow!("`{name}` has no background to remove")),
				}
			}
			LayerAction::Interact => {
				self.interacting = true;
				Ok(())
			}
			LayerAction::Reorder(to) => {
				let result = edit(state, format!("Reorder `{name}`"), None, |draft| {
					draft.move_item(layer, index, to)
				});
				if result.is_ok() {
					self.follow(layer, |at| Some(reordered(at, index, to)));
				}
				result
			}
			LayerAction::Top(_) if state.off_air().is_some() => Err(anyhow::anyhow!(OFF_AIR_TOP)),
			LayerAction::Top(top) => {
				let to = match top {
					true => Layer::top(),
					false => match self.scene(state) {
						Ok(scene) => scene,
						Err(why) => return (spot, Err(anyhow::anyhow!(why))),
					},
				};
				let count = collection.items(&to).map_or(0, <[Item]>::len);
				// The always-on-top layers never go on, so they have no
				// keyframes to play, nor slots, nor a picture under them to
				// keep clear of; it stays where it was drawn, in each picture
				// it goes to.
				let drawn = |format| {
					let placed = collection.portrayed(&keep::placed(state, layer, &item, format), format);
					let (rect, crop) =
						super::slots::drawn(state, layer, index, format).unwrap_or((item.rect, item.crop));
					match item.slot {
						None => (placed.rect, placed.crop),
						Some(_) => (rect, crop),
					}
				};
				let (rect, crop) = drawn(Format::Landscape);
				let dual = collection.dual(&to) && collection.dual(layer);
				let portrait = dual.then(|| {
					let (rect, crop) = drawn(Format::Portrait);
					Placement { rect, crop }
				});
				let moved = Item {
					keyframes: if top { Vec::new() } else { item.keyframes.clone() },
					slot: None,
					keep_clear: if top { None } else { item.keep_clear },
					rect,
					crop,
					format: item.format.filter(|_| dual),
					portrait: portrait.filter(|_| item.shown_in(Format::Portrait)),
					..item.clone()
				};
				let label = match top {
					true => format!("Keep `{name}` always on top"),
					false => format!("Move `{name}` into {}", place(&to)),
				};
				let result = edit(state, label, None, |draft| {
					draft.remove_item(layer, index)?;
					draft.insert_item(&to, count, moved)
				});
				if result.is_ok() {
					self.select(Some(Picked {
						layer: to,
						index: count,
					}));
				}
				result
			}
			LayerAction::Duplicate { independent } => {
				let mut copy = Item {
					id: moq_scene::Id::fresh(),
					auto: false,
					..item.clone()
				};
				// A scene has one main slot, so the copy takes a tile.
				if copy.slot == Some(moq_scene::Slot::Main) {
					copy.slot = Some(moq_scene::Slot::Tile);
				}
				let mut source = None;
				if independent {
					let (cloned, video) = match copy_of(collection, &name) {
						Ok(copy) => copy,
						Err(err) => return (spot, Err(err)),
					};
					let named = collection.unused_name(&format!("{} copy", collection.capture(&name)));
					copy.source = named.clone();
					source = Some((named, cloned, video));
				}
				let label = match independent {
					true => format!("Duplicate `{name}` as its own copy"),
					false => format!("Duplicate `{name}`"),
				};
				let result = edit(state, label, None, |draft| {
					if let Some((named, cloned, video)) = source {
						draft.set_source(&named, Some(cloned))?;
						draft.set_video(&named, video)?;
					}
					draft.insert_item(layer, index + 1, copy)
				});
				if result.is_ok() {
					self.follow(layer, |at| Some(if at > index { at + 1 } else { at }));
					self.select(Some(Picked {
						layer: layer.clone(),
						index: index + 1,
					}));
				}
				result
			}
			LayerAction::Independent => make_independent(state, layer, index, &item),
			LayerAction::Mend(mend) => {
				let capture = collection.capture(&name).to_string();
				match mend {
					Mend::PickAgain => state
						.pick_again(&capture)
						.with_context(|| format!("cannot pick `{capture}` again")),
					Mend::Reopen => {
						state.restart(&capture);
						Ok(())
					}
					Mend::Replace(source) => edit(state, format!("Change what `{capture}` captures"), None, |draft| {
						draft.set_source(&capture, Some(source))
					}),
					Mend::Expected => super::dark::expect(state, &capture, true),
				}
			}
			LayerAction::Remove => {
				let label = format!("Remove `{name}` {}", place(layer));
				let result = edit(state, label, None, |draft| remove_layer(draft, layer, index));
				if result.is_ok() {
					self.follow(layer, |selected| match selected.cmp(&index) {
						std::cmp::Ordering::Less => Some(selected),
						std::cmp::Ordering::Equal => None,
						std::cmp::Ordering::Greater => Some(selected - 1),
					});
				}
				result
			}
		};
		(spot, result)
	}
}

/// Remove the layer at `index` of `layer`, then its source once nothing
/// else uses it, as [`prune`] says.
pub(super) fn remove_layer(draft: &mut moq_scene::Draft, layer: &Layer, index: usize) -> Result<(), moq_scene::Error> {
	let item = draft.remove_item(layer, index)?;
	prune(draft, [item.source])
}

/// Remove each of `sources`, and the source each clones, once no layer,
/// clone, role, filter, or stinger uses it and it is not published on its
/// own. A broadcast stays, as a guest's does for their card, being one Add
/// cannot make again; so does a role, which names slots.
pub(super) fn prune(
	draft: &mut moq_scene::Draft,
	sources: impl IntoIterator<Item = String>,
) -> Result<(), moq_scene::Error> {
	for source in sources {
		let capture = draft.collection().capture(&source).to_string();
		for name in [source, capture] {
			let collection = draft.collection();
			let unused = collection.sources.get(&name).is_some_and(|source| {
				!source.is_role()
					&& !matches!(source, Source::Broadcast { .. })
					&& !collection.published.contains_key(&name)
					&& super::layers::unplaced(collection, &name)
			});
			if unused {
				draft.remove_source(&name)?;
			}
		}
	}
	Ok(())
}

/// What a right click on the picture away from the layers asked for.
enum PictureAction {
	Add,
	Paste,
}

/// What a layer's toolbar, menu, or row asks of it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum LayerAction {
	/// Show it, or hide it.
	Show(bool),
	/// Lock it, or unlock it.
	Lock(bool),
	/// Start or stop cropping it on the picture.
	Crop,
	/// Fit its picture inside the canvas, keeping its shape.
	Fit,
	/// Fill the canvas with its picture, keeping its shape and cropping the rest.
	Fill,
	/// Put it in a slot of its scene, or set it free where it is drawn.
	Slot(Option<moq_scene::Slot>),
	/// Round its corners so.
	Shape([f32; 4]),
	/// Remove its source's background, or stop.
	CutOut(bool),
	/// Pass the pointer and keyboard to its web page.
	Interact,
	/// Move it to this index of its list, back to front.
	Reorder(usize),
	/// Keep it always on top, or move it into the scene.
	Top(bool),
	/// Put another layer just in front, showing the same source, or a copy
	/// of its own.
	Duplicate {
		independent: bool,
	},
	/// Show a copy of its own of what it shows, so its look is its own.
	Independent,
	/// Fix what it shows, which went dark or stalled.
	Mend(Mend),
	Remove,
}

/// Where `at` lands once the layer at `from` moves to `to` of the same list.
pub(super) fn reordered(at: usize, from: usize, to: usize) -> usize {
	match at {
		at if at == from => to,
		at if from < to && (from + 1..=to).contains(&at) => at - 1,
		at if to < from && (to..from).contains(&at) => at + 1,
		at => at,
	}
}

/// What a layer's menu and toolbar offer, from the collection as it is.
pub(super) struct Menu {
	item: Item,
	/// Its place in its list, and the list's length.
	index: usize,
	count: usize,
	/// Whether it is always on top.
	top: bool,
	/// Whether its source shows a web page, which it can be interacted with.
	web: bool,
	/// How many lists of layers show its source.
	linked: usize,
	/// Whether it can show a copy of its own: not a role nothing fills.
	copyable: bool,
	/// Whether its scene is open off air, where nothing goes always on top,
	/// as that is drawn on program.
	off_air: bool,
	/// Whether it can go in a slot, with Smart layout on.
	slots: bool,
	/// Whether it offers a copy of its own, with Linked layers on.
	linking: bool,
	/// Whether the picture Studio edits shows it, so it can fit or fill it.
	placeable: bool,
}

impl Panels {
	/// What `picked` offers, if it is still there.
	pub(super) fn menu(&self, state: &State, picked: &Picked) -> Option<Menu> {
		let off_air = state.off_air().is_some();
		let mods = &self.controls.mods;
		let slots = mods.on(crate::mods::Mod::Layout);
		let linking = mods.on(crate::mods::Mod::Linked);
		let collection = state.collection();
		let format = collection.format_of(&picked.layer, self.format);
		Menu::of(state, picked, off_air).map(|menu| Menu {
			slots,
			linking,
			placeable: menu.item.shown_in(format),
			..menu
		})
	}
}

impl Menu {
	/// What `picked` offers, if it is still there, `off_air` or not, with no mods.
	fn of(state: &State, picked: &Picked, off_air: bool) -> Option<Self> {
		let collection = state.collection();
		let item = picked.item(collection)?.clone();
		let capture = collection.sources.get(collection.capture(&item.source));
		Some(Self {
			index: picked.index,
			count: collection.items(&picked.layer).map_or(0, <[Item]>::len),
			top: picked.layer.scene.is_none(),
			web: matches!(capture, Some(Source::Browser { .. })),
			linked: shown_in(collection, &item.source).len(),
			copyable: !collection.unfilled(&item.source),
			off_air,
			slots: false,
			linking: false,
			placeable: true,
			item,
		})
	}
}

/// A layer's core actions, as a right click on it and its row's menu offer
/// them, with those of the mods on; the one chosen.
pub(super) fn layer_menu(ui: &mut Ui, menu: &Menu) -> Option<LayerAction> {
	let mut action = None;
	let item = &menu.item;
	let (verb, visible) = match item.visible {
		true => ("Hide", false),
		false => ("Show", true),
	};
	if ui.button(verb).clicked() {
		action = Some(LayerAction::Show(visible));
	}
	let (verb, locked) = match item.locked {
		true => ("Unlock", false),
		false => ("Lock", true),
	};
	if ui
		.button(verb)
		.on_hover_text("A locked layer stays put: clicks on the picture pass through it")
		.clicked()
	{
		action = Some(LayerAction::Lock(locked));
	}
	// The toolbar offers them on the picture, which a hidden layer is not on.
	if !item.visible && item.slot.is_none() && menu.placeable {
		if ui
			.button("Fit")
			.on_hover_text("As large as fits on the canvas, keeping its shape")
			.clicked()
		{
			action = Some(LayerAction::Fit);
		}
		if ui
			.button("Fill")
			.on_hover_text("Cover the canvas, keeping its shape and cropping the rest")
			.clicked()
		{
			action = Some(LayerAction::Fill);
		}
	}
	ui.separator();
	let front = menu.count.saturating_sub(1);
	let moves = [
		("Bring forward", menu.index < front, (menu.index + 1).min(front)),
		("Send backward", menu.index > 0, menu.index.saturating_sub(1)),
	];
	for (name, enabled, to) in moves {
		if ui.add_enabled(enabled, egui::Button::new(name)).clicked() {
			action = Some(LayerAction::Reorder(to));
		}
	}
	if !menu.top && menu.slots {
		use moq_scene::Slot;
		ui.separator();
		let slots = [
			(
				Some(Slot::Main),
				"Put in the main slot",
				"The largest slot; the layer in it moves to the tiles",
			),
			(
				Some(Slot::Tile),
				"Put in a tile",
				"Beside the main slot, in the order of the layers",
			),
			(None, "Set free", "Placed where it is now, by its own rect"),
		];
		for (slot, name, hover) in slots {
			if item.slot != slot && ui.button(name).on_hover_text(hover).clicked() {
				action = Some(LayerAction::Slot(slot));
			}
		}
	}
	let top = match menu.top {
		true => "Move into this scene",
		false => "Keep always on top",
	};
	let hover = match menu.top {
		true => "Show it in the scene on program alone, under the always-on-top layers",
		false => "Draw it over every scene on program, through every cut; it loses its keyframes",
	};
	let button = ui
		.add_enabled(!menu.off_air, egui::Button::new(top))
		.on_hover_text(hover)
		.on_disabled_hover_text(OFF_AIR_TOP);
	if button.clicked() {
		action = Some(LayerAction::Top(!menu.top));
	}
	ui.separator();
	if ui
		.button("Duplicate")
		.on_hover_text("Another layer showing the same source: an edit to the source's look shows in both")
		.clicked()
	{
		action = Some(LayerAction::Duplicate { independent: false });
	}
	if menu.linking {
		if ui
			.add_enabled(menu.copyable, egui::Button::new("Duplicate as its own copy"))
			.on_hover_text("Another layer showing a copy of the source with a look of its own")
			.on_disabled_hover_text(NOTHING_TO_COPY)
			.clicked()
		{
			action = Some(LayerAction::Duplicate { independent: true });
		}
		if menu.linked > 1
			&& ui
				.add_enabled(menu.copyable, egui::Button::new("Make independent"))
				.on_hover_text(linked_note(menu.linked))
				.on_disabled_hover_text(NOTHING_TO_COPY)
				.clicked()
		{
			action = Some(LayerAction::Independent);
		}
	}
	ui.separator();
	if ui
		.add(kit::button(ui.ctx(), Icon::Remove, "Remove"))
		.on_hover_text("Take it out of this list; its source stays, under Add while nothing shows it")
		.clicked()
	{
		action = Some(LayerAction::Remove);
	}
	action
}

/// What making a layer linked `linked` times independent does.
pub(super) fn linked_note(linked: usize) -> String {
	format!(
		"Shown in {linked} places, which share its look. Make independent to give this layer a copy of its \
		 own, with a crop and filters of its own."
	)
}

/// The selected layer's toolbar, over the picture at `at` within `picture`:
/// what acts on the picture alone, crop, fit, fill, interact with a page,
/// lock, and remove; the inspector holds the rest.
fn toolbar(ui: &mut Ui, picture: egui::Rect, at: egui::Rect, menu: &Menu, cropping: bool) -> Option<LayerAction> {
	let height = 32.0;
	// Over the layer, or under it, or inside its top, wherever there is room.
	let (pivot, anchor) = if at.top() - TOOLBAR_GAP - height >= picture.top() {
		(
			egui::Align2::RIGHT_BOTTOM,
			at.right_top() - egui::vec2(0.0, TOOLBAR_GAP),
		)
	} else if at.bottom() + TOOLBAR_GAP + height <= picture.bottom() {
		(
			egui::Align2::RIGHT_TOP,
			at.right_bottom() + egui::vec2(0.0, TOOLBAR_GAP),
		)
	} else {
		(
			egui::Align2::RIGHT_TOP,
			at.right_top() + egui::vec2(-TOOLBAR_GAP, TOOLBAR_GAP),
		)
	};
	let mut action = None;
	egui::Area::new(ui.id().with("toolbar"))
		.order(egui::Order::Middle)
		.pivot(pivot)
		.fixed_pos(anchor)
		.constrain_to(picture.expand(8.0))
		.show(ui.ctx(), |ui| {
			egui::Frame::new()
				.fill(kit::POPOVER)
				.stroke(egui::Stroke::new(1.0, kit::LINE))
				.corner_radius(8)
				.inner_margin(egui::Margin::same(3))
				.show(ui, |ui| {
					ui.spacing_mut().item_spacing.x = 2.0;
					ui.spacing_mut().button_padding = egui::vec2(8.0, 3.0);
					ui.horizontal(|ui| {
						let locked = menu.item.locked;
						let crop =
							egui::Button::selectable(cropping, (Icon::Crop.image(ui.ctx(), 13.0, kit::TEXT), "Crop"));
						let crop = ui
							.add_enabled(!locked, crop)
							.on_hover_text("Drag an edge to trim the picture, or inside to move it under the frame")
							.on_disabled_hover_text("Locked; unlock it to crop it");
						if crop.clicked() {
							action = Some(LayerAction::Crop);
						}
						// Its slot places a layer in one.
						if menu.item.slot.is_none() {
							let fit = ui
								.add(egui::Button::selectable(false, "Fit"))
								.on_hover_text("As large as fits on the canvas, keeping its shape");
							if fit.clicked() {
								action = Some(LayerAction::Fit);
							}
							let fill = ui
								.add(egui::Button::selectable(false, "Fill"))
								.on_hover_text("Cover the canvas, keeping its shape and cropping the rest");
							if fill.clicked() {
								action = Some(LayerAction::Fill);
							}
						}
						// A page takes the pointer and keyboard; nothing else offers it.
						if menu.web {
							let interact =
								egui::Button::new((Icon::Interact.image(ui.ctx(), 13.0, kit::TEXT), "Interact"));
							let interact = ui
								.add(interact)
								.on_hover_text("Pass the mouse and keyboard to the page; Escape stops");
							if interact.clicked() {
								action = Some(LayerAction::Interact);
							}
						}
						let (icon, name, lock) = match locked {
							true => (Icon::Unlock, "Unlock", false),
							false => (Icon::Lock, "Lock", true),
						};
						let button = IconButton::new(icon, name)
							.small()
							.note(Some("A locked layer stays put: clicks on the picture pass through it"));
						if ui.add(button).clicked() {
							action = Some(LayerAction::Lock(lock));
						}
						let note = match locked {
							true => "Locked; unlock it to remove it",
							false => "Remove it, and its source once nothing else shows it. Delete or Backspace too",
						};
						let remove = IconButton::new(Icon::Remove, "Remove").small().note(Some(note));
						let remove = ui.add_enabled(!locked, remove);
						if remove.clicked() {
							action = Some(LayerAction::Remove);
						}
					});
				});
		});
	action
}

/// The corner shapes, square, rounded, circle, and arch; the one picked, if
/// one is, other than `current`.
pub(super) fn shapes(ui: &mut Ui, current: [f32; 4]) -> Option<[f32; 4]> {
	const SHAPES: [(&str, [f32; 4]); 4] = [
		("Square", [0.0; 4]),
		("Rounded", [0.12; 4]),
		("Circle, or a pill on a layer that is not square", [0.5; 4]),
		("Arch", [0.5, 0.5, 0.06, 0.06]),
	];
	let mut picked = None;
	ui.horizontal(|ui| {
		for (name, corners) in SHAPES {
			let on = corners == current;
			let (rect, response) = ui.allocate_exact_size(egui::vec2(48.0, 40.0), egui::Sense::click());
			let response = kit::tip(response, name, None);
			let (fill, stroke) = match (on, response.hovered()) {
				(true, _) => (kit::ACCENT.gamma_multiply(0.18), kit::ACCENT),
				(false, true) => (kit::P3, kit::LINE),
				(false, false) => (kit::P2, kit::LINE),
			};
			let painter = ui.painter();
			painter.rect(
				rect,
				kit::RADIUS,
				fill,
				egui::Stroke::new(1.0, stroke),
				egui::StrokeKind::Inside,
			);
			let tile = egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(20.0));
			let radius = corners.map(|corner| (corner * 20.0).round() as u8);
			let corner = egui::CornerRadius {
				nw: radius[0],
				ne: radius[1],
				se: radius[2],
				sw: radius[3],
			};
			painter.rect_filled(tile, corner, if on { kit::ACCENT } else { kit::DIM });
			if response.clicked() && !on {
				picked = Some(corners);
			}
		}
	});
	picked
}

/// While interacting, a note over the top of the picture `image` naming the
/// page, with a button that stops; whether it was clicked.
fn interacting_banner(ui: &mut Ui, image: egui::Rect, page: &str) -> bool {
	let mut stop = false;
	egui::Area::new(ui.id().with("interacting"))
		.order(egui::Order::Middle)
		.pivot(egui::Align2::CENTER_TOP)
		.fixed_pos(image.center_top() + egui::vec2(0.0, 12.0))
		.show(ui.ctx(), |ui| {
			kit::popover_frame()
				.stroke(egui::Stroke::new(1.0, kit::CUE))
				.inner_margin(egui::Margin::symmetric(12, 6))
				.show(ui, |ui| {
					ui.horizontal(|ui| {
						ui.label(format!("Interacting with `{page}`. Escape stops."));
						stop = ui.button("Stop").clicked();
					});
				});
		});
	stop
}

/// The layers of every list showing `source`, each once.
pub(super) fn shown_in(collection: &Collection, source: &str) -> Vec<Layer> {
	collection
		.layers()
		.filter(|(_, items)| items.iter().any(|item| item.source == source))
		.map(|(layer, _)| layer.clone())
		.collect()
}

/// Why a layer showing a role nothing fills offers no copy of its own.
pub(super) const NOTHING_TO_COPY: &str = "A role nothing fills has nothing to copy";

/// The source and video settings of a copy of its own of `name`, as
/// [`clone_of`] gives them, or why there is none: a role nothing fills,
/// which a clone cannot show.
pub(super) fn copy_of(collection: &Collection, name: &str) -> anyhow::Result<(Source, Option<Video>)> {
	anyhow::ensure!(!collection.unfilled(name), "{NOTHING_TO_COPY}");
	Ok(clone_of(collection, name))
}

/// Point the layer at `index` of `layer` at a copy of its own of what it
/// shows, which keeps its look, so editing that look no longer changes the
/// layers it was linked to.
pub(super) fn make_independent(state: &mut State, layer: &Layer, index: usize, item: &Item) -> anyhow::Result<()> {
	let collection = state.collection();
	let (source, video) = copy_of(collection, &item.source)?;
	let name = collection.unused_name(&format!("{} copy", collection.capture(&item.source)));
	let label = format!("Make `{}` {} independent", item.source, place(layer));
	let shown = Item {
		source: name.clone(),
		..item.clone()
	};
	edit(state, label, None, |draft| {
		draft.set_source(&name, Some(source))?;
		draft.set_video(&name, video)?;
		draft.set_item(layer, index, shown)
	})
}

/// Whether a layer showing `source` gets a copy of its own in a scene
/// duplicated with its own copies: not a scene or the program drawn in it,
/// which stays one picture, nor a role nothing fills, which has nothing to
/// copy and stays the role.
pub(super) fn own_copy(collection: &Collection, source: &str) -> bool {
	let shown = collection.sources.get(collection.capture(source));
	!matches!(
		shown,
		Some(Source::Scene { .. } | Source::Program | Source::Role { .. })
	)
}

/// `scene` named `name`, laid out the same in each format, but neither
/// published, recorded, nor safe, and carrying the audio scene on program.
pub(super) fn scene_copy(scene: &Scene, name: String) -> Scene {
	Scene {
		name,
		published: false,
		recorded: false,
		audio: None,
		safe: false,
		// A copy is the host's, never the studio's to give away.
		items: scene
			.items
			.iter()
			.map(|item| Item {
				id: moq_scene::Id::fresh(),
				auto: false,
				..item.clone()
			})
			.collect(),
		..scene.clone()
	}
}

/// Add a scene after the one at `index`, as large and showing the same
/// layers, named for it, and return its name. Its layers show the same
/// sources, or with `independent` each a copy of its own, keeping the look,
/// except where [`own_copy`] says not.
pub(super) fn duplicate_scene(state: &mut State, index: usize, independent: bool) -> anyhow::Result<String> {
	let collection = state.collection();
	let scene = collection.scenes.get(index).context("the scene is gone")?;
	let name = std::iter::once(format!("{} copy", scene.name))
		.chain((2..).map(|n| format!("{} copy {n}", scene.name)))
		.find(|name| collection.scene(name).is_none())
		.expect("an unused name");
	let mut copy = scene_copy(scene, name.clone());
	// Each source shown, and the copy of its own each of its layers shows.
	let mut copies: BTreeMap<String, (String, Source, Option<Video>)> = BTreeMap::new();
	if independent {
		let mut taken = BTreeSet::new();
		for item in &mut copy.items {
			if !own_copy(collection, &item.source) {
				continue;
			}
			let (named, ..) = copies.entry(item.source.clone()).or_insert_with(|| {
				let base = format!("{} copy", collection.capture(&item.source));
				let named = std::iter::once(base.clone())
					.chain((2..).map(|n| format!("{base} {n}")))
					.find(|name| !collection.sources.contains_key(name) && !taken.contains(name))
					.expect("an unused name");
				taken.insert(named.clone());
				let (source, video) = clone_of(collection, &item.source);
				(named, source, video)
			});
			item.source = named.clone();
		}
	}
	let label = match independent {
		true => format!("Duplicate scene `{}` with its own copies", scene.name),
		false => format!("Duplicate scene `{}`", scene.name),
	};
	edit(state, label, None, |draft| {
		for (named, source, video) in copies.into_values() {
			draft.set_source(&named, Some(source))?;
			draft.set_video(&named, video)?;
		}
		draft.insert_scene(index + 1, copy)
	})?;
	Ok(name)
}

/// The width over height of what `item` shows: after its crop if `cropped`,
/// else after its source's alone. `None` for a source that fills any shape,
/// such as a color.
fn aspect(state: &State, item: &Item, cropped: bool, format: Format) -> Option<f32> {
	let collection = state.collection();
	let capture = collection.capture(&item.source);
	let (width, height) = match collection.sources.get(capture)? {
		Source::Browser { width, height, .. } | Source::Overlay { width, height, .. } => (*width, *height),
		// The program, or a scene, as `format`'s picture draws it: turned
		// in portrait while drawn in both.
		Source::Scene { scene } => collection
			.formatted(format)
			.canvas(Some(scene))
			.map(|canvas| (canvas.width, canvas.height))?,
		Source::Program => {
			let canvas = collection.canvas_of(format);
			(canvas.width, canvas.height)
		}
		Source::Color { .. } => return None,
		_ => state.compositor.picture_size(capture)?,
	};
	let crop = match cropped {
		true => collection.crop(item),
		false => collection
			.video
			.get(&item.source)
			.map(|video| video.crop)
			.unwrap_or_default(),
	};
	let width = width as f32 * (1.0 - crop.left - crop.right);
	let height = height as f32 * (1.0 - crop.top - crop.bottom);
	let aspect = width / height;
	(aspect.is_finite() && aspect > 0.0).then_some(aspect)
}

#[cfg(test)]
mod tests {
	use super::*;

	const SHOW: &str = r##"
version = 1

[canvas]
width = 1920
height = 1080
framerate = 30

[sources.cam]
kind = "camera"

[sources.copy]
kind = "clone"
source = "cam"

[sources.guest]
kind = "broadcast"
path = "room/guest"

[sources.slot]
kind = "role"

[[scenes]]
name = "Main"

[[scenes.items]]
source = "cam"

[[scenes.items]]
source = "copy"

[[scenes.items]]
source = "guest"

[[scenes.items]]
source = "slot"

[[scenes]]
name = "Other"

[[scenes.items]]
source = "cam"
"##;

	/// Removing a layer removes its source, and the one a clone copies, once
	/// no other layer, clone, or filter uses it and it is not published, but
	/// never a broadcast or a role.
	#[test]
	fn removing_the_last_layer_removes_its_source() {
		let mut collection = Collection::from_toml(SHOW).unwrap();
		let main = Layer::scene("Main");
		let other = Layer::scene("Other");
		let remove = |collection: &mut Collection, layer: &Layer, source: &str| {
			let index = collection
				.items(layer)
				.unwrap()
				.iter()
				.position(|item| item.source == source);
			let mut draft = collection.draft("remove");
			remove_layer(&mut draft, layer, index.unwrap()).unwrap();
			*collection = draft.collection().clone();
		};
		let has = |collection: &Collection, name: &str| collection.sources.contains_key(name);

		// The clone's layer goes, and the clone; its camera stays for the
		// layers still showing it.
		remove(&mut collection, &main, "copy");
		assert!(!has(&collection, "copy") && has(&collection, "cam"));
		remove(&mut collection, &main, "cam");
		assert!(has(&collection, "cam"), "Other still shows it");
		let mut published = collection.clone();
		published.published.insert("cam".into(), Default::default());
		remove(&mut published, &other, "cam");
		assert!(has(&published, "cam"), "published on its own");
		remove(&mut collection, &other, "cam");
		assert!(!has(&collection, "cam"), "gone with its last layer");

		remove(&mut collection, &main, "guest");
		remove(&mut collection, &main, "slot");
		assert!(has(&collection, "guest") && has(&collection, "slot"), "kept");
	}
}
