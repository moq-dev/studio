//! The window: one live picture, with the scenes, the panic key, and the
//! sound always around it, and pages for the rest. Settings and the stream's
//! health in detail are windows over the pages.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use egui::{Color32, Ui};
use moq_scene::browser::Paint;
use moq_scene::source::{Feed, Status};
use moq_scene::{
	Canvas, Clip, Collection, Crop, Direction, Draft, Filter, Format, Id, Item, Layer, LayerId, Placement, Rect, Scene,
	SceneId, Source, Text, Thumbnail, Transition, Video,
};
use winit::keyboard::{KeyCode, PhysicalKey};

use crate::controls::{Action, Controls, Group};
use crate::devices::{self, Listing, Pick, Privacy};
use crate::engine::{Engine, State};
use crate::health::{self, Verdict};
use crate::hotkeys::{self, Bindings, Hotkeys, Reach};
use crate::interact::Interact;
use crate::kit::{self, Icon, IconButton, Tally, TallyFrame};
use crate::mix;
use crate::mods::Mod;
use crate::snap::{self, Grab, Snap};

mod add;
mod build;
mod destinations;
mod drop;
mod formats;
mod input;
mod inspector;
mod layers;
mod layout;
mod levels;
mod live;
mod mixer;
mod mods;
mod palette;
pub(crate) mod repaint;
mod settings;
mod shell;
mod shows;
mod sound;
mod stalled;
mod start;

#[cfg(test)]
pub(crate) use add::Kind as AddKind;
use input::InputOwner;
use levels::Levels;
#[cfg(test)]
pub(crate) use mixer::View as MixView;
#[cfg(test)]
pub(crate) use shell::PAGES;
pub(crate) use shell::{dashed, window_buttons};
pub use shows::Leave;

/// The smallest the window gets, at which every part still has room.
pub const MIN_SIZE: egui::Vec2 = layout::MIN;

/// The pages, each the window's middle: the title bar and the strip of
/// scenes, the panic key, and the sound are around every one. Studio and
/// Mods are always there; a mod adds the others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Page {
	/// The live picture, edited where it shows, with its layers beside it
	/// and the inspector.
	#[default]
	Studio,
	/// Every sound and audio scene, with its sends.
	Mix,
	/// Each feature most streamers never use, as a card to switch it on.
	Mods,
}

impl Page {
	const ALL: [Self; 3] = [Self::Studio, Self::Mix, Self::Mods];

	/// The mod that must be on for the page to be listed, if any.
	fn needs(self) -> Option<Mod> {
		match self {
			Self::Studio | Self::Mods => None,
			Self::Mix => Some(Mod::Audio),
		}
	}

	fn name(self) -> &'static str {
		match self {
			Self::Studio => "Studio",
			Self::Mix => "Mix",
			Self::Mods => "Mods",
		}
	}

	fn icon(self) -> Icon {
		match self {
			Self::Studio => Icon::Live,
			Self::Mix => Icon::Mix,
			Self::Mods => Icon::Advanced,
		}
	}
}

/// The Settings window's panes: what a broadcaster sets once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Setting {
	/// The format, the canvas size and frame rate, and the transition.
	#[default]
	Show,
	/// Where the show streams: its relays, their tokens, and the broadcast.
	Destinations,
	/// The folder, and what a recording holds.
	Recording,
	Hotkeys,
	/// The room guests join, its key, the join page, and how long a link lasts.
	Guests,
}

impl Setting {
	pub(crate) const ALL: [Self; 5] = [
		Self::Show,
		Self::Destinations,
		Self::Recording,
		Self::Hotkeys,
		Self::Guests,
	];

	/// The mod that must be on for the pane to be listed, if any.
	pub(crate) fn needs(self) -> Option<Mod> {
		match self {
			Self::Guests => Some(Mod::Guests),
			_ => None,
		}
	}

	pub(crate) fn name(self) -> &'static str {
		match self {
			Self::Show => "Show",
			Self::Destinations => "Destinations",
			Self::Recording => "Recording",
			Self::Hotkeys => "Hotkeys",
			Self::Guests => "Guests",
		}
	}

	fn icon(self) -> Icon {
		match self {
			Self::Show => Icon::Media,
			Self::Destinations => Icon::Broadcast,
			Self::Recording => Icon::Record,
			Self::Hotkeys => Icon::Hotkeys,
			Self::Guests => Icon::Guests,
		}
	}

	/// Each setting in its pane by the name its row shows, which the palette
	/// finds it by, with what else it answers to and the mod it needs, if
	/// any.
	pub(crate) fn rows(self) -> &'static [(&'static str, &'static [&'static str], Option<Mod>)] {
		match self {
			Self::Show => &[
				("Format", &["portrait", "landscape", "vertical"], Some(Mod::Formats)),
				("Both at once", &["dual", "portrait", "phones"], Some(Mod::Formats)),
				("Canvas size", &["resolution", "1080p", "720p"], None),
				("Frame rate", &["fps"], None),
				("Transition", &["fade", "slide", "wipe", "cut"], None),
			],
			Self::Destinations => &[
				("Relay", &["token", "server", "url"], None),
				("Failover relay", &["backup"], None),
				("Broadcast name", &["path"], None),
				(
					destinations::LIST,
					&["rtmp", "whip", "stream key", "restream", "simulcast"],
					None,
				),
				("Encode only while someone watches", &["on demand", "viewers"], None),
				("Virtual camera", &["webcam", "video call"], None),
			],
			Self::Recording => &[("Sound", &["audio"], Some(Mod::Audio))],
			Self::Hotkeys => &[],
			Self::Guests => &[
				("Room", &[], None),
				("Room key", &[], None),
				("Join page", &[], None),
				("Link lifetime", &["expiry", "expires"], None),
			],
		}
	}

	/// What else the palette finds the pane by, besides its name and lead.
	fn words(self) -> &'static [&'static str] {
		match self {
			Self::Show => &["canvas"],
			Self::Destinations => &["relay", "token", "stream"],
			Self::Recording => &["folder", "record"],
			Self::Hotkeys => &["keys", "shortcuts", "bind"],
			Self::Guests => &["invite", "join", "room"],
		}
	}

	/// The line under the pane's title.
	fn lead(self) -> &'static str {
		match self {
			Self::Show => "The shape of the picture, and how scenes go on air. It is saved in the show file.",
			Self::Destinations => {
				"Where the stream goes, saved as you change it. Tokens and stream keys stay in the system's credential \
				 store, never in a file."
			}
			Self::Recording => "What the record button saves, from any page.",
			Self::Hotkeys => "Kept on this computer, not in the show.",
			Self::Guests => {
				"People who join from a web page, appearing as sources. Saved as you change it, beside the show."
			}
		}
	}
}

/// The Studio page's left column: the layers, or the inspector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Side {
	#[default]
	Layers,
	/// The inspector, a tab of its own when the window is too narrow for
	/// its column.
	Inspect,
}

impl Side {
	/// The tabs beside the inspector's own column.
	const ALL: [Self; 1] = [Self::Layers];

	/// The tabs when the window is too narrow for the inspector's column.
	const NARROW: [Self; 2] = [Self::Layers, Self::Inspect];

	fn name(self) -> &'static str {
		match self {
			Self::Layers => "Layers",
			Self::Inspect => "Inspector",
		}
	}
}

/// The studio window.
pub struct Studio {
	panels: Panels,
}

impl Studio {
	/// The studio on `engine`, streaming as `stream` sets, `framed` if its
	/// title bar is the window's frame.
	pub fn new(
		render: &eframe::egui_wgpu::RenderState,
		engine: Arc<Engine>,
		stream: crate::stream::Stream,
		runtime: tokio::runtime::Handle,
		framed: bool,
	) -> Self {
		// egui samples whatever the compositor's textures hold each frame, so
		// they are registered again only when a resize replaces them, or the
		// program starts or stops showing layers over it. The engine draws the
		// preview only while a scene is open off air, which shows it.
		let (program, preview) = {
			let state = engine.state.lock().unwrap();
			let program = Registered::new(render, state.compositor.program());
			let preview = state
				.compositor
				.preview()
				.map(|texture| Registered::new(render, texture));
			(program, preview)
		};
		let controls = Arc::new(Controls::new(engine.clone(), stream, runtime.clone()));
		drop(controls.follow_relays());
		let panels = Panels {
			engine,
			runtime,
			controls,
			hotkeys: None,
			binding: None,
			hotkeys_shown: false,
			refusal: None,
			program,
			program_drawn: Canvas::default(),
			preview,
			portrait: None,
			portrait_drawn: None,
			portrait_preview: None,
			format: Format::Landscape,
			framed,
			page: Page::default(),
			locked: false,
			rail: true,
			sound_options: None,
			setting: None,
			details: false,
			side: Side::default(),
			more: false,
			going: None,
			confirm_end: false,
			live_copied: None,
			ready: None,
			tokens: 0,
			dialing: None,
			stream_form: None,
			destination: None,
			guests_form: None,
			guest_key_confirmation: false,
			typing: false,
			saving: None,
			saved: None,
			picker: None,
			restart: None,
			pictures: Default::default(),
			selection: None,
			cropping: false,
			double_click: Default::default(),
			gestures: Gestures::default(),
			snapping: Snapping::default(),
			direction: Direction::Left,
			drag: None,
			title_needs: 0.0,
			renaming_audio: None,
			renaming_pad: None,
			removing_pad: None,
			speaker: None,
			speakers: mixer::Speakers::default(),
			desk: mixer::Desk::default(),
			canvas: None,
			adding: add::Adding::default(),
			devices: Devices::default(),
			interacting: false,
			input_owner: InputOwner::Global,
			interact: Interact::default(),
			moving: None,
			staged: false,
			thumbnails: BTreeMap::new(),
			thumbnails_shown: BTreeSet::new(),
			thumbnails_sent: BTreeSet::new(),
			bound: BTreeMap::new(),
			guest: String::new(),
			shown: None,
			message: None,
			faults: Vec::new(),
			leaving: None,
			shows: Vec::new(),
			show_dialog: None,
			renaming_show: None,
			quick: start::QuickStart::default(),
			levels: Levels::default(),
			dropping: drop::Dropping::default(),
			keyboard: None,
			palette: None,
		};
		Self { panels }
	}
}

impl Studio {
	/// The show's engine.
	pub fn engine(&self) -> &Arc<Engine> {
		&self.panels.engine
	}

	/// What `--control` reports of the studio: the page, what is on program
	/// and open off air, the selected layer, each source's status and level, whether
	/// it is on air or recording, and the show's whole scene document.
	#[cfg(any(unix, test))]
	pub fn describe(&self) -> serde_json::Value {
		let panels = &self.panels;
		let state = panels.engine.state.lock().unwrap();
		let collection = state.collection();
		let status = |status: Status| match status {
			Status::Starting => "starting".to_string(),
			Status::Live => "live".to_string(),
			Status::Offline => "offline".to_string(),
			Status::Failed(why) => format!("failed: {why}"),
			Status::Ended => "ended".to_string(),
			other => format!("{other:?}").to_lowercase(),
		};
		let sources: BTreeMap<&str, serde_json::Value> = state
			.sources
			.iter()
			.map(|(name, feed)| {
				let peak = panels.levels.sound(name).peak();
				let value = serde_json::json!({
					"status": status(feed.status()),
					"peak_db": (peak > 0.0).then(|| decibels(peak)),
				});
				(name, value)
			})
			.collect();
		// As a view settles, a source starts with its first frame.
		let starting: Vec<&str> = state
			.sources
			.iter()
			.filter(|(_, feed)| matches!(feed.status(), Status::Starting))
			.map(|(name, _)| name)
			.collect();
		let selection = panels.selection.and_then(|picked| {
			let item = picked.item(collection)?;
			let (layer, index) = picked.at(collection)?;
			Some(serde_json::json!({
				"scene": layer.scene,
				"index": index,
				"source": item.source,
			}))
		});
		let name = |scene: SceneId| collection.scene_by_id(scene).map(|scene| &scene.name);
		let on_air = match panels.engine.on_air() {
			crate::engine::OnAir::Off => "off",
			crate::engine::OnAir::Starting => "starting",
			crate::engine::OnAir::Live(_) => "live",
			crate::engine::OnAir::Ending => "ending",
		};
		let recording = panels.engine.recorder.status().is_some_and(|status| !status.done);
		serde_json::json!({
			"page": panels.page.name(),
			"program": state.compositor.program_scene().and_then(name),
			"off_air": state.off_air().and_then(name),
			"selection": selection,
			"on_air": on_air,
			"recording": recording,
			"sources": sources,
			"starting": starting,
			"frames": panels.engine.stats.rendered.load(Ordering::Relaxed),
			"framerate": state.compositor.canvas().framerate,
			"show": collection,
		})
	}

	/// Claim the show for closing against a go-live, which a hotkey could
	/// start after an off-air check alone.
	pub fn reserve_close(&self) -> anyhow::Result<()> {
		self.panels.controls.reserve_close()
	}

	/// Save the settings edits still held, even one being typed, on the way
	/// out of the show, since Settings saves them on its own.
	pub fn flush_settings(&mut self) -> anyhow::Result<()> {
		self.panels.flush_settings()
	}

	/// Give the show back after a close that left it open.
	pub fn release_close(&self) {
		self.panels.controls.release_close();
	}

	/// Say why the show stays open.
	pub fn refuse(&mut self, err: anyhow::Error) {
		self.panels.report(Err(err));
	}

	/// Give back what the studio registered with the window: the program, the
	/// preview, and each thumbnail, whose compositor textures they would
	/// otherwise keep alive.
	pub fn release(self, render: &eframe::egui_wgpu::RenderState) {
		let panels = self.panels;
		let mut renderer = render.renderer.write();
		for registered in std::iter::once(&panels.program)
			.chain(panels.preview.iter())
			.chain(panels.portrait.iter())
			.chain(panels.portrait_preview.iter())
			.chain(panels.thumbnails.values())
		{
			renderer.free_texture(&registered.id);
		}
	}
}

#[cfg(all(test, not(feature = "capture")))]
impl Studio {
	/// The page shown, and the Settings pane open, if any.
	pub(crate) fn shown(&self) -> (Page, Option<Setting>) {
		(self.panels.page, self.panels.setting)
	}

	/// Close Settings, as its close button would.
	pub(crate) fn close_settings(&mut self) {
		self.panels.close_settings();
	}

	/// Whether what is called `name` was sought and drawn lit.
	pub(crate) fn lit(ctx: &egui::Context, name: &str) -> bool {
		settings::lit(ctx, name)
	}

	/// The canvas a file dropped outside the picture would land on.
	pub(crate) fn drop_canvas(&self) -> Canvas {
		let state = self.panels.engine.state.lock().unwrap();
		self.panels.landing(&state, None).unwrap().canvas
	}
}

#[cfg(test)]
impl Studio {
	/// Turn to `page`, as its button in the title bar would.
	pub(crate) fn turn(&mut self, page: Page) {
		self.panels.page = page;
	}

	/// Lock the picture against edits, or unlock it, as the title bar's
	/// Editable switch would.
	pub(crate) fn lock(&mut self, locked: bool) {
		self.panels.locked = locked;
	}

	/// Say `text` as an action's outcome.
	pub(crate) fn say(&mut self, text: &str) {
		self.panels.say(Ok(text.to_string()));
	}

	/// Open the layers' rail or close it, as the title bar's Layers switch
	/// would.
	pub(crate) fn rail(&mut self, open: bool) {
		self.panels.rail = open;
	}

	/// Open the options of the sound called `name`, as its gear would.
	pub(crate) fn sound_options(&mut self, name: &str) {
		self.panels.sound_options = Some(name.to_string());
	}

	/// Add `source` as `name` to the edited scene, as its card in Add would.
	pub(crate) fn add_card(&mut self, name: &str, source: Source) {
		let pick = devices::Pick {
			name: name.to_string(),
			source,
			size: None,
		};
		self.panels.take_card(&add::Card::New(pick), None);
	}

	/// Edit `format`'s picture on Studio, as its tab under the picture would.
	pub(crate) fn edit_format(&mut self, format: Format) {
		self.panels.format = format;
	}

	/// Turn to MIX in `view`, with the strip of the sound called `opened`
	/// open, as clicking its name would.
	pub(crate) fn mix(&mut self, view: mixer::View, opened: Option<&str>) {
		self.panels.page = Page::Mix;
		self.panels.desk = mixer::Desk::new(view, opened);
	}

	/// List `listing` as this machine's devices, in place of any listing
	/// under way, and keep it as Add and the palette open.
	pub(crate) fn seed_devices(&mut self, listing: Listing) {
		self.panels.devices.listing = Some(listing);
		self.panels.devices.pending = None;
		self.panels.devices.fixed = true;
	}

	/// Wayland's system picker before any listing has returned.
	pub(crate) fn seed_system_picker(&mut self) {
		self.panels.devices = Devices {
			fixed: true,
			system_picker: true,
			..Default::default()
		};
	}

	/// Land the file at `path` on the picture, as the Media card's dialog
	/// does once a file is picked.
	pub(crate) fn pick_file(&mut self, path: std::path::PathBuf) {
		self.panels.dropping.arrive(drop::Arrival::File(path), None);
	}

	/// Open Settings at `setting`, as the gear would.
	pub(crate) fn open(&mut self, setting: Setting) {
		self.panels.setting = Some(setting);
	}

	/// Open the stream's health in detail, as the health dot's popover would.
	pub(crate) fn details(&mut self) {
		self.panels.details = true;
	}

	/// Scroll Settings to the row called `name` and light it, opening what
	/// holds it, as the palette does for a setting it found.
	#[cfg(test)]
	pub(crate) fn seek(&self, ctx: &egui::Context, name: &str) {
		settings::seek(ctx, name);
	}

	/// Press GO LIVE, as its button would, with the check it waits on
	/// started over, as a change to what it checks does.
	pub(crate) fn going(&mut self) {
		self.panels.ready = None;
		self.panels.press_go_live();
	}

	/// What the buttons and hotkeys do, such as going live.
	pub(crate) fn controls(&self) -> Arc<Controls> {
		self.panels.controls.clone()
	}

	/// Bind `key` to `action`, as the Hotkeys pane would.
	pub(crate) fn bind(&mut self, action: &Action, key: hotkeys::Binding) {
		let hotkeys = self.panels.hotkeys.as_mut().expect("the window handed over its keys");
		hotkeys.bind(action, Some(key)).expect("a key bound to nothing else");
	}

	/// Switch the mod `which` on or off, as its card on the MODS page would.
	pub(crate) fn switch(&mut self, which: Mod, on: bool) {
		self.panels.switch(which, on);
	}

	/// Open the scene called `scene` off air on Studio, as its pad's menu would.
	pub(crate) fn edit_off_air(&mut self, scene: &str) {
		let scene = self.panels.engine.state.lock().unwrap().named(scene);
		let result = scene.and_then(|scene| self.panels.open_off_air(scene));
		result.expect("a scene to open");
	}

	/// Whether a layer is selected.
	pub(crate) fn selected(&self) -> bool {
		self.panels.selection.is_some()
	}

	/// Open Add with `picking`'s picker under its buttons, as `A` and a
	/// press of that button would.
	pub(crate) fn open_add(&mut self, picking: Option<add::Kind>) {
		self.panels.page = Page::Studio;
		self.panels.open_add();
		self.panels.adding.picking = picking;
	}

	/// Turn to Studio with `side` shown, and the layer at
	/// `index` of the scene on program selected, front first, as a click on
	/// its row would.
	pub(crate) fn build(&mut self, side: Side, index: Option<usize>) {
		let panels = &mut self.panels;
		panels.page = Page::Studio;
		panels.side = side;
		let state = panels.engine.state.lock().unwrap();
		let layer = state.compositor.program_scene().map(LayerId::Scene);
		let items = layer.and_then(|layer| state.collection().items_by_id(layer));
		panels.selection = index.zip(layer).map(|(index, layer)| Picked {
			layer,
			item: items.unwrap_or_default().iter().rev().nth(index).expect("a layer").id,
		});
	}

	/// Open the inspector's More, as a click on it would.
	pub(crate) fn more(&mut self) {
		self.panels.more = true;
	}
}

/// Where this user's picks are kept, in the app's settings rather than the
/// scene file, which moves between machines without one operator's keys.
const SPEAKER: &str = "speaker";
const SNAPPING: &str = "snapping";
const HOTKEYS: &str = "hotkeys";
const LOCKED: &str = "locked";
const RAIL: &str = "layers_rail";
const MODS: &str = "mods";

impl Studio {
	/// Take up what this user picked last time, and start hearing the keys
	/// they bound. Called from the window's thread, which `window` is.
	pub fn load(&mut self, window: hotkeys::Window<'_>) {
		let ctx = window.ctx.clone();
		self.panels
			.engine
			.set_repaint_callback(Arc::new(move || ctx.request_repaint()));
		let ctx = window.ctx.clone();
		self.panels
			.engine
			.set_frame_repaint_callback(Arc::new(move || ctx.request_repaint_after(repaint::FRAME_PERIOD)));
		self.panels.engine.set_repaint_visible(true);
		let mut bindings = Bindings::new();
		if let Some(storage) = window.frame.storage() {
			let panels = &mut self.panels;
			panels.speaker = eframe::get_value::<Option<String>>(storage, SPEAKER).flatten();
			panels.snapping = eframe::get_value(storage, SNAPPING).unwrap_or_default();
			bindings = eframe::get_value(storage, HOTKEYS)
				.map(hotkeys::kept)
				.unwrap_or_default();
			let mods = eframe::get_value(storage, MODS)
				.map(crate::mods::kept)
				.unwrap_or_default();
			panels.controls.mods.load(&mods);
			panels.locked = eframe::get_value(storage, LOCKED).unwrap_or_default();
			panels.rail = eframe::get_value(storage, RAIL).unwrap_or(true);
		}
		// The show as it opens switches on what it uses without a word.
		self.panels.follow_mods(false);
		self.panels.keyboard = Some(window.keyboard.clone());
		let hotkeys = Hotkeys::new(window, self.panels.controls.clone(), &self.panels.runtime, bindings);
		self.panels.hotkeys = Some(hotkeys);
	}

	pub fn save(&mut self, storage: &mut dyn eframe::Storage) {
		let panels = &self.panels;
		eframe::set_value(storage, SPEAKER, &panels.speaker);
		eframe::set_value(storage, SNAPPING, &panels.snapping);
		eframe::set_value(storage, LOCKED, &panels.locked);
		eframe::set_value(storage, RAIL, &panels.rail);
		eframe::set_value(storage, MODS, &panels.controls.mods.saved());
		if let Some(hotkeys) = &panels.hotkeys {
			eframe::set_value(storage, HOTKEYS, &hotkeys.bindings());
		}
	}

	/// Run before each frame, and while the window is hidden, when `ui` is not.
	pub fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
		let visible = ctx.input(|input| repaint::viewport_visible(input.viewport()));
		self.panels.engine.set_repaint_visible(visible);
		// Every page keeps the live scene pads and sound strip around the
		// middle, and Settings and MODS leave those pictures visible too.
		// Keep their frame-driven updates capped at 60 Hz whenever the window
		// itself is visible.
		self.panels.engine.set_frame_repaint(visible);
		if visible && self.panels.setting.is_none() && self.panels.page == Page::Studio {
			ctx.request_repaint_after(repaint::AUDIO_PERIOD);
		} else if visible
			&& self.panels.setting == Some(Setting::Destinations)
			&& self.panels.engine.state.lock().unwrap().camera().is_some()
		{
			// Camera counters in live Settings are useful at a slow cadence.
			ctx.request_repaint_after(repaint::COUNTER_PERIOD);
		}
		// A wait for a key ends once the operator leaves the window, such as
		// for a game, so the hotkeys are not held off while they play.
		let left = ctx.input(|input| {
			let viewport = input.viewport();
			viewport.focused == Some(false) || viewport.minimized == Some(true) || viewport.occluded == Some(true)
		});
		if left {
			self.panels.end_binding();
			// No field has the keyboard while the window does not, so an
			// edit left in one saves rather than wait for the window's return.
			self.panels.typing = false;
		}
		// Before each frame, and while the window is hidden, so the keys
		// follow a keyboard layout change while a game has focus.
		if let Some(hotkeys) = &mut self.panels.hotkeys {
			hotkeys.hear();
		}
		self.panels.follow_stream_save();
		self.panels.autosave_settings(ctx);
		self.panels.follow_ready();
	}

	/// Draw the window.
	pub fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
		let panels = &mut self.panels;
		// Everything the title bar, the strip, and the live picture show,
		// under one short lock, so drawing them never holds the engine's
		// state, which the program's render thread wants each frame.
		panels.follow_mods(true);
		let snapshot = panels.snapshot(ui.ctx(), frame);
		if let Some(fired) = panels.controls.fired() {
			panels.say(fired);
		}
		panels.begin_input(ui.ctx());
		panels.dropping.follow(ui.ctx(), frame);
		panels.shortcuts(ui.ctx());
		panels.drops_read();
		panels.staged = false;
		// Add opened this frame from another page, as the palette's Add a
		// source does, shows once Studio draws next frame.
		let adding = panels.adding.open;
		panels.window(ui, &snapshot);
		panels.palette(ui.ctx());
		panels.input_owner.finish(ui.ctx());
		panels.drops_elsewhere(ui.ctx());
		// A stage not shown hears no input, so it lets go of the pages, as
		// turning Interact off does, and Add over it closes.
		if !panels.staged {
			panels.let_go();
			if adding {
				panels.close_add();
			}
		}
		// A thumbnail nothing shows is not drawn, until it is again.
		if repaint::thumbnail_set_changed(&panels.thumbnails_sent, &panels.thumbnails_shown) {
			let shown = panels.thumbnails_shown.iter().cloned();
			let shown = shown.map(|thumbnail| (thumbnail, moq_scene::Detail::default()));
			panels.engine.state.lock().unwrap().compositor.set_thumbnails(shown);
			panels.thumbnails_sent.clone_from(&panels.thumbnails_shown);
		}
	}
}

/// A compositor texture as egui shows it.
pub(crate) struct Registered {
	pub(crate) id: egui::TextureId,
	texture: wgpu::Texture,
}

impl Registered {
	pub(crate) fn new(render: &eframe::egui_wgpu::RenderState, texture: &wgpu::Texture) -> Self {
		let view = texture.create_view(&Default::default());
		let id = render
			.renderer
			.write()
			.register_native_texture(&render.device, &view, wgpu::FilterMode::Linear);
		Self {
			id,
			texture: texture.clone(),
		}
	}

	/// Show `texture` in `registered` from now on, while there is one,
	/// registering it when it appears and giving it back when it goes, as the
	/// portrait picture does when the show stops going out in portrait.
	pub(crate) fn follow_while(
		registered: &mut Option<Self>,
		render: &eframe::egui_wgpu::RenderState,
		texture: Option<&wgpu::Texture>,
	) {
		match (registered.as_mut(), texture) {
			(Some(shown), Some(texture)) => shown.follow(render, texture),
			(None, Some(texture)) => *registered = Some(Self::new(render, texture)),
			(Some(_), None) => {
				if let Some(gone) = registered.take() {
					render.renderer.write().free_texture(&gone.id);
				}
			}
			(None, None) => {}
		}
	}

	/// Show `texture` from now on, if a resize replaced the one shown.
	pub(crate) fn follow(&mut self, render: &eframe::egui_wgpu::RenderState, texture: &wgpu::Texture) {
		if self.texture == *texture {
			return;
		}
		let view = texture.create_view(&Default::default());
		render.renderer.write().update_egui_texture_from_wgpu_texture(
			&render.device,
			&view,
			wgpu::FilterMode::Linear,
			self.id,
		);
		self.texture = texture.clone();
	}
}

/// What every page draws from, plus the half-typed forms.
struct Panels {
	engine: Arc<Engine>,
	runtime: tokio::runtime::Handle,
	/// What buttons and hotkeys both do, with the picks they share.
	controls: Arc<Controls>,
	/// The bound keys, once the window can register them.
	hotkeys: Option<Hotkeys>,
	/// The action the Hotkeys tab waits on a key for.
	binding: Option<Action>,
	/// Whether the Hotkeys tab was drawn since the last frame took this.
	hotkeys_shown: bool,
	/// The last key the Hotkeys tab would not bind, by the action it was
	/// pressed for, and why.
	refusal: Option<(Action, String)>,
	/// The program as viewers see it: the live picture.
	program: Registered,
	/// The program's size this frame, as its texture was drawn.
	program_drawn: Canvas,
	/// The scene open off air, which the compositor draws while there is one.
	preview: Option<Registered>,
	/// The portrait picture as viewers see it, while the show goes out in
	/// portrait.
	portrait: Option<Registered>,
	/// Its size this frame, as its texture was drawn, while there is one.
	portrait_drawn: Option<Canvas>,
	/// The preview in portrait, while the show goes out in portrait.
	portrait_preview: Option<Registered>,
	/// The picture Studio edits a scene drawn in both in.
	format: Format,
	/// Whether the title bar is the window's frame, which moves, resizes,
	/// and closes it.
	framed: bool,
	/// The page the window shows.
	page: Page,
	/// Whether the Studio page's picture is locked against edits, as during
	/// a broadcast where a stray drag would move a layer on air.
	locked: bool,
	/// Whether the Studio page's left rail, the layers and Add, is open.
	rail: bool,
	/// The sound whose options popover is open in the strip, by name.
	sound_options: Option<String>,
	/// The Settings window's tab, while it is open.
	setting: Option<Setting>,
	/// Whether the stream's health shows in detail.
	details: bool,
	/// The Studio page's left column.
	side: Side,
	/// Whether the inspector's More is open, for every layer alike.
	more: bool,
	/// The Go live popover, while open.
	going: Option<live::Going>,
	/// Whether the clock's End stream popover opens on the next frame, as the
	/// palette asks.
	confirm_end: bool,
	/// When the active broadcast address was copied, while the LIVE popover
	/// confirms it briefly.
	live_copied: Option<kio::clock::Instant>,
	/// The check going live waits on, kept fresh in the background off air.
	ready: Option<live::Ready>,
	/// How many saves set a relay's token, which a check made before is
	/// stale after.
	tokens: u64,
	/// Since when the preferred relay has been on its first dial, which the
	/// check waits out a while.
	dialing: Option<kio::clock::Instant>,
	/// The Destinations pane's form, holding edits until they save.
	stream_form: Option<live::Form>,
	/// The form adding or changing an RTMP or WHIP destination, while open.
	destination: Option<destinations::Editing>,
	/// The Guests pane's form, holding edits until they save.
	guests_form: Option<settings::GuestForm>,
	/// Whether generating over an existing room key needs confirmation.
	guest_key_confirmation: bool,
	/// Whether a field of the Settings pane shown had the keyboard last
	/// frame, which holds its edits from saving.
	typing: bool,
	/// A save of the stream file under way.
	saving: Option<live::Saving>,
	/// How the last save of the stream file went, for the pane that asked.
	saved: Option<(Setting, String)>,
	/// A system file dialog Settings opened, until it closes.
	picker: Option<settings::Picker>,
	/// A change that restarts encoders, waiting for a yes while on air.
	restart: Option<settings::Restart>,
	/// Each mod's picture on the MODS page, decoded once it first shows.
	pictures: std::collections::HashMap<Mod, egui::TextureHandle>,
	/// The layer the inspector edits, the picture's handles hold, and a copy
	/// takes.
	selection: Option<Picked>,
	/// Whether a drag on the selected layer's edges crops it rather than
	/// resizing it.
	cropping: bool,
	/// One unpaired click, keyed by the control it hit.
	double_click: kit::DoubleClick,
	gestures: Gestures,
	snapping: Snapping,
	/// The direction a slide or wipe last had, which the transition picker
	/// offers again after a fade.
	direction: Direction,
	/// The layer a drag on the Studio page's picture holds.
	drag: Option<Drag>,
	/// The layer whose row is being dragged to a new place.
	moving: Option<Id>,
	/// The width the title bar's full controls took when last drawn, past
	/// which it draws them compact.
	title_needs: f32,
	/// The audio scene its strip's sheet renames, by name, and the name typed
	/// so far.
	renaming_audio: Option<(String, String)>,
	/// The scene its pad's sheet renames, and the name typed so far.
	renaming_pad: Option<(SceneId, String)>,
	/// The scene its pad's sheet asks whether to remove.
	removing_pad: Option<SceneId>,
	/// The output Listen plays on, by [`mix::Speaker::id`], or `None` for the
	/// system default. Saved per user, not in the shared scene file.
	speaker: Option<String>,
	speakers: mixer::Speakers,
	/// The MIX page's view and the strip open on it.
	desk: mixer::Desk,
	/// The custom canvas the Show pane holds until it is applied, or `None`
	/// while it shows the collection's by name.
	canvas: Option<Canvas>,
	/// Add, over the stage while open.
	adding: add::Adding,
	devices: Devices,
	/// Whether the Studio page's picture passes the mouse and keyboard to the
	/// selected layer's web page, until Escape.
	interacting: bool,
	/// The owner chosen once at the start of the current frame's dispatch.
	input_owner: InputOwner,
	interact: Interact,
	/// Whether this frame drew the Studio page's picture, which hears input.
	staged: bool,
	/// Each thumbnail the compositor drew of those shown last frame.
	thumbnails: BTreeMap<Thumbnail, Registered>,
	/// The thumbnails this frame shows, which the compositor draws from now on.
	thumbnails_shown: BTreeSet<Thumbnail>,
	/// The active thumbnail set sent to the compositor last frame.
	thumbnails_sent: BTreeSet<Thumbnail>,
	/// The page `interact` holds state for under each name, so one stopped or
	/// restarted under it, as an edit does, is forgotten.
	bound: BTreeMap<String, moq_scene::browser::Page>,
	/// The name typed for the next guest.
	guest: String,
	/// The join link on screen.
	shown: Option<Shown>,
	/// The outcome of the last action that happened nowhere in particular,
	/// and when, shown for a while.
	message: Option<(Result<String, String>, kio::clock::Instant)>,
	/// Failures shown where they happened, newest last.
	faults: Vec<Fault>,
	/// What the Show menu asked the window for, until the window takes it.
	leaving: Option<Leave>,
	/// The other shows the Show menu lists.
	shows: Vec<crate::recent::Show>,
	/// The Show menu's file dialog, while open.
	show_dialog: Option<shows::Dialog>,
	/// The show's name and the one typed so far, while renaming it.
	renaming_show: Option<(String, String)>,
	/// The quick start's state, while the picture is empty.
	quick: start::QuickStart,
	/// Each sound's and audio scene's recent levels, for the meters.
	levels: Levels,
	/// The files and pastes landing on the picture.
	dropping: drop::Dropping,
	/// The keys the window hears before egui, which say when a paste was
	/// pressed, once the window has handed them over.
	keyboard: Option<hotkeys::Keyboard>,
	/// The command palette, while open.
	palette: Option<palette::Palette>,
}

/// A layer, by the list it is in and its identity, so it is still that layer
/// however its list or the scenes are reordered or renamed.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Picked {
	layer: LayerId,
	item: Id,
}

impl Picked {
	/// The layer as `collection` has it, if it is still there.
	fn item<'a>(&self, collection: &'a Collection) -> Option<&'a Item> {
		collection.item_by_id(self.layer, self.item)
	}

	/// Its list and its place there, back to front, as `collection` has them
	/// and an edit to it names them, if it is still there.
	fn at(&self, collection: &Collection) -> Option<(Layer, usize)> {
		let index = collection.index_of_item(self.layer, self.item)?;
		Some((collection.layer_by_id(self.layer)?, index))
	}

	/// The layer in the list `collection` has it in now, as an undo can move
	/// it between two, if Studio edits it there: in `scene`, or always on top
	/// unless `off_air`, as those are drawn on program.
	fn follow(self, collection: &Collection, scene: Option<SceneId>, off_air: bool) -> Option<Self> {
		let layer = collection.layer_of_item(self.item)?;
		let edited = match layer {
			LayerId::Scene(within) => scene == Some(within),
			LayerId::Top => !off_air,
		};
		edited.then_some(Self { layer, ..self })
	}

	/// Make the layer `item` in `draft`, wherever that has it.
	fn set(&self, draft: &mut Draft, item: Item) -> Result<(), moq_scene::Error> {
		let gone = || moq_scene::Error::Conflict("the layer is gone".into());
		let (layer, index) = self.at(draft.collection()).ok_or_else(gone)?;
		draft.set_item(&layer, index, item)
	}

	/// The layer at rest in `format`'s picture, at its place there, if it is
	/// still there.
	fn rest(&self, collection: &Collection, format: Format) -> Option<Item> {
		Some(collection.portrayed(self.item(collection)?, format))
	}

	/// The layer placed at `rect` with `crop` in `format`'s picture, as it
	/// is in the other, if it is still there and shown in that picture.
	fn placed(&self, collection: &Collection, format: Format, rect: Rect, crop: Crop) -> Option<Item> {
		let mut item = self.item(collection)?.clone();
		// Not shown there, it has no place there.
		if !item.shown_in(format) {
			return None;
		}
		// Drawn in both without a portrait place, it is fitted
		// there from its landscape one, so it keeps where it was fitted.
		let follows = format == Format::Landscape && collection.portrait;
		if follows && item.portrait.is_none() && item.shown_in(Format::Portrait) {
			item.portrait = Some(collection.placement(&item, Format::Portrait));
		}
		Some(item.placed(format, Placement { rect, crop }))
	}
}

/// Where a failure happened, which shows it there.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Spot {
	/// The rows and the inspector of the layers of a list showing a source.
	Layer(LayerId, String),
	/// A scene's pad.
	Pad(SceneId),
	/// Add, over the stage.
	Add,
}

/// A failure at a spot, and when, shown there for a while.
struct Fault {
	spot: Spot,
	text: String,
	at: kio::clock::Instant,
}

/// How long a failure shows where it happened, unless the next edit there
/// succeeds first.
const FAULT: Duration = Duration::from_secs(10);

/// A source or a layer: what a look editor edits.
#[derive(Clone, Debug, PartialEq)]
enum Selection {
	Source(String),
	Item(Picked),
}

/// What a look editor sets on a selection.
#[derive(Clone, Debug, PartialEq)]
struct Look {
	crop: Crop,
	filters: Vec<Filter>,
}

impl Selection {
	/// The look of what is selected, or `None` if it is gone or has no picture.
	fn look(&self, collection: &Collection) -> Option<Look> {
		match self {
			Self::Source(name) => {
				collection.sources.get(name).filter(|source| source.has_video())?;
				let video = collection.video.get(name).cloned().unwrap_or_default();
				Some(Look {
					crop: video.crop,
					filters: video.filters,
				})
			}
			Self::Item(picked) => {
				let item = picked.item(collection)?;
				Some(Look {
					crop: item.crop,
					filters: item.filters.clone(),
				})
			}
		}
	}

	/// The filters of what is selected, or `None` if it is gone or has no picture.
	fn filters(&self, collection: &Collection) -> Option<Vec<Filter>> {
		self.look(collection).map(|look| look.filters)
	}

	fn set_look(&self, draft: &mut Draft, look: Look) -> Result<(), moq_scene::Error> {
		let Look { crop, filters } = look;
		match self {
			Self::Source(name) => draft.set_video(name, Some(Video { crop, filters })),
			Self::Item(picked) => {
				let item = picked.item(draft.collection()).cloned();
				let item = item.ok_or_else(|| moq_scene::Error::Conflict("the layer is gone".into()))?;
				picked.set(draft, Item { crop, filters, ..item })
			}
		}
	}

	fn set_filters(&self, draft: &mut Draft, filters: Vec<Filter>) -> Result<(), moq_scene::Error> {
		let look = self
			.look(draft.collection())
			.ok_or_else(|| moq_scene::Error::Conflict("the selection is gone".into()))?;
		self.set_look(draft, Look { filters, ..look })
	}

	fn describe(&self, collection: &Collection) -> String {
		match self {
			Self::Source(name) => format!("source `{name}`"),
			Self::Item(picked) => {
				let source = picked.item(collection).map_or("nothing", |item| item.source.as_str());
				format!("`{source}` {}", place(collection, picked.layer))
			}
		}
	}
}

/// Numbers the drags and typing sessions, so the edits one makes over many
/// frames undo as one.
#[derive(Default)]
struct Gestures(u64);

impl Gestures {
	/// The gesture `response` is part of, if it lasts across frames.
	fn of(&mut self, response: &egui::Response) -> Option<u64> {
		// A button's click opens its popup, whose edits it then reports, such
		// as a color's: all from one opening are one gesture.
		let popup = !response.sense.senses_drag();
		if response.drag_started() || response.gained_focus() || (popup && response.clicked()) {
			self.0 += 1;
		}
		let picked = popup && response.changed() && !response.clicked();
		// The release is the drag's last frame, and can still edit.
		(response.dragged() || response.drag_stopped() || response.has_focus() || picked).then_some(self.0)
	}

	/// A gesture of its own.
	fn next(&mut self) -> u64 {
		self.0 += 1;
		self.0
	}
}

/// Where `layer`'s layers are, as an edit's label says it: in a scene, or
/// always on top.
fn place(collection: &Collection, layer: LayerId) -> String {
	match collection.layer_by_id(layer) {
		Some(Layer { scene: Some(scene) }) => format!("in scene `{scene}`"),
		Some(Layer { scene: None }) => "always on top".into(),
		None => "in a scene that is gone".into(),
	}
}

/// Build an edit labelled `label` with `build` and commit it.
fn edit(
	state: &mut State,
	label: impl Into<String>,
	gesture: Option<u64>,
	build: impl FnOnce(&mut Draft) -> Result<(), moq_scene::Error>,
) -> anyhow::Result<()> {
	let mut draft = state.collection().draft(label);
	build(&mut draft)?;
	state.commit(draft, gesture)
}

/// Put `item`, with what it shows, on the clipboard; what to say.
fn clip(ctx: &egui::Context, state: &State, item: &Item) -> anyhow::Result<String> {
	let dir = &state.sources.context().dir;
	let text = Clip::items(state.collection(), vec![item.clone()], dir).to_toml()?;
	ctx.copy_text(text);
	Ok(format!("copied `{}`", item.source))
}

impl Panels {
	/// The keyboard shortcuts, and the clipboard.
	fn shortcuts(&mut self, ctx: &egui::Context) {
		// Drain the window's paste notification even if another owner took
		// its text, so a paste cannot arrive in the workspace a frame late.
		let pasted = self.keyboard.as_ref().and_then(hotkeys::Keyboard::pasted);
		if self.input_owner.palette_key(ctx, self.palette.is_some()) {
			self.toggle_palette();
			return;
		}
		if !self.input_owner.workspace() {
			self.dropping.forget_paste();
			return;
		}
		if pasted == Some(hotkeys::Pasted::Asked) {
			self.dropping.paste_asked(ctx.pointer_latest_pos());
		}
		let pressed = pasted == Some(hotkeys::Pasted::Read);
		let text = ctx.input(|input| input.events.iter().any(|event| matches!(event, egui::Event::Paste(_))));
		let menu = self.dropping.menu_pasted(ctx, text);
		// Shift first, since the plain shortcut also matches with it held.
		let redo = ctx.input_mut(|input| {
			input.consume_key(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, egui::Key::Z)
				|| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Y)
		});
		if redo {
			self.redo();
		} else if ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Z)) {
			self.undo();
		}
		let (copy, paste) = ctx.input(|input| {
			let copy = input.events.iter().any(|event| matches!(event, egui::Event::Copy));
			let paste = input.events.iter().find_map(|event| match event {
				egui::Event::Paste(text) => Some(text.clone()),
				_ => None,
			});
			(copy, paste)
		});
		if copy {
			self.copy(ctx);
		}
		// At the pointer, or where a menu's Paste lands.
		let at = match menu {
			Some((at, _)) => at,
			None => ctx.pointer_latest_pos(),
		};
		let other = menu.is_some_and(|(_, other)| other);
		match paste {
			Some(text) => self.paste(&text, at),
			None if pressed || other => self.dropping.paste_clipboard(at),
			None => {}
		}
	}

	/// [Follow](Picked::follow) the selected layer, or let go of it, a drag,
	/// and a crop under way once Studio no longer edits it: an edit or an undo
	/// removed it, or a pad, a hotkey, or opening a scene off air took its
	/// scene away, so a paste, the inspector, and the picture never act on a
	/// scene the picture does not show. Called under every lock that uses one,
	/// since a take can land between two.
	fn follow_reloads(&mut self, state: &State) {
		let Some(picked) = self.selection else { return };
		let off_air = state.off_air().is_some();
		match picked.follow(state.collection(), self.edited(state), off_air) {
			Some(picked) => self.selection = Some(picked),
			None => self.deselect_item(),
		}
	}

	/// Undo the newest edit, keeping the selected layer while it is still
	/// there; a drag under way ends, as it moves from where the layer was.
	fn undo(&mut self) {
		self.drag = None;
		let result = self.engine.state.lock().unwrap().undo();
		self.report(result.map(|label| match label {
			Some(label) => format!("undid: {label}"),
			None => "nothing to undo".into(),
		}));
	}

	/// Redo the newest edit undone, as [`undo`](Self::undo) undoes one.
	fn redo(&mut self) {
		self.drag = None;
		let result = self.engine.state.lock().unwrap().redo();
		self.report(result.map(|label| match label {
			Some(label) => format!("redid: {label}"),
			None => "nothing to redo".into(),
		}));
	}

	fn report(&mut self, result: anyhow::Result<String>) {
		self.say(result.map_err(|err| format!("{err:#}")));
	}

	/// Show `message` for a while.
	fn say(&mut self, message: Result<String, String>) {
		self.message = Some((message, kio::clock::now()));
	}

	/// Report a failure that happened nowhere in particular; a success shows
	/// for itself.
	fn check(&mut self, result: anyhow::Result<()>) {
		if let Err(err) = result {
			self.report(Err(err));
		}
	}

	/// Show a failure at `spot`, or clear the last one there on a success.
	fn fail(&mut self, spot: Spot, result: anyhow::Result<()>) {
		self.faults.retain(|fault| fault.spot != spot);
		if let Err(err) = result {
			self.faults.push(Fault {
				spot,
				text: format!("{err:#}"),
				at: kio::clock::now(),
			});
		}
	}

	/// The failure showing at `spot`, if one does.
	fn fault(&self, spot: &Spot) -> Option<&str> {
		let now = kio::clock::now();
		let fault = self.faults.iter().rev().find(|fault| fault.spot == *spot)?;
		(now.saturating_duration_since(fault.at) < FAULT).then_some(fault.text.as_str())
	}

	/// Deselect the layer, and let go of any drag and crop under way.
	fn deselect_item(&mut self) {
		self.selection = None;
		self.drag = None;
		self.moving = None;
		self.cropping = false;
	}

	/// Select `picked`, leaving cropping and interacting with the last one.
	fn select(&mut self, picked: Option<Picked>) {
		if self.selection != picked {
			self.cropping = false;
		}
		self.selection = picked;
	}

	/// The layers Studio edits, and new sources go in: the scene open off
	/// air's, or else the scene on program's. The always-on-top layers over
	/// the program are [`LayerId::Top`].
	fn scene(&self, state: &State) -> Result<LayerId, String> {
		match self.edited(state) {
			Some(scene) => Ok(LayerId::Scene(scene)),
			None => Err("Take a scene to edit what it shows.".into()),
		}
	}

	/// The scene Studio edits: the one open off air, or else the one on
	/// program.
	fn edited(&self, state: &State) -> Option<SceneId> {
		state.off_air().or_else(|| state.compositor.program_scene())
	}

	/// Open `scene` for editing off air, on Studio.
	fn open_off_air(&mut self, scene: SceneId) -> anyhow::Result<()> {
		self.engine.state.lock().unwrap().open_off_air(scene)?;
		self.page = Page::Studio;
		Ok(())
	}

	/// Copy the selected layer, with what it shows, to the clipboard.
	fn copy(&mut self, ctx: &egui::Context) {
		let engine = self.engine.clone();
		let state = engine.state.lock().unwrap();
		self.follow_reloads(&state);
		let collection = state.collection();
		let item = self.selection.as_ref().and_then(|picked| picked.item(collection));
		let Some(item) = item.cloned() else {
			drop(state);
			self.report(Err(anyhow::anyhow!("select a layer to copy it")));
			return;
		};
		let result = clip(ctx, &state, &item);
		drop(state);
		self.report(result);
	}

	/// Paste layers into the selected layer's list, or the scene on program,
	/// or filters onto the selected layer; or files or a web address at `at`
	/// on screen, as if dropped there. Other text may name what the clipboard
	/// holds beside it, as macOS Finder names copied files, so the clipboard's
	/// files or picture are pasted instead.
	fn paste(&mut self, text: &str, at: Option<egui::Pos2>) {
		if let Some(arrivals) = drop::Arrival::of_text(text) {
			for arrival in arrivals {
				self.dropping.arrive(arrival, at);
			}
			return;
		}
		let Ok(clip) = Clip::from_toml(text) else {
			self.dropping.paste_clipboard(at);
			return;
		};
		let engine = self.engine.clone();
		let mut state = engine.state.lock().unwrap();
		self.follow_reloads(&state);
		// A failure with no layer to show it on is the toast's.
		let mut spot = None;
		let result = (|| match clip {
			Clip::Items(items) => {
				let into = match self.selection {
					Some(picked) => picked.layer,
					None => self.scene(&state).map_err(anyhow::Error::msg)?,
				};
				let dir = state.sources.context().dir.clone();
				let collection = state.collection();
				let layer = collection.layer_by_id(into).context("the scene is gone")?;
				let label = format!("Paste into {}", place(collection, into));
				edit(&mut state, label, None, |draft| draft.paste(&layer, &items, &dir))?;
				Ok(())
			}
			Clip::Filters(pasted) => {
				let picked = self.selection.context("select a layer to paste filters onto")?;
				let item = picked.item(state.collection()).context("the selected layer is gone")?;
				spot = Some(Spot::Layer(picked.layer, item.source.clone()));
				let selection = Selection::Item(picked);
				let mut filters = selection
					.filters(state.collection())
					.context("the layer has no picture to filter")?;
				filters.extend(pasted.filters);
				let what = selection.describe(state.collection());
				edit(&mut state, format!("Paste filters onto {what}"), None, |draft| {
					selection.set_filters(draft, filters)
				})
			}
		})();
		drop(state);
		match spot {
			Some(spot) => self.fail(spot, result),
			None => self.check(result),
		}
	}

	/// Let go of every page the picture passed input to.
	fn let_go(&mut self) {
		if self.interact.pages().next().is_none() {
			return;
		}
		let engine = self.engine.clone();
		let state = engine.state.lock().unwrap();
		self.rebind(&state.sources);
		deliver(&state.sources, self.interact.release());
	}

	/// Forget the pages `interact` holds that stopped or restarted, and note
	/// the page under each name it newly holds.
	fn rebind(&mut self, sources: &moq_scene::source::Sources) {
		let held: BTreeSet<String> = self.interact.pages().map(str::to_string).collect();
		self.bound.retain(|name, _| held.contains(name));
		for name in held {
			let current = sources.get(&name).and_then(Feed::page);
			match (self.bound.get(&name), current) {
				(Some(bound), Some(current)) if bound.same(current) => {}
				(None, Some(current)) => {
					self.bound.insert(name, current.clone());
				}
				_ => {
					self.interact.forget(&name);
					self.bound.remove(&name);
				}
			}
		}
	}
}

/// Packet counters are available even in intervals with no bytes to divide by.
fn uplink_loss(uplink: &health::Uplink) -> String {
	let packets = uplink.lost_packets.map(|count| match count {
		1 => "1 packet".into(),
		_ => format!("{count} packets"),
	});
	let bytes = uplink.loss.map(|loss| format!("{:.2}% of bytes", loss * 100.0));
	match (packets, bytes) {
		(Some(packets), Some(bytes)) => format!("{packets} · {bytes}"),
		(packets, bytes) => or_unknown(packets.or(bytes)),
	}
}

/// Each of `tracks`, under the source whose own it is when `sources`.
fn tracks_health(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, tracks: &[health::Track]) {
	// The grid uses last frame's widths. Leave room for a changing bitrate.
	let rate_width = ui
		.painter()
		.layout_no_wrap("99.9 Mb/s".into(), egui::TextStyle::Body.resolve(ui.style()), kit::TEXT)
		.size()
		.x;
	let grid = egui::Grid::new(id).min_col_width(rate_width).striped(true);
	grid.show(ui, |ui| {
		let headings = ["Track", "Granted", "Sent", "Frames"];
		for heading in headings {
			ui.strong(heading);
		}
		ui.end_row();
		for track in tracks {
			ui.label(&track.label).on_hover_text(&track.id);
			match track.enabled {
				false => ui
					.label("off")
					.on_hover_text("The grant cannot fund it, so viewers use another"),
				true => ui.label(or_unknown(track.granted.map(health::rate))),
			};
			ui.label(or_unknown(track.sent.map(health::rate)));
			ui.label(or_unknown(track.framerate.map(|framerate| format!("{framerate:.0}/s"))));
			ui.end_row();
		}
	});
}

/// A verdict's color: green while healthy, amber while degraded, red once
/// unhealthy, which is a failure.
fn color(verdict: Verdict) -> Color32 {
	match verdict {
		Verdict::Healthy => kit::OK,
		Verdict::Degraded => kit::CUE,
		Verdict::Unhealthy => kit::ERR,
		Verdict::Unknown => kit::DIM,
	}
}

fn verdict(ui: &mut Ui, verdict: Verdict) {
	let text = match verdict {
		Verdict::Unknown => "Unknown",
		Verdict::Healthy => "Healthy",
		Verdict::Degraded => "Degraded",
		Verdict::Unhealthy => "Unhealthy",
	};
	ui.add(kit::Pill::new(text).dot(color(verdict)));
}

fn or_unknown(value: Option<String>) -> String {
	value.unwrap_or_else(|| "-".into())
}

/// An edit a scene's pad makes to it.
enum SceneAction {
	Rename(String),
	/// Move it this many places along the strip.
	Move(isize),
	Remove,
	/// Make it the scene the panic key cuts to, or stop.
	Safe(bool),
	/// A new scene after it showing the same sources.
	Duplicate,
}

/// A strip of the mixer, which sends into audio scenes: a source's sound, or
/// an audio scene, each by name.
#[derive(Clone, Copy)]
enum Strip<'a> {
	Sound(&'a str),
	Scene(&'a str),
}

impl Strip<'_> {
	/// The strip as an edit's label names it.
	fn what(self) -> String {
		match self {
			Self::Sound(name) => format!("`{name}`"),
			Self::Scene(name) => format!("audio scene `{name}`"),
		}
	}

	/// What sending it into the audio scene `to`, or stopping, is called in
	/// the history.
	fn label(self, to: &str, on: bool) -> String {
		let what = self.what();
		match on {
			true => format!("Put {what} in `{to}`"),
			false => format!("Take {what} out of `{to}`"),
		}
	}

	/// Send it into the audio scene `to` of `scenes`, or stop; whether that
	/// changed them.
	fn send(self, scenes: &mut [moq_scene::AudioScene], to: &str, on: bool) -> bool {
		let Some(into) = scenes.iter_mut().find(|scene| scene.name == to) else {
			return false;
		};
		let (held, name) = match self {
			Self::Sound(name) => (&mut into.sounds, name),
			Self::Scene(name) => (&mut into.scenes, name),
		};
		match on {
			true => held.insert(name.to_string()),
			false => held.remove(name),
		}
	}
}

/// `scenes` with the one called `name` on program instead, and the edit's
/// label.
fn on_program(scenes: &[moq_scene::AudioScene], name: &str) -> (Vec<moq_scene::AudioScene>, String) {
	let mut next = scenes.to_vec();
	for scene in &mut next {
		scene.program = scene.name == name;
	}
	(next, format!("Put audio scene `{name}` on program"))
}

fn describe_filter(filter: &Filter) -> String {
	let name = filter_name(filter);
	match filter {
		Filter::Opacity { amount }
		| Filter::Brightness { amount }
		| Filter::Contrast { amount }
		| Filter::Saturate { amount }
		| Filter::Grayscale { amount }
		| Filter::Sepia { amount }
		| Filter::Invert { amount } => format!("{name} {:.0}%", amount * 100.0),
		Filter::HueRotate { degrees } => format!("{name} {degrees:.0}°"),
		Filter::Blur { radius } => format!("{name} {radius:.1} px"),
		_ => name.to_string(),
	}
}

fn filter_name(filter: &Filter) -> &'static str {
	match filter {
		Filter::Opacity { .. } => "opacity",
		Filter::Brightness { .. } => "brightness",
		Filter::Contrast { .. } => "contrast",
		Filter::Saturate { .. } => "saturation",
		Filter::Grayscale { .. } => "grayscale",
		Filter::Sepia { .. } => "sepia",
		Filter::Invert { .. } => "invert",
		Filter::HueRotate { .. } => "hue rotation",
		Filter::Blur { .. } => "blur",
		Filter::DropShadow { .. } => "drop shadow",
		Filter::ChromaKey { .. } => "chroma key",
	}
}

fn transition_name(transition: &Transition) -> &'static str {
	match transition {
		Transition::Fade { .. } => "fade",
		Transition::Slide { .. } => "slide",
		Transition::Wipe { .. } => "wipe",
	}
}

fn direction_name(direction: Direction) -> &'static str {
	match direction {
		Direction::Left => "left",
		Direction::Right => "right",
		Direction::Up => "up",
		Direction::Down => "down",
	}
}

/// A new filter of each kind, as the Add menu offers it: one that leaves the
/// picture as it is where the kind allows.
fn templates() -> [Filter; 11] {
	[
		Filter::Opacity { amount: 1.0 },
		Filter::Brightness { amount: 1.0 },
		Filter::Contrast { amount: 1.0 },
		Filter::Saturate { amount: 1.0 },
		Filter::Grayscale { amount: 0.0 },
		Filter::Sepia { amount: 0.0 },
		Filter::Invert { amount: 0.0 },
		Filter::HueRotate { degrees: 0.0 },
		Filter::Blur { radius: 4.0 },
		Filter::DropShadow {
			x: 4.0,
			y: 4.0,
			blur: 4.0,
			color: moq_scene::Rgba([0, 0, 0, 128]),
		},
		Filter::ChromaKey {
			color: moq_scene::Rgba([0, 255, 0, 255]),
			similarity: 0.4,
			smoothness: 0.08,
			spill: 0.1,
		},
	]
}

/// The gesture an edit through `response` belongs to, if it changed anything.
fn changed(response: &egui::Response, gestures: &mut Gestures) -> Option<Option<u64>> {
	let gesture = gestures.of(response);
	response.changed().then_some(gesture)
}

/// Edit `filter`'s settings; the gesture of the edit, if it made one.
fn filter_ui(ui: &mut Ui, filter: &mut Filter, gestures: &mut Gestures) -> Option<Option<u64>> {
	ui.label(filter_name(filter));
	let mut edits = Vec::new();
	let slider = |ui: &mut Ui, value: &mut f32, range| ui.add(egui::Slider::new(value, range));
	match filter {
		Filter::Opacity { amount }
		| Filter::Grayscale { amount }
		| Filter::Sepia { amount }
		| Filter::Invert { amount } => {
			edits.push(slider(ui, amount, 0.0..=1.0));
		}
		Filter::Brightness { amount } | Filter::Contrast { amount } | Filter::Saturate { amount } => {
			edits.push(slider(ui, amount, 0.0..=3.0));
		}
		Filter::HueRotate { degrees } => edits.push(ui.add(egui::Slider::new(degrees, -180.0..=180.0).suffix("°"))),
		Filter::Blur { radius } => {
			edits.push(ui.add(egui::Slider::new(radius, 0.0..=100.0).logarithmic(true).suffix(" px")));
		}
		Filter::DropShadow { x, y, blur, color } => {
			edits.push(ui.add(egui::DragValue::new(x).prefix("x ").suffix(" px")));
			edits.push(ui.add(egui::DragValue::new(y).prefix("y ").suffix(" px")));
			edits.push(ui.add(egui::Slider::new(blur, 0.0..=50.0).suffix(" px")));
			edits.push(color_ui(ui, color));
		}
		Filter::ChromaKey {
			color,
			similarity,
			smoothness,
			spill,
		} => {
			edits.push(color_ui(ui, color));
			for (label, value) in [("similarity", similarity), ("smoothness", smoothness), ("spill", spill)] {
				ui.weak(label);
				edits.push(slider(ui, value, 0.0..=1.0));
			}
		}
	}
	edits.iter().find_map(|response| changed(response, gestures))
}

/// Edit `color` with straight alpha.
fn color_ui(ui: &mut Ui, color: &mut moq_scene::Rgba) -> egui::Response {
	let [r, g, b, a] = color.0;
	let mut edited = Color32::from_rgba_unmultiplied(r, g, b, a);
	let response = egui::color_picker::color_edit_button_srgba(ui, &mut edited, egui::color_picker::Alpha::OnlyBlend);
	if response.changed() {
		*color = moq_scene::Rgba(edited.to_srgba_unmultiplied());
	}
	response
}

/// A source to add: its name, what it is, and the layers it joins if it
/// has a picture, where [`add::put`] puts it.
struct New {
	name: String,
	source: Source,
	layer: Option<LayerId>,
	/// Its picture's size, where the listing knew it.
	size: Option<[u32; 2]>,
}

/// Add `new`, placed among its layers if it has a picture and heard in the
/// audio scene on program if it has sound. Returns its name.
fn add(state: &mut State, new: New) -> anyhow::Result<String> {
	let New {
		name,
		source,
		layer,
		size,
	} = new;
	anyhow::ensure!(!name.is_empty(), "a source needs a name");
	anyhow::ensure!(
		!state.collection().sources.contains_key(&name),
		"there is already a source named `{name}`"
	);
	let heard = source.has_audio();
	let placed = layer.filter(|_| source.has_video()).map(|into| {
		let layer = state.collection().layer_by_id(into).context("the scene is gone")?;
		let picture = add::Picture {
			size,
			..add::Picture::of(&source)
		};
		let (index, item) = add::put(state, into, &name, picture);
		anyhow::Ok((layer, index, item))
	});
	let placed = placed.transpose()?;
	edit(state, format!("Add `{name}`"), None, |draft| {
		draft.set_source(&name, Some(source))?;
		if heard {
			draft.hear(&name)?;
		}
		if let Some((layer, index, item)) = placed {
			draft.insert_item(&layer, index, item)?;
		}
		Ok(())
	})?;
	Ok(name)
}

/// Hand each input to its page.
fn deliver(
	sources: &moq_scene::source::Sources,
	inputs: impl IntoIterator<Item = (String, moq_scene::browser::Input)>,
) {
	for (name, input) in inputs {
		if let Some(page) = sources.get(&name).and_then(|feed| feed.page()) {
			page.send(input);
		}
	}
}

/// A join link on screen.
struct Shown {
	name: String,
	invite: crate::guests::Invite,
	/// Or why the link cannot be one, so it can still be copied.
	qr: Result<egui::TextureHandle, String>,
	/// The room it joins. Weak, so a room the studio left is never kept, and
	/// another never takes its place in [`Self::joins`].
	room: std::sync::Weak<crate::guests::Room>,
}

impl Shown {
	/// Whether it joins `room`, rather than one the studio has left.
	fn joins(&self, room: &Arc<crate::guests::Room>) -> bool {
		std::ptr::eq(self.room.as_ptr(), Arc::as_ptr(room))
	}
}

/// `text` as a QR code, one texel per module, inside the quiet zone scanners need.
fn qr(ctx: &egui::Context, text: &str) -> Result<egui::TextureHandle, String> {
	const QUIET: i32 = 4;
	let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Low)
		.map_err(|err| format!("The join link is too long for a QR code ({err:?})"))?;
	let side = code.size() + 2 * QUIET;
	let pixels = (0..side)
		.flat_map(|y| (0..side).map(move |x| (x, y)))
		// Outside the code, which is the quiet zone, reads as light.
		.map(|(x, y)| match code.get_module(x - QUIET, y - QUIET) {
			true => Color32::BLACK,
			false => Color32::WHITE,
		})
		.collect();
	let image = egui::ColorImage::new([side as usize; 2], pixels);
	Ok(ctx.load_texture("join link", image, egui::TextureOptions::NEAREST))
}

/// When a join link stops working, from `now`.
fn expiry(expires: kio::clock::Wall, now: kio::clock::Wall) -> String {
	match expires.checked_duration_since(now) {
		Some(left) if !left.is_zero() => {
			// Whole minutes, rounded up, so a link never reads as expired early.
			let minutes = left.as_secs().div_ceil(60).max(1);
			let left = Duration::from_secs(minutes * 60);
			format!("expires in {}", moq_tokio::cli::Duration::from(left))
		}
		_ => "expired".into(),
	}
}

/// What each encoder of the video `id` names costs: the sizes it publishes,
/// or with `recording`, what the recording's own encoder costs.
fn renditions(
	ui: &mut Ui,
	id: impl std::hash::Hash + std::fmt::Debug,
	video: &crate::engine::VideoStats,
	recording: bool,
) {
	let count = |value: &std::sync::atomic::AtomicU64| value.load(Ordering::Relaxed);
	let millis = |value: &std::sync::atomic::AtomicU64| format!("{:.1} ms", count(value) as f64 / 1000.0);
	// Only the sizes published, since a small picture, or an encoder that
	// refused the half size, has the full size alone.
	let [canvas, half, record, _] = &video.renditions;
	let published = video.sizes.load(Ordering::Relaxed);
	let mut columns = match recording {
		true => vec![("Recording", record)],
		false => vec![("Full size", canvas)],
	};
	if !recording && published > 1 {
		columns.push(("Half size", half));
	}
	egui::Grid::new(("renditions", id, recording)).show(ui, |ui| {
		ui.strong("");
		for (heading, _) in &columns {
			ui.strong(*heading);
		}
		ui.end_row();
		let row = |ui: &mut Ui, label: &str, cell: &dyn Fn(&crate::engine::Load) -> String| {
			ui.label(label);
			for (_, load) in &columns {
				ui.label(cell(load));
			}
			ui.end_row();
		};
		row(ui, "Handed to the encoder", &|load| {
			format!("{} frames, last {}", count(&load.copied), millis(&load.copy_us))
		});
		let zero_copy = video.zero_copy.load(Ordering::Relaxed);
		row(ui, "Read back to the CPU", &|load| match zero_copy {
			true => "none; the encoder reads the GPU".to_string(),
			false => format!("{} frames", count(&load.read_back)),
		});
		row(ui, "Dropped", &|load| format!("{} frames", count(&load.dropped)));
		row(ui, "Encoded", &|load| {
			format!("{} frames, last {}", count(&load.encoded), millis(&load.encode_us))
		});
	});
	let off = match recording {
		true => record.error().map(|error| format!("recording encoder off: {error}")),
		false => half.error().map(|error| format!("half size off: {error}")),
	};
	if let Some(off) = off {
		ui.colored_label(ui.visuals().warn_fg_color, off);
	}
}

/// Show the live ladder's shared full-size encoder beside its independent half
/// size encoder. The full-size load lives in the private recording stats.
fn live_renditions(
	ui: &mut Ui,
	id: impl std::hash::Hash + std::fmt::Debug,
	full: &crate::engine::VideoStats,
	half: &crate::engine::VideoStats,
) {
	let count = |value: &std::sync::atomic::AtomicU64| value.load(Ordering::Relaxed);
	let millis = |value: &std::sync::atomic::AtomicU64| format!("{:.1} ms", count(value) as f64 / 1000.0);
	let mut columns = vec![("Full size", &full.renditions[2])];
	if half.sizes.load(Ordering::Relaxed) > 0 {
		columns.push(("Half size", &half.renditions[1]));
	}
	egui::Grid::new(("live-renditions", id)).show(ui, |ui| {
		ui.strong("");
		for (heading, _) in &columns {
			ui.strong(*heading);
		}
		ui.end_row();
		let row = |ui: &mut Ui, label: &str, cell: &dyn Fn(&crate::engine::Load) -> String| {
			ui.label(label);
			for (_, load) in &columns {
				ui.label(cell(load));
			}
			ui.end_row();
		};
		row(ui, "Handed to the encoder", &|load| {
			format!("{} frames, last {}", count(&load.copied), millis(&load.copy_us))
		});
		let zero_copy = full.zero_copy.load(Ordering::Relaxed);
		row(ui, "Read back to the CPU", &|load| match zero_copy {
			true => "none; the encoder reads the GPU".to_string(),
			false => format!("{} frames", count(&load.read_back)),
		});
		row(ui, "Dropped", &|load| format!("{} frames", count(&load.dropped)));
		row(ui, "Encoded", &|load| {
			format!("{} frames, last {}", count(&load.encoded), millis(&load.encode_us))
		});
	});
	if let Some(error) = half.renditions[1].error() {
		ui.colored_label(ui.visuals().warn_fg_color, format!("half size off: {error}"));
	}
}

/// Draw `texture` as large as fits, keeping the canvas's shape.
fn picture(ui: &mut Ui, texture: egui::TextureId, canvas: Canvas, sense: egui::Sense) -> egui::Response {
	let available = ui.available_size();
	let aspect = canvas.width as f32 / canvas.height as f32;
	let mut size = egui::vec2(available.x, available.x / aspect);
	if size.y > available.y {
		size = egui::vec2(available.y * aspect, available.y);
	}
	ui.vertical_centered(|ui| ui.add(egui::Image::new((texture, size)).sense(sense)))
		.inner
}

/// How the live picture snaps a dragged item, kept in this user's settings.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Snapping {
	on: bool,
	/// Whether the grid is drawn and snapped to.
	grid: bool,
	/// The grid's spacing in canvas pixels.
	spacing: u32,
}

impl Default for Snapping {
	fn default() -> Self {
		Self {
			on: true,
			grid: false,
			spacing: 40,
		}
	}
}

/// A layer a drag on the Studio page's picture holds.
struct Drag {
	picked: Picked,
	grab: Grab,
	/// The layer's rect and crop, and where the pointer was in canvas
	/// pixels, when the drag started. Each frame drags from these, so snaps
	/// never accumulate.
	rect: Rect,
	crop: Crop,
	origin: [f32; 2],
	/// Whether the item's source draws a picture of its own shape, which a
	/// resize keeps unless Shift is held.
	fixed: bool,
	/// Kept from the start, since the frame that releases the drag no longer
	/// reports it but still moves the item.
	gesture: Option<u64>,
	/// The snapped rect, its guides, and its spacing, unless snapping is off.
	hints: Option<snap::Snapped>,
}

/// How far, in points on screen, the pointer reaches to an edge or a line.
const REACH: f32 = 8.0;

/// Where the visible layers of `scene` and the always-on-top ones show
/// excluding `dragged`. A layer dragged in an
/// off-air scene still snaps to the always-on-top ones because its off-air stage
/// draws them as the program will.
fn others(state: &State, scene: Option<SceneId>, dragged: Id, format: Format) -> Vec<Rect> {
	let layers = scene.map(LayerId::Scene).into_iter().chain([LayerId::Top]);
	let items = layers.flat_map(|layer| portrayed(state.collection(), layer, format));
	let others = items.filter(|item| item.visible && item.id != dragged);
	others.map(|item| item.rect).collect()
}

/// `layer`'s layers at rest as `format`'s picture draws them, in order: each
/// at its place there, and hidden unless shown there.
fn portrayed(collection: &Collection, layer: LayerId, format: Format) -> Vec<Item> {
	let items = collection.items_by_id(layer).unwrap_or_default().iter();
	items.map(|item| collection.portrayed(item, format)).collect()
}

/// Whether `source` draws a picture of its own shape, as a camera, a screen,
/// an image, or a video does, rather than filling any shape.
fn fixed_shape(source: Option<&Source>) -> bool {
	matches!(
		source,
		Some(
			Source::Camera { .. }
				| Source::Display { .. }
				| Source::Window { .. }
				| Source::PickedDisplay
				| Source::PickedWindow
				| Source::Image { .. }
				| Source::Media { .. }
				| Source::Broadcast { .. }
		)
	)
}

fn cursor(grab: Grab) -> egui::CursorIcon {
	use snap::Side::{End, Start};
	match grab {
		Grab::Resize { x: Some(_), y: None } => egui::CursorIcon::ResizeHorizontal,
		Grab::Resize { x: None, y: Some(_) } => egui::CursorIcon::ResizeVertical,
		Grab::Resize {
			x: Some(Start),
			y: Some(Start),
		}
		| Grab::Resize {
			x: Some(End),
			y: Some(End),
		} => egui::CursorIcon::ResizeNwSe,
		Grab::Resize { x: Some(_), y: Some(_) } => egui::CursorIcon::ResizeNeSw,
		Grab::Move | Grab::Resize { x: None, y: None } => egui::CursorIcon::Move,
	}
}

/// The live picture on screen, mapping canvas pixels to points.
struct View {
	rect: egui::Rect,
	/// Canvas pixels per point.
	scale: f32,
}

impl View {
	fn new(rect: egui::Rect, canvas: Canvas) -> Self {
		Self {
			rect,
			scale: canvas.width as f32 / rect.width(),
		}
	}

	/// The canvas position under `pos`.
	fn point(&self, pos: egui::Pos2) -> [f32; 2] {
		let offset = (pos - self.rect.min) * self.scale;
		[offset.x, offset.y]
	}

	/// A distance on screen, in canvas pixels.
	fn canvas(&self, points: f32) -> f32 {
		points * self.scale
	}

	fn pos(&self, x: f32, y: f32) -> egui::Pos2 {
		self.rect.min + egui::vec2(x, y) / self.scale
	}

	fn screen(&self, rect: &Rect) -> egui::Rect {
		egui::Rect::from_two_pos(
			self.pos(rect.x, rect.y),
			self.pos(rect.x + rect.width, rect.y + rect.height),
		)
	}

	/// The line at `at` on `axis`, from `from` to `to` across it.
	fn line(&self, axis: snap::Axis, at: f32, from: f32, to: f32) -> [egui::Pos2; 2] {
		match axis {
			snap::Axis::X => [self.pos(at, from), self.pos(at, to)],
			snap::Axis::Y => [self.pos(from, at), self.pos(to, at)],
		}
	}

	fn grid(&self, painter: &egui::Painter, spacing: f32) {
		// Any finer on screen, the grid is a wash.
		if spacing / self.scale < 4.0 {
			return;
		}
		let stroke = egui::Stroke::new(1.0, Color32::from_white_alpha(32));
		let size = self.rect.size() * self.scale;
		for (axis, length, across) in [(snap::Axis::X, size.x, size.y), (snap::Axis::Y, size.y, size.x)] {
			let mut at = spacing;
			while at < length {
				painter.line_segment(self.line(axis, at, 0.0, across), stroke);
				at += spacing;
			}
		}
	}

	/// An outline with a handle at each corner and edge: squares that
	/// resize, or bars that crop while `cropping`.
	fn selected(&self, painter: &egui::Painter, rect: &Rect, color: Color32, cropping: bool) {
		let rect = self.screen(rect);
		painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.5, color), egui::StrokeKind::Outside);
		for x in [rect.left(), rect.center().x, rect.right()] {
			for y in [rect.top(), rect.center().y, rect.bottom()] {
				if (x, y) == (rect.center().x, rect.center().y) {
					continue;
				}
				let size = match (cropping, x == rect.center().x, y == rect.center().y) {
					(false, _, _) => egui::Vec2::splat(7.0),
					(true, true, _) => egui::vec2(16.0, 4.0),
					(true, _, true) => egui::vec2(4.0, 16.0),
					(true, _, _) => egui::Vec2::splat(9.0),
				};
				let handle = egui::Rect::from_center_size(egui::pos2(x, y), size);
				let edge = egui::Stroke::new(1.0, Color32::WHITE);
				painter.rect(handle, 1.0, color, edge, egui::StrokeKind::Outside);
				// Painted, not a widget: the picture takes the drag. Named in the
				// tree so a screen reader, or `--control`, can find it.
				let side = |at: f32, low: f32, high: f32, names: [&'static str; 2]| match at {
					_ if at == low => Some(names[0]),
					_ if at == high => Some(names[1]),
					_ => None,
				};
				let place = [
					side(y, rect.top(), rect.bottom(), ["top", "bottom"]),
					side(x, rect.left(), rect.right(), ["left", "right"]),
				];
				let place: Vec<&str> = place.into_iter().flatten().collect();
				let verb = if cropping { "Crop" } else { "Resize" };
				let name = format!("{verb} the layer from the {}", place.join(" "));
				painter
					.ctx()
					.accesskit_node_builder(egui::Id::new(("handle", verb, &name)), |node| {
						node.set_label(name.as_str());
						node.set_bounds(egui::accesskit::Rect {
							x0: handle.min.x.into(),
							y0: handle.min.y.into(),
							x1: handle.max.x.into(),
							y1: handle.max.y.into(),
						});
					});
			}
		}
	}

	/// While cropping a layer at `rect` showing `crop` of its picture, where
	/// the whole picture would be, dashed, so a drag can bring it back.
	fn whole(&self, painter: &egui::Painter, rect: &Rect, crop: &Crop) {
		let (wide, tall) = (1.0 - crop.left - crop.right, 1.0 - crop.top - crop.bottom);
		if wide <= 0.0 || tall <= 0.0 {
			return;
		}
		let (width, height) = (rect.width / wide, rect.height / tall);
		let whole = Rect {
			x: rect.x - crop.left * width,
			y: rect.y - crop.top * height,
			width,
			height,
		};
		let stroke = egui::Stroke::new(1.0, Color32::from_white_alpha(120));
		let outline = self.screen(&whole);
		let corners = [
			outline.left_top(),
			outline.right_top(),
			outline.right_bottom(),
			outline.left_bottom(),
			outline.left_top(),
		];
		for side in corners.windows(2) {
			painter.extend(egui::Shape::dashed_line(side, stroke, 4.0, 4.0));
		}
	}

	fn hovered(&self, painter: &egui::Painter, rect: &Rect, color: Color32) {
		let stroke = egui::Stroke::new(1.0, color.gamma_multiply(0.6));
		painter.rect_stroke(self.screen(rect), 0.0, stroke, egui::StrokeKind::Outside);
	}

	/// The guides the dragged item lines up on, and the equal spaces beside it.
	fn hints(&self, painter: &egui::Painter, snapped: &snap::Snapped) {
		let stroke = egui::Stroke::new(1.0, GUIDE);
		for guide in &snapped.guides {
			painter.line_segment(self.line(guide.axis, guide.at, guide.from, guide.to), stroke);
		}
		for gap in &snapped.gaps {
			// A gap along X is a horizontal span: a line at its `at` on Y.
			let (across, tick) = match gap.axis {
				snap::Axis::X => (snap::Axis::Y, egui::vec2(0.0, 4.0)),
				snap::Axis::Y => (snap::Axis::X, egui::vec2(4.0, 0.0)),
			};
			let [start, end] = self.line(across, gap.at, gap.start, gap.end);
			painter.line_segment([start, end], stroke);
			for pos in [start, end] {
				painter.line_segment([pos - tick, pos + tick], stroke);
			}
		}
	}
}

/// Smart guides and spacing hints, bright enough to read over any picture.
const GUIDE: Color32 = Color32::from_rgb(0xff, 0x3d, 0xf0);

fn describe(source: &Source) -> String {
	let or_default = |id: &Option<String>| id.clone().unwrap_or_else(|| "default".into());
	match source {
		Source::Camera { id } => format!("camera: {}", or_default(id)),
		Source::Display { id } => format!("display: {}", or_default(id)),
		Source::Window { id } => format!("window: {id}"),
		Source::PickedDisplay => "display: picked".into(),
		Source::PickedWindow => "window: picked".into(),
		Source::Microphone { id } => format!("microphone: {}", or_default(id)),
		Source::SystemAudio => "system audio".into(),
		Source::Image { path } => format!("image: {}", path.display()),
		Source::Media { path, looping, .. } => {
			let ending = if *looping { "looping" } else { "once" };
			format!("media: {} ({ending})", path.display())
		}
		Source::Color { color } => format!("color: {color}"),
		Source::Broadcast { path } => format!("broadcast: {path}"),
		Source::Browser { url, width, height } => format!("browser: {url} ({width}x{height})"),
		Source::Text(text) => format!("text: {}", text.text),
		Source::Scene { scene } => format!("scene: {scene}"),
	}
}

/// The quietest gain the slider offers, which it treats as silence.
const MUTE_DB: f32 = -60.0;

/// Where every page's meters turn from healthy to hot, in dB below full
/// scale: broadcast's usual alignment level.
const HOT_DB: f32 = -18.0;

fn decibels(gain: f32) -> f32 {
	if gain <= 0.0 {
		MUTE_DB
	} else {
		(20.0 * gain.log10()).max(MUTE_DB)
	}
}

/// The linear gain of `db` decibels, silence at or below [`MUTE_DB`].
fn gain(db: f32) -> f32 {
	if db <= MUTE_DB { 0.0 } else { 10f32.powf(db / 20.0) }
}

/// A field for a gain in decibels, `-inf` at [`MUTE_DB`], that drags or
/// takes an exact level typed.
fn gain_field(db: &mut f32) -> egui::DragValue<'_> {
	egui::DragValue::new(db)
		.range(MUTE_DB..=12.0)
		// A scene file may hold more boost; showing it must not cut it.
		.clamp_existing_to_range(false)
		.speed(0.1)
		.custom_formatter(|db, _| match db <= f64::from(MUTE_DB) {
			true => "-inf".to_string(),
			false => format!("{db:+.1}"),
		})
		.custom_parser(|text| match text.trim() {
			"-inf" => Some(f64::from(MUTE_DB)),
			text => text.parse().ok(),
		})
}

/// The capture devices this machine has, listed in the background.
#[derive(Default)]
struct Devices {
	listing: Option<Listing>,
	pending: Option<std::sync::mpsc::Receiver<Listing>>,
	/// Whether to list again once the listing under way arrives, asked for
	/// while it ran, so a camera plugged in since shows.
	again: bool,
	/// A listing a test seeded, which [`Self::start`] keeps.
	fixed: bool,
	/// Whether a test-seeded listing should use Wayland's system picker.
	system_picker: bool,
	/// Whether the user had macOS asked for Screen Recording since launch.
	asked: bool,
}

impl Devices {
	/// Whether screens and windows are picked in the system's picker here,
	/// honoring the fixture when a test seeds one.
	fn system(&self) -> bool {
		if self.fixed {
			self.system_picker
		} else {
			devices::system_picker()
		}
	}

	/// The button that gets back `privacy`, and why it is needed, while macOS
	/// withholds it.
	fn blocked(&self, privacy: Privacy) -> Option<(&'static str, &'static str)> {
		let blocked = self.listing.as_ref()?.blocked.contains(&privacy);
		blocked.then(|| privacy.remedy(self.asked))
	}

	/// Do what [`Self::blocked`]'s button says: have macOS ask for Screen
	/// Recording and list afresh with its answer, or open `privacy`'s pane in
	/// System Settings.
	fn unblock(&mut self, runtime: &tokio::runtime::Handle, privacy: Privacy) -> anyhow::Result<()> {
		if privacy == Privacy::Screen && !self.asked {
			self.asked = true;
			self.start(runtime, true);
			return Ok(());
		}
		crate::open::open(std::path::Path::new(&privacy.pane()))
	}

	/// List afresh as the window comes back to the front once what macOS
	/// withholds has changed, as the user answers its prompt or changes System
	/// Settings.
	fn refocus(&mut self, ctx: &egui::Context, runtime: &tokio::runtime::Handle) {
		let focused = ctx.input(|input| input.events.contains(&egui::Event::WindowFocused(true)));
		if focused && self.stale(&devices::blocked()) {
			self.renew(runtime);
		}
	}

	/// Whether the listing kept is from when macOS withheld something other
	/// than `blocked`.
	fn stale(&self, blocked: &[Privacy]) -> bool {
		self.listing.as_ref().is_some_and(|listing| listing.blocked != blocked)
	}

	/// List on a thread, first having macOS `ask` for Screen Recording.
	fn refresh(&mut self, runtime: &tokio::runtime::Handle, ask: bool) -> std::io::Result<()> {
		let (send, recv) = std::sync::mpsc::channel();
		// The capture backends' listing futures are `!Send` on macOS, as their
		// capture futures are (which is why each device gets its own thread),
		// so poll the listing on a thread rather than spawn it. Not the runtime's
		// blocking pool, which dropping the runtime waits out, so a listing stuck
		// on a permission prompt cannot hold the studio open once it closes.
		let handle = runtime.clone();
		std::thread::Builder::new().name("devices".into()).spawn(move || {
			if ask {
				devices::ask_for_screen();
			}
			let _ = send.send(handle.block_on(devices::list()));
		})?;
		self.pending = Some(recv);
		Ok(())
	}

	fn poll(&mut self, runtime: &tokio::runtime::Handle) {
		if let Some(listing) = self.pending.as_ref().and_then(|pending| pending.try_recv().ok()) {
			self.listing = Some(listing);
			self.pending = None;
			if std::mem::take(&mut self.again) {
				self.renew(runtime);
			}
		}
	}

	/// List unless a listing is kept or under way, as the first one does.
	fn list(&mut self, runtime: &tokio::runtime::Handle) {
		if self.listing.is_none() && self.pending.is_none() {
			self.renew(runtime);
		}
	}

	/// List afresh, or once the listing under way arrives.
	fn renew(&mut self, runtime: &tokio::runtime::Handle) {
		self.poll(runtime);
		if self.pending.is_some() {
			self.again = true;
			return;
		}
		self.start(runtime, false);
	}

	/// List afresh in place of any listing under way, first having macOS `ask`
	/// for Screen Recording, reporting why it cannot start as the failure of
	/// every kind.
	fn start(&mut self, runtime: &tokio::runtime::Handle, ask: bool) {
		if self.fixed {
			return;
		}
		if let Err(err) = self.refresh(runtime, ask) {
			let failed = || Err(devices::Error::retryable(format!("cannot list devices: {err}")));
			self.listing = Some(Listing {
				cameras: failed(),
				displays: failed(),
				windows: failed(),
				audio: failed(),
				blocked: Vec::new(),
			});
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A listing of a Mac withholding `blocked`, kept as a test's own.
	fn withholding(blocked: Vec<Privacy>) -> Devices {
		let withheld = || Err(devices::Error::retryable("withheld"));
		Devices {
			listing: Some(Listing {
				cameras: Ok(Vec::new()),
				displays: withheld(),
				windows: withheld(),
				audio: Ok(Vec::new()),
				blocked,
			}),
			fixed: true,
			..Devices::default()
		}
	}

	/// Nothing asks macOS for Screen Recording until the button is pressed,
	/// after which it leads to System Settings, and what is not withheld has
	/// no button.
	#[test]
	fn screen_recording_is_asked_for_once_on_a_press() {
		let runtime = tokio::runtime::Runtime::new().unwrap();
		let mut devices = withholding(vec![Privacy::Screen]);
		assert!(!devices.asked);
		assert_eq!(devices.blocked(Privacy::Camera), None);
		assert_eq!(devices.blocked(Privacy::Screen), Some(Privacy::Screen.remedy(false)));
		devices.unblock(runtime.handle(), Privacy::Screen).unwrap();
		assert!(devices.asked);
		assert_eq!(devices.blocked(Privacy::Screen), Some(Privacy::Screen.remedy(true)));
	}

	/// A first refusal, of what was not withheld as the devices were listed,
	/// outdates the listing as much as an allowance does.
	#[test]
	fn an_answer_to_macos_outdates_the_listing() {
		let screen = withholding(vec![Privacy::Screen]);
		assert!(!screen.stale(&[Privacy::Screen]));
		assert!(screen.stale(&[]));
		assert!(withholding(Vec::new()).stale(&[Privacy::Microphone]));
		assert!(!Devices::default().stale(&[Privacy::Screen]), "nothing is listed yet");
	}

	/// The gain field shows a boost past its range without cutting it, and
	/// takes an exact level, so a sound can go back to exactly 0 dB.
	#[test]
	fn a_typed_gain_is_exact() {
		use egui::accesskit::Role;
		use egui_kittest::kittest::Queryable;

		// The kit's faces take effect a frame after they are installed.
		let mut harness = egui_kittest::Harness::new_ui_state(
			|ui, (held, ready): &mut (f32, bool)| {
				if !std::mem::replace(ready, true) {
					kit::install(ui.ctx());
					return;
				}
				let mut db = decibels(*held);
				if ui.add(kit::Number::new(gain_field(&mut db)).unit("dB")).changed() {
					*held = gain(db);
				}
			},
			(10.0, false),
		);
		harness.run();
		assert_eq!(harness.state().0, 10.0, "showing +20 dB changed it");
		harness.get_all_by_role(Role::SpinButton).next().unwrap().click();
		harness.run();
		harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
		harness.get_all_by_role(Role::SpinButton).next().unwrap().type_text("0");
		harness.key_press(egui::Key::Enter);
		harness.run();
		assert_eq!(harness.state().0, 1.0);
	}

	/// Every edit a slider drag makes, the one its release makes included,
	/// is one gesture, so it undoes as one.
	#[test]
	fn a_drag_and_its_release_are_one_gesture() {
		use egui::accesskit::Role;
		use egui_kittest::kittest::Queryable;

		// The value, the gestures of the edits made, and the gesture counter.
		let mut harness = egui_kittest::Harness::new_ui_state(
			|ui, (value, edits, gestures): &mut (f32, Vec<Option<u64>>, Gestures)| {
				let response = ui.add(kit::Slider::new(value).width(214.0));
				if let Some(gesture) = changed(&response, gestures) {
					edits.push(gesture);
				}
			},
			(0.0, Vec::new(), Gestures::default()),
		);
		let rect = harness.get_by_role(Role::Slider).rect();
		let at = |fraction| egui::pos2(egui::lerp(rect.x_range(), fraction), rect.center().y);
		harness.drag_at(at(0.75));
		harness.run();
		harness.hover_at(at(0.5));
		harness.run();
		harness.hover_at(at(0.4));
		harness.drop_at(at(0.25));
		harness.run();
		let (value, edits, _) = harness.state();
		assert!((value - 0.25).abs() < 0.05, "{value}");
		assert!(edits.len() >= 2, "{edits:?}");
		assert!(
			edits[0].is_some() && edits.iter().all(|edit| *edit == edits[0]),
			"{edits:?}"
		);
	}

	/// While the show goes out in both, placing a layer in the landscape
	/// picture leaves where the portrait picture draws it, even fitted there
	/// without a place of its own; a layer shown only in landscape takes no
	/// portrait place.
	#[test]
	fn a_landscape_edit_leaves_the_portrait_picture_alone() {
		let mut collection = Collection::new();
		collection.portrait = true;
		let color = moq_scene::Rgba([255, 255, 255, 255]);
		collection.sources.insert("logo".into(), Source::Color { color });
		let rect = |x| Rect {
			x,
			y: 40.0,
			width: 320.0,
			height: 180.0,
		};
		collection.scenes[0].items = vec![
			Item::new("logo", rect(40.0)),
			Item {
				format: Some(Format::Landscape),
				..Item::new("logo", rect(40.0))
			},
		];
		collection.validate().unwrap();
		let scene = &collection.scenes[0];
		let picked = |index: usize| Picked {
			layer: LayerId::Scene(scene.id),
			item: scene.items[index].id,
		};
		let fitted = collection.placement(&collection.scenes[0].items[0], Format::Portrait);
		let moved = picked(0).placed(&collection, Format::Landscape, rect(400.0), Crop::default());
		let moved = moved.unwrap();
		assert_eq!(moved.rect, rect(400.0));
		assert_eq!(moved.portrait, Some(fitted), "kept where it was fitted");
		let only = picked(1).placed(&collection, Format::Landscape, rect(400.0), Crop::default());
		assert_eq!(only.unwrap().portrait, None);

		// Placed in portrait, its landscape place stays.
		let tall = picked(0).placed(&collection, Format::Portrait, rect(0.0), Crop::default());
		let tall = tall.unwrap();
		assert_eq!(
			(tall.rect, tall.portrait.map(|placed| placed.rect)),
			(rect(40.0), Some(rect(0.0)))
		);
	}

	/// The selected layer stays the one selected as layers are reordered,
	/// added, and removed around it, its scene is moved and renamed, it goes
	/// always on top and back, and any of that is undone and redone; it is let
	/// go of only while it is not there, or not drawn where Studio edits.
	#[test]
	fn a_selection_follows_its_layer() {
		let mut collection = Collection::new();
		for name in ["cam", "logo", "chat"] {
			let color = moq_scene::Rgba([255, 255, 255, 255]);
			collection.sources.insert(name.into(), Source::Color { color });
		}
		let fill = Rect::fill(&collection.canvas);
		collection.scenes[0].items = ["cam", "logo", "chat"].map(|name| Item::new(name, fill)).into();
		collection.scenes.push(Scene::new("Other"));
		let scene = collection.scenes[0].id;
		let picked = Picked {
			layer: LayerId::Scene(scene),
			item: collection.scenes[0].items[1].id,
		};
		let mut history = moq_scene::History::new();
		let mut at = vec![picked.at(&collection)];
		let mut edit = |collection: &mut Collection, build: &dyn Fn(&mut Draft) -> Result<(), moq_scene::Error>| {
			let mut draft = collection.draft("Edit");
			build(&mut draft).unwrap();
			let edit = draft.finish().unwrap();
			collection.apply(&edit).unwrap();
			history.record(edit, None);
			let followed = picked.follow(collection, Some(scene), false);
			at.push(followed.and_then(|picked| picked.at(collection)));
			at.last().unwrap().clone()
		};
		let main = Layer::scene("Scene");
		let moved = edit(&mut collection, &|draft| draft.move_item(&main, 0, 2));
		assert_eq!(moved, Some((main.clone(), 0)), "the one behind went in front");
		let moved = edit(&mut collection, &|draft| {
			draft.insert_item(&main, 0, Item::new("logo", fill))
		});
		assert_eq!(moved, Some((main.clone(), 1)), "its twin went behind it");
		let moved = edit(&mut collection, &|draft| draft.remove_item(&main, 0).map(drop));
		assert_eq!(moved, Some((main.clone(), 0)), "and was removed");
		// The other scene takes the name its own gives up.
		let moved = edit(&mut collection, &|draft| {
			draft.rename_scene(0, "Renamed")?;
			draft.rename_scene(1, "Scene")?;
			draft.move_scene(0, 1)
		});
		assert_eq!(moved, Some((Layer::scene("Renamed"), 0)));
		let item = Item {
			crop: Crop {
				left: 0.5,
				..Crop::default()
			},
			..picked.item(&collection).unwrap().clone()
		};
		edit(&mut collection, &|draft| picked.set(draft, item.clone()));
		assert_eq!(collection.scenes[1].items[0].crop.left, 0.5, "an edit reaches it");
		let renamed = Layer::scene("Renamed");
		let moved = edit(&mut collection, &|draft| {
			let item = draft.remove_item(&renamed, 0)?;
			draft.insert_item(&Layer::top(), 0, item)
		});
		assert_eq!(moved, Some((Layer::top(), 0)));
		assert_eq!(picked.follow(&collection, Some(scene), true), None, "drawn on program");
		let gone = edit(&mut collection, &|draft| draft.remove_item(&Layer::top(), 0).map(drop));
		assert_eq!(gone, None);

		// Back to the start and forward again, one at a time and in jumps.
		let last = at.len() - 1;
		for position in (0..=last).rev().chain(0..=last).chain([2, 5, 0, last, 1]) {
			history.seek(&mut collection, position).unwrap();
			let followed = picked.follow(&collection, Some(scene), false);
			let now = followed.and_then(|picked| picked.at(&collection));
			assert_eq!(now, at[position], "after {position}");
		}
		let other = collection.scene_id("Other");
		assert_eq!(
			picked.follow(&collection, other, false),
			None,
			"another scene is edited"
		);
	}

	/// A duplicated scene is laid out as the original in both formats, in
	/// layers of its own, but is none of the scenes there is one of at most.
	#[test]
	fn a_duplicated_scene_keeps_its_layout() {
		let rect = |x| Rect {
			x,
			y: 0.0,
			width: 100.0,
			height: 100.0,
		};
		let layer = Item {
			portrait: Some(Placement {
				rect: rect(20.0),
				crop: Crop::default(),
			}),
			..Item::new("cam", rect(40.0))
		};
		let scene = moq_scene::Scene {
			recorded: true,
			safe: true,
			items: vec![layer],
			..moq_scene::Scene::new("Interview")
		};
		let copy = build::scene_copy(&scene, "Interview copy".into());
		assert_eq!(copy.name, "Interview copy");
		assert_eq!(copy.items, scene.items, "at the same places in each picture");
		assert_ne!(copy.id, scene.id);
		assert_ne!(copy.items[0].id, scene.items[0].id);
		assert!(!copy.recorded && !copy.safe);
	}
}
