//! Add: a modal over the stage with one row of buttons, one for each kind
//! of thing the edited scene can show. A button that needs a choice opens
//! its picker under the row, whose cards add in one click, or where they
//! are dragged onto the picture.

use egui::{Align2, Rect, Sense, Stroke, Vec2, pos2, vec2};

use super::drop::Landing;
use super::*;

/// A card's height.
const CARD: f32 = 104.0;
/// The narrowest a card gets before a row holds one fewer.
const CARD_MIN: f32 = 180.0;
/// Room between cards.
const GAP: f32 = 10.0;
/// Add's widest.
const WIDE: f32 = 780.0;

/// How much of the canvas's width a picture-in-picture takes.
const PIP: f32 = 0.3;
/// How far a picture-in-picture sits from the canvas's edges, as a part of
/// its width.
const MARGIN: f32 = 0.025;
/// How much of the canvas a layer must cover to hide what is behind it.
const COVERS: f32 = 0.9;
/// How far new text sits from the canvas's edges, as a part of its shorter
/// side: 65 pixels in from 1080p's, inside its title-safe area.
const TEXT_INSET: f32 = 0.06;

/// Add's buttons, each a kind of thing to add.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
	Camera,
	Screen,
	Window,
	File,
	Page,
	Text,
	Color,
	Microphone,
	Show,
	Guest,
}

impl Kind {
	const ALL: [Self; 10] = [
		Self::Camera,
		Self::Screen,
		Self::Window,
		Self::File,
		Self::Page,
		Self::Text,
		Self::Color,
		Self::Microphone,
		Self::Show,
		Self::Guest,
	];

	fn name(self) -> &'static str {
		match self {
			Self::Camera => "Camera",
			Self::Screen => "Screen",
			Self::Window => "Window",
			Self::File => "File",
			Self::Page => "Web page",
			Self::Text => "Text",
			Self::Color => "Color",
			Self::Microphone => "Microphone",
			Self::Show => "From the show",
			Self::Guest => "Guest",
		}
	}

	/// What its button says it does, to a screen reader.
	fn label(self) -> &'static str {
		match self {
			Self::Camera => "Add a camera",
			Self::Screen => "Add a screen",
			Self::Window => "Add a window",
			Self::File => "Add a file",
			Self::Page => "Add a web page",
			Self::Text => "Add text",
			Self::Color => "Add a color",
			Self::Microphone => "Add a microphone",
			Self::Show => "Add from the show",
			Self::Guest => "Add a guest",
		}
	}

	fn icon(self) -> Icon {
		match self {
			Self::Camera => Icon::Camera,
			Self::Screen => Icon::Display,
			Self::Window => Icon::Window,
			Self::File => Icon::Image,
			Self::Page => Icon::Web,
			Self::Text => Icon::Text,
			Self::Color => Icon::Color,
			Self::Microphone => Icon::Mic,
			Self::Show => Icon::Scene,
			Self::Guest => Icon::Guests,
		}
	}
}

/// The layer of Add's backdrop, egui's modal layer while it is open.
fn scrim() -> egui::LayerId {
	egui::LayerId::new(egui::Order::Middle, egui::Id::new("add scrim"))
}

/// Add's own state.
pub(super) struct Adding {
	/// Whether it is open over the stage.
	pub(super) open: bool,
	/// The button whose picker shows under the row, if any.
	pub(super) picking: Option<Kind>,
	/// The web address typed so far.
	url: String,
	/// The color the Color picker adds.
	color: Color32,
	/// The microphones' levels while the Microphone picker shows.
	meters: Meters,
	/// Whether a guest's link was just put on screen, to scroll to once.
	reveal: bool,
	/// Whether the visible guest link was copied this frame.
	copied: bool,
}

impl Default for Adding {
	fn default() -> Self {
		Self {
			open: false,
			picking: None,
			url: String::new(),
			color: Color32::from_rgb(0x1f, 0x24, 0x33),
			meters: Meters::default(),
			reveal: false,
			copied: false,
		}
	}
}

impl Adding {
	/// Close it, letting go of the microphones its meters hold.
	pub(super) fn close(&mut self) {
		self.open = false;
		self.picking = None;
		self.meters = Meters::default();
		self.copied = false;
	}
}

/// What a card adds, which a drag onto the picture carries.
#[derive(Clone, Debug)]
pub(super) enum Card {
	/// A source new to the show, named after the pick, numbered past any of
	/// that name, unless the show already has the device it captures.
	New(Pick),
	/// A source the show already has, such as a guest's.
	Existing(String),
}

/// A card as it draws: its icon, its name and the line under it, and what
/// it adds.
struct Entry {
	icon: Icon,
	name: String,
	line: String,
	card: Card,
}

impl Entry {
	/// What tells it from every other card as the lists change: the source
	/// it adds, which names its device as the system knows it so two cameras
	/// of one model differ.
	fn key(&self) -> String {
		match &self.card {
			Card::New(pick) => format!("{:?}", pick.source),
			Card::Existing(name) => format!("source {name}"),
		}
	}
}

/// What a click in Add asks for.
enum Asked {
	Card(Card),
	/// Show this button's picker.
	Pick(Kind),
	/// The system's file dialog for an image or video.
	Media,
	Page(url::Url),
	/// List the devices again, after the user fixed what stopped them.
	Retry,
	/// Get back what macOS withholds.
	Unblock(Privacy),
	/// Something asked of a guest or the room.
	Guest(Guest),
}

impl Panels {
	/// Open Add with only its buttons, listing the devices afresh.
	pub(super) fn open_add(&mut self) {
		self.adding.open = true;
		self.adding.picking = None;
		// A workspace paste still waiting for the clipboard's text would
		// otherwise land once Add closes.
		self.dropping.forget_paste();
		self.devices.renew(&self.runtime);
	}

	/// Close Add, if open.
	pub(super) fn close_add(&mut self) {
		self.adding.close();
	}

	/// Draw Add over `stage` while it is open, hidden while one of its cards
	/// is dragged so the picture under it can take the drop.
	pub(super) fn add_modal(&mut self, ui: &mut Ui, stage: Rect) {
		if !self.adding.open {
			return;
		}
		let ctx = ui.ctx().clone();
		self.devices.poll(&self.runtime);
		self.devices.refocus(&ctx, &self.runtime);
		if self.devices.pending.is_some() {
			ctx.request_repaint_after(Duration::from_millis(100));
		}
		if let Some(card) = egui::DragAndDrop::payload::<Card>(&ctx) {
			dragged(&ctx, &card);
			return;
		}
		// Over the whole window, and egui's modal layer, so nothing beside it
		// takes a click or the keyboard while it is open: a scene's pad that
		// had it loses it, so Enter cannot press it.
		let screen = ctx.content_rect();
		let scrim = egui::Area::new(self::scrim().id)
			.order(self::scrim().order)
			.fixed_pos(screen.min)
			.show(&ctx, |ui| {
				let (rect, response) = ui.allocate_exact_size(screen.size(), Sense::click());
				ui.painter().rect_filled(rect, 0, kit::BG.gamma_multiply(0.7));
				kit::named(response, "Beside Add")
			});
		ctx.memory_mut(|memory| memory.set_modal_layer(scrim.response.layer_id));
		let width = (stage.width() - 48.0).clamp(320.0, WIDE);
		let tall = (stage.height() - 210.0).max(160.0);
		let frame = egui::Frame::new()
			.fill(kit::P1)
			.stroke(Stroke::new(1.0, kit::LINE))
			.corner_radius(14)
			.inner_margin(egui::Margin::same(18))
			.shadow(egui::Shadow {
				offset: [0, 24],
				blur: 60,
				spread: 0,
				color: Color32::from_black_alpha(200),
			});
		let title = {
			let state = self.engine.state.lock().unwrap();
			let edited = self.edited(&state);
			match edited.and_then(|scene| state.collection().scene_by_id(scene)) {
				Some(scene) => format!("Add to {}", scene.name),
				None => "Add".to_string(),
			}
		};
		// A picker left open for a button no longer shown, as Guest once
		// Guest rooms is switched off, closes.
		let guests = self.controls.mods.on(Mod::Guests);
		self.adding.picking.take_if(|kind| *kind == Kind::Guest && !guests);
		let mut closed = scrim.inner.clicked();
		let mut asked = None;
		// At a fixed top, not centered by its height, which a picker opening
		// or the listing arriving changes: that would move a button from
		// under the pointer.
		let id = egui::Id::new("add");
		let top = stage.top() + 24.0;
		let left = stage.center().x - (width + 36.0) / 2.0;
		egui::Area::new(id)
			.order(egui::Order::Foreground)
			.fixed_pos(pos2(left, top))
			.show(&ctx, |ui| {
				// An area lays out in its size last frame, which would keep the
				// list as short as it first was.
				let room = Rect::from_min_size(ui.max_rect().min, vec2(width + 36.0, stage.height()));
				ui.scope_builder(egui::UiBuilder::new().max_rect(room), |ui| {
					frame.show(ui, |ui| {
						ui.set_width(width);
						let title = egui::RichText::new(&title).font(kit::ui_strong(17.0)).color(kit::TEXT);
						let close =
							kit::header_with_action(ui, title, IconButton::new(Icon::Close, "Close").key(Some("Esc")));
						closed |= kit::named(close, "Close Add").clicked();
						ui.add_space(12.0);
						asked = self.buttons(ui, guests);
						if let Some(fault) = self.fault(&Spot::Add) {
							ui.add_space(8.0);
							ui.colored_label(kit::ERR, fault);
						}
						let Some(kind) = self.adding.picking else {
							return;
						};
						ui.add_space(4.0);
						egui::ScrollArea::vertical()
							.id_salt(("add", kind))
							.max_height(tall)
							.auto_shrink([false, true])
							.show(ui, |ui| {
								let picked = match kind {
									Kind::Camera | Kind::Screen | Kind::Window => self.devices_picker(ui, kind),
									Kind::Page => self.page_picker(ui),
									Kind::Color => self.color_picker(ui),
									Kind::Microphone => self.microphone_picker(ui),
									Kind::Show => self.show_picker(ui),
									Kind::Guest => self.guests_picker(ui),
									// These add at once, with no picker.
									Kind::File | Kind::Text => None,
								};
								asked = asked.take().or(picked);
							});
					});
				});
			});
		if self.adding.picking != Some(Kind::Microphone) {
			self.adding.meters = Meters::default();
		}
		if closed {
			self.close_add();
			return;
		}
		match asked {
			Some(Asked::Card(card)) => self.take_card(&card, None),
			Some(Asked::Pick(kind)) => {
				self.adding.picking = Some(kind);
				self.fail(Spot::Add, Ok(()));
			}
			Some(Asked::Media) => {
				self.quick.dialog = Some(super::start::media_dialog(&self.runtime));
				self.close_add();
			}
			Some(Asked::Page(url)) => {
				self.adding.url.clear();
				// The edited picture's size, so a page added in portrait lays
				// itself out for a portrait screen.
				let canvas = {
					let state = self.engine.state.lock().unwrap();
					let collection = state.collection();
					match self.landing(&state, None) {
						Ok(landing) => landing.canvas,
						Err(_) => collection.canvas,
					}
				};
				let (width, height) = moq_scene::browser::page_size(canvas);
				let page = Pick {
					name: url.host_str().unwrap_or("Web page").to_string(),
					source: Source::Browser {
						url: url.to_string(),
						width,
						height,
					},
					size: None,
				};
				self.take_card(&Card::New(page), None);
			}
			Some(Asked::Retry) => {
				self.devices.listing = None;
				self.devices.renew(&self.runtime);
			}
			Some(Asked::Unblock(privacy)) => {
				let result = self.devices.unblock(&self.runtime, privacy);
				self.fail(Spot::Add, result);
			}
			Some(Asked::Guest(action)) => self.guest_action(&ctx, action),
			None => {}
		}
	}

	/// The row of buttons, Guest only while Guest rooms is on; what a press asks
	/// for. One that needs a choice opens its picker, unless the system's
	/// picker is the way here; the others add at once.
	fn buttons(&self, ui: &mut Ui, guests: bool) -> Option<Asked> {
		let mut asked = None;
		ui.horizontal_wrapped(|ui| {
			ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
			for kind in Kind::ALL {
				if kind == Kind::Guest && !guests {
					continue;
				}
				let on = self.adding.picking == Some(kind);
				let button = kit::button(ui.ctx(), kind.icon(), kind.name())
					.selected(on)
					.min_size(vec2(0.0, 32.0));
				// One file dialog at a time.
				let enabled = kind != Kind::File || self.quick.dialog.is_none();
				if kit::named(ui.add_enabled(enabled, button), kind.label()).clicked() {
					asked = Some(self.press(kind));
				}
			}
		});
		asked
	}

	/// What pressing `kind`'s button asks for.
	fn press(&self, kind: Kind) -> Asked {
		let system = |source| Asked::Card(Card::New(devices::picker(source)));
		match kind {
			Kind::File => Asked::Media,
			Kind::Text => Asked::Card(Card::New(super::start::text())),
			Kind::Screen if self.devices.system() => system(Source::PickedDisplay),
			Kind::Window if self.devices.system() => system(Source::PickedWindow),
			kind => Asked::Pick(kind),
		}
	}

	/// The page's keys while Add is open: Escape closes it, and no other
	/// reaches the picture under it.
	pub(super) fn add_keys(&mut self, ui: &Ui) {
		if !self.adding.open {
			return;
		}
		// Not while a modal over it, such as the palette, takes Escape.
		let over = ui
			.ctx()
			.memory(|memory| memory.top_modal_layer())
			.is_some_and(|layer| layer != scrim());
		if !over
			&& !ui.ctx().text_edit_focused()
			&& ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
		{
			self.close_add();
		}
	}

	/// Add what `card` adds to the edited scene, then close Add with its
	/// layer selected. A device the show already has, by what it captures,
	/// is placed again rather than copied. Dropped at `landing`, resolved as
	/// the picture it was dropped on drew, it lands there as a dropped file
	/// does, or says why it cannot.
	pub(super) fn take_card(&mut self, card: &Card, landing: Option<Result<Landing, String>>) {
		let landing = match landing.transpose() {
			Ok(landing) => landing,
			Err(why) => return self.added(Err(anyhow::anyhow!(why))),
		};
		let engine = self.engine.clone();
		let mut state = engine.state.lock().unwrap();
		self.follow_reloads(&state);
		let (existing, size) = match card {
			Card::New(pick) => (existing(state.collection(), &pick.source), pick.size),
			Card::Existing(name) => (Some(name.clone()), None),
		};
		if let Some(name) = existing {
			let result = self.place_existing(&mut state, &name, size, landing.as_ref());
			drop(state);
			return self.added(result.map(|()| name));
		}
		let Card::New(pick) = card else {
			unreachable!("a source the show has is placed above")
		};
		// Two cameras of the same model share a name; number the later ones.
		let name = state.collection().unused_name(&pick.name);
		let source = pick.source.clone();
		let result = match landing {
			None => {
				let layer = self.scene(&state).ok();
				let size = pick.size;
				add(
					&mut state,
					New {
						name,
						source,
						layer,
						size,
					},
				)
			}
			Some(landing) => {
				let picture = Picture {
					size: pick.size,
					..Picture::of(&source)
				};
				let collection = state.collection();
				let item = (source.has_video()).then(|| dropped(collection, &landing, &name, picture));
				let added = self.add_layer(&mut state, &landing, name.clone(), source, item);
				added.map(|()| name)
			}
		};
		drop(state);
		self.added(result);
	}

	/// Put `name`, a source the show has, in the edited scene: dropped at
	/// `landing`, as [`Self::take_card`] says, or else where [`place`] puts
	/// it. One with no picture is heard on the stream instead. `size` is its
	/// picture's as the listing knows it now.
	fn place_existing(
		&mut self,
		state: &mut State,
		name: &str,
		size: Option<[u32; 2]>,
		landing: Option<&Landing>,
	) -> anyhow::Result<()> {
		let collection = state.collection();
		let picture = Picture {
			size,
			..Picture::shown(collection, name).context("the source is gone")?
		};
		let source = picture.source;
		if !source.has_video() {
			let program = collection.program_audio().map(|scene| collection.heard(scene));
			anyhow::ensure!(
				!program.is_some_and(|heard| heard.contains(name)),
				"`{name}` is already heard on the stream"
			);
			return edit(state, format!("Hear `{name}`"), None, |draft| draft.hear(name));
		}
		let into = match landing {
			Some(landing) => landing.layer,
			None => self.scene(state).map_err(|why| anyhow::anyhow!(why))?,
		};
		let layer = collection.layer_by_id(into).context("the scene is gone")?;
		let (mut index, mut item) = put(state, into, name, picture);
		if let Some(landing) = landing {
			item = dropped(collection, landing, name, picture);
			index = collection.items(&layer).map_or(0, <[Item]>::len);
		}
		// Its sound joins the stream with it, as a new source's does.
		let heard = source.has_audio();
		let label = format!("Add `{name}` {}", super::place(collection, into));
		edit(state, label, None, |draft| {
			draft.insert_item(&layer, index, item)?;
			if heard {
				draft.hear(name)?;
			}
			Ok(())
		})
	}

	/// Follow an added source to its layer and close Add, or show why it was
	/// not added.
	pub(super) fn added(&mut self, result: anyhow::Result<String>) {
		match result {
			Ok(name) => {
				let state = self.engine.state.lock().unwrap();
				let picked = self.scene(&state).ok().and_then(|layer| {
					let mut items = state.collection().items_by_id(layer)?.iter().rev();
					let item = items.find(|item| item.source == name)?.id;
					Some(Picked { layer, item })
				});
				drop(state);
				match picked {
					Some(picked) => {
						self.select(Some(picked));
						self.side = Side::Layers;
					}
					// A sound alone has no layer to show it.
					None => self.say(Ok(format!("added `{name}`"))),
				}
				self.fail(Spot::Add, Ok(()));
				self.close_add();
			}
			Err(err) => self.fail(Spot::Add, Err(err)),
		}
	}

	/// The studio's own list of this machine's cameras, screens, or windows,
	/// as `kind` asks.
	fn devices_picker(&mut self, ui: &mut Ui, kind: Kind) -> Option<Asked> {
		// Exclude the program camera to avoid a feedback loop.
		let own = self.engine.state.lock().unwrap().camera().map(|camera| camera.id);
		let Some(listing) = &self.devices.listing else {
			looking(ui);
			return None;
		};
		let is_own = |pick: &Pick| matches!(&pick.source, Source::Camera { id: Some(id) } if own.as_ref() == Some(id));
		let (heading, picks, privacy) = match kind {
			Kind::Screen => ("Screens", &listing.displays, Privacy::Screen),
			Kind::Window => ("Windows", &listing.windows, Privacy::Screen),
			_ => ("Cameras", &listing.cameras, Privacy::Camera),
		};
		let blocked = self.devices.blocked(privacy);
		// While the listing asked for as Add opened is under way, the one
		// before it shows but takes no pick: a display is chosen by its place
		// in the list, which a monitor unplugged since can give another.
		let refreshing = self.devices.pending.is_some();
		if refreshing {
			looking(ui);
		}
		ui.scope(|ui| {
			if refreshing {
				ui.disable();
			}
			caption(ui, heading, None);
			if let Some(remedy) = blocked {
				return withheld(ui, privacy, remedy);
			}
			match picks {
				Ok(picks) if picks.iter().all(is_own) => {
					ui.label(egui::RichText::new("None found").color(kit::FAINT));
					None
				}
				Ok(picks) => {
					let shown: Vec<Entry> = picks
						.iter()
						.filter(|pick| !is_own(pick))
						.map(|pick| device(kind.icon(), pick))
						.collect();
					cards(ui, heading, &shown)
				}
				Err(err) => unavailable(ui, err),
			}
		})
		.inner
	}

	/// A web address, and the button adding its page.
	fn page_picker(&mut self, ui: &mut Ui) -> Option<Asked> {
		let mut asked = None;
		caption(ui, "Web page", None);
		// A page this build cannot render would add a layer that only fails.
		let missing = moq_scene::browser::MISSING;
		ui.horizontal(|ui| {
			if missing.is_some() {
				ui.disable();
			}
			let button = 120.0;
			let field = ui.add(
				egui::TextEdit::singleline(&mut self.adding.url)
					.hint_text("https://")
					.desired_width(ui.available_width() - button - 8.0),
			);
			let field = kit::named(field, "Web page URL");
			let entered = self.input_owner.entered(&field);
			// After the field, so Enter adds what it holds this frame.
			let parsed = super::start::parse_web_url(&self.adding.url);
			let url = parsed.as_ref().ok().and_then(|url| url.clone());
			let add = ui.add_enabled(
				url.is_some(),
				kit::button(ui.ctx(), Icon::Web, "Add page").min_size(vec2(button, 0.0)),
			);
			if let Some(url) = url.filter(|_| missing.is_none() && (add.clicked() || entered)) {
				asked = Some(Asked::Page(url));
			}
		});
		if let Err(why) = super::start::parse_web_url(&self.adding.url) {
			ui.label(egui::RichText::new(why).color(kit::CUE));
		}
		if let Some(why) = missing {
			ui.label(egui::RichText::new(format!("Web pages: {why}")).color(kit::FAINT));
		}
		asked
	}

	/// A color to pick, and the button adding it behind everything.
	fn color_picker(&mut self, ui: &mut Ui) -> Option<Asked> {
		caption(ui, "Color", Some("Goes behind everything"));
		let mut color = self.adding.color;
		egui::color_picker::color_picker_color32(ui, &mut color, egui::color_picker::Alpha::Opaque);
		self.adding.color = color;
		ui.add_space(8.0);
		let add = ui.add(kit::button(ui.ctx(), Icon::Color, "Add color"));
		add.clicked().then(|| {
			Asked::Card(Card::New(Pick {
				name: "Color".into(),
				source: Source::Color {
					color: moq_scene::Rgba(color.to_srgba_unmultiplied()),
				},
				size: None,
			}))
		})
	}

	/// What the show already has to put inside the edited scene.
	fn show_picker(&mut self, ui: &mut Ui) -> Option<Asked> {
		let shown = self.the_show();
		caption(ui, "From the show", None);
		if shown.is_empty() {
			ui.label(egui::RichText::new("Nothing else in the show yet").color(kit::FAINT));
			return None;
		}
		cards(ui, "show", &shown)
	}

	/// Other scenes and broadcasts no layer shows.
	/// The exception is a joined room's guest, whose broadcasts the
	/// Guest picker holds.
	fn the_show(&self) -> Vec<Entry> {
		let state = self.engine.state.lock().unwrap();
		let collection = state.collection();
		let edited = self.edited(&state);
		let new = |icon, name: &str, line: &str, source| Entry {
			icon,
			name: name.into(),
			line: line.into(),
			card: Card::New(Pick {
				name: name.into(),
				source,
				size: None,
			}),
		};
		let mut shown = Vec::new();
		for scene in &collection.scenes {
			if Some(scene.id) != edited {
				let source = Source::Scene {
					scene: scene.name.clone(),
				};
				shown.push(new(Icon::Scene, &scene.name, "Scene", source));
			}
		}
		// Such as a guest's while the room is down, which removing its last
		// layer keeps, since nothing else in Add makes it again.
		let room = self.engine.room();
		let guest = |source| {
			room.as_ref()
				.is_some_and(|room| crate::guests::plays_guest(room.path(), source))
		};
		for (name, source) in &collection.sources {
			if matches!(source, Source::Broadcast { .. }) && super::layers::unplaced(collection, name) && !guest(source)
			{
				shown.push(Entry {
					icon: Icon::Broadcast,
					name: name.clone(),
					line: "Broadcast in no scene".into(),
					card: Card::Existing(name.clone()),
				});
			}
		}
		shown
	}

	/// Each microphone with its level, so the one that moves is the one
	/// heard, and the system's sound where it can be captured.
	fn microphone_picker(&mut self, ui: &mut Ui) -> Option<Asked> {
		// The meters follow the inputs listed now, so one no longer listed,
		// or a listing that failed, stops capturing.
		let Some(listing) = self.devices.listing.as_ref() else {
			self.adding.meters.follow(&self.runtime, &[]);
			looking(ui);
			return None;
		};
		let error = listing.microphones.as_ref().err();
		let mut asked = error.and_then(|error| unavailable(ui, error));
		if listing.audio().next().is_none() {
			self.adding.meters.follow(&self.runtime, &[]);
			if error.is_none() {
				ui.label(egui::RichText::new("No microphones found").color(kit::FAINT));
			}
			return asked;
		}
		// Nor is one macOS withholds, which metering would have it ask for.
		let mut inputs: Vec<Input> = listing.audio().filter_map(|pick| Input::of(&pick.source)).collect();
		inputs.retain(|input| self.devices.blocked(input.privacy()).is_none());
		self.adding.meters.follow(&self.runtime, &inputs);
		ui.ctx().request_repaint_after(Duration::from_millis(33));
		let blocked = self.devices.blocked(Privacy::Microphone);
		let note = (blocked.is_none() && error.is_none()).then_some("Talk, and watch which one moves");
		caption(ui, "Microphones", note);
		let mut told = Vec::new();
		for pick in listing.audio() {
			let input = Input::of(&pick.source);
			// What gets back the inputs macOS withholds, once in their place.
			let privacy = input.as_ref().map(Input::privacy);
			if let Some(privacy) = privacy
				&& let Some(remedy) = self.devices.blocked(privacy)
			{
				if !told.contains(&privacy) {
					told.push(privacy);
					asked = asked.or(withheld(ui, privacy, remedy));
				}
				continue;
			}
			let level = input.as_ref().and_then(|input| self.adding.meters.level(input));
			if kit::scroll_row(ui, ("audio input", input), |ui| sound_row(ui, pick, level)).clicked() {
				asked = Some(Asked::Card(Card::New(pick.clone())));
			}
		}
		asked
	}

	/// Invite a guest, then each guest who joined as a card with their live
	/// picture, placed as any card is.
	fn guests_picker(&mut self, ui: &mut Ui) -> Option<Asked> {
		let engine = self.engine.clone();
		let Some(room) = engine.room() else {
			match self.controls.room_failure() {
				Some(failure) => ui.colored_label(kit::ERR, format!("Guests cannot join: {failure}")),
				None => ui.label("Guests join a room on your relay, which needs a room and its key."),
			};
			if ui
				.add(kit::button(ui.ctx(), Icon::Settings, "Set up the room"))
				.clicked()
			{
				self.setting = Some(Setting::Guests);
			}
			return None;
		};
		// A link into a room the studio has left joins nothing.
		self.shown.take_if(|shown| !shown.joins(&room));

		let now = kio::clock::wall();
		let guests = guest_cards(self.engine.state.lock().unwrap().collection(), &room, now);
		let here = guests.iter().filter(|guest| guest.own && guest.here).count();
		let note = match here {
			0 => "Nobody here yet".to_string(),
			here => format!("{here} here"),
		};
		let mut asked = None;
		caption(ui, "Guests", Some(&note));
		ui.horizontal(|ui| {
			let button = 110.0;
			let field = ui.add(
				egui::TextEdit::singleline(&mut self.guest)
					.hint_text("A guest's name")
					.desired_width(ui.available_width() - button - 8.0),
			);
			let field = kit::named(field, "Guest's name");
			let entered = self.input_owner.entered(&field);
			let invite = ui.add(kit::button(ui.ctx(), Icon::Add, "Invite").min_size(vec2(button, 0.0)));
			if invite.clicked() || entered {
				asked = Some(Asked::Guest(Guest::Invite(self.guest.trim().to_string())));
			}
		});
		ui.add_space(10.0);
		if let Some(shown) = &self.shown
			&& invite_box(
				ui,
				shown,
				now,
				std::mem::take(&mut self.adding.reveal),
				&mut self.adding.copied,
			) {
			asked = Some(Asked::Guest(Guest::Hide));
		}
		if guests.is_empty() {
			ui.label(
				egui::RichText::new("Nobody invited yet. A guest shows here once they open their link.")
					.color(kit::FAINT),
			);
			return asked;
		}
		let failure = room.actionable_renewal_failure();
		let width = ui.available_width();
		let columns = ((width + GAP) / (CARD_MIN + GAP)).floor().clamp(1.0, 3.0) as usize;
		let card_width = (width - GAP * (columns - 1) as f32) / columns as f32;
		for row in guests.chunks(columns) {
			let (rect, _) = ui.allocate_exact_size(vec2(width, guest_height(card_width)), Sense::hover());
			for (column, guest) in row.iter().enumerate() {
				let at = Rect::from_min_size(
					pos2(rect.left() + column as f32 * (card_width + GAP), rect.top()),
					vec2(card_width, rect.height()),
				);
				asked = self.guest_card(ui, at, guest, failure.as_deref()).or(asked);
			}
			ui.add_space(GAP);
		}
		asked
	}

	/// Draw `guest`'s card in `at`; what it asks for.
	fn guest_card(&mut self, ui: &mut Ui, at: Rect, guest: &GuestCard, failure: Option<&str>) -> Option<Asked> {
		let mut asked = None;
		let sense = match (&guest.source, guest.own) {
			(Some(_), _) => Sense::click_and_drag(),
			// Their menu opens from a right click, whether or not they joined.
			(None, true) => Sense::click(),
			(None, false) => Sense::hover(),
		};
		let mut cell = ui.new_child(egui::UiBuilder::new().max_rect(at));
		let response = kit::scroll_row(&mut cell, ("guest card", &guest.guest, &guest.title), |ui| {
			ui.interact(at, ui.id().with("card"), sense)
		});
		let id = response.id;
		let label = format!("Add {}", guest.title);
		response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, guest.source.is_some(), &label));
		if let Some(source) = &guest.source {
			if response.drag_started() {
				egui::DragAndDrop::set_payload(ui.ctx(), Card::Existing(source.clone()));
			}
			if response.clicked() {
				asked = Some(Asked::Card(Card::Existing(source.clone())));
			}
		}
		let painter = ui.painter_at(at);
		let lit = guest.source.is_some() && response.hovered();
		painter.rect(
			at,
			10,
			kit::P2,
			Stroke::new(1.0, if lit { kit::ACCENT } else { kit::LINE }),
			egui::StrokeKind::Inside,
		);

		// Their picture, while they are here to have one.
		let picture = Rect::from_min_size(
			at.min + vec2(1.0, 1.0),
			vec2(at.width() - 2.0, (at.width() - 2.0) * 9.0 / 16.0),
		);
		let top = egui::CornerRadius {
			nw: 9,
			ne: 9,
			sw: 0,
			se: 0,
		};
		let thumbnail = guest
			.source
			.as_ref()
			.filter(|_| guest.here)
			.map(|source| Thumbnail::Source(source.clone()));
		let texture = thumbnail.as_ref().and_then(|thumbnail| {
			let registered = self.thumbnails.get(thumbnail)?;
			let size = vec2(registered.texture.width() as f32, registered.texture.height() as f32);
			Some(egui::load::SizedTexture::new(registered.id, size))
		});
		match texture {
			Some(texture) => {
				egui::Image::new(texture)
					.corner_radius(top)
					.uv(cover(texture.size, picture.size()))
					.paint_at(ui, picture);
			}
			None => {
				painter.rect_filled(picture, top, kit::P3);
				let icon = Rect::from_center_size(picture.center() - vec2(0.0, 9.0), Vec2::splat(22.0));
				Icon::Guests.paint(ui, icon, 22.0, kit::FAINT);
				let why = match (guest.here, &guest.source) {
					(true, _) => "Waiting for their picture",
					(false, Some(_)) => "Not here now",
					(false, None) => "Not here yet",
				};
				painter.text(
					picture.center() + vec2(0.0, 17.0),
					Align2::CENTER_CENTER,
					why,
					kit::ui(11.5),
					kit::DIM,
				);
			}
		}
		if let Some(thumbnail) = thumbnail.filter(|_| ui.is_rect_visible(at)) {
			self.thumbnails_shown.insert(thumbnail);
		}
		if let Some(scene) = guest.scenes.first() {
			let text = match guest.scenes.len() {
				1 => format!("In {scene}"),
				more => format!("In {scene} +{}", more - 1),
			};
			let galley = painter.layout_no_wrap(text, kit::ui_strong(10.0), Color32::WHITE);
			let tag = Rect::from_min_size(picture.min + vec2(7.0, 7.0), galley.size() + vec2(12.0, 8.0));
			painter.rect_filled(tag, 5, Color32::from_black_alpha(200));
			painter.galley(tag.min + vec2(6.0, 4.0), galley, Color32::WHITE);
		}

		// Their name, and how they are doing.
		let line = picture.bottom() + 9.0;
		let failing = failure.filter(|_| guest.renewed && !guest.removed);
		let (dot, status) = standing(guest, failing);
		let status = painter.layout_no_wrap(status.into(), kit::ui(11.5), kit::DIM);
		let right = at.right() - 12.0;
		let status_at = pos2(right - status.size().x, line + 1.0);
		painter.circle_filled(pos2(status_at.x - 9.0, line + 8.0), 3.5, dot);
		painter.galley(status_at, status, kit::DIM);
		// Clipped before their status, whose dot sits 9 points ahead of it.
		let name_room = Rect::from_min_max(pos2(at.left() + 12.0, at.top()), pos2(status_at.x - 16.0, at.bottom()));
		painter.with_clip_rect(name_room).text(
			pos2(at.left() + 12.0, line),
			Align2::LEFT_TOP,
			&guest.title,
			kit::ui_strong(13.0),
			kit::TEXT,
		);
		ui.interact(
			name_room.with_max_y(line + 18.0).with_min_y(line),
			id.with("name"),
			Sense::hover(),
		)
		.on_hover_text(&guest.title);
		if let Some(failure) = failing {
			let spot = Rect::from_min_max(pos2(status_at.x - 16.0, line), pos2(right, line + 18.0));
			ui.interact(spot, id.with("renewal"), Sense::hover())
				.on_hover_text(format!(
					"Their token is not renewing, so they leave when their link expires: {failure}"
				));
		}

		// Whether the stream carries their sound.
		let sound = line + 24.0;
		let (note, ink) = match (&guest.voice, &guest.source) {
			(
				Some((
					_,
					Sound {
						routed: false,
						muted: false,
					},
				)),
				_,
			) => ("Not heard yet", kit::CUE),
			(
				Some((
					_,
					Sound {
						routed: false,
						muted: true,
					},
				)),
				_,
			) => ("Not heard, muted", kit::CUE),
			(Some((_, Sound { muted: true, .. })), _) => ("Muted in audio", kit::CUE),
			(Some(_), _) => ("Heard on the stream", kit::DIM),
			(None, Some(_)) => ("Screen share", kit::DIM),
			(None, None) => ("Waiting to join", kit::DIM),
		};
		// Never under Hear, which sits at the right.
		let hearing = matches!(&guest.voice, Some((_, Sound { routed: false, .. })));
		let room = Rect::from_min_max(
			pos2(at.left() + 12.0, at.top()),
			pos2(if hearing { right - 56.0 } else { right }, at.bottom()),
		);
		painter.with_clip_rect(room).text(
			pos2(at.left() + 12.0, sound + 2.0),
			Align2::LEFT_TOP,
			note,
			kit::ui(11.5),
			ink,
		);
		if let Some((voice, Sound { routed: false, .. })) = &guest.voice {
			let hear = Rect::from_min_size(pos2(right - 48.0, sound - 1.0), vec2(48.0, 22.0));
			let button = ui.interact(hear, id.with("hear"), Sense::click());
			let label = format!("Hear {}", guest.title);
			button.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label));
			painter.rect(
				hear,
				6,
				if button.hovered() { kit::P3 } else { kit::P1 },
				Stroke::new(1.0, kit::LINE),
				egui::StrokeKind::Inside,
			);
			painter.text(
				hear.center(),
				Align2::CENTER_CENTER,
				"Hear",
				kit::ui_strong(11.5),
				kit::TEXT,
			);
			let button = button.on_hover_text(format!(
				"Send {}'s sound to the stream, leaving its mute state as it is. Placing them in a scene does too.",
				guest.guest
			));
			if button.clicked() {
				asked = Some(Asked::Guest(Guest::Hear(voice.clone())));
			}
		}

		// Their menu, from a button for whoever does not know to right-click.
		if guest.own || guest.source.is_some() {
			response.context_menu(|ui| {
				if let Some(chosen) = guest_menu(ui, guest) {
					asked = Some(Asked::Guest(chosen));
				}
			});
			let more_id = id.with("more");
			let open = egui::Popup::is_id_open(ui.ctx(), more_id.with("popup"));
			if open || ui.rect_contains_pointer(at) {
				let at = pos2(picture.right() - 19.0, picture.top() + 19.0);
				let room = Rect::from_center_size(at, Vec2::splat(24.0));
				let more = ui.interact(room, more_id, Sense::click());
				more.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Guest options"));
				let lit = open || more.hovered();
				let fill = if lit { kit::P3 } else { Color32::from_black_alpha(160) };
				ui.painter().rect_filled(room, 6, fill);
				Icon::More.paint(ui, room, 16.0, if lit { kit::TEXT } else { Color32::WHITE });
				let more = kit::tip(more, "Guest options", None);
				let chosen = egui::Popup::menu(&more).show(|ui| guest_menu(ui, guest));
				if let Some(chosen) = chosen.and_then(|shown| shown.inner) {
					asked = Some(Asked::Guest(chosen));
				}
			}
		}
		asked
	}

	/// Do what a click in the Guest picker asked of the room.
	fn guest_action(&mut self, ctx: &egui::Context, action: Guest) {
		let engine = self.engine.clone();
		let Some(room) = engine.room() else {
			return;
		};
		let typed = matches!(action, Guest::Invite(_));
		match action {
			Guest::Invite(name) | Guest::Link(name) => match room.invite(&name) {
				Ok(invite) => {
					self.show(ctx, &room, name, invite);
					// What was typed is spent only when it made the link.
					if typed {
						self.guest.clear();
					}
					self.fail(Spot::Add, Ok(()));
				}
				Err(err) => self.fail(Spot::Add, Err(err)),
			},
			Guest::Show(name) => {
				let link = room.participants().remove(&name).and_then(|guest| guest.invite);
				if let Some(link) = link {
					self.show(ctx, &room, name, link);
				}
			}
			Guest::Hide => self.shown = None,
			Guest::Hear(source) => {
				let result = edit(
					&mut engine.state.lock().unwrap(),
					format!("Hear `{source}`"),
					None,
					|draft| draft.hear(&source),
				);
				self.fail(Spot::Add, result);
			}
			Guest::Forget(source) => {
				let result = edit(
					&mut engine.state.lock().unwrap(),
					format!("Remove `{source}`"),
					None,
					|draft| draft.remove_source(&source),
				);
				self.fail(Spot::Add, result);
			}
			Guest::Remove(name) => {
				if let Err(err) = room.stop_renewing(&name) {
					return self.fail(Spot::Add, Err(err));
				}
				let mut state = engine.state.lock().unwrap();
				let mut draft = state.collection().draft(format!("Remove `{name}` from scenes"));
				let result = match room.take_off(&mut draft, &name) {
					Ok(false) => Ok(()),
					Ok(true) => state.commit(draft, None),
					Err(err) => Err(err.into()),
				};
				drop(state);
				self.report(result.map(|()| format!("removed {name} from every scene and muted them")));
			}
		}
	}

	/// While a card is dragged over `picture`, which shows `canvas`, outline
	/// where it would land; the card and where it lands, or why it cannot,
	/// once it is let go there.
	pub(super) fn card_on_picture(
		&self,
		ui: &Ui,
		state: &State,
		picture: &egui::Response,
		canvas: Canvas,
	) -> Option<(Card, Result<Landing, String>)> {
		let card = egui::DragAndDrop::payload::<Card>(ui.ctx())?;
		let pointer = ui.ctx().pointer_latest_pos()?;
		if !picture.contains_pointer() {
			return None;
		}
		let scale = picture.rect.size() / vec2(canvas.width.max(1) as f32, canvas.height.max(1) as f32);
		let at = (pointer - picture.rect.min) / scale;
		let at = [at.x, at.y];
		let collection = state.collection();
		let shown = match &*card {
			Card::New(pick) => Some(Picture {
				size: pick.size,
				..Picture::of(&pick.source)
			}),
			Card::Existing(name) => Picture::shown(collection, name),
		};
		// Resolved now, under the lock the picture was drawn with, so a take
		// before the drop is taken cannot move it to another scene.
		let landing = self.landing(state, Some(at));
		if let Some((shown, landing)) = shown
			.filter(|shown| shown.source.has_video())
			.zip(landing.as_ref().ok())
		{
			let rect = dropping(collection, landing, shown);
			let outline = Rect::from_min_size(
				picture.rect.min + vec2(rect.x, rect.y) * scale,
				vec2(rect.width, rect.height) * scale,
			);
			ui.painter()
				.rect_stroke(outline, 4, Stroke::new(2.0, kit::ACCENT), egui::StrokeKind::Inside);
		}
		let card = picture.dnd_release_payload::<Card>()?;
		Some(((*card).clone(), landing))
	}
}

/// The part of a texture that covers a room of a different shape, centered.
fn cover(texture: Vec2, room: Vec2) -> Rect {
	let (texture, room) = (texture.x / texture.y.max(1.0), room.x / room.y.max(1.0));
	match texture > room {
		true => {
			let width = room / texture;
			Rect::from_min_max(pos2((1.0 - width) / 2.0, 0.0), pos2((1.0 + width) / 2.0, 1.0))
		}
		false => {
			let height = texture / room;
			Rect::from_min_max(pos2(0.0, (1.0 - height) / 2.0), pos2(1.0, (1.0 + height) / 2.0))
		}
	}
}

impl Panels {
	/// Put `invite`'s link for `name` on screen as a QR code.
	pub(super) fn show(
		&mut self,
		ctx: &egui::Context,
		room: &Arc<crate::guests::Room>,
		name: String,
		invite: crate::guests::Invite,
	) {
		self.adding.copied = false;
		self.adding.reveal = true;
		let qr = qr(ctx, invite.link.as_str());
		let room = Arc::downgrade(room);
		self.shown = Some(Shown { name, invite, qr, room });
	}
}

/// A card in the Guest picker: a guest, or their screen beside their camera.
struct GuestCard {
	/// The guest it belongs to.
	guest: String,
	/// What it is called.
	title: String,
	/// The source its picture shows, which a click places and a drag carries.
	source: Option<String>,
	/// Whether its broadcast is announced now.
	here: bool,
	/// Whether it is the guest's own card, which holds their menu.
	own: bool,
	/// The scenes showing them.
	scenes: Vec<String>,
	/// The source playing their microphone, and what the stream does with it.
	voice: Option<(String, Sound)>,
	/// Whether the studio renews their token.
	renewed: bool,
	/// Whether the host removed them from scenes.
	removed: bool,
	/// Their newest link, while it works.
	link: Option<crate::guests::Invite>,
}

/// A card for each guest the room knows of, then one for each screen
/// shared beside a camera.
fn guest_cards(collection: &Collection, room: &crate::guests::Room, now: kio::clock::Wall) -> Vec<GuestCard> {
	let program = collection.program_audio().map(|scene| collection.heard(scene));
	let sound = |voice: String| {
		let muted = collection.audio.get(&voice).is_some_and(|audio| audio.muted);
		let routed = program.as_ref().is_some_and(|heard| heard.contains(voice.as_str()));
		(voice, Sound { routed, muted })
	};
	let mut cards = Vec::new();
	let mut screens = Vec::new();
	for (name, guest) in room.known(collection) {
		let sources = room.sources_of(collection, &name);
		let voice = room.voices(collection, &name).next().map(str::to_string);
		let screen = room.screens(collection, &name).next().map(str::to_string);
		let scenes = shown_in(collection, &sources);
		// Their camera speaks for them, or else their screen.
		let source = voice.clone().or_else(|| screen.clone());
		let camera = voice.is_some();
		cards.push(GuestCard {
			guest: name.clone(),
			title: name.clone(),
			here: guest.camera || (!camera && guest.screen),
			source,
			own: true,
			scenes,
			voice: voice.map(sound),
			renewed: guest.renewed(),
			removed: guest.removed,
			link: guest.invite.filter(|link| link.expires > now),
		});
		// A guest sharing a screen beside their camera has a card for each.
		if let Some(screen) = screen.filter(|_| camera) {
			screens.push(GuestCard {
				guest: name.clone(),
				title: format!("{name}'s screen"),
				here: guest.screen,
				scenes: shown_in(collection, std::slice::from_ref(&screen)),
				source: Some(screen),
				own: false,
				voice: None,
				renewed: false,
				removed: guest.removed,
				link: None,
			});
		}
	}
	cards.extend(screens);
	cards
}

/// What the stream does with a guest's microphone.
#[derive(Clone, Copy)]
struct Sound {
	/// Whether the audio scene on program holds it.
	routed: bool,
	/// Whether Mix mutes it, which a route leaves as it is.
	muted: bool,
}

/// What a click in the Guest picker asks of the room.
enum Guest {
	/// Make a link for a guest by this name.
	Invite(String),
	/// Make this guest a new link.
	Link(String),
	/// Show this guest's link again.
	Show(String),
	/// Put the link away.
	Hide,
	/// Send the sound of this source to the stream.
	Hear(String),
	/// Take this guest out of every scene and stop renewing their token.
	Remove(String),
	/// Remove this source from the show.
	Forget(String),
}

/// The color and words for how a guest is doing: removed, failing to renew
/// their token for the reason `failing` gives, here, or not.
fn standing(guest: &GuestCard, failing: Option<&str>) -> (Color32, &'static str) {
	match (guest.removed, failing, guest.here) {
		(true, ..) => (kit::CUE, "Removed"),
		(false, Some(_), _) => (kit::ERR, "Not renewing"),
		(false, None, true) => (kit::OK, "Here"),
		(false, None, false) => (kit::FAINT, "Not here"),
	}
}

/// How tall a guest's card is, `width` wide: its picture, and two lines.
fn guest_height(width: f32) -> f32 {
	(width - 2.0) * 9.0 / 16.0 + 62.0
}

/// The scenes with a layer showing any of `sources`, in the show's order.
fn shown_in(collection: &Collection, sources: &[String]) -> Vec<String> {
	let ours = |item: &Item| sources.iter().any(|source| source == &item.source);
	let scenes = collection.scenes.iter();
	scenes
		.filter(|scene| scene.items.iter().any(ours))
		.map(|scene| scene.name.clone())
		.collect()
}

/// A guest's menu, from their card's right click or its ⋯ button, and what it chose.
fn guest_menu(ui: &mut Ui, guest: &GuestCard) -> Option<Guest> {
	let mut chosen = None;
	// The guest's own, not their screen's, which is only a source.
	if guest.own {
		if ui
			.button("New link")
			.on_hover_text("An earlier link keeps working until it expires")
			.clicked()
		{
			chosen = Some(Guest::Link(guest.guest.clone()));
		}
		if guest.link.is_some() && ui.button("Show link").clicked() {
			chosen = Some(Guest::Show(guest.guest.clone()));
		}
		let remove = ui
			.button("Remove from scenes")
			.on_hover_text(
				"Take their camera and screen out of every scene and mute them. Their token stops renewing, so they leave within the link lifetime in Settings, Guests. Undo puts them back in the scenes; only New link renews them again.",
			);
		if remove.clicked() {
			chosen = Some(Guest::Remove(guest.guest.clone()));
		}
	}
	if let Some(source) = &guest.source {
		let forget = ui.button("Remove for good").on_hover_text(
			"Take this picture out of the show, and out of every scene and audio scene holding it. It comes back if they join again.",
		);
		if forget.clicked() {
			chosen = Some(Guest::Forget(source.clone()));
		}
	}
	if chosen.is_some() {
		ui.close();
	}
	chosen
}

/// The link just made, as a code to scan and a button to copy it, which
/// shows only as a code since the link is the guest's credential. `reveal`
/// scrolls to it. Whether the host put it away.
fn invite_box(ui: &mut Ui, shown: &Shown, now: kio::clock::Wall, reveal: bool, copied: &mut bool) -> bool {
	let mut hide = false;
	let drawn = egui::Frame::new()
		.fill(kit::P2)
		.stroke(Stroke::new(1.0, kit::LINE))
		.corner_radius(12)
		.inner_margin(egui::Margin::same(12))
		.show(ui, |ui| {
			ui.set_width(ui.available_width());
			ui.horizontal_top(|ui| {
				match &shown.qr {
					Ok(qr) => {
						ui.add(egui::Image::new((qr.id(), vec2(104.0, 104.0))).corner_radius(8));
					}
					Err(err) => {
						ui.colored_label(kit::ERR, format!("{err}; copy the link instead."));
					}
				}
				ui.vertical(|ui| {
					let title = egui::RichText::new(format!("Invite {}", shown.name))
						.font(kit::ui_strong(14.0))
						.color(kit::TEXT);
					hide = kit::header_with_action(ui, title, IconButton::new(Icon::Close, "Hide link")).clicked();
					ui.label(
						egui::RichText::new(format!(
							"They scan this or open the link in any browser. Nothing to install. Their link {}.",
							expiry(shown.invite.expires, now)
						))
						.font(kit::ui(12.0))
						.color(kit::DIM),
					);
					ui.add_space(6.0);
					let label = if *copied { "Copied" } else { "Copy link" };
					if ui.add(kit::button(ui.ctx(), Icon::Copy, label)).clicked() {
						ui.ctx().copy_text(shown.invite.link.to_string());
						*copied = true;
					}
				});
			});
		});
	if reveal {
		drawn.response.scroll_to_me(None);
	}
	ui.add_space(10.0);
	hide
}

/// What a new layer shows: its source, its picture's size where the
/// listing knows it, as it does a display's or a window's, and the source's
/// own crop, which one the show has may trim before any layer's.
#[derive(Clone, Copy)]
pub(super) struct Picture<'a> {
	pub(super) source: &'a Source,
	pub(super) size: Option<[u32; 2]>,
	pub(super) crop: moq_scene::Crop,
}

impl<'a> Picture<'a> {
	/// `source`, new to the show, its size unknown until it shows.
	pub(super) fn of(source: &'a Source) -> Self {
		Self {
			source,
			size: None,
			crop: moq_scene::Crop::default(),
		}
	}

	/// The show's source `name`, through its own crop.
	fn shown(collection: &'a Collection, name: &str) -> Option<Self> {
		let source = collection.sources.get(name)?;
		let crop = collection.video.get(name).map(|video| video.crop);
		Some(Self {
			crop: crop.unwrap_or_default(),
			..Self::of(source)
		})
	}

	/// `[width, height]` with the source's own crop trimmed off.
	fn trimmed(&self, [width, height]: [f32; 2]) -> [f32; 2] {
		let crop = self.crop;
		[
			width * (1.0 - crop.left - crop.right),
			height * (1.0 - crop.top - crop.bottom),
		]
	}
}

/// Where a new layer goes in one picture: among `items`, a layer's layers
/// where that picture draws them on `canvas`, under `pinned`, those always
/// on top, which hide a corner but take no part in the order.
#[derive(Clone, Copy)]
pub(super) struct Among<'a> {
	pub(super) items: &'a [Item],
	pub(super) pinned: &'a [Item],
	pub(super) canvas: Canvas,
}

/// Where a new layer showing `picture` goes `among` a picture's layers: its
/// index, back first, and its place. The first picture fills the canvas,
/// behind any smaller layers; one over layers already covering it lands as
/// a picture-in-picture in the first corner clear of the others; a color
/// goes behind everything; a page lands at its own size, shrunk to fit the
/// canvas and centered if larger; and text lands at its own size as a lower
/// third, in from the bottom left corner.
pub(super) fn place(collection: &Collection, among: &Among, picture: Picture) -> (usize, moq_scene::Rect) {
	let Among { items, canvas, .. } = *among;
	let front = items.len();
	let shown = picture.source;
	let (width, height) = (canvas.width as f32, canvas.height as f32);
	if let Some([w, h]) = own(shown) {
		if let Source::Text(_) = shown {
			let inset = (width.min(height) * TEXT_INSET).round();
			let fit = ((width - 2.0 * inset) / w).min((height - 2.0 * inset) / h).min(1.0);
			let rect = moq_scene::Rect {
				x: inset,
				y: height - inset - h * fit,
				width: w * fit,
				height: h * fit,
			};
			return (front, rect);
		}
		// At its own size, or shrunk to fit and centered, as a portrait
		// page is in the landscape picture.
		let fit = (width / w).min(height / h).min(1.0);
		let (w, h) = ((w * fit).round(), (h * fit).round());
		let rect = moq_scene::Rect {
			x: if fit < 1.0 { ((width - w) / 2.0).round() } else { 0.0 },
			y: if fit < 1.0 { ((height - h) / 2.0).round() } else { 0.0 },
			width: w,
			height: h,
		};
		return (front, rect);
	}
	let fill = moq_scene::Rect::fill(&canvas);
	if matches!(shown, Source::Color { .. }) {
		return (0, fill);
	}
	// Text leaves what is around it to see, and a layer faded out not at all, so
	// neither hides anything behind it.
	let opaque = |item: &&Item| {
		let opacity: f32 = collection
			.filters(item)
			.map(|filter| match filter {
				moq_scene::Filter::Opacity { amount } => *amount,
				_ => 1.0,
			})
			.product();
		item.visible && opacity > 0.0 && !matches!(collection.sources.get(&item.source), Some(Source::Text(_)))
	};
	// Together, as two halves of a split screen do.
	let opaques: Vec<&moq_scene::Rect> = items.iter().filter(opaque).map(|item| &item.rect).collect();
	if covered(canvas, &opaques) < COVERS {
		// Behind what is there already, which it would hide.
		return (0, fill);
	}
	(front, corner(among, None))
}

/// The layer `picture`, dropped at `landing`, becomes as `name`: at its
/// own shape in the picture it lands in, at most half the canvas, and for a
/// layer drawn in both, centered at its own shape in the landscape picture
/// too, as a scene drawn in both has a shape in each.
pub(super) fn dropped(collection: &Collection, landing: &Landing, name: &str, picture: Picture) -> Item {
	let mut item = super::drop::landed(collection, landing, name, dropping(collection, landing, picture));
	if item.portrait.is_some() {
		let canvas = collection.canvas;
		let center = [canvas.width as f32 / 2.0, canvas.height as f32 / 2.0];
		item.rect = super::drop::land(canvas, size(collection, picture, Format::Landscape), center);
	}
	item
}

/// Where `picture` dropped at `landing` lands in the picture it lands in,
/// in canvas pixels.
fn dropping(collection: &Collection, landing: &Landing, picture: Picture) -> moq_scene::Rect {
	let size = size(collection, picture, landing.format);
	super::drop::land(landing.canvas, size, landing.at)
}

/// How large `picture` is in `format`'s picture, in canvas pixels: a
/// page's or text's own size or its listed one, or else as tall as the
/// program at the shape [`shape`] gives it there.
fn size(collection: &Collection, picture: Picture, format: Format) -> [f32; 2] {
	own(picture.source)
		.or(picture.size.map(|size| size.map(|side| side as f32)))
		.map(|size| picture.trimmed(size))
		.unwrap_or_else(|| {
			let height = collection.canvas.height as f32;
			[height * shape(collection, picture, format), height]
		})
}

/// A page's or text's own size.
fn own(shown: &Source) -> Option<[f32; 2]> {
	let (width, height) = shown.size()?;
	Some([width as f32, height as f32])
}

/// Whether `rect` covers nearly all of `canvas`.
fn covers(canvas: Canvas, rect: &moq_scene::Rect) -> bool {
	covered(canvas, &[rect]) >= COVERS
}

/// How much of `canvas` `rects` cover together, from 0 to 1: the canvas cut
/// at every edge, each cell under any of them counted once.
fn covered(canvas: Canvas, rects: &[&moq_scene::Rect]) -> f32 {
	let (width, height) = (canvas.width as f32, canvas.height as f32);
	let cuts = |edges: &mut dyn Iterator<Item = f32>, most: f32| {
		let mut cuts: Vec<f32> = edges.map(|edge| edge.clamp(0.0, most)).chain([0.0, most]).collect();
		cuts.sort_by(f32::total_cmp);
		cuts.dedup();
		cuts
	};
	let xs = cuts(&mut rects.iter().flat_map(|rect| [rect.x, rect.x + rect.width]), width);
	let ys = cuts(
		&mut rects.iter().flat_map(|rect| [rect.y, rect.y + rect.height]),
		height,
	);
	let mut area = 0.0;
	for x in xs.windows(2) {
		for y in ys.windows(2) {
			let (cx, cy) = ((x[0] + x[1]) / 2.0, (y[0] + y[1]) / 2.0);
			let under = |rect: &&&moq_scene::Rect| {
				rect.x <= cx && cx < rect.x + rect.width && rect.y <= cy && cy < rect.y + rect.height
			};
			if rects.iter().any(|rect| under(&rect)) {
				area += (x[1] - x[0]) * (y[1] - y[0]);
			}
		}
	}
	area / (width * height)
}

/// A picture-in-picture on the canvas `among` names, at the canvas's shape
/// unless `shape` gives one, in the first corner clear of its layers that
/// don't cover it and those always on top, the bottom right first, or else
/// the bottom right.
fn corner(among: &Among, shape: Option<f32>) -> moq_scene::Rect {
	let Among { items, pinned, canvas } = *among;
	let (width, height) = (canvas.width as f32, canvas.height as f32);
	let shape = shape.unwrap_or(width / height);
	// No taller than the canvas, as on a short banner of a scene.
	let w = (width * PIP).min(height * shape).round();
	let h = (w / shape).round().min(height);
	// Each margin no larger than the room its axis leaves.
	let margin = (width * MARGIN).round();
	let (left, top) = (
		margin.min(((width - w) / 2.0).floor()),
		margin.min(((height - h) / 2.0).floor()),
	);
	let (right, bottom) = (width - left - w, height - top - h);
	let corners = [(right, bottom), (left, bottom), (right, top), (left, top)];
	let others: Vec<&moq_scene::Rect> = items
		.iter()
		.chain(pinned)
		.filter(|item| item.visible && !covers(canvas, &item.rect))
		.map(|item| &item.rect)
		.collect();
	let overlaps = |a: &moq_scene::Rect, b: &moq_scene::Rect| {
		a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
	};
	let pip = |(x, y)| moq_scene::Rect {
		x,
		y,
		width: w,
		height: h,
	};
	corners
		.into_iter()
		.map(pip)
		.find(|rect| others.iter().all(|other| !overlaps(rect, other)))
		.unwrap_or_else(|| pip(corners[0]))
}

/// Where `picture`, added as `name` to `layer`, goes by [`place`]: among the
/// layers as each picture draws them, under those always on top, in the
/// landscape picture and, for a layer drawn in both, in the portrait one
/// too, as [`both`] says, whichever picture is edited.
pub(super) fn put(state: &State, layer: LayerId, name: &str, picture: Picture) -> (usize, Item) {
	let collection = state.collection();
	let canvas = collection.canvas;
	let drawn = |format| {
		let items = portrayed(collection, layer, format);
		let pinned = match layer {
			LayerId::Scene(_) => portrayed(collection, LayerId::Top, format),
			LayerId::Top => Vec::new(),
		};
		(items, pinned)
	};
	let landscape = drawn(Format::Landscape);
	let portrait = collection.portrait.then(|| drawn(Format::Portrait));
	fn among(drawn: &(Vec<Item>, Vec<Item>), canvas: Canvas) -> Among<'_> {
		Among {
			items: &drawn.0,
			pinned: &drawn.1,
			canvas,
		}
	}
	let turned = collection.canvas_of(Format::Portrait);
	let portrait = portrait.as_ref().map(|portrait| among(portrait, turned));
	both(collection, among(&landscape, canvas), portrait, name, picture)
}

/// [`place`] in the landscape picture and, given its layers, in the
/// portrait one too: where the two agree on the order, each picture's
/// place; where one would put it behind and the other in front, in front
/// as a picture-in-picture in both. In each, its picture is cropped to the
/// shape it is given there. One the system's picker chooses has no shape
/// until it shows, so it is left uncropped and given no portrait place, the
/// portrait picture fitting it whole as it does any layer without one,
/// except as an inset in front of both, there at the landscape inset's
/// shape in the portrait picture's own clear corner.
fn both(
	collection: &Collection,
	landscape: Among,
	portrait: Option<Among>,
	name: &str,
	picture: Picture,
) -> (usize, Item) {
	let (index, rect) = place(collection, &landscape, picture);
	let mut item = Item::new(name.to_string(), rect);
	let unknown = picture.size.is_none() && matches!(picture.source, Source::PickedDisplay | Source::PickedWindow);
	let Some(portrait) = portrait else {
		if !unknown {
			item.crop = covering(collection, picture, Format::Landscape, &item.rect);
		}
		return (index, item);
	};
	let (at, rect) = place(collection, &portrait, picture);
	let rect = match at == index {
		true => rect,
		false => {
			item.rect = corner(&landscape, None);
			let shape = unknown.then_some(item.rect.width / item.rect.height);
			let rect = corner(&portrait, shape);
			if unknown {
				item.portrait = Some(moq_scene::Placement {
					rect,
					crop: moq_scene::Crop::default(),
				});
			}
			rect
		}
	};
	if !unknown {
		item.crop = covering(collection, picture, Format::Landscape, &item.rect);
		item.portrait = Some(moq_scene::Placement {
			crop: covering(collection, picture, Format::Portrait, &rect),
			rect,
		});
	}
	(index.max(at), item)
}

/// The even crop that shows `picture` in `rect` of `format`'s picture
/// unstretched, as CSS `object-fit: cover` does: none where their shapes
/// match, or for a color, which has none.
fn covering(collection: &Collection, picture: Picture, format: Format, rect: &moq_scene::Rect) -> moq_scene::Crop {
	let (shown, wanted) = (shape(collection, picture, format), rect.width / rect.height);
	let color = matches!(picture.source, Source::Color { .. });
	match color || (shown / wanted - 1.0).abs() < 1e-3 {
		true => moq_scene::Crop::default(),
		false => moq_scene::Crop::covering(shown, wanted),
	}
}

/// The aspect ratio of `picture` in `format`, using its listed size, a page's
/// or text's own size, or the program canvas. Scenes
/// use the turned canvas in the portrait picture.
fn shape(collection: &Collection, picture: Picture, format: Format) -> f32 {
	let wide = |canvas: Canvas| canvas.width as f32 / canvas.height as f32;
	let shown = picture.source;
	let (own, turns) = match (own(shown), picture.size, shown) {
		(Some([width, height]), ..) => (width / height, false),
		(None, Some([width, height]), _) => (width as f32 / height.max(1) as f32, false),
		(None, None, Source::Scene { .. }) => (wide(collection.canvas), collection.portrait),
		_ => (wide(collection.canvas), false),
	};
	let shown = match (format, turns) {
		(Format::Portrait, true) => own / wide(collection.canvas).powi(2),
		_ => own,
	};
	let [width, height] = picture.trimmed([shown, 1.0]);
	width / height
}

/// A listed device as its card shows it.
fn device(icon: Icon, pick: &Pick) -> Entry {
	let line = match &pick.source {
		Source::Camera { .. } => "Camera",
		Source::Display { .. } => "Display",
		Source::Window { .. } => "Window",
		_ => "",
	};
	Entry {
		icon,
		name: pick.name.clone(),
		line: line.into(),
		card: Card::New(pick.clone()),
	}
}

/// The source the show already has capturing the device `source` does, by
/// what identifies it, such as a camera's id. Each pick in the system's
/// picker is a source of its own, since its grant belongs to the first.
fn existing(collection: &Collection, source: &Source) -> Option<String> {
	let device = matches!(
		source,
		Source::Camera { .. }
			| Source::Display { .. }
			| Source::Window { .. }
			| Source::Microphone { .. }
			| Source::SystemAudio
	);
	let mut same = collection.sources.iter().filter(|(_, have)| *have == source);
	device.then(|| same.next().map(|(name, _)| name.clone())).flatten()
}

/// A section's caption, with `note` beside it.
fn caption(ui: &mut Ui, text: &str, note: Option<&str>) {
	ui.add_space(12.0);
	ui.horizontal(|ui| {
		ui.label(kit::caps(text, kit::display(11.0)).color(kit::DIM));
		if let Some(note) = note {
			ui.label(egui::RichText::new(note).font(kit::ui(11.5)).color(kit::FAINT));
		}
	});
	ui.add_space(6.0);
}

/// While the listing is under way.
fn looking(ui: &mut Ui) {
	ui.add_space(12.0);
	ui.horizontal(|ui| {
		ui.spinner();
		ui.label(egui::RichText::new("Looking for cameras, screens, and microphones…").color(kit::DIM));
	});
}

/// Why a kind of device cannot be listed, and the way to list it again once
/// that is fixed.
fn unavailable(ui: &mut Ui, err: &devices::Error) -> Option<Asked> {
	let again = err.retryable.then(|| kit::button(ui.ctx(), Icon::Reload, "Try again"));
	notice(ui, &err.message, 110.0, again).then_some(Asked::Retry)
}

/// Why macOS withholds `privacy`, and the button that gets it back.
fn withheld(ui: &mut Ui, privacy: Privacy, (button, why): (&str, &str)) -> Option<Asked> {
	let button = kit::button(ui.ctx(), Icon::Settings, button);
	notice(ui, why, 200.0, Some(button)).then_some(Asked::Unblock(privacy))
}

/// `text` under a warning sign, with `button` in the `room` beside it;
/// whether it was clicked.
fn notice(ui: &mut Ui, text: &str, room: f32, button: Option<egui::Button<'_>>) -> bool {
	let mut clicked = false;
	egui::Frame::new()
		.fill(kit::P2)
		.stroke(Stroke::new(1.0, kit::LINE))
		.corner_radius(kit::RADIUS)
		.inner_margin(egui::Margin::same(10))
		.show(ui, |ui| {
			ui.set_width(ui.available_width());
			ui.horizontal_top(|ui| {
				let (icon, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
				Icon::Warning.paint(ui, icon, 15.0, kit::CUE);
				let width = ui.available_width() - room;
				let left = egui::Layout::top_down(egui::Align::Min);
				ui.allocate_ui_with_layout(vec2(width.max(80.0), 0.0), left, |ui| {
					ui.set_width(ui.available_width());
					ui.add(egui::Label::new(egui::RichText::new(text).color(kit::DIM)).wrap());
				});
				clicked = button.is_some_and(|button| ui.add(button).clicked());
			});
		});
	clicked
}

/// `shown` as rows of cards, under `id`, each draggable onto the picture;
/// what a click asks for.
fn cards(ui: &mut Ui, id: &str, shown: &[Entry]) -> Option<Asked> {
	let width = ui.available_width();
	let columns = ((width + GAP) / (CARD_MIN + GAP)).floor().clamp(1.0, 3.0) as usize;
	let card_width = (width - GAP * (columns - 1) as f32) / columns as f32;
	let mut asked = None;
	for row in shown.chunks(columns) {
		let (rect, _) = ui.allocate_exact_size(vec2(width, CARD), Sense::hover());
		for (column, shown) in row.iter().enumerate() {
			let at = Rect::from_min_size(
				pos2(rect.left() + column as f32 * (card_width + GAP), rect.top()),
				vec2(card_width, CARD),
			);
			// Not by its name, which two devices can share, nor its place,
			// which a listing arriving under a press can give another.
			let mut cell = ui.new_child(egui::UiBuilder::new().max_rect(at));
			let response = kit::scroll_row(&mut cell, ("add card", id, shown.key()), |ui| {
				card(ui, at, ui.id().with("card"), shown)
			});
			if response.drag_started() {
				egui::DragAndDrop::set_payload(ui.ctx(), shown.card.clone());
			}
			if response.clicked() {
				asked = Some(Asked::Card(shown.card.clone()));
			}
		}
		ui.add_space(GAP);
	}
	asked
}

/// Draw `shown` in `rect`: an icon in a well, its name, and the line under
/// it, lit while hovered.
fn card(ui: &mut Ui, rect: Rect, id: egui::Id, shown: &Entry) -> egui::Response {
	let response = ui.interact(rect, id, Sense::click_and_drag());
	let label = format!("Add {}", shown.name);
	response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &label));
	let lit = response.hovered();
	let painter = ui.painter_at(rect);
	let stroke = if lit { kit::ACCENT } else { kit::LINE };
	painter.rect(rect, 10, kit::P2, Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
	let well = Rect::from_min_max(rect.min + vec2(1.0, 1.0), pos2(rect.right() - 1.0, rect.top() + 56.0));
	painter.rect_filled(
		well,
		egui::CornerRadius {
			nw: 9,
			ne: 9,
			sw: 0,
			se: 0,
		},
		kit::P3,
	);
	let ink = if ui.is_enabled() { kit::TEXT } else { kit::FAINT };
	shown
		.icon
		.paint(ui, Rect::from_center_size(well.center(), Vec2::splat(22.0)), 22.0, ink);
	let text = painter.with_clip_rect(rect.shrink2(vec2(12.0, 0.0)));
	text.text(
		pos2(rect.left() + 12.0, well.bottom() + 9.0),
		Align2::LEFT_TOP,
		&shown.name,
		kit::ui_strong(13.0),
		ink,
	);
	text.text(
		pos2(rect.left() + 12.0, well.bottom() + 28.0),
		Align2::LEFT_TOP,
		&shown.line,
		kit::ui(11.5),
		kit::DIM,
	);
	if lit {
		let pill = Rect::from_min_size(pos2(rect.right() - 58.0, rect.top() + 8.0), vec2(50.0, 20.0));
		painter.rect_filled(pill, 6, kit::ACCENT);
		painter.text(
			pill.center(),
			Align2::CENTER_CENTER,
			"+ Add",
			kit::ui_strong(11.0),
			Color32::WHITE,
		);
	}
	response
}

/// A microphone's row: its name, its level if metered, and a click adds it.
fn sound_row(ui: &mut Ui, pick: &Pick, level: Option<f32>) -> egui::Response {
	let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
	let label = format!("Add {}", pick.name);
	response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label));
	let lit = response.hovered();
	let painter = ui.painter_at(rect);
	painter.rect(
		rect,
		8,
		if lit { kit::P3 } else { kit::P2 },
		Stroke::new(1.0, if lit { kit::ACCENT } else { kit::LINE }),
		egui::StrokeKind::Inside,
	);
	let icon = match pick.source {
		Source::SystemAudio => Icon::Sound,
		_ => Icon::Mic,
	};
	icon.paint(
		ui,
		Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), Vec2::splat(16.0)),
		15.0,
		kit::TEXT,
	);
	let meter = 160.0_f32.min(rect.width() * 0.35);
	let name = painter.with_clip_rect(rect.with_max_x(rect.right() - meter - 70.0));
	name.text(
		pos2(rect.left() + 40.0, rect.center().y),
		Align2::LEFT_CENTER,
		&pick.name,
		kit::ui_medium(13.0),
		kit::TEXT,
	);
	let bar = Rect::from_min_size(
		pos2(rect.right() - meter - 64.0, rect.center().y - 4.5),
		vec2(meter, 9.0),
	);
	if let Some(level) = level {
		let at = super::levels::position(level);
		// Within the row, which has already taken its space.
		ui.place(bar, kit::Meter::new(at, at).run(kit::Run::Across, meter, 9.0));
	}
	if lit {
		painter.text(
			pos2(rect.right() - 14.0, rect.center().y),
			Align2::RIGHT_CENTER,
			"+ Add",
			kit::ui_strong(11.0),
			kit::ACCENT,
		);
	}
	response
}

/// The card under the pointer while it is dragged out of Add.
fn dragged(ctx: &egui::Context, card: &Card) {
	let Some(pointer) = ctx.pointer_latest_pos() else {
		return;
	};
	let name = match card {
		Card::New(pick) => pick.name.as_str(),
		Card::Existing(name) => name.as_str(),
	};
	egui::Area::new(egui::Id::new("add dragged"))
		.order(egui::Order::Tooltip)
		.fixed_pos(pointer + vec2(14.0, 18.0))
		.interactable(false)
		.show(ctx, |ui| {
			egui::Frame::new()
				.fill(kit::POPOVER)
				.stroke(Stroke::new(1.0, kit::ACCENT))
				.corner_radius(8)
				.inner_margin(egui::Margin::symmetric(10, 6))
				.show(ui, |ui| {
					ui.label(egui::RichText::new(format!("Let go to add {name} here")).color(kit::TEXT));
				});
		});
}

/// Each listed input's level while the Microphone picker shows it, each opened on a
/// thread of its own and let go once it is no longer shown.
#[derive(Default)]
struct Meters {
	#[cfg(feature = "capture")]
	open: std::collections::HashMap<Input, Meter>,
}

/// An input a meter listens to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Input {
	/// A microphone, by its id.
	Microphone(String),
	/// The system's sound.
	System,
}

impl Input {
	/// What `source` listens to, if it is a listed input.
	fn of(source: &Source) -> Option<Self> {
		match source {
			Source::Microphone { id: Some(id) } => Some(Self::Microphone(id.clone())),
			Source::SystemAudio => Some(Self::System),
			_ => None,
		}
	}

	/// What macOS must allow to hear it.
	fn privacy(&self) -> Privacy {
		match self {
			Self::Microphone(_) => Privacy::Microphone,
			Self::System => Privacy::Screen,
		}
	}
}

#[cfg(feature = "capture")]
struct Meter {
	/// The loudest peak since the last look, as `f32` bits, which order as
	/// the levels do since none is negative.
	peak: Arc<std::sync::atomic::AtomicU32>,
	/// Whether the microphone could not be opened, which leaves no level.
	failed: Arc<std::sync::atomic::AtomicBool>,
	/// The level shown, falling back from each peak.
	shown: f32,
	/// Dropped to let go of the microphone.
	_stop: tokio::sync::oneshot::Sender<()>,
}

impl Meters {
	/// Meter exactly `inputs`.
	#[cfg(feature = "capture")]
	fn follow(&mut self, runtime: &tokio::runtime::Handle, inputs: &[Input]) {
		self.open.retain(|input, _| inputs.contains(input));
		for input in inputs {
			if self.open.contains_key(input) {
				continue;
			}
			match Meter::open(runtime, input) {
				Ok(meter) => {
					self.open.insert(input.clone(), meter);
				}
				Err(err) => tracing::warn!(%err, "cannot meter an input"),
			}
		}
	}

	#[cfg(not(feature = "capture"))]
	fn follow(&mut self, _: &tokio::runtime::Handle, _: &[Input]) {}

	/// The level of `input`, from 0 to 1, unless it is not metered.
	#[cfg(feature = "capture")]
	fn level(&mut self, input: &Input) -> Option<f32> {
		use std::sync::atomic::Ordering;
		let meter = self.open.get_mut(input)?;
		if meter.failed.load(Ordering::Relaxed) {
			return None;
		}
		let peak = f32::from_bits(meter.peak.swap(0, Ordering::Relaxed));
		meter.shown = peak.max(meter.shown * 0.85);
		Some(meter.shown)
	}

	#[cfg(not(feature = "capture"))]
	fn level(&mut self, _: &Input) -> Option<f32> {
		None
	}
}

#[cfg(feature = "capture")]
impl Meter {
	/// Open `input` on a thread of its own: the capture backends' futures
	/// are `!Send` on macOS, as the device listing's are.
	fn open(runtime: &tokio::runtime::Handle, input: &Input) -> std::io::Result<Self> {
		use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
		let peak = Arc::new(AtomicU32::new(0));
		let failed = Arc::new(AtomicBool::new(false));
		let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
		let source = match input {
			Input::Microphone(id) => moq_audio::capture::Source::Microphone(Some(id.clone())),
			Input::System => moq_audio::capture::Source::System,
		};
		let (heard, failing) = (peak.clone(), failed.clone());
		let handle = runtime.clone();
		std::thread::Builder::new().name("meter".into()).spawn(move || {
			handle.block_on(async move {
				tokio::select! {
					_ = stopped => {}
					result = listen(source, &heard) => {
						if let Err(err) = result {
							tracing::info!(%err, "cannot meter an input");
						}
						failing.store(true, Ordering::Relaxed);
					}
				}
			});
		})?;
		Ok(Self {
			peak,
			failed,
			shown: 0.0,
			_stop: stop,
		})
	}
}

/// Capture `source`, keeping the loudest peak in `peak` until it fails.
#[cfg(feature = "capture")]
async fn listen(source: moq_audio::capture::Source, peak: &std::sync::atomic::AtomicU32) -> anyhow::Result<()> {
	let mut config = moq_audio::capture::Config::default();
	config.source = source;
	let capture = moq_audio::capture::Producer::open(config).await?;
	let consumer = capture.consume();
	tokio::select! {
		result = capture.run() => result?,
		result = peaks(consumer, peak) => match result? {},
	}
	anyhow::bail!("the microphone stopped")
}

/// Keep the loudest peak `consumer` reads in `peak`, until it fails.
#[cfg(feature = "capture")]
async fn peaks(
	mut consumer: moq_audio::capture::Consumer,
	peak: &std::sync::atomic::AtomicU32,
) -> Result<std::convert::Infallible, moq_audio::Error> {
	loop {
		let buffer = consumer.read().await?;
		let loudest = buffer
			.data
			.iter()
			.fold(0.0_f32, |loudest, sample| loudest.max(sample.abs()));
		peak.fetch_max(loudest.min(1.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn add_offers_retry_only_when_listing_can_recover() {
		use egui_kittest::kittest::Queryable;
		for retryable in [false, true] {
			let error = devices::Error {
				message: "Cannot list devices".into(),
				retryable,
			};
			let mut ready = false;
			let mut harness = egui_kittest::Harness::new_ui(|ui| {
				if !std::mem::replace(&mut ready, true) {
					kit::install(ui.ctx());
					return;
				}
				unavailable(ui, &error);
			});
			harness.run();
			harness.get_by_label(&error.message);
			assert_eq!(harness.query_by_label("Try again").is_some(), retryable);
		}
	}

	const SHOW: &str = r##"
version = 1

[canvas]
width = 1920
height = 1080
framerate = 30

[sources.screen]
kind = "display"

[sources.logo]
kind = "color"
color = "#ffffff"

[sources.text]
kind = "text"
text = "hi"

[[scenes]]
name = "Main"
"##;

	/// The scene `Main` showing `items`, each a source and its place.
	fn scene(items: &[(&str, [f32; 4])]) -> Collection {
		let mut collection = Collection::from_toml(SHOW).unwrap();
		let mut draft = collection.draft("items");
		for (index, (source, [x, y, width, height])) in items.iter().enumerate() {
			let rect = moq_scene::Rect {
				x: *x,
				y: *y,
				width: *width,
				height: *height,
			};
			draft
				.insert_item(&Layer::scene("Main"), index, Item::new(source.to_string(), rect))
				.unwrap();
		}
		collection = draft.collection().clone();
		collection
	}

	fn placed(collection: &Collection, source: Source, at: Option<[f32; 2]>) -> (usize, [f32; 4]) {
		let items = collection.items(&Layer::scene("Main")).unwrap_or_default();
		let (index, rect) = match at {
			Some(at) => (items.len(), {
				let size = size(collection, Picture::of(&source), Format::Landscape);
				super::super::drop::land(collection.canvas, size, at)
			}),
			None => place(collection, &wide(collection, items), Picture::of(&source)),
		};
		(index, [rect.x, rect.y, rect.width, rect.height])
	}

	/// `items` in the landscape picture, nothing always on top.
	fn wide<'a>(collection: &Collection, items: &'a [Item]) -> Among<'a> {
		Among {
			items,
			pinned: &[],
			canvas: collection.canvas,
		}
	}

	/// `items` in the portrait picture, nothing always on top.
	fn tall<'a>(collection: &Collection, items: &'a [Item]) -> Among<'a> {
		Among {
			canvas: collection.canvas.turned(),
			..wide(collection, items)
		}
	}

	const CAMERA: Source = Source::Camera { id: None };
	const FULL: [f32; 4] = [0.0, 0.0, 1920.0, 1080.0];

	/// The first picture fills the canvas, and one over a picture filling it
	/// lands in the first corner clear of the others, the bottom right first.
	#[test]
	fn a_camera_over_a_screen_lands_in_a_corner() {
		assert_eq!(placed(&scene(&[]), CAMERA, None), (0, FULL));
		let screen = scene(&[("screen", FULL)]);
		assert_eq!(placed(&screen, CAMERA, None), (1, [1296.0, 708.0, 576.0, 324.0]));
		let taken = scene(&[("screen", FULL), ("logo", [1296.0, 708.0, 576.0, 324.0])]);
		assert_eq!(placed(&taken, CAMERA, None), (2, [48.0, 708.0, 576.0, 324.0]));
	}

	/// Added in both pictures, it takes each one's place where they agree
	/// on the order; where the landscape picture would put it behind a
	/// graphic and the portrait one in front of a display shown only there,
	/// it goes in front as a picture-in-picture in both, hiding neither.
	#[test]
	fn both_pictures_agree_or_it_goes_in_front() {
		let collection = scene(&[]);
		let rect = |[x, y, width, height]: [f32; 4]| moq_scene::Rect { x, y, width, height };
		let shown = |source: &str, at: [f32; 4], visible: bool| Item {
			visible,
			..Item::new(source.to_string(), rect(at))
		};
		let upright = [0.0, 0.0, 1080.0, 1920.0];
		let corner = [1296.0, 708.0, 576.0, 324.0];
		let added = |landscape: &[Item], portrait: &[Item]| {
			let (landscape, portrait) = (wide(&collection, landscape), tall(&collection, portrait));
			let (index, item) = both(&collection, landscape, Some(portrait), "cam", Picture::of(&CAMERA));
			let portrait = item.portrait.unwrap().rect;
			(index, item.rect, portrait)
		};

		let landscape = [shown("screen", FULL, true)];
		let portrait = [shown("screen", upright, true)];
		assert_eq!(
			added(&landscape, &portrait),
			(1, rect(corner), rect([729.0, 1317.0, 324.0, 576.0])),
			"over a screen in both, a corner in each"
		);

		let landscape = [shown("screen", FULL, false), shown("logo", corner, true)];
		let portrait = [shown("screen", upright, true), shown("logo", corner, false)];
		assert_eq!(
			added(&landscape, &portrait),
			(
				2,
				rect([48.0, 708.0, 576.0, 324.0]),
				rect([729.0, 1317.0, 324.0, 576.0])
			),
			"in front in both, clear of the landscape graphic"
		);

		// The other way: behind a small screen in landscape, over it in portrait.
		let landscape = [shown("screen", corner, true)];
		let portrait = [shown("screen", upright, true)];
		assert_eq!(
			added(&landscape, &portrait),
			(
				1,
				rect([48.0, 708.0, 576.0, 324.0]),
				rect([729.0, 1317.0, 324.0, 576.0])
			),
			"in front in both, clear of the landscape screen"
		);
	}

	/// In the portrait picture a camera's 16:9 picture is cropped evenly to
	/// the shape it is given, never squeezed; a page keeps its own shape and
	/// a color has none to crop; one dropped there lands at its own shape.
	#[test]
	fn portrait_crops_rather_than_squeezes() {
		let mut collection = scene(&[]);
		collection.portrait = true;
		let empty = |picture| {
			both(
				&collection,
				wide(&collection, &[]),
				Some(tall(&collection, &[])),
				"new",
				picture,
			)
		};
		let (_, item) = empty(Picture::of(&CAMERA));
		assert!(item.crop.is_none(), "16:9 on 16:9");
		let portrait = item.portrait.unwrap();
		assert_eq!(portrait.rect, moq_scene::Rect::fill(&collection.canvas.turned()));
		// 9:16 of a 16:9 picture: the middle (81/256) of its width.
		let trim = (1.0 - 81.0 / 256.0) / 2.0;
		assert_eq!(
			portrait.crop,
			moq_scene::Crop {
				left: trim,
				right: trim,
				..Default::default()
			}
		);

		let screen = Item::new("screen".to_string(), moq_scene::Rect::fill(&collection.canvas));
		let tall = Item::new("screen".to_string(), moq_scene::Rect::fill(&collection.canvas.turned()));
		let (screen, tall) = ([screen], [tall]);
		let (landscape, portrait) = (wide(&collection, &screen), self::tall(&collection, &tall));
		let (_, inset) = both(&collection, landscape, Some(portrait), "cam", Picture::of(&CAMERA));
		assert_eq!(inset.portrait.unwrap().crop.left, trim, "an inset too");

		let page = Source::Browser {
			url: "https://example.com".into(),
			width: 1920,
			height: 1080,
		};
		let (_, page) = empty(Picture::of(&page));
		assert!(
			page.crop.is_none() && page.portrait.unwrap().crop.is_none(),
			"fitted at its shape"
		);
		let color = Source::Color {
			color: moq_scene::Rgba([0, 0, 0, 255]),
		};
		let (_, color) = empty(Picture::of(&color));
		assert!(color.portrait.unwrap().crop.is_none());

		// A window the listing says is 9:16 fills the portrait picture
		// uncropped, and is cropped to the landscape one's shape there.
		let window = Source::Window { id: "phone".into() };
		let phone = Picture {
			size: Some([1080, 1920]),
			..Picture::of(&window)
		};
		let (_, window) = empty(phone);
		assert!(window.portrait.unwrap().crop.is_none(), "9:16 on 9:16");
		assert!(
			window.crop.top > 0.0 && window.crop.left == 0.0,
			"cropped top and bottom"
		);

		// One the system's picker chooses may be any shape, so none is
		// guessed: uncropped, and fitted whole in the portrait picture.
		let pickers = [Source::PickedWindow, Source::PickedDisplay];
		for picked in &pickers {
			let (_, item) = empty(Picture::of(picked));
			assert!(item.crop.is_none() && item.portrait.is_none(), "{picked:?}");
			let (_, inset) = both(&collection, landscape, Some(portrait), "picked", Picture::of(picked));
			assert!(inset.crop.is_none() && inset.portrait.is_none(), "{picked:?} inset");
			// Over a screen only the portrait picture shows, in front as an
			// inset in both, there at this inset's shape in a corner of its own.
			let only = wide(&collection, &[]);
			let (index, item) = both(&collection, only, Some(portrait), "picked", Picture::of(picked));
			assert_eq!(index, 1, "{picked:?} in front");
			assert!(item.rect.width < collection.canvas.width as f32 && item.crop.is_none());
			// At the landscape inset's shape, in the first portrait corner
			// clear of a layer always on top there.
			let pin = Item::new(
				"logo".to_string(),
				moq_scene::Rect {
					x: 729.0,
					y: 1500.0,
					width: 324.0,
					height: 300.0,
				},
			);
			let (pins, items) = ([pin], [tall[0].clone()]);
			let pinned = Among {
				items: &items,
				pinned: &pins,
				canvas: collection.canvas.turned(),
			};
			let (_, item) = both(&collection, only, Some(pinned), "picked", Picture::of(picked));
			let placed = item.portrait.unwrap();
			assert_eq!(placed.crop, moq_scene::Crop::default());
			assert_eq!(
				placed.rect,
				moq_scene::Rect {
					x: 27.0,
					y: 1711.0,
					width: 324.0,
					height: 182.0,
				},
				"{picked:?} bottom left"
			);
		}

		let landing = |picture| {
			let landing = super::super::drop::Landing {
				layer: LayerId::Scene(collection.scenes[0].id),
				format: Format::Portrait,
				canvas: collection.canvas.turned(),
				at: [540.0, 960.0],
				onto: None,
			};
			let item = dropped(&collection, &landing, "new", picture);
			let portrait = item.portrait.unwrap().rect;
			([item.rect.width, item.rect.height], [portrait.width, portrait.height])
		};
		assert_eq!(
			landing(Picture::of(&CAMERA)),
			([960.0, 540.0], [540.0, 304.0]),
			"16:9, half the width"
		);
		assert_eq!(
			landing(phone),
			([304.0, 540.0], [540.0, 960.0]),
			"9:16, half the height"
		);
		// A scene drawn in both shows its portrait picture there, and its
		// landscape one in the landscape picture.
		let mut collection = collection.clone();
		collection.scenes.push(moq_scene::Scene::new("Guest"));
		let guest = Source::Scene { scene: "Guest".into() };
		let landing = super::super::drop::Landing {
			layer: LayerId::Scene(collection.scenes[0].id),
			format: Format::Portrait,
			canvas: collection.canvas.turned(),
			at: [540.0, 960.0],
			onto: None,
		};
		let item = dropped(&collection, &landing, "guest", Picture::of(&guest));
		let portrait = item.portrait.unwrap().rect;
		assert_eq!(
			([item.rect.width, item.rect.height], [portrait.width, portrait.height]),
			([960.0, 540.0], [540.0, 960.0]),
			"each picture's own shape"
		);
	}

	/// On a short banner of a canvas the inset still lands wholly on it, and
	/// on the usual canvas where it always has.
	#[test]
	fn an_inset_fits_a_short_canvas() {
		let collection = scene(&[]);
		let inside = |canvas: Canvas| {
			let rect = corner(
				&Among {
					items: &[],
					pinned: &[],
					canvas,
				},
				None,
			);
			let (width, height) = (canvas.width as f32, canvas.height as f32);
			assert!(rect.x >= 0.0 && rect.y >= 0.0, "{rect:?}");
			assert!(
				rect.x + rect.width <= width && rect.y + rect.height <= height,
				"{rect:?}"
			);
			rect
		};
		let banner = Canvas {
			width: 4096,
			height: 100,
			..collection.canvas
		};
		inside(banner);
		let rect = inside(collection.canvas);
		assert_eq!([rect.x, rect.y, rect.width, rect.height], [1296.0, 708.0, 576.0, 324.0]);
	}

	/// A source the show crops is placed at the shape its crop leaves, so
	/// Add's crop doesn't trim it again.
	#[test]
	fn a_cropped_source_keeps_its_crop_shape() {
		let mut collection = scene(&[]);
		let halved = moq_scene::Crop {
			left: 0.25,
			right: 0.25,
			..Default::default()
		};
		collection.video.insert(
			"screen".into(),
			moq_scene::Video {
				crop: halved,
				..Default::default()
			},
		);
		let picture = Picture::shown(&collection, "screen").unwrap();
		let tall = moq_scene::Rect {
			x: 0.0,
			y: 0.0,
			width: 960.0,
			height: 1080.0,
		};
		assert!(covering(&collection, picture, Format::Landscape, &tall).is_none());
		let full = moq_scene::Rect::fill(&collection.canvas);
		assert_eq!(
			covering(&collection, picture, Format::Landscape, &full).top,
			0.25,
			"trimmed top and bottom, not again at the sides"
		);
	}

	/// A layer always on top in a corner keeps the new inset out of it,
	/// though it takes no part in the order.
	#[test]
	fn a_pinned_corner_is_taken() {
		let collection = scene(&[]);
		let screen = [Item::new(
			"screen".to_string(),
			moq_scene::Rect::fill(&collection.canvas),
		)];
		let corner = moq_scene::Rect {
			x: 1296.0,
			y: 708.0,
			width: 576.0,
			height: 324.0,
		};
		let pinned = [Item::new("logo".to_string(), corner)];
		let among = Among {
			pinned: &pinned,
			..wide(&collection, &screen)
		};
		let (index, rect) = place(&collection, &among, Picture::of(&CAMERA));
		assert_eq!(index, 1, "over the scene's own layer");
		assert_eq!([rect.x, rect.y], [48.0, 708.0], "bottom left, clear of the pinned one");
	}

	/// A page the size of a canvas past what a page renders is scaled down
	/// to fit it, keeping its shape.
	#[test]
	fn a_page_fits_the_renderer() {
		let canvas = |width, height| Canvas {
			width,
			height,
			..Canvas::default()
		};
		assert_eq!(moq_scene::browser::page_size(canvas(1920, 1080)), (1920, 1080));
		assert_eq!(moq_scene::browser::page_size(canvas(5120, 1440)), (4096, 1152));
	}

	/// Two halves of a split screen cover the canvas together, so a camera
	/// goes in front of them rather than hidden behind both.
	#[test]
	fn a_split_screen_covers_together() {
		let split = scene(&[
			("screen", [0.0, 0.0, 960.0, 1080.0]),
			("logo", [960.0, 0.0, 960.0, 1080.0]),
		]);
		assert_eq!(placed(&split, CAMERA, None), (2, [1296.0, 708.0, 576.0, 324.0]));
		// A half faded out hides nothing.
		let mut faded = split.clone();
		let mut draft = faded.draft("fade");
		let mut item = faded.items(&Layer::scene("Main")).unwrap()[0].clone();
		item.filters = vec![moq_scene::Filter::Opacity { amount: 0.0 }];
		draft.set_item(&Layer::scene("Main"), 0, item).unwrap();
		faded = draft.collection().clone();
		assert_eq!(placed(&faded, CAMERA, None), (0, FULL));
		// Overlapping halves count their overlap once.
		let overlap = scene(&[
			("screen", [0.0, 0.0, 1200.0, 1080.0]),
			("logo", [600.0, 0.0, 600.0, 1080.0]),
		]);
		assert_eq!(placed(&overlap, CAMERA, None), (0, FULL));
	}

	/// With nothing covering the canvas, a new picture fills it behind what
	/// is there, which it would otherwise hide; text covers nothing.
	#[test]
	fn a_full_picture_goes_behind_smaller_ones() {
		let small = scene(&[("logo", [0.0, 0.0, 200.0, 100.0]), ("text", FULL)]);
		assert_eq!(placed(&small, CAMERA, None), (0, FULL));
	}

	/// A color goes behind everything, a page lands at its own size, text as a
	/// lower third at its own size, or as wide as the picture allows, and a
	/// drop lands centered where it was let go.
	#[test]
	fn colors_pages_and_drops() {
		let screen = scene(&[("screen", FULL)]);
		let color = Source::Color {
			color: moq_scene::Rgba([0, 0, 0, 255]),
		};
		assert_eq!(placed(&screen, color, None), (0, FULL));
		let page = Source::Browser {
			url: "https://example.com".into(),
			width: 800,
			height: 600,
		};
		assert_eq!(placed(&screen, page, None), (1, [0.0, 0.0, 800.0, 600.0]));
		let tall = Source::Browser {
			url: "https://example.com".into(),
			width: 1080,
			height: 1920,
		};
		assert_eq!(
			placed(&screen, tall, None),
			(1, [656.0, 0.0, 608.0, 1080.0]),
			"a portrait page fits the landscape picture, centered"
		);
		let words = moq_scene::Text::new("Ada Lovelace");
		let (width, height) = words.bounds().unwrap();
		let (width, height) = (width as f32, height as f32);
		let third = [65.0, 1080.0 - 65.0 - height, width, height];
		assert_eq!(placed(&screen, Source::Text(words), None), (1, third));
		let wide = Source::Text(moq_scene::Text::new("Ada Lovelace ".repeat(10)));
		let (_, [x, _, width, height]) = placed(&screen, wide.clone(), None);
		assert_eq!((x, width.round()), (65.0, 1790.0), "shrunk to the room there is");
		let (w, h) = wide.size().unwrap();
		assert!((width / height - w as f32 / h as f32).abs() < 0.1, "at its own shape");
		assert_eq!(
			placed(&screen, CAMERA, Some([1500.0, 300.0])),
			(1, [960.0, 30.0, 960.0, 540.0]),
			"half the canvas, kept on it"
		);
	}

	/// A guest whose token does not renew says so on their card, unless the
	/// host removed them, who leave anyway.
	#[test]
	fn a_failing_renewal_shows_on_the_card() {
		let guest = |removed, here| GuestCard {
			guest: "Robin".into(),
			title: "Robin".into(),
			source: Some("Robin".into()),
			here,
			own: true,
			scenes: Vec::new(),
			voice: None,
			renewed: true,
			removed,
			link: None,
		};
		assert_eq!(standing(&guest(false, true), None).1, "Here");
		assert_eq!(standing(&guest(false, false), None).1, "Not here");
		assert_eq!(
			standing(&guest(false, true), Some("closed")),
			(kit::ERR, "Not renewing")
		);
		assert_eq!(standing(&guest(true, true), None).1, "Removed");
	}

	/// A guest's screen card shows their screenshare, never a second source
	/// playing their camera, which sorts before it.
	#[test]
	fn a_second_camera_is_not_a_screen() {
		let url = |text| url::Url::parse(text).unwrap();
		let room = crate::guests::Room::new(
			&url("https://relay.example/show"),
			"room",
			crate::guests::tests::key("show/room", &[""], &[""]),
			url("https://studio.example/join/"),
			crate::guests::tests::EXPIRY,
		)
		.unwrap();
		let mut collection = scene(&[]);
		let cards = |collection: &Collection| -> Vec<_> {
			let cards = guest_cards(collection, &room, kio::clock::wall());
			cards.into_iter().map(|card| (card.title, card.source)).collect()
		};
		let card = |title: &str, source: &str| (title.to_string(), Some(source.to_string()));
		let play = |file: &str| Source::Broadcast {
			path: format!("room/alice/{file}"),
		};
		collection.sources.insert("alice".into(), play("camera.hang"));
		collection.sources.insert("alice 2".into(), play("camera.hang"));
		assert_eq!(cards(&collection), [card("alice", "alice")], "no screen is shared");
		collection.sources.insert("alice screen".into(), play("screen.hang"));
		assert_eq!(
			cards(&collection),
			[card("alice", "alice"), card("alice's screen", "alice screen")]
		);
		// With no camera, their screen is their own card.
		collection.sources.remove("alice");
		collection.sources.remove("alice 2");
		assert_eq!(cards(&collection), [card("alice", "alice screen")]);
	}

	/// A link just put on screen scrolls into view from a list scrolled past
	/// it, once, so the host can scroll away again.
	#[test]
	fn a_new_link_scrolls_into_view() {
		use egui_kittest::kittest::Queryable;

		let shown = Shown {
			name: "Zoe".into(),
			invite: crate::guests::Invite {
				link: url::Url::parse("https://studio.example/join/").unwrap(),
				expires: kio::clock::wall() + Duration::from_secs(3600),
			},
			qr: Err("No code".into()),
			room: std::sync::Weak::new(),
		};
		let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 200.0));
		// The kit's faces take effect a frame after they are installed.
		let mut harness = egui_kittest::Harness::builder().with_size(view.size()).build_ui_state(
			|ui, (reveal, ready, copied): &mut (bool, bool, bool)| {
				if !std::mem::replace(ready, true) {
					kit::install(ui.ctx());
					return;
				}
				egui::ScrollArea::vertical().show(ui, |ui| {
					invite_box(ui, &shown, kio::clock::wall(), std::mem::take(reveal), copied);
					ui.add_space(1000.0);
					ui.label("Last guest");
				});
			},
			(false, false, false),
		);
		let seen = |harness: &egui_kittest::Harness<'_, (bool, bool, bool)>| {
			let copy = harness
				.query_by_label("Copy link")
				.or_else(|| harness.query_by_label("Copied"))
				.expect("invite copy button");
			[
				view.contains_rect(harness.get_by_label("Hide link").rect()),
				view.contains_rect(copy.rect()),
			]
		};
		harness.run();
		harness.get_by_label("Last guest").scroll_to_me();
		harness.run();
		assert_eq!(seen(&harness), [false, false], "scrolled past");
		harness.state_mut().0 = true;
		harness.run();
		assert_eq!(seen(&harness), [true, true]);
		harness.get_by_label("Copy link").click();
		harness.run();
		assert!(harness.query_by_label("Copied").is_some(), "copying gives feedback");
		harness.get_by_label("Last guest").scroll_to_me();
		harness.run();
		assert_eq!(seen(&harness), [false, false], "it scrolls once");
	}

	/// An input's meter takes no space of its own, so the next row starts
	/// below the whole row.
	#[test]
	fn a_metered_input_keeps_clear_of_the_next() {
		use egui_kittest::kittest::Queryable;

		let mic = |name: &str| Pick {
			name: name.into(),
			source: Source::Microphone { id: Some(name.into()) },
			size: None,
		};
		let system = Pick {
			name: "System audio".into(),
			source: Source::SystemAudio,
			size: None,
		};
		let rows = |level: Option<f32>| {
			let picks = [mic("Desk"), system.clone()];
			let mut ready = false;
			let mut harness = egui_kittest::Harness::builder().build_ui(move |ui| {
				// The kit's faces take effect a frame after they are installed.
				if !std::mem::replace(&mut ready, true) {
					kit::install(ui.ctx());
					return;
				}
				for pick in &picks {
					sound_row(ui, pick, level);
				}
			});
			harness.run();
			["Add Desk", "Add System audio"].map(|label| harness.get_by_label(label).rect())
		};
		let [desk, system] = rows(Some(0.5));
		assert!(system.top() >= desk.bottom(), "{desk:?} runs into {system:?}");
		assert_eq!([desk, system], rows(None), "as without a meter");
	}

	/// A device the show already captures is found by what identifies it, so
	/// adding it again places that source; a pick in the system's picker, a
	/// color, or a page is always new.
	#[test]
	fn a_device_the_show_has_is_reused() {
		let mut collection = scene(&[]);
		let camera = |id: &str| Source::Camera { id: Some(id.into()) };
		let mic = Source::Microphone {
			id: Some("desk".into()),
		};
		collection.sources.insert("Sony".into(), camera("a6400"));
		collection.sources.insert("Desk mic".into(), mic.clone());
		collection.sources.insert("Screen".into(), Source::PickedDisplay);
		assert_eq!(existing(&collection, &camera("a6400")).as_deref(), Some("Sony"));
		assert_eq!(existing(&collection, &camera("facetime")), None, "another camera");
		assert_eq!(existing(&collection, &mic).as_deref(), Some("Desk mic"));
		// `screen` in SHOW is the main display.
		assert_eq!(
			existing(&collection, &Source::Display { id: None }).as_deref(),
			Some("screen")
		);
		assert_eq!(
			existing(&collection, &Source::PickedDisplay),
			None,
			"a grant of its own"
		);
		let white = Source::Color {
			color: moq_scene::Rgba([255, 255, 255, 255]),
		};
		assert_eq!(existing(&collection, &white), None, "a second color is its own");
	}
}
