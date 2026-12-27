//! Named views of the window, rendered to PNG with no display: `just shots`.
//!
//! Each view is a test that opens the show in `shots/show.toml` on a fresh
//! engine and draws one state of the window through egui_kittest, on the GPU
//! the compositor uses. A still view draws the same picture every time, which
//! its test checks by drawing it twice; a live one shows something that moves,
//! such as an encoder's timings. Tests that go live also use this GPU.
//! Off-air interactions run in `ui_tests` on wgpu's CPU-only no-op backend.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use eframe::egui_wgpu;
use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable, by};
use moq_scene::Source;
use moq_scene::source::Status;

use crate::mods::Mod;
use crate::ui::{AddKind, MixView, Page, Setting, Side};
use crate::{App, Window, autosave, devices, engine, hotkeys, recent, show, stream};

/// The window's size, the mock-ups'.
pub(crate) const SIZE: egui::Vec2 = egui::vec2(1440.0, 900.0);

/// A window snapped to half of a 1440x900 screen, as the compact mock-up's.
pub(crate) const HALF: egui::Vec2 = egui::vec2(711.0, 872.0);

/// A window whose picture leaves little room under the quick start's cards.
pub(crate) const COMPACT: egui::Vec2 = egui::vec2(750.0, 600.0);

/// The longest a view waits for its sources and pictures to settle.
pub(crate) const SETTLE: Duration = Duration::from_secs(20);

/// What a view opens.
enum Open {
	/// The studio on the show in `shots/<show>`, in a window `size` large,
	/// turned to `view`, with a relay of its own to go live on if `relay`.
	Studio {
		view: View,
		size: egui::Vec2,
		show: &'static str,
		relay: bool,
	},
	/// The kit's gallery, with a sheet open over it or not.
	Kit { sheet: bool, scale: f32 },
	/// The page a show opens from, waiting for another studio to close it.
	Held,
	/// The fatal error screen shown when a named show cannot open.
	Failed { error: &'static str },
}

/// Where a view turns the studio.
enum View {
	Page(Page),
	/// Studio on a new show, as the first launch opens it: one empty scene,
	/// with its available Quick Start cards.
	FirstLaunch,
	/// The system picker is ready while the cameras are still being listed.
	FirstLaunchWayland,
	/// Studio on a new show whose camera and screen listings failed.
	FirstLaunchFailed,
	/// The first launch on a Mac that has not allowed Screen Recording, after
	/// its card `asked` for it or before.
	FirstLaunchWithheld {
		asked: bool,
	},
	/// The first launch after a file no source shows was picked: its refusal
	/// under the cards.
	Refused,
	/// Studio with its picture locked and the layers' rail closed.
	Locked,
	/// Studio saying `text`, as an action's outcome.
	Said(&'static str),
	/// Studio with the options of the sound called this open from its gear.
	SoundOptions(&'static str),
	/// The MIX page in a view, with the strip of the sound named open.
	Mix(MixView, Option<&'static str>),
	/// MIX with Headphones' menu open, as a right click on its strip opens it.
	MixMenu,
	/// The Studio page with `side` shown, and the layer of the
	/// scene on program at `index`, front first, selected.
	Build {
		side: Side,
		index: Option<usize>,
	},
	/// Add open on a tab over Studio, listing a few devices.
	Add(Option<AddKind>),
	/// A microphone listing failure with system audio still available.
	AddMicrophonesFailed,
	/// The same on a Mac withholding the screen and the microphone.
	AddWithheld(AddKind),
	/// Studio with the host's layer selected and its row's menu open.
	Menu,
	/// A long-named web layer's row menu with the picture locked.
	LockedMenu,
	/// Studio with the host's layer selected and the inspector's More open.
	More,
	/// The edit history, under the title bar's undo, after an edit.
	History,
	/// Studio after an edit it cannot save, as the scene file changed outside
	/// it.
	Unsaved,
	/// Studio with the pointer on a scene's pad, which shows its ⋯ button.
	PadHover,
	/// Studio asking whether to remove a scene holding two sources, from its
	/// pad's ⋯ menu.
	RemovePrompt,
	/// The show's menu, open from the title bar, with a few other shows.
	ShowMenu,
	/// On air, the show's menu with New show dimmed, saying why under the
	/// pointer.
	ShowMenuLive,
	/// Settings, at a pane.
	Setting(Setting),
	/// The Destinations pane with one-run overrides, Advanced expanded.
	FlaggedDestinations,
	/// On air, Settings at a pane.
	OnAirSetting(Setting),
	/// The Destinations pane on a show that goes out on three servers too,
	/// after a press of the button named, if any.
	Servers(Option<&'static str>),
	/// GO LIVE pressed on that show, its popover waiting on the check.
	GoingToServers,
	/// That show on air, where one server takes it and another refuses its
	/// key: the Destinations pane, or the health dot's popover.
	OnAirServers {
		settings: bool,
	},
	/// On air, Settings' Show pane asking before 720p restarts the video.
	Restart,
	/// Settings' Show pane with Custom's editor open.
	CustomCanvas,
	/// Settings' Guests pane, its room unable to join at launch, as its key
	/// file is missing.
	GuestsFailed,
	/// The stream's health in detail.
	Health,
	/// Studio after a mute, with the health dot's popover open and the
	/// pointer on undo, which names the mute.
	Hover,
	/// GO LIVE pressed: on a show with a relay, its popover waiting on the
	/// check, started over; on one without, asking for a relay.
	Going,
	/// On air, at the Studio page.
	OnAir,
	/// Recording the program locally.
	Recording,
	/// On air, the clock clicked, asking before it ends the stream.
	EndConfirm,
	/// On air, with the health dot's popover or its Details window open.
	OnAirHealth {
		details: bool,
	},
	/// A scene, by name, open for editing off air.
	OffAir(&'static str),
	/// Studio with the host's camera stalled selected, and what to do about it
	/// open from its badge.
	Stalled,
	/// Add's Guests tab in a room with `Robin`, in a scene and heard, and
	/// `Sam`, who is neither and shares a screen too, and the link just made
	/// for `Alex`, who has not joined.
	AddGuests,
	/// Studio on the drop views' show, with a file dragged or dropped on the
	/// picture.
	Drop(Drop),
	/// On the dual-format show, the layer of the scene on program at
	/// `index`, front first, selected, Studio editing `format`'s picture, with
	/// the scene `off_air` open off air, if any.
	Dual {
		format: moq_scene::Format,
		index: Option<usize>,
		off_air: Option<&'static str>,
	},
	/// The portrait picture of Break, off air, with a picture just added.
	DualAdded,
	/// The command palette, open by its key over Studio with a few keys
	/// bound, with what is typed into it.
	Palette(&'static str),
	/// MODS, each switched on, as a power user has it.
	ModsOn,
	/// Studio with each mod on, and the pages' menu open, as a window too
	/// narrow for their tabs has it.
	PagesMenu,
}

/// The studio on the dual-format views' show, at the mock-ups' size, with
/// the camera's layer selected, editing `format`'s picture.
fn dual(format: moq_scene::Format) -> Open {
	Open::Studio {
		view: View::Dual {
			format,
			index: Some(2),
			off_air: None,
		},
		size: SIZE,
		show: "dual.toml",
		relay: false,
	}
}

impl View {
	/// The mods a view switches on, beyond those its show uses.
	fn mods(&self) -> Vec<Mod> {
		match self {
			Self::Mix(..) | Self::MixMenu => vec![Mod::Audio],
			Self::Setting(Setting::Guests) | Self::GuestsFailed | Self::AddGuests => vec![Mod::Guests],
			Self::ModsOn | Self::PagesMenu => Mod::ALL.to_vec(),
			_ => Vec::new(),
		}
	}
}

/// A file over the picture, at the pointer.
#[derive(Clone, Copy)]
enum Drop {
	/// A logo dragged over the picture, away from every layer.
	Hover,
	/// A picture dropped on the host's picture, which asks whether to replace
	/// its file.
	Replace,
	/// An AVI dropped, which says why it cannot play.
	Refused,
	/// A logo from outside the show's directory dropped away from every
	/// layer, copied beside the show, and placed there, selected.
	Placed,
}

/// The studio on the drop views' show, turned to Studio with `drop`.
fn dropping(drop: Drop) -> Open {
	Open::Studio {
		view: View::Drop(drop),
		size: SIZE,
		show: "drop.toml",
		relay: false,
	}
}

/// Studio with the host's layer, the middle of the scene on program's three,
/// selected, as the mock-up's.
const BUILD: View = View::Build {
	side: Side::Layers,
	index: Some(1),
};

/// A message as long as recording into a macOS temporary folder says.
const SAID: &str =
	"recording into /private/var/folders/9d/l02zfgrs7c16twd3wbpdmhkc0000gn/T/tmp.HrrhFAOJJ9/recorded/recordings";

/// The studio on the shots' show, at the mock-ups' size, turned to `view`.
fn on_show(view: View) -> Open {
	Open::Studio {
		view,
		size: SIZE,
		show: "show.toml",
		relay: false,
	}
}

/// [`on_show`], with a relay to go live on.
fn relayed(view: View) -> Open {
	Open::Studio {
		view,
		size: SIZE,
		show: "show.toml",
		relay: true,
	}
}

/// The studio on the MIX views' show, `size` large, turned to MIX in `view`
/// with the strip of the sound called `opened` open.
fn mixing(view: MixView, opened: Option<&'static str>, size: egui::Vec2) -> Open {
	Open::Studio {
		view: View::Mix(view, opened),
		size,
		show: "mix.toml",
		relay: false,
	}
}

/// Whether a view draws the same picture every time.
#[derive(PartialEq)]
enum Motion {
	Still,
	Live,
}

/// A test per view, named for `just shots <name>`.
macro_rules! views {
	($($(#[doc = $doc:literal])* $name:ident: $motion:ident, $open:expr;)*) => {$(
		$(#[doc = $doc])*
		#[test]
		#[ignore = "draws on a GPU; run with `just shots`"]
		fn $name() {
			shot(stringify!($name), Motion::$motion, $open);
		}
	)*};
}

// Every view. A quest that adds a page or a state adds its row, and an
// `Open` variant for a state no existing one reaches.
views! {
	/// Every widget of the kit in every state.
	kit: Still, Open::Kit { sheet: false, scale: 1.0 };
	/// The same icons and controls on a 2× display.
	kit_2x: Still, Open::Kit { sheet: false, scale: 2.0 };
	/// The kit's sheet, over the gallery.
	kit_sheet: Still, Open::Kit { sheet: true, scale: 1.0 };
	/// A scene's pad with the pointer on it: its ⋯ button, which opens the menu
	/// a right click does.
	pad_hover: Still, on_show(View::PadHover);
	/// Removing a scene holding more than one source asks first.
	remove_prompt: Still, on_show(View::RemovePrompt);
	/// A new show, as the first launch opens it: the quick start on the empty
	/// picture, its cards naming the camera and screen they add, or Text when
	/// browser sources are not in this build.
	first_launch: Still, on_show(View::FirstLaunch);
	/// Quick Start on Wayland before the device listing returns.
	first_launch_wayland: Still, on_show(View::FirstLaunchWayland);
	/// The quick start after camera and screen listings failed, with the card's
	/// retry popover open.
	first_launch_failed: Still, on_show(View::FirstLaunchFailed);
	/// The first launch on a Mac: its Screen card asks for Screen Recording,
	/// which nothing has asked for yet.
	first_launch_withheld: Still, on_show(View::FirstLaunchWithheld { asked: false });
	/// The same once refused: the card opens System Settings, and the line
	/// over the cards says to quit and reopen after.
	first_launch_refused_screen: Still, on_show(View::FirstLaunchWithheld { asked: true });
	/// The first launch after the Media card's dialog picked an AVI: why it
	/// cannot play, clear of the cards.
	first_launch_refused: Still, on_show(View::Refused);
	/// The same in a window with little room under the cards.
	first_launch_refused_compact: Still, Open::Studio { view: View::Refused, size: COMPACT, show: "show.toml", relay: false };
	/// The Studio page: the picture, editable, with the layers' rail beside
	/// it, and the slim strip of the pads, the panic key, and each sound's
	/// volume, meter, mute, and gear.
	studio: Still, on_show(View::Page(Page::Studio));
	/// Studio locked against stray edits with the layers' rail closed: the
	/// picture as large as the window allows.
	studio_locked: Still, on_show(View::Locked);
	/// A microphone's options from its gear in the strip: monitoring it alone,
	/// its delay and pan, and its capture filter chain.
	audio_popover: Still, Open::Studio { view: View::SoundOptions("mic"), size: SIZE, show: "audio-filters.toml", relay: false };
	/// What the title bar's controls show under the pointer.
	studio_hover: Still, on_show(View::Hover);
	/// A portrait show: the scenes and the sound in columns beside the
	/// picture.
	studio_portrait: Still, Open::Studio { view: View::Page(Page::Studio), size: SIZE, show: "portrait.toml", relay: false };
	/// A window snapped beside a game stacks the picture, the scenes, and the
	/// sound.
	studio_compact: Still, Open::Studio { view: View::Page(Page::Studio), size: HALF, show: "show.toml", relay: false };
	/// The smallest window with each mod on: the pages in one menu, open,
	/// so their tabs leave REC and Go live clear.
	studio_narrowest: Still, Open::Studio { view: View::PagesMenu, size: crate::ui::MIN_SIZE, show: "show.toml", relay: false };
	/// A long message in a window as small as a 1024x768 screen leaves it:
	/// it keeps between the page's columns, clear of Add a layer.
	studio_said: Still, Open::Studio { view: View::Said(SAID), size: egui::vec2(1024.0, 681.0), show: "show.toml", relay: false };
	/// Studio with the host's layer selected, as the `overhaul-edit` mock-up
	/// frame has it: its row in Layers, its handles and the toolbar of what
	/// acts on the picture, and the inspector's essentials with More closed.
	edit: Still, on_show(BUILD);
	/// The same with the inspector's More open: its place, crop,
	/// filters, and its source's own.
	edit_more: Still, on_show(View::More);
	/// A text's layer selected: its words, font size, and colors in the
	/// inspector.
	edit_text: Still, Open::Studio { view: View::Build { side: Side::Layers, index: Some(0) }, size: SIZE, show: "text.toml", relay: false };
	/// Add over the stage, as `A` opens it: one row of buttons.
	add: Still, on_show(View::Add(None));
	/// Add's Camera picker: this machine's cameras, each a card adding it in
	/// one click.
	add_cameras: Still, on_show(View::Add(Some(AddKind::Camera)));
	/// The From the show picker lists the show's other scenes.
	add_show: Still, on_show(View::Add(Some(AddKind::Show)));
	/// Add's Microphone picker, each with its level.
	add_microphones: Still, on_show(View::Add(Some(AddKind::Microphone)));
	/// A retry for the failed microphones beside a working System audio pick.
	add_microphones_failed: Still, on_show(View::AddMicrophonesFailed);
	/// Add's Screen picker on a Mac that has not allowed Screen Recording.
	add_screens_withheld: Still, on_show(View::AddWithheld(AddKind::Screen));
	/// Add's Microphone picker on a Mac that also refused the microphone: what
	/// gets back each, in place of the microphones and the system's sound.
	add_microphones_withheld: Still, on_show(View::AddWithheld(AddKind::Microphone));
	/// Add's Color picker.
	add_color: Still, on_show(View::Add(Some(AddKind::Color)));
	/// Add's guests: the link just made, and who joined. Not still, as the
	/// code encodes a token signed afresh each run.
	add_guests: Live, on_show(View::AddGuests);
	/// A layer row's menu, as a right click opens it.
	build_menu: Still, on_show(View::Menu);
	/// The web page's Interact action and the inspector's close button.
	locked_web_menu: Still, on_show(View::LockedMenu);
	/// Studio in a window snapped beside a game: the inspector is a tab beside
	/// Layers and Add.
	build_compact: Still, Open::Studio { view: BUILD, size: HALF, show: "show.toml", relay: false };
	/// A scene open off air: its pad and the frame turn amber, and the live
	/// picture shrinks to a corner beside the banner that takes it live or goes back.
	/// Layers lists the scene's own alone.
	build_off_air: Still, on_show(View::OffAir("Break"));
	/// Too narrow for the banner beside the live picture, it goes under it.
	build_off_air_compact: Still, Open::Studio { view: View::OffAir("Break"), size: HALF, show: "show.toml", relay: false };
	/// A stalled camera marked on the row, picture, scene pad and health
	/// dot, with the badge open to offer to open the camera again.
	build_stalled: Live, Open::Studio { view: View::Stalled, size: SIZE, show: "stalled.toml", relay: false };
	/// A logo dragged over the picture: where it lands, outlined and named
	/// for the kind of layer it becomes, and Add's row for that kind lit.
	build_drop: Still, dropping(Drop::Hover);
	/// A picture dropped on an image layer asks whether to replace that
	/// layer's file or add a layer.
	build_drop_replace: Still, dropping(Drop::Replace);
	/// An AVI dropped says, at the bottom of the stage, why it cannot play and
	/// what the studio does.
	build_drop_refused: Still, dropping(Drop::Refused);
	/// The logo dropped lands where it was let go, at its own size, selected.
	build_dropped: Still, dropping(Drop::Placed);
	/// A show going out in both formats: the landscape picture edited, the
	/// portrait one small beside it, and under them the tabs that pick which
	/// and where the selected camera is shown, which the inspector says too,
	/// and each pad showing the pair, as the `dual` mock-up frame has it.
	build_dual: Still, dual(moq_scene::Format::Landscape);
	/// It in a half-size window: the chip keeps clear of the tabs, or leaves
	/// the choice to the inspector where there is no room.
	build_dual_compact: Still, Open::Studio { view: View::Dual { format: moq_scene::Format::Landscape, index: Some(2), off_air: None }, size: HALF, show: "dual.toml", relay: false };
	/// Editing the portrait picture: the camera's handles at its portrait
	/// place, the landscape picture small beside it.
	build_dual_portrait: Still, dual(moq_scene::Format::Portrait);
	/// Another scene of it open off air in portrait, its layers at their
	/// places there.
	build_dual_off_air: Still, Open::Studio { view: View::Dual { format: moq_scene::Format::Portrait, index: None, off_air: Some("Guests") }, size: SIZE, show: "dual.toml", relay: false };
	/// Editing the portrait picture of a scene off air, a 16:9 picture just
	/// added from Add: a picture-in-picture in each, cropped evenly to the
	/// portrait inset's shape rather than squeezed into it.
	build_dual_added: Still, Open::Studio { view: View::DualAdded, size: SIZE, show: "dual.toml", relay: false };
	/// Settings, Show on it: Both at once on.
	settings_show_dual: Still, Open::Studio { view: View::Setting(Setting::Show), size: SIZE, show: "dual.toml", relay: false };
	/// GO LIVE's popover on it: both formats in one broadcast to each relay, and the
	/// encoder and connection checked for both pictures.
	golive_dual: Live, Open::Studio { view: View::Going, size: SIZE, show: "dual.toml", relay: true };
	/// On air on it: the landscape picture edited in its ON AIR frame, the
	/// portrait one small beside it.
	on_air_dual: Live, Open::Studio { view: View::OnAir, size: SIZE, show: "dual.toml", relay: true };
	/// MIX: a strip per sound and per audio scene, with their sends, and a
	/// small live picture in the sound's place.
	mix: Still, mixing(MixView::Strips, None, SIZE);
	/// A microphone strip opened to its gain, pan, delay, filters and sends,
	/// its neighbours narrowed.
	mix_strip: Still, mixing(MixView::Strips, Some("mic"), SIZE);
	/// System audio ducks under the microphone in the recording alone.
	mix_filters: Still, Open::Studio { view: View::Mix(MixView::Strips, Some("music")), size: SIZE, show: "audio-filters.toml", relay: false };
	/// An audio scene's menu: rename, move, or remove it.
	mix_menu: Still, Open::Studio { view: View::MixMenu, size: SIZE, show: "mix.toml", relay: false };
	/// The same sends as a matrix.
	mix_routes: Still, mixing(MixView::Routes, None, SIZE);
	/// MIX in a stacked window, its strips scrolling, its live picture as
	/// tall as the sound's slot allows.
	mix_compact: Still, mixing(MixView::Strips, None, HALF);
	/// The edit history, open under undo.
	history: Still, on_show(View::History);
	/// A second launch, waiting for the first to close the show.
	held: Still, Open::Held;
	/// A show-open failure remains visible with its error, Copy error, and Quit.
	startup_error: Still, Open::Failed { error: "cannot open show.toml: the scene file is not valid" };
	/// An edit that cannot be saved, as the scene file changed outside the
	/// studio: why, and how to keep it, over the page.
	unsaved: Still, on_show(View::Unsaved);
	/// The health dot's details off air: the encoders and their timings.
	health: Live, on_show(View::Health);
	/// Settings, Show with the format, canvas size and frame rate.
	settings_show: Still, on_show(View::Setting(Setting::Show));
	/// Settings, Show in the smallest window: each row's control under its
	/// name, and the categories as icons.
	settings_compact: Still, Open::Studio { view: View::Setting(Setting::Show), size: crate::ui::MIN_SIZE, show: "show.toml", relay: false };
	/// Settings, Show on air, saying what a new size does then.
	settings_show_on_air: Live, relayed(View::OnAirSetting(Setting::Show));
	/// On air, a new canvas size waits for a yes before it restarts the video.
	settings_restart: Live, relayed(View::Restart);
	/// Custom's editor: a width, height, and frame rate of the host's own.
	settings_custom: Still, on_show(View::CustomCanvas);
	/// Settings, Recording: the folder, and what a recording holds.
	settings_recording: Still, on_show(View::Setting(Setting::Recording));
	/// Settings, Hotkeys: each action by what it is for, on keycaps.
	settings_hotkeys: Still, on_show(View::Setting(Setting::Hotkeys));
	/// Settings, Guests, with no room yet.
	settings_guests: Still, on_show(View::Setting(Setting::Guests));
	/// Settings, Guests, when the room saved cannot be joined, such as when
	/// its key file is gone: why, and Try again.
	settings_guests_failed: Live, relayed(View::GuestsFailed);
	/// MODS: a card for each feature most streamers never use, each off.
	mods: Still, on_show(View::Page(Page::Mods));
	/// MODS with each switched on, each card with its Show me.
	mods_on: Still, on_show(View::ModsOn);
	/// MODS in a window snapped to half the screen: the cards in fewer
	/// columns.
	mods_compact: Still, Open::Studio { view: View::Page(Page::Mods), size: HALF, show: "show.toml", relay: false };
	/// The command palette as its key opens it: every action that can run
	/// now, each with its key, before the pages, settings, and what can be
	/// added.
	palette: Still, on_show(View::Palette(""));
	/// The palette finding what `take` names: the scenes.
	palette_found: Still, on_show(View::Palette("take"));
	/// The palette finding a setting by its name.
	palette_setting: Still, on_show(View::Palette("frame"));
	/// The show's menu: its file, the other recent shows to switch to, New
	/// show, Open show file, Rename, Export a copy, Copy, and Paste.
	show_menu: Still, on_show(View::ShowMenu);
	/// On air, switching shows is dimmed, and says to end the stream first.
	show_menu_live: Live, relayed(View::ShowMenuLive);
	/// GO LIVE on a show with no relay: its popover asks for one, and its
	/// token, to go live now.
	golive_inline: Still, on_show(View::Going);
	/// GO LIVE's popover while the check runs: the relay and its state, the
	/// encoder and the connection as they come in, and going live once they
	/// pass.
	golive_checking: Live, relayed(View::Going);
	/// GO LIVE's popover on a show that goes out on RTMP and WHIP servers too:
	/// each with its switch, and how many places going live reaches.
	golive_servers: Live, relayed(View::GoingToServers);
	/// On air: the accent frame, ON AIR, and the clock.
	on_air: Live, relayed(View::OnAir);
	/// The stop control and recording clock in the title bar.
	recording: Live, on_show(View::Recording);
	/// On air, the clock clicked: the redacted broadcast address can be copied,
	/// then the streamer can End stream or Keep live.
	end_confirm: Live, relayed(View::EndConfirm);
	/// On air, the health dot's popover: the worst problem, every
	/// destination, the uplink, and the encoder.
	on_air_health: Live, relayed(View::OnAirHealth { details: false });
	/// Details on air, with the relay, uplink, tracks and encoders.
	on_air_health_details: Live, relayed(View::OnAirHealth { details: true });
	/// Settings, Destinations: the relay, its token, and the broadcast's
	/// name, with the failover and on demand under Advanced.
	settings_destinations: Still, on_show(View::Setting(Setting::Destinations));
	/// Settings, Destinations with RTMP and WHIP servers beside the relay: one
	/// on, one that takes a portrait picture the show lacks, and one off.
	settings_servers: Still, on_show(View::Servers(None));
	/// The form adding an RTMP server.
	settings_servers_add: Still, on_show(View::Servers(Some("Add RTMP destination")));
	/// The form adding a WHIP server, whose whole address is its secret.
	settings_servers_whip: Still, on_show(View::Servers(Some("Add WHIP destination")));
	/// The form changing one, with its own bitrate and codec.
	settings_servers_edit: Still, on_show(View::Servers(Some("Edit RTMP 1")));
	/// The same form in the smallest window.
	settings_servers_compact: Still, Open::Studio { view: View::Servers(Some("Edit RTMP 1")), size: crate::ui::MIN_SIZE, show: "show.toml", relay: false };
	/// The servers on air: one live and what it takes, one that refused its key
	/// and why, and one off.
	settings_servers_on_air: Live, relayed(View::OnAirServers { settings: true });
	/// The health dot's popover while a server refuses its key: why, and each
	/// server beside the relay.
	on_air_health_servers: Live, relayed(View::OnAirServers { settings: false });
	/// Settings, Destinations with the relay, failover token and on-demand
	/// encoding overridden for this run.
	settings_destinations_flagged: Live, relayed(View::FlaggedDestinations);
}

/// Draw the view `name` opens into `$SHOTS_DIR/<name>.png`, twice if it is
/// still, failing if the two differ.
fn shot(name: &str, motion: Motion, open: Open) {
	let out = std::env::var_os("SHOTS_DIR").expect("SHOTS_DIR names where the PNGs go; run `just shots`");
	// Absolute, before the change of directory below.
	let out = std::path::absolute(out).unwrap();
	std::fs::create_dir_all(&out).unwrap();

	let (_show, runtime, gpu) = lavapipe();
	let _entered = runtime.enter();
	let fixture = Path::new(env!("CARGO_MANIFEST_DIR"));
	let image = shoot(&open, &gpu, &runtime, &fixture.join("shots"));
	let path = out.join(format!("{name}.png"));
	if motion == Motion::Still {
		let again = shoot(&open, &gpu, &runtime, &fixture.join("shots"));
		if image != again {
			// Both, to see what moved.
			let again_path = out.join(format!("{name}.again.png"));
			image::DynamicImage::ImageRgba8(again)
				.to_rgb8()
				.save(&again_path)
				.unwrap();
			image::DynamicImage::ImageRgba8(image).to_rgb8().save(&path).unwrap();
			panic!(
				"the still view `{name}` drew a different picture twice: {}",
				again_path.display()
			);
		}
	}
	// The window is opaque, and a quarter smaller without the alpha.
	image::DynamicImage::ImageRgba8(image).to_rgb8().save(&path).unwrap();
	println!("{}", path.display());
}

/// A directory of its own to open the show from, made the current one, a
/// runtime, and Mesa's software GPU.
///
/// The show is opened as `show.toml` from there, so the window names it the
/// same on every machine. nextest runs each test in a process of its own,
/// which the change of directory relies on.
fn lavapipe() -> (tempfile::TempDir, tokio::runtime::Runtime, engine::Gpu) {
	let show = tempfile::tempdir().unwrap();
	let fixture = Path::new(env!("CARGO_MANIFEST_DIR"));
	std::fs::copy(
		fixture.join("../moq-scene/src/test_data/person.jpg"),
		show.path().join("person.jpg"),
	)
	.unwrap();
	std::env::set_current_dir(show.path()).unwrap();

	let runtime = tokio::runtime::Runtime::new().unwrap();
	// Vulkan only, where `just shots` names lavapipe the sole driver: any other
	// backend would find the host's hardware and draw a different picture.
	let gpu = runtime
		.block_on(engine::Gpu::new(wgpu::Backends::VULKAN))
		.expect("a GPU");
	let info = gpu.adapter.get_info();
	assert_eq!(
		info.device_type,
		wgpu::DeviceType::Cpu,
		"views draw on lavapipe, not {}",
		info.name
	);
	(show, runtime, gpu)
}

/// How a view starts the studio: recording beside the show.
pub(crate) fn launch(gpu: &engine::Gpu) -> engine::Launch {
	engine::Launch {
		gpu: gpu.clone(),
		recordings: ".".into(),
		sessions: Default::default(),
		windowed: false,
	}
}

/// `show.toml`'s stream settings, on `relay` if given, with tokens in a store
/// of the test's own.
pub(crate) fn stream(relay: Option<&Relay>) -> stream::Stream {
	stream_with_flags(relay, stream::Flags::default())
}

fn stream_with_flags(relay: Option<&Relay>, flags: stream::Flags) -> stream::Stream {
	stream_with(relay, flags, stream::Credentials::memory())
}

fn stream_with(relay: Option<&Relay>, mut flags: stream::Flags, credentials: stream::Credentials) -> stream::Stream {
	let mut client = moq_tokio::connect::Config::default();
	if let Some(relay) = relay {
		flags.relay = Some(relay.url.clone());
		client.tls.fingerprint = vec![relay.fingerprint.clone()];
	}
	stream::Stream::load(Path::new("show.toml"), flags, client, Default::default(), credentials).unwrap()
}

/// `show.toml`'s stream settings with three servers beside the relay, their
/// keys in the store returned: two at the RTMP server `rtmp` takes, the second
/// in portrait or, with `refused`, under a key it refuses, and a WHIP one
/// that is off.
fn servers(rtmp: &str, refused: bool) -> stream::Credentials {
	use crate::destinations::{Id, Saved};
	use crate::sharing::Encode;
	// Small enough on air for a software encoder to keep up with.
	let encode = match refused {
		true => Encode {
			lines: 360,
			bitrate: 800,
			..Encode::default()
		},
		false => Encode {
			bitrate: 8000,
			..Encode::default()
		},
	};
	let second = Encode {
		format: match refused {
			true => moq_scene::Format::Landscape,
			false => moq_scene::Format::Portrait,
		},
		..encode
	};
	let kept = [
		("RTMP 1", rtmp, KEY, true, encode),
		("RTMP 2", rtmp, "expired", true, second),
		(
			"WHIP 1",
			"https://whip.example.com/",
			"https://whip.example.com/in/key",
			false,
			Encode::default(),
		),
	];
	let credentials = stream::Credentials::memory();
	let destinations = kept.map(|(name, url, secret, on, encode)| {
		let id = Id::fresh();
		credentials
			.set(&stream::Account::Destination(id.clone()), Some(secret))
			.unwrap();
		Saved {
			id,
			name: name.into(),
			url: url.parse().unwrap(),
			on,
			encode,
		}
	});
	let saved = stream::Saved {
		destinations: destinations.into(),
		..Default::default()
	};
	std::fs::write("show.stream.toml", toml::to_string(&saved).unwrap()).unwrap();
	credentials
}

/// The stream key [`Ingest`] takes.
const KEY: &str = "key";

/// An RTMP server of the view's own, running on `runtime`, which takes whatever
/// is sent under [`KEY`] and refuses any other key.
struct Ingest {
	url: String,
	/// How many publishes it is taking now.
	taking: Arc<std::sync::atomic::AtomicUsize>,
}

impl Ingest {
	fn start(runtime: &tokio::runtime::Runtime) -> Self {
		let bound = moq_rtmp::Server::bind("127.0.0.1:0".parse().unwrap());
		let mut server = runtime.block_on(bound).expect("bind");
		let url = format!("rtmp://{}/live", server.local_addr().unwrap());
		let taking = Arc::<std::sync::atomic::AtomicUsize>::default();
		let count = taking.clone();
		runtime.spawn(async move {
			loop {
				let moq_rtmp::Request::Publish(publish) = server.accept().await else {
					continue;
				};
				if publish.stream_key() != KEY {
					let _ = publish.reject("the stream key is not valid").await;
					continue;
				}
				let count = count.clone();
				tokio::spawn(async move {
					let Ok(mut published) = publish.open().await else {
						return;
					};
					count.fetch_add(1, Ordering::Relaxed);
					while let Ok(Some(_)) = published.next().await {}
					count.fetch_sub(1, Ordering::Relaxed);
				});
			}
		});
		Self { url, taking }
	}
}

/// A relay of the view's own, running on `runtime`.
pub(crate) struct Relay {
	url: url::Url,
	fingerprint: String,
}

impl Relay {
	pub(crate) fn start(runtime: &tokio::runtime::Runtime) -> Self {
		runtime.block_on(async {
			moq_tokio::crypto::install_default();
			let fixture = moq_relay::test_relay().await.expect("test relay");
			let ready = fixture.relay.ready();
			tokio::spawn(fixture.relay.run());
			ready.wait().await.expect("relay ready");
			Self {
				url: fixture.url,
				fingerprint: fixture.fingerprint,
			}
		})
	}
}

/// Start the studio by `launch` on `show.toml`, streaming as `stream` sets.
pub(crate) fn start(launch: engine::Launch, stream: stream::Stream, runtime: &tokio::runtime::Runtime) -> App {
	let (autosave, collection) = autosave::Autosave::open("show.toml".into()).unwrap();
	App::Starting(
		runtime
			.block_on(engine::Engine::start(launch, autosave, collection))
			.unwrap(),
		Box::new(stream),
	)
}

/// GO LIVE on a show with no relay asks for one in its popover, and Go
/// live now saves it, waits on the check, and goes live once it passes,
/// with no further press. A click on the
/// clock then asks before it ends the stream: Keep live keeps it on air, End
/// stream ends it. The window as a person uses it, on a real engine and
/// relay, with the check's results fed in, since timing the encoder and
/// measuring the connection fall short on a loaded host; `probe` and `uplink`
/// test those against a real encoder and relay. It draws no view.
#[test]
#[ignore = "draws on a GPU; run with `just shots`"]
fn go_live_from_no_relay_and_end_on_confirm() {
	let (_show, runtime, gpu) = lavapipe();
	let _entered = runtime.enter();
	let fixture = Path::new(env!("CARGO_MANIFEST_DIR"));
	std::fs::copy(fixture.join("shots/show.toml"), "show.toml").unwrap();
	let mut relay = Relay::start(&runtime);
	relay.url.set_path("/anon");
	// The relay's certificate is trusted, but no relay is set.
	let mut client = moq_tokio::connect::Config::default();
	client.tls.fingerprint = vec![relay.fingerprint.clone()];
	let credentials = stream::Credentials::memory();
	let stream = stream::Stream::load(
		Path::new("show.toml"),
		Default::default(),
		client,
		Default::default(),
		credentials,
	)
	.unwrap();
	let app = start(launch(&gpu), stream, &runtime);
	let mut harness = window(app, &gpu, &runtime, SIZE, recent::Recent::default());
	harness.step();
	let engine = harness.engine();
	// An encoder that keeps up, on a connection measuring until told.
	let (carries, fed) = tokio::sync::watch::channel(None);
	let App::Studio(studio) = &mut harness.state_mut().app else {
		panic!("the studio starts on its first frame")
	};
	*studio.controls().fed.lock().unwrap() = Some(crate::controls::Fed {
		encodings: vec![crate::probe::Encoding {
			encoder: "openh264".into(),
			gpu: false,
			bitrate: moq_net::bandwidth::Rate::from_mbps(4),
			frame: Duration::from_millis(5),
		}],
		carries: fed,
	});
	runtime
		.block_on(kio::clock::timeout(SETTLE, settle(&mut harness, &engine)))
		.expect("the sources and pictures settle");

	harness.get_by_label("Go live").click();
	harness.run_steps(2);
	harness
		.get_all_by_role(Role::TextInput)
		.next()
		.expect("the popover asks for a relay")
		.focus();
	harness.run_steps(2);
	harness
		.get_all_by_role(Role::TextInput)
		.next()
		.unwrap()
		.type_text(relay.url.as_str());
	harness.run_steps(2);
	harness.get_by_role(Role::PasswordInput).focus();
	harness.run_steps(2);
	harness.key_press(egui::Key::Enter);
	// The save runs on a thread of its own; once it lands and the relay is
	// dialed, the check measures the connection, and the popover waits on it.
	runtime
		.block_on(kio::clock::timeout(SETTLE, async {
			while harness
				.query_by_label("Measuring the connection to the relay")
				.is_none()
			{
				harness.step();
				kio::clock::sleep(Duration::from_millis(20)).await;
			}
		}))
		.expect("the check measures the connection");
	harness.run_steps(4);
	assert!(
		harness.query_by_label("Going live once checked").is_some(),
		"it waits on the check"
	);
	assert_eq!(engine.on_air(), engine::OnAir::Off, "and not before it passes");
	carries.send_replace(Some(moq_net::bandwidth::Rate::from_mbps(100)));
	runtime
		.block_on(kio::clock::timeout(SETTLE, async {
			while engine.on_air().live().is_none() {
				harness.step();
				assert!(harness.query_by_label("Go live anyway").is_none(), "the check passes");
				kio::clock::sleep(Duration::from_millis(20)).await;
			}
		}))
		.expect("the studio goes live once the check passes");
	let saved = std::fs::read_to_string("show.stream.toml").unwrap();
	assert!(
		saved.contains(relay.url.host_str().unwrap()),
		"the relay is saved: {saved}"
	);

	harness.run_steps(2);
	harness.get_by_label("Live: end the stream").click();
	harness.run_steps(2);
	harness.get_by_label("Copy").click();
	harness.step();
	let copied = harness
		.output()
		.platform_output
		.commands
		.iter()
		.find_map(|command| match command {
			egui::OutputCommand::CopyText(text) => Some(text.clone()),
			_ => None,
		})
		.expect("the address reaches the clipboard");
	harness.step();
	assert!(
		harness.query_by_label("Copied").is_some(),
		"the broadcast address is copied"
	);
	assert_eq!(copied, format!("{}/studio", relay.url));
	harness.get_by_label("Keep live").click();
	harness.run_steps(2);
	assert!(harness.query_by_label("Keep live").is_none(), "the popover closes");
	assert!(engine.on_air().live().is_some(), "and the stream stays on air");
	harness.get_by_label("Live: end the stream").click();
	harness.run_steps(2);
	harness.get_by_label("End stream").click();
	runtime
		.block_on(kio::clock::timeout(SETTLE, async {
			while engine.on_air() != engine::OnAir::Off {
				harness.step();
				kio::clock::sleep(Duration::from_millis(20)).await;
			}
		}))
		.expect("the stream ends");
}

/// On Studio, the quick start never draws over the program on air, where one
/// click would put a device straight on the stream: an empty show going live
/// hides it, and ending the stream brings it back. It draws no view.
#[test]
#[ignore = "draws on a GPU; run with `just shots`"]
fn the_quick_start_waits_off_air() {
	let (_show, runtime, gpu) = lavapipe();
	let _entered = runtime.enter();
	let text = show::first(moq_scene::Canvas::default(), false)
		.unwrap()
		.to_toml()
		.unwrap();
	std::fs::write("show.toml", text).unwrap();
	let relay = Relay::start(&runtime);
	let app = start(launch(&gpu), stream(Some(&relay)), &runtime);
	let mut harness = window(app, &gpu, &runtime, SIZE, recent::Recent::default());
	harness.step();
	let engine = harness.engine();
	let App::Studio(studio) = &mut harness.state_mut().app else {
		panic!("the studio starts on its first frame")
	};
	studio.seed_devices(first_devices());
	harness.run_steps(2);
	assert!(
		harness.query_by_label("Screen").is_some(),
		"the quick start is shown off air"
	);

	let App::Studio(studio) = &harness.state().app else {
		unreachable!("checked above")
	};
	studio.controls().go_live().expect("going live starts");
	runtime
		.block_on(kio::clock::timeout(SETTLE, async {
			while engine.on_air().live().is_none() {
				kio::clock::sleep(Duration::from_millis(20)).await;
			}
		}))
		.expect("the studio goes live");
	harness.run_steps(2);
	assert!(
		harness.query_by_label("Screen").is_none(),
		"the quick start draws over the program on air"
	);

	runtime.block_on(engine.end_stream()).expect("the stream ends");
	harness.run_steps(2);
	assert!(
		harness.query_by_label("Screen").is_some(),
		"the quick start is back off air"
	);
}

/// The Show menu disables New show while live and enables it again off air.
#[test]
#[ignore = "draws on a GPU; run with `just shots`"]
fn the_show_menu_stays_on_the_show_while_live() {
	let (_show, runtime, gpu) = lavapipe();
	let _entered = runtime.enter();
	let fixture = Path::new(env!("CARGO_MANIFEST_DIR"));
	std::fs::copy(fixture.join("shots/show.toml"), "show.toml").unwrap();
	let relay = Relay::start(&runtime);
	let app = start(launch(&gpu), stream(Some(&relay)), &runtime);
	let mut harness = window(app, &gpu, &runtime, SIZE, recent::Recent::default());
	harness.step();
	let engine = harness.engine();
	runtime
		.block_on(kio::clock::timeout(SETTLE, settle(&mut harness, &engine)))
		.expect("the sources and pictures settle");
	let App::Studio(studio) = &harness.state().app else {
		panic!("the studio starts on its first frame")
	};
	studio.controls().go_live().expect("going live starts");
	runtime
		.block_on(kio::clock::timeout(SETTLE, async {
			engine
				.on_air_changes()
				.wait_for(|air| air.live().is_some())
				.await
				.unwrap();
		}))
		.expect("the studio goes live");

	// On air, the row is dimmed and nothing happens.
	harness.get_by_label("The show").click();
	harness.run_steps(4);
	harness.get_by_label("New show").click();
	harness.run_steps(4);
	assert!(matches!(harness.state().app, App::Studio(_)), "switched on air");
	runtime.block_on(engine.end_stream()).expect("the stream ends");
	harness.run_steps(2);

	harness.get_by_label("The show").click();
	harness.run_steps(4);
	assert!(!harness.get_by_label("New show").accesskit_node().is_disabled());
}

/// A destination as a person adds one: Settings takes an address pasted with
/// its key on the end, the Go live popover counts it, and going live sends it
/// the program beside the relay. On air its switch hangs up, back on sends
/// again, and Remove ends it for good, with the key never in the stream file.
/// It draws no view.
#[test]
#[ignore = "draws on a GPU; run with `just shots`"]
fn a_server_is_added_sent_to_and_removed() {
	use crate::health::Sending;
	let (_show, runtime, gpu) = lavapipe();
	let _entered = runtime.enter();
	let fixture = Path::new(env!("CARGO_MANIFEST_DIR"));
	std::fs::copy(fixture.join("shots/show.toml"), "show.toml").unwrap();
	let relay = Relay::start(&runtime);
	let ingest = Ingest::start(&runtime);
	let app = start(launch(&gpu), stream(Some(&relay)), &runtime);
	let mut harness = window(app, &gpu, &runtime, SIZE, recent::Recent::default());
	harness.step();
	let engine = harness.engine();
	// An encoder and a connection with room to spare.
	let (_carries, fed) = tokio::sync::watch::channel(Some(moq_net::bandwidth::Rate::from_mbps(100)));
	let App::Studio(studio) = &mut harness.state_mut().app else {
		panic!("the studio starts on its first frame")
	};
	let controls = studio.controls();
	*controls.fed.lock().unwrap() = Some(crate::controls::Fed {
		encodings: vec![crate::probe::Encoding {
			encoder: "openh264".into(),
			gpu: false,
			bitrate: moq_net::bandwidth::Rate::from_mbps(4),
			frame: Duration::from_millis(5),
		}],
		carries: fed,
	});
	studio.open(Setting::Destinations);
	runtime
		.block_on(kio::clock::timeout(SETTLE, settle(&mut harness, &engine)))
		.expect("the sources and pictures settle");
	let until = |harness: &mut Harness<'_, Window>, what: &str, done: &dyn Fn(&Harness<'_, Window>) -> bool| {
		let waited = kio::clock::timeout(SETTLE, async {
			while !done(harness) {
				harness.step();
				kio::clock::sleep(Duration::from_millis(20)).await;
			}
		});
		if runtime.block_on(waited).is_err() {
			panic!("{what}: {:?}", engine.destinations());
		}
		harness.run_steps(2);
	};
	let settings = |harness: &mut Harness<'_, Window>, open: bool| {
		match open {
			true => {
				let App::Studio(studio) = &mut harness.state_mut().app else {
					panic!("the studio stays open")
				};
				studio.open(Setting::Destinations);
			}
			false => harness.key_press(egui::Key::Escape),
		}
		harness.run_steps(4);
	};

	harness.get_by_label("Add RTMP destination").click();
	harness.run_steps(4);
	// Refused where it is typed, which stays to be put right.
	harness.get_by_role_and_label(Role::TextInput, "Server address").focus();
	harness.run_steps(2);
	harness
		.get_by_role_and_label(Role::TextInput, "Server address")
		.type_text(&ingest.url);
	harness.run_steps(2);
	harness.get_by_label("Add").click();
	harness.run_steps(4);
	harness.get_by_label("Type the stream key the server gave you.");
	harness.get_by_role_and_label(Role::TextInput, "Server address").focus();
	harness.run_steps(2);
	harness
		.get_by_role_and_label(Role::TextInput, "Server address")
		.type_text(&format!("/{KEY}"));
	harness.run_steps(2);
	harness.key_press(egui::Key::Enter);
	until(&mut harness, "it is saved", &|harness| {
		harness.query_by_label("Edit RTMP 1").is_some()
	});
	assert!(harness.query_by_label("Stream key").is_none(), "the form closes");
	let file = || std::fs::read_to_string("show.stream.toml").unwrap();
	assert!(file().contains(&ingest.url), "{}", file());
	assert!(
		!file().contains(&format!("/{KEY}")),
		"the key is in the file: {}",
		file()
	);
	settings(&mut harness, false);

	let App::Studio(studio) = &mut harness.state_mut().app else {
		panic!("the studio stays open")
	};
	studio.going();
	harness.step();
	until(&mut harness, "the check passes, and it goes live", &|_| {
		engine.on_air().live().is_some()
	});
	let taking = || ingest.taking.load(Ordering::Relaxed);
	let live = || {
		let now = engine.destinations();
		now.len() == 1 && now[0].state == Sending::Live
	};
	until(&mut harness, "the server takes it", &|_| taking() == 1 && live());

	settings(&mut harness, true);
	harness.get_by_label("Go live to RTMP 1").click();
	until(&mut harness, "it hangs up", &|harness| {
		taking() == 0 && harness.query_by_label("Off").is_some()
	});
	harness.get_by_label("Saved. The stream on air follows it now.");
	assert!(engine.on_air().live().is_some(), "and the stream goes on");
	harness.get_by_label("Go live to RTMP 1").click();
	until(&mut harness, "it is sent to again", &|_| taking() == 1 && live());

	harness.get_by_label("Edit RTMP 1").click();
	harness.run_steps(4);
	harness.get_by_label("Remove").click();
	until(&mut harness, "it is gone", &|harness| {
		taking() == 0 && harness.query_by_label("Go live to RTMP 1").is_none()
	});
	assert!(engine.destinations().is_empty());
	assert!(!file().contains("destinations"), "{}", file());

	runtime.block_on(engine.end_stream()).expect("the stream ends");
}

/// Draw what `open` opens on a fresh engine, from a scene file in `shows`.
fn shoot(open: &Open, gpu: &engine::Gpu, runtime: &tokio::runtime::Runtime, shows: &Path) -> image::RgbaImage {
	const PAGE: &str = "Live scoreboard and match commentary for the championship finals";
	if let &Open::Kit { sheet, scale } = open {
		return gallery(runtime.block_on(gpu.render_state()).unwrap(), sheet, scale);
	}
	if let Open::Held = open {
		return launch_screen(runtime.block_on(gpu.render_state()).unwrap(), |ui| {
			crate::draw_opening(ui, "My Show", true)
		});
	}
	if let Open::Failed { error } = open {
		return launch_screen(runtime.block_on(gpu.render_state()).unwrap(), |ui| {
			crate::draw_failure(ui, error)
		});
	}
	let app = match open {
		Open::Kit { .. } | Open::Held | Open::Failed { .. } => unreachable!("drawn without an engine"),
		Open::Studio { show, view, relay, .. } => {
			let mut text = match view {
				View::FirstLaunch
				| View::FirstLaunchWayland
				| View::FirstLaunchFailed
				| View::FirstLaunchWithheld { .. }
				| View::Refused => show::first(moq_scene::Canvas::default(), true)
					.unwrap()
					.to_toml()
					.unwrap(),
				_ => std::fs::read_to_string(shows.join(show)).unwrap(),
			};
			if let View::AddGuests = view {
				text.push_str(
					"\n[sources.Robin]\nkind = \"broadcast\"\npath = \"room/Robin/camera.hang\"\n\
					 \n[sources.Sam]\nkind = \"broadcast\"\npath = \"room/Sam/camera.hang\"\n\
					 \n[sources.\"Sam screen\"]\nkind = \"broadcast\"\npath = \"room/Sam/screen.hang\"\n\
					 \n[[scenes]]\nname = \"Guest duo\"\nitems = [\n    \
					 { source = \"Robin\", rect = { x = 0, y = 0, width = 1920, height = 1080 } },\n]\n",
				);
			}
			std::fs::write("show.toml", text).unwrap();
			if let View::GuestsFailed = view {
				std::fs::write("show.stream.toml", "room = \"guests\"\nroom_key = \"guests.jwk\"\n").unwrap();
			}
			let relay = relay.then(|| Relay::start(runtime));
			let mut flags = stream::Flags::default();
			if let View::FlaggedDestinations = view {
				std::fs::write("show.stream.toml", "on_demand = true\n").unwrap();
				flags.on_demand = Some(false);
				flags.failover = Some(relay.as_ref().unwrap().url.join("/backup").unwrap());
				flags.failover_token = Some("fixture".parse().unwrap());
			}
			let credentials = match view {
				View::Servers(_) | View::GoingToServers => servers("rtmps://live.example.com/app", false),
				View::OnAirServers { .. } => servers(&Ingest::start(runtime).url, true),
				_ => stream::Credentials::memory(),
			};
			start(launch(gpu), stream_with(relay.as_ref(), flags, credentials), runtime)
		}
	};
	let size = match open {
		Open::Studio { size, .. } => *size,
		_ => SIZE,
	};
	let recent = match open {
		Open::Studio {
			view: View::ShowMenu, ..
		} => recent_shows(),
		_ => recent::Recent::default(),
	};
	// What a view picks stays until the window has read it.
	let picks = tempfile::tempdir().unwrap();
	let mut harness = window(app, gpu, runtime, size, recent);

	let Open::Studio { view, .. } = open else {
		unreachable!("drawn without an engine")
	};
	harness.step();
	let ctx = harness.ctx.clone();
	let App::Studio(studio) = &mut harness.state_mut().app else {
		panic!("the studio starts on its first frame")
	};
	let controls = studio.controls();
	for which in view.mods() {
		studio.switch(which, true);
	}
	match view {
		View::Page(page) => studio.turn(*page),
		View::FirstLaunch => studio.seed_devices(first_devices()),
		View::FirstLaunchWayland => studio.seed_system_picker(),
		View::FirstLaunchFailed => studio.seed_devices(failed_devices()),
		View::FirstLaunchWithheld { .. } => studio.seed_devices(withheld_devices()),
		View::Refused => {
			studio.seed_devices(first_devices());
			let path = picks.path().join("intro.avi");
			std::fs::write(&path, AVI).unwrap();
			studio.pick_file(path);
		}
		View::Locked => {
			studio.lock(true);
			studio.rail(false);
		}
		View::SoundOptions(name) => studio.sound_options(name),
		View::Mix(view, opened) => studio.mix(*view, *opened),
		View::MixMenu => studio.mix(MixView::Strips, None),
		View::Build { side, index } => studio.build(*side, *index),
		View::Add(picking) => {
			studio.seed_devices(add_devices());
			studio.open_add(*picking);
		}
		View::AddMicrophonesFailed => {
			studio.seed_devices(devices::Listing {
				microphones: Err(devices::Error::retryable("Could not list microphones")),
				..add_devices()
			});
			studio.open_add(Some(AddKind::Microphone));
		}
		View::AddWithheld(picking) => {
			studio.seed_devices(withheld_devices());
			studio.open_add(Some(*picking));
		}
		View::AddGuests => {
			studio.seed_devices(add_devices());
			studio.open_add(Some(AddKind::Guest));
		}
		View::Menu => studio.build(Side::Layers, Some(1)),
		View::LockedMenu => {
			studio.add_card(
				PAGE,
				Source::Browser {
					url: "https://example.com/scoreboard".into(),
					width: 800,
					height: 600,
				},
			);
			studio.lock(true);
		}
		View::More => {
			studio.build(Side::Layers, Some(1));
			studio.more();
		}
		View::Setting(Setting::Hotkeys) => {
			studio.bind(
				&crate::controls::Action::Panic,
				hotkeys::Binding {
					modifiers: egui::Modifiers::MAC_CMD,
					key: winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::F9),
					name: winit::keyboard::Key::Named(winit::keyboard::NamedKey::F9),
				},
			);
			studio.open(Setting::Hotkeys);
		}
		View::Setting(setting) | View::OnAirSetting(setting) => studio.open(*setting),
		View::Servers(_) => studio.open(Setting::Destinations),
		View::FlaggedDestinations => {
			studio.open(Setting::Destinations);
			studio.seek(&ctx, "Failover relay");
		}
		View::ModsOn => studio.turn(Page::Mods),
		View::PagesMenu => studio.turn(Page::Studio),
		View::Restart | View::CustomCanvas => studio.open(Setting::Show),
		View::GuestsFailed => studio.open(Setting::Guests),
		View::Health => studio.details(),
		View::Hover
		| View::Going
		| View::GoingToServers
		| View::OnAirServers { .. }
		| View::Said(_)
		| View::History
		| View::Unsaved
		| View::PadHover
		| View::RemovePrompt
		| View::ShowMenu
		| View::ShowMenuLive
		| View::OnAir
		| View::Recording
		| View::EndConfirm
		| View::OnAirHealth { .. } => {}
		View::OffAir(scene) => studio.edit_off_air(scene),
		View::Stalled => studio.build(Side::Layers, Some(1)),
		View::Drop(_) => studio.build(Side::Layers, None),
		View::Dual { format, index, off_air } => {
			studio.build(Side::Layers, *index);
			studio.edit_format(*format);
			if let Some(scene) = off_air {
				studio.edit_off_air(scene);
			}
		}
		View::DualAdded => {
			studio.build(Side::Layers, None);
			studio.edit_format(moq_scene::Format::Portrait);
			studio.edit_off_air("Break");
			let source = Source::Image {
				path: "person.jpg".into(),
			};
			studio.add_card("Person", source);
		}
		View::Palette(_) => {
			let key = |code, name: &str| hotkeys::Binding {
				modifiers: egui::Modifiers::NONE,
				key: winit::keyboard::PhysicalKey::Code(code),
				name: winit::keyboard::Key::Character(name.into()),
			};
			use crate::controls::Action;
			use winit::keyboard::KeyCode;
			studio.bind(&Action::Panic, key(KeyCode::F9, "F9"));
			studio.bind(&Action::Scene("Main".into()), key(KeyCode::F1, "F1"));
			studio.bind(&Action::Record, key(KeyCode::Numpad0, "0"));
		}
	}
	let engine = harness.engine();
	if let View::Stalled = view {
		let stalled = Duration::from_secs(4);
		engine.state.lock().unwrap().stalled.insert("host".into(), stalled);
	}
	if let View::AddGuests = view {
		let connect = url::Url::parse("https://relay.example/show").unwrap();
		let page = url::Url::parse("https://join.studio.moq.dev/").unwrap();
		let key = crate::guests::tests::key("show/room", &[""], &[""]);
		let room = crate::guests::Room::new(&connect, "room", key, page, crate::guests::tests::EXPIRY).unwrap();
		engine.join(Some(crate::guests::Joining::offline(room))).unwrap();
		let room = engine.room().expect("the room joined");
		let nothing = (&moq_scene::Collection::new(), &moq_scene::History::new());
		for broadcast in ["Robin/camera.hang", "Sam/camera.hang", "Sam/screen.hang"] {
			room.observe(&moq_net::Path::new(broadcast).unwrap(), true, nothing.0, nothing.1);
		}
		// Robin is heard once in a scene, as placing them does; Sam is not.
		let mut state = engine.state.lock().unwrap();
		let mut draft = state.collection().draft("Hear `Robin`");
		draft.hear("Robin").unwrap();
		state.commit(draft, None).unwrap();
	}
	if let View::OnAir
	| View::EndConfirm
	| View::OnAirHealth { .. }
	| View::OnAirServers { .. }
	| View::OnAirSetting(_)
	| View::Restart
	| View::ShowMenuLive = view
	{
		controls.go_live().expect("going live starts");
		runtime
			.block_on(kio::clock::timeout(SETTLE, async {
				// The rate in Health takes two samples of the live stream.
				while engine.on_air().live().is_none()
					|| (matches!(view, View::OnAirHealth { .. }) && engine.health.lock().unwrap().uplink.sent.is_none())
				{
					kio::clock::sleep(Duration::from_millis(20)).await;
				}
			}))
			.unwrap_or_else(|_| panic!("the studio goes live: {:?}", controls.refused.lock().unwrap()));
	}
	if let View::OnAirServers { .. } = view {
		use crate::health::Sending;
		runtime
			.block_on(kio::clock::timeout(SETTLE, async {
				// One takes it, once graded, and the other says why not.
				loop {
					let sent = engine.health.lock().unwrap().destinations.clone();
					if let [taken, refused] = &sent[..]
						&& taken.state == Sending::Live
						&& taken.sent.is_some_and(|sent| sent.as_bps() > 0)
						&& matches!(refused.state, Sending::Failed(_))
					{
						break;
					}
					kio::clock::sleep(Duration::from_millis(20)).await;
				}
			}))
			.unwrap_or_else(|_| panic!("each server settles: {:?}", engine.destinations()));
	}
	runtime
		.block_on(kio::clock::timeout(SETTLE, settle(&mut harness, &engine)))
		.expect("the sources and pictures settle");
	match view {
		View::Hover => hover(&mut harness),
		View::Recording => {
			engine.recorder.start(false).expect("start recording the program");
			harness.step();
			harness.get_by_label_contains("Stop recording");
		}
		// Pressed once the window settled, which the check, started over,
		// would otherwise pass in, going live.
		View::Going | View::GoingToServers => {
			let App::Studio(studio) = &mut harness.state_mut().app else {
				panic!("the studio stays open")
			};
			studio.going();
			harness.run_steps(4);
		}
		View::Servers(Some(button)) => {
			harness.get_by_label(button).click();
			harness.run_steps(4);
		}
		View::OnAirServers { settings: true } => {
			let App::Studio(studio) = &mut harness.state_mut().app else {
				panic!("the studio stays open")
			};
			studio.open(Setting::Destinations);
			harness.run_steps(4);
		}
		View::OnAirServers { settings: false } => {
			harness.get_by_label("Unhealthy").click();
			harness.run_steps(4);
			harness.get_by_label("Fix RTMP 2");
		}
		View::EndConfirm => {
			harness.get_by_label("Live: end the stream").click();
			harness.run_steps(4);
		}
		View::FirstLaunchWithheld { asked: true } => {
			harness.get_by_label("Screen").click();
			harness.run_steps(4);
			// Clear of the card, which the pointer would light.
			harness.hover_at(egui::Pos2::ZERO);
			harness.run_steps(4);
		}
		View::FirstLaunchFailed => {
			harness.get_by_label("Camera").click();
			harness.run_steps(4);
			assert!(harness.query_by_label("Try again").is_some());
		}
		View::Restart => {
			harness.get_by_label("720p").click();
			harness.run_steps(4);
		}
		View::PagesMenu => {
			harness.get_by_label(crate::ui::PAGES).click();
			harness.run_steps(4);
		}
		View::CustomCanvas => {
			harness.get_all_by_label("Custom").next().unwrap().click();
			harness.run_steps(4);
		}
		View::AddGuests => {
			harness.get_by_role(Role::TextInput).click();
			harness.run_steps(2);
			harness.get_by_role(Role::TextInput).type_text("Alex");
			harness.run_steps(2);
			harness.get_by_label("Invite").click();
			harness.run_steps(4);
			harness.get_by_label("Copy link").click();
			harness.run_steps(1);
		}
		View::GuestsFailed => runtime
			.block_on(kio::clock::timeout(SETTLE, async {
				while harness.query_by_label_contains("Guests cannot join").is_none() {
					harness.step();
					kio::clock::sleep(Duration::from_millis(20)).await;
				}
			}))
			.expect("the room fails to join at launch"),
		View::OnAir if engine.state.lock().unwrap().collection().portrait => runtime
			.block_on(kio::clock::timeout(SETTLE, async {
				// Each picture's rate shows once health hears what its video
				// sent, both in the program's broadcast, told apart by shape,
				// as a label such as `video H.264 360x640` says.
				let sending = |tall: bool| {
					let report = engine.health.lock().unwrap();
					report.program.iter().any(|track| {
						let size = track
							.label
							.strip_prefix("video ")
							.and_then(|label| label.rsplit_once(' '));
						let shape = size
							.and_then(|(_, size)| size.split_once('x'))
							.and_then(|(width, height)| Some(width.parse::<u32>().ok()? < height.parse::<u32>().ok()?));
						shape == Some(tall) && track.sent.is_some()
					})
				};
				while !(sending(false) && sending(true)) {
					harness.step();
					kio::clock::sleep(Duration::from_millis(20)).await;
				}
				harness.run_steps(2);
			}))
			.expect("both pictures send"),
		View::OnAirHealth { details } => {
			let pill = ["Healthy", "Starting", "Degraded", "Unhealthy"]
				.into_iter()
				.find_map(|name| harness.query_by_label(name))
				.expect("the health dot");
			pill.click();
			harness.run_steps(2);
			if *details {
				// A changing problem above the button can move it between
				// pointer events. Activate the button by its accessible ID.
				harness.get_by_label("Details").click_accesskit();
				harness.run_steps(4);
				harness.get_by_label("Round trip");
				harness.get_by_label("Media written");
			} else {
				harness.get_by_label("Encoder");
			}
			harness.get_all_by_label("Sent to relay").next().expect("relay rate");
			harness.get_all_by_label("Uplink loss").next().expect("loss rate");
			for label in ["Watching", "Viewers", "Reporting"] {
				assert!(harness.query_by_label(label).is_none(), "{label}");
			}
		}
		View::MixMenu => {
			harness.get_by_label("Audio scene Headphones").click_secondary();
			harness.run_steps(4);
		}
		View::Stalled => {
			runtime
				.block_on(kio::clock::timeout(SETTLE, async {
					while engine.health.lock().unwrap().stalled == 0 {
						kio::clock::sleep(Duration::from_millis(20)).await;
					}
				}))
				.expect("the health dot counts the stalled camera");
			harness.run_steps(2);
			harness.get_by_label("What happened to host").click();
			harness.run_steps(4);
			harness.get_by_label("Open it again");
		}
		View::Menu | View::LockedMenu => {
			let row = if matches!(view, View::LockedMenu) { PAGE } else { "host" };
			harness.get_all_by_label(row).next().unwrap().click_secondary();
			harness.run_steps(4);
		}
		View::ShowMenu => {
			harness.get_by_label("The show").click();
			harness.run_steps(4);
		}
		View::ShowMenuLive => {
			harness.get_by_label("The show").click();
			harness.run_steps(4);
			harness.get_by_label("New show").hover();
			// egui shows a tooltip once the pointer rests half a second.
			harness.run_steps(4);
		}
		View::Drop(drop) => drag(&mut harness, &engine, *drop),
		View::Palette(query) => {
			harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::K);
			harness.run_steps(2);
			if !query.is_empty() {
				harness.get_by_role(Role::TextInput).type_text(query);
			}
			harness.run_steps(4);
		}
		View::PadHover => {
			harness.get_by_label("Interview").hover();
			harness.run_steps(4);
		}
		View::RemovePrompt => {
			harness.get_by_label("Break").hover();
			harness.run_steps(2);
			harness.get_by_label("Scene options").click();
			harness.run_steps(2);
			harness.get_by_label("Remove").click();
			harness.run_steps(4);
		}
		View::History => {
			harness
				.get_all(by().label_contains("Mute "))
				.next()
				.expect("a sound to mute")
				.click();
			harness.run_steps(2);
			harness.get_by_label("History").click();
			harness.run_steps(4);
		}
		View::Unsaved => {
			let theirs = std::fs::read_to_string("show.toml").unwrap() + "\n# Edited by hand.\n";
			std::fs::write("show.toml", &theirs).unwrap();
			harness
				.get_all(by().label_contains("Mute "))
				.next()
				.expect("a sound to mute")
				.click();
			harness.run_steps(2);
			engine.save().expect_err("saved over an outside edit");
			assert_eq!(std::fs::read_to_string("show.toml").unwrap(), theirs);
			harness.run_steps(4);
		}
		_ => {}
	}
	fresh_glyphs(&mut harness);
	if let View::Said(text) = view {
		// The first frame sizes the message and the second paints it.
		// Show it fresh in both so renderer load cannot age it between frames.
		for _ in 0..2 {
			let App::Studio(studio) = &mut harness.state_mut().app else {
				panic!("the studio stays open")
			};
			studio.say(text);
			harness.step();
		}
		harness.get_by_label(text);
	}
	let image = harness.render().unwrap();
	if let View::AddMicrophonesFailed = view {
		harness.get_by_label("Could not list microphones");
		harness.get_by_label("Try again");
		harness.get_by_label("Add System audio");
	}
	if let View::FirstLaunchWayland = view {
		harness.get_by_label("Screen").click();
		harness.run_steps(2);
		let state = engine.state.lock().unwrap();
		assert_eq!(state.collection().sources.get("Screen"), Some(&Source::PickedDisplay));
	}
	if let View::LockedMenu = view {
		harness.get_by_label("Interact").click();
		harness.run_steps(2);
		harness.get_by_label("Stop").click();
		harness.run_steps(2);
		// Below the title bar's Close, beside the long heading.
		harness
			.get_all_by_label("Close")
			.max_by(|a, b| a.rect().top().total_cmp(&b.rect().top()))
			.unwrap()
			.click();
		harness.run_steps(2);
		let App::Studio(studio) = &harness.state().app else {
			unreachable!()
		};
		assert!(!studio.selected());
	}
	if let View::Unsaved = view {
		// Out of the way now it is drawn, so quitting saves.
		std::fs::remove_file("show.toml").unwrap();
	}
	image
}

/// Pack egui's glyphs anew from the frame about to be drawn. They are packed
/// in the order text first appears, and a glyph's edge samples its
/// neighbour's, so a view whose text changed while it settled, such as the
/// health dot's on a show with a failed source, would otherwise draw a pixel
/// differently from run to run. New font definitions repack the atlas.
fn fresh_glyphs(harness: &mut Harness<'_, Window>) {
	let ctx = harness.ctx.clone();
	let fonts = ctx.fonts(|fonts| fonts.definitions().clone());
	let mut other = fonts.clone();
	other
		.families
		.insert(egui::FontFamily::Name("repack".into()), Vec::new());
	ctx.set_fonts(other);
	harness.step();
	ctx.set_fonts(fonts);
	harness.step();
}

/// A window whose studio ends with it, however the test returns.
///
/// Fields drop in order, so the window lets go of the studio before it quits.
/// A test's own handles on the engine drop sooner still, declared after this.
pub(crate) struct TestWindow<'a> {
	harness: Harness<'a, Window>,
	quit: Quit<'a>,
}

impl TestWindow<'_> {
	/// The studio open in the window.
	pub(crate) fn engine(&self) -> Arc<engine::Engine> {
		self.quit.started.get().expect("a studio is open")
	}
}

impl<'a> std::ops::Deref for TestWindow<'a> {
	type Target = Harness<'a, Window>;

	fn deref(&self) -> &Self::Target {
		&self.harness
	}
}

impl std::ops::DerefMut for TestWindow<'_> {
	fn deref_mut(&mut self) -> &mut Self::Target {
		&mut self.harness
	}
}

/// Ends the studio in `started` on drop as quitting does, and fails the test
/// unless the engine's last reference drops too.
struct Quit<'a> {
	started: Arc<crate::Started>,
	runtime: &'a tokio::runtime::Runtime,
}

impl Quit<'_> {
	fn quit(&self) {
		let engine = self.started.take().expect("the window opened a studio");
		let saved = crate::shutdown(&engine, self.runtime.handle());
		self.runtime.block_on(engine.release()).expect("the studio is released");
		saved.expect("the show saves");
	}
}

impl std::ops::Drop for Quit<'_> {
	fn drop(&mut self) {
		if !std::thread::panicking() {
			return self.quit();
		}
		// The engine's threads keep it alive until it stops, so a failed test
		// quits too. A second panic, as on state the first poisoned, would abort
		// before the first is reported, so it ends here, having printed itself.
		let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.quit()));
	}
}

/// A window on `app`, `size` large, keeping the studio it starts.
pub(crate) fn window<'a>(
	app: App,
	gpu: &engine::Gpu,
	runtime: &'a tokio::runtime::Runtime,
	size: egui::Vec2,
	recent: recent::Recent,
) -> TestWindow<'a> {
	let opener = show::Opener {
		gpu: gpu.clone(),
		runtime: runtime.handle().clone(),
		flags: Default::default(),
		client: Default::default(),
		quic: Default::default(),
		credentials: stream::Credentials::memory(),
		windowed: false,
	};
	let render = runtime.block_on(gpu.render_state()).unwrap();
	let started = Arc::<crate::Started>::default();
	let kept = started.clone();
	let harness = Harness::builder()
		// Studio draws its own window buttons here. They leave less room
		// for page tabs than macOS's traffic lights at the same width.
		.with_os(egui::os::OperatingSystem::Nix)
		.with_size(size)
		.renderer(egui_kittest::wgpu::WgpuTestRenderer::from_render_state(render.clone()))
		.build_eframe(move |cc| {
			crate::kit::install(&cc.egui_ctx);
			Window {
				app,
				render: render.clone(),
				opener,
				started: kept,
				recent,
				// The view's own, never the user's storage.
				shows: Some(std::path::absolute("shows").unwrap()),
				aired: None,
				keyboard: hotkeys::Keyboard::default(),
				notice: None,
				failed: Default::default(),
				closed: Default::default(),
				exiting: Default::default(),
				protected: false,
				#[cfg(unix)]
				control: None,
			}
		});
	TestWindow {
		harness,
		quit: Quit { started, runtime },
	}
}

/// Draw the kit's gallery, with a sheet over it if `sheet`.
fn gallery(render: egui_wgpu::RenderState, sheet: bool, scale: f32) -> image::RgbaImage {
	let mut harness = Harness::builder()
		.with_size(SIZE)
		.with_pixels_per_point(scale)
		.renderer(egui_kittest::wgpu::WgpuTestRenderer::from_render_state(render))
		.build_eframe(|cc| {
			crate::kit::install(&cc.egui_ctx);
			crate::kit::gallery::Gallery::new(sheet)
		});
	// Enough for the popover and the sheet to settle where they open.
	harness.run_steps(4);
	harness.render().unwrap()
}

/// Draw a launch screen without starting a show.
fn launch_screen(render: egui_wgpu::RenderState, draw: impl Fn(&mut egui::Ui)) -> image::RgbaImage {
	let renderer = egui_kittest::wgpu::WgpuTestRenderer::from_render_state(render);
	let mut installed = false;
	let mut harness = Harness::builder().with_size(SIZE).renderer(renderer).build_ui(|ui| {
		// Its fonts are there from the next frame.
		if !std::mem::replace(&mut installed, true) {
			crate::kit::install(ui.ctx());
			return;
		}
		draw(ui);
	});
	harness.run_steps(4);
	harness.render().unwrap()
}

/// A file the system drops, which the studio reads by its path.
#[derive(Debug)]
pub(crate) struct Dropped(pub(crate) std::path::PathBuf);

impl egui::DroppedFile for Dropped {
	fn path(&self) -> &Path {
		&self.0
	}

	fn bytes(&self) -> Result<Vec<u8>, String> {
		unreachable!("the studio reads the file itself")
	}
}

/// The start of an AVI, a video the studio cannot play.
pub(crate) const AVI: &[u8] = b"RIFF\x04\0\0\0AVI ";

/// A file on the picture as `drop` has it, from the show's directory.
fn drag(harness: &mut Harness<'_, Window>, engine: &engine::Engine, drop: Drop) {
	// A white ring, as the mock-up's logo.
	let logo = image::RgbaImage::from_fn(400, 400, |x, y| {
		let distance = ((x as f32 - 200.0).powi(2) + (y as f32 - 200.0).powi(2)).sqrt();
		match (120.0..190.0).contains(&distance) {
			true => image::Rgba([255, 255, 255, 255]),
			false => image::Rgba([0, 0, 0, 0]),
		}
	});
	let dir = std::env::current_dir().unwrap();
	let outside = tempfile::tempdir().unwrap();
	// The drop that copies the logo in brings it from outside the show.
	match drop {
		Drop::Placed => logo.save(outside.path().join("logo.png")).unwrap(),
		_ => logo.save(dir.join("logo.png")).unwrap(),
	}
	std::fs::write(dir.join("intro.avi"), AVI).unwrap();

	// Away from every layer, or on the host's picture at the right.
	let (path, at) = match drop {
		Drop::Hover => (dir.join("logo.png"), egui::pos2(470.0, 330.0)),
		Drop::Replace => (dir.join("logo.png"), egui::pos2(985.0, 330.0)),
		Drop::Refused => (dir.join("intro.avi"), egui::pos2(470.0, 330.0)),
		Drop::Placed => (outside.path().join("logo.png"), egui::pos2(470.0, 330.0)),
	};
	harness.input_mut().events.push(egui::Event::PointerMoved(at));
	match drop {
		Drop::Hover => harness.input_mut().hovered_files.push(egui::HoveredFile {
			path: Some(path.clone()),
			..Default::default()
		}),
		Drop::Replace | Drop::Refused | Drop::Placed => {
			harness.input_mut().dropped_files.push(Arc::new(Dropped(path.clone())))
		}
	}
	harness.run_steps(4);
	if let Drop::Placed = drop {
		// Read and copied on a thread of its own.
		let selected = |harness: &mut Harness<'_, Window>| match &harness.state().app {
			App::Studio(studio) => studio.selected(),
			_ => false,
		};
		let placed = async {
			while !selected(harness) {
				kio::clock::sleep(Duration::from_millis(20)).await;
				harness.step();
			}
		};
		tokio::runtime::Handle::current()
			.block_on(kio::clock::timeout(SETTLE, placed))
			.expect("the dropped logo is placed");
		assert_eq!(
			std::fs::read(dir.join("logo.png")).unwrap(),
			std::fs::read(&path).unwrap(),
			"copied beside the show"
		);
		// Away from the pointer, as a person moves on, and with the source's
		// picture opened and drawn.
		harness.input_mut().events.push(egui::Event::PointerGone);
		tokio::runtime::Handle::current()
			.block_on(kio::clock::timeout(SETTLE, settle(harness, engine)))
			.expect("the dropped logo's picture settles");
	}
}

/// Mute the first sound, open the health dot's popover, and rest the pointer
/// on undo until its tooltip shows.
fn hover(harness: &mut Harness<'_, Window>) {
	harness
		.get_all(by().label_contains("Mute "))
		.next()
		.expect("a sound to mute")
		.click();
	harness.run_steps(2);
	harness.get_by_label("No relay").click();
	harness.run_steps(2);
	harness.get_by_label_contains("Undo: Mute").hover();
	// egui shows a tooltip once the pointer rests half a second.
	harness.run_steps(4);
}

/// The other shows the Show menu lists: a few recent ones, beside the
/// view's directory, opened before it.
pub(crate) fn recent_shows() -> recent::Recent {
	let day = 24 * 3600;
	let now = recent::now();
	let shows = [
		("Friday Night Ranked", Some((3 * day, 3 * 3600 + 120))),
		("Sunday Chill", Some((6 * day, 6000))),
		("Podcast with Sam", None),
	];
	let mut recent = recent::Recent::default();
	// Oldest first, so the first is the latest opened.
	for (index, (name, live)) in shows.into_iter().enumerate().rev() {
		let path = std::path::absolute(format!("{name}.toml")).unwrap();
		std::fs::write(&path, "").unwrap();
		recent.opened(&path, now - 21 * day + (5 - index as u64) * 3600);
		if let Some((ago, lasted)) = live {
			recent.aired(&path, recent::Aired { at: now - ago, lasted });
		}
	}
	recent
}

/// The devices a first launch finds: a camera, and a screen.
pub(crate) fn first_devices() -> devices::Listing {
	let pick = |name: &str, source| devices::Pick {
		name: name.into(),
		source,
		size: None,
	};
	devices::Listing {
		cameras: Ok(vec![pick(
			"Sony A6400",
			Source::Camera {
				id: Some("a6400".into()),
			},
		)]),
		displays: Ok(vec![pick("Built-in display", Source::Display { id: Some("1".into()) })]),
		windows: Ok(Vec::new()),
		microphones: Ok(Vec::new()),
		system_audio: None,
		blocked: Vec::new(),
	}
}

/// The devices of a first launch whose camera and screen listings failed.
fn failed_devices() -> devices::Listing {
	devices::Listing {
		cameras: Err(devices::Error::retryable("Camera access was denied")),
		displays: Err(devices::Error::retryable("The screen-sharing portal did not respond")),
		windows: Ok(Vec::new()),
		microphones: Ok(Vec::new()),
		system_audio: None,
		blocked: Vec::new(),
	}
}

/// The devices of a Mac whose user has not allowed Screen Recording and
/// refused the microphone.
fn withheld_devices() -> devices::Listing {
	let withheld = || Err(devices::Error::retryable("macOS has not allowed Screen Recording"));
	let pick = |name: &str, source| devices::Pick {
		name: name.into(),
		source,
		size: None,
	};
	devices::Listing {
		displays: withheld(),
		windows: withheld(),
		microphones: Ok(vec![pick(
			"Desk mic (CoreAudio)",
			Source::Microphone {
				id: Some("desk".into()),
			},
		)]),
		system_audio: Some(devices::system_pick()),
		blocked: vec![devices::Privacy::Screen, devices::Privacy::Microphone],
		..first_devices()
	}
}

/// A desk's devices, as Add lists them: two cameras, two displays, two
/// windows, two microphones, and the system's sound.
pub(crate) fn add_devices() -> devices::Listing {
	let pick = |name: &str, source| devices::Pick {
		name: name.into(),
		source,
		size: None,
	};
	let camera = |id: &str| Source::Camera { id: Some(id.into()) };
	let display = |id: &str| Source::Display { id: Some(id.into()) };
	let window = |id: &str| Source::Window { id: id.into() };
	let mic = |id: &str| Source::Microphone { id: Some(id.into()) };
	devices::Listing {
		cameras: Ok(vec![
			pick("Sony A6400", camera("a6400")),
			pick("Laptop camera", camera("facetime")),
		]),
		displays: Ok(vec![pick("Display 1", display("1")), pick("Display 2", display("2"))]),
		windows: Ok(vec![
			pick("Season 4 (Neon Drift)", window("41")),
			pick("Run of show (Notes)", window("42")),
		]),
		microphones: Ok(vec![
			pick("Desk mic (PipeWire)", mic("desk")),
			pick("Headset (PipeWire)", mic("headset")),
		]),
		system_audio: Some(devices::system_pick()),
		blocked: Vec::new(),
	}
}

/// Wait until every source has started, health has reported that state, and the
/// program has drawn every thumbnail phase once, then draw.
///
/// egui's clock advances with each step, so draw a fixed number of frames
/// regardless of how long the program takes to settle.
pub(crate) async fn settle(harness: &mut Harness<'_, Window>, engine: &engine::Engine) {
	// The thumbnails and preview the view shows, which the compositor draws
	// only once a frame asks for them.
	harness.step();
	let mut since: Option<u64> = None;
	loop {
		let rendered = engine.stats.rendered.load(Ordering::Relaxed);
		let (started, framerate) = {
			let state = engine.state.lock().unwrap();
			let started = state.sources.iter().all(|(_, feed)| {
				!matches!(feed.status(), Status::Starting) && !matches!(feed.track(), Some(Status::Starting))
			});
			(started, u64::from(state.compositor.canvas().framerate))
		};
		let period = (framerate / u64::from(moq_scene::Detail::default().rate.max(1))).max(1);
		match since {
			None if started => {
				since = Some(rendered);
				if engine.on_air().live().is_none() {
					engine.grade_now(kio::clock::now());
				}
			}
			Some(since) if rendered > since + period => break,
			_ => {}
		}
		// The program draws on a clock of its own, at the canvas rate.
		kio::clock::sleep(Duration::from_millis(20)).await;
	}
	// Twice: once for egui to lay out what it learned, once to draw it.
	harness.run_steps(2);
}
