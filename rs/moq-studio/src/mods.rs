//! Mods: the features most streamers never use, each off until switched on
//! on the MODS page. While one is off, no page, menu, hotkey list, palette,
//! or Settings pane shows it, its hotkeys and a phone's presses do nothing,
//! and the show does not use it. They are kept per user, beside the hotkeys,
//! since most are about how the operator works rather than the show.

use std::sync::atomic::{AtomicU16, Ordering};

/// A feature most streamers never use, built in but hidden until switched on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Mod {
	/// Per-layer Stream and Recording toggles, for a recording mixed apart
	/// from the stream. Saved as `Audio`, the name older builds read, so the
	/// setting holds across versions.
	#[serde(rename = "Audio")]
	Mix,
	/// The REVIEW page, the replay buffer, clips, and markers.
	Review,
	/// Scene slots and layers keeping out of the way.
	Layout,
	/// Portrait shows, and going out in both formats at once.
	Formats,
	/// Cue a scene, then take it.
	Studio,
	/// The multiview window.
	Multiview,
	/// Phones paired as remotes.
	Remote,
	/// Scenes and sources published on their own, and scenes of their own size.
	Published,
	/// The GRAPH page.
	Graph,
	/// Where a layer's source shows elsewhere, sharing its look, and a copy
	/// of its own to edit apart.
	Linked,
	/// A room guests join from a link: Settings, Guests and Add's Guest.
	Guests,
}

impl Mod {
	/// Each mod, in the order the MODS page lists them.
	pub const ALL: [Self; 11] = [
		Self::Guests,
		Self::Mix,
		Self::Review,
		Self::Studio,
		Self::Layout,
		Self::Formats,
		Self::Multiview,
		Self::Remote,
		Self::Published,
		Self::Linked,
		Self::Graph,
	];

	pub fn name(self) -> &'static str {
		match self {
			Self::Mix => "Separate recording mix",
			Self::Review => "Replay & review",
			Self::Layout => "Smart layout",
			Self::Formats => "Both formats",
			Self::Studio => "Studio mode",
			Self::Multiview => "Multiview",
			Self::Remote => "Phone remote",
			Self::Published => "Published scenes",
			Self::Graph => "Scene graph",
			Self::Linked => "Linked layers",
			Self::Guests => "Guest rooms",
		}
	}

	/// Who it is for, in a line under its name.
	pub fn who(self) -> &'static str {
		match self {
			Self::Mix => "For shows whose recording needs a mix of its own.",
			Self::Review => "For gaming and sports streams that replay the big moment.",
			Self::Layout => "For talk shows whose guests come and go.",
			Self::Formats => "For streaming to phones in portrait, alone or beside landscape.",
			Self::Studio => "For producers who line up the next shot before it airs.",
			Self::Multiview => "For producers with a second monitor.",
			Self::Remote => "For streamers away from the desk, or a co-host on a phone.",
			Self::Published => "For feeding other apps and studios a scene or source of their own.",
			Self::Graph => "For tinkerers who want to see and wire everything at once.",
			Self::Linked => "For shows reusing a camera across many scenes.",
			Self::Guests => "For podcasts and interviews with people joining from a browser.",
		}
	}

	/// The picture of what it adds, a still of the window with it on, as
	/// `just mod-pictures` renders it.
	pub fn picture(self) -> &'static [u8] {
		match self {
			Self::Mix => include_bytes!("../mods/mix.webp"),
			Self::Review => include_bytes!("../mods/review.webp"),
			Self::Layout => include_bytes!("../mods/layout.webp"),
			Self::Formats => include_bytes!("../mods/formats.webp"),
			Self::Studio => include_bytes!("../mods/studio.webp"),
			Self::Multiview => include_bytes!("../mods/multiview.webp"),
			Self::Remote => include_bytes!("../mods/remote.webp"),
			Self::Published => include_bytes!("../mods/published.webp"),
			Self::Graph => include_bytes!("../mods/graph.webp"),
			Self::Linked => include_bytes!("../mods/linked.webp"),
			Self::Guests => include_bytes!("../mods/guests.webp"),
		}
	}

	/// What it adds, in a line under its name.
	pub fn help(self) -> &'static str {
		match self {
			Self::Mix => {
				"Keep a layer's sound out of the stream or the recording alone, such as music only one may carry."
			}
			Self::Review => "A REVIEW page: replay the last moments, save clips, and mark moments of the stream.",
			Self::Layout => "Slots that tile a scene's guests, and layers that keep out of the way of what matters.",
			Self::Formats => "A portrait show, or a portrait picture for phones beside the landscape one.",
			Self::Studio => "Cue a scene off air, then TAKE it or AUTO it live by the transition.",
			Self::Multiview => "A window of every scene and source, for a second monitor.",
			Self::Remote => "Phones paired by a QR code drive the scenes, TAKE, and the mutes.",
			Self::Published => {
				"Scenes and sources as broadcasts of their own, at their own size, with their own virtual camera."
			}
			Self::Graph => "Every source and scene, drawn as one map you can wire.",
			Self::Linked => {
				"Where else a layer's source shows, sharing its look, and a copy of its own to edit it apart."
			}
			Self::Guests => "A room on your relay that guests join from a link, and a Guest button in Add.",
		}
	}

	/// What else the palette finds it by.
	pub fn words(self) -> &'static [&'static str] {
		match self {
			Self::Mix => &["mix", "recording", "stream", "music", "split"],
			Self::Review => &["replay", "clip", "marker", "instant"],
			Self::Layout => &["slots", "keep out of the way", "dodge", "tile"],
			Self::Formats => &["portrait", "vertical", "dual", "phones"],
			Self::Studio => &["cue", "take", "preview", "next"],
			Self::Multiview => &["monitor", "tiles"],
			Self::Remote => &["phone", "pair", "qr"],
			Self::Published => &["publish", "broadcast", "scene size", "virtual camera"],
			Self::Graph => &["wires", "nodes", "map"],
			Self::Linked => &["linked", "independent", "copy", "shared"],
			Self::Guests => &["guest", "room", "invite", "interview", "podcast"],
		}
	}

	fn bit(self) -> u16 {
		1 << self as u16
	}
}

/// The mods switched on, which hotkeys read from outside the window's frames.
#[derive(Default)]
pub struct Mods(AtomicU16);

impl Mods {
	/// Whether `which` is on.
	pub fn on(&self, which: Mod) -> bool {
		self.0.load(Ordering::Relaxed) & which.bit() != 0
	}

	/// Switch `which` on or off.
	pub fn set(&self, which: Mod, on: bool) {
		match on {
			true => self.0.fetch_or(which.bit(), Ordering::Relaxed),
			false => self.0.fetch_and(!which.bit(), Ordering::Relaxed),
		};
	}

	/// Each mod on, as this user's settings keep them: by name, so a mod
	/// added or reordered leaves the others as they were.
	pub fn saved(&self) -> Vec<Mod> {
		Mod::ALL.into_iter().filter(|which| self.on(*which)).collect()
	}

	/// Switch on exactly the mods `saved` names.
	pub fn load(&self, saved: &[Mod]) {
		let bits = saved.iter().fold(0, |bits, which| bits | which.bit());
		self.0.store(bits, Ordering::Relaxed);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn each_mod_switches_alone() {
		let mods = Mods::default();
		for which in Mod::ALL {
			assert!(!mods.on(which), "{which:?} starts off");
		}
		mods.set(Mod::Review, true);
		mods.set(Mod::Graph, true);
		mods.set(Mod::Review, false);
		let on: Vec<Mod> = Mod::ALL.into_iter().filter(|which| mods.on(*which)).collect();
		assert_eq!(on, [Mod::Graph]);
	}

	#[test]
	fn load_replaces() {
		let mods = Mods::default();
		mods.set(Mod::Studio, true);
		mods.load(&[Mod::Remote, Mod::Mix]);
		assert_eq!(mods.saved(), [Mod::Mix, Mod::Remote], "only those, in the page's order");
	}

	/// Each picture decodes, at the size `just mod-pictures` makes them.
	#[test]
	fn each_mod_has_a_picture() {
		for which in Mod::ALL {
			let picture = image::load_from_memory_with_format(which.picture(), image::ImageFormat::WebP)
				.unwrap_or_else(|err| panic!("{which:?}'s picture: {err}"));
			assert_eq!((picture.width(), picture.height()), (640, 400), "{which:?}");
		}
	}
}
