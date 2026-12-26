//! Mods: the features most streamers never use, each off until switched on
//! on the MODS page. While one is off, no page, menu, hotkey list, palette,
//! or Settings pane shows it, its hotkeys do nothing, and the show does not
//! use it. They are kept per user, beside the hotkeys, since most are about
//! how the operator works rather than the show.

use std::sync::atomic::{AtomicU16, Ordering};

use serde::Deserialize as _;
use serde::de::IntoDeserializer;
use serde::de::value::Error;

/// A feature most streamers never use, built in but hidden until switched on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Mod {
	/// Audio scenes, their sends, and the MIX page.
	Audio,
	/// The REVIEW page, the replay buffer, clips, and markers.
	Review,
	/// Scene slots and layers keeping out of the way.
	Layout,
	/// Portrait shows, and going out in both formats at once.
	Formats,
	/// Scenes and sources published on their own, and scenes of their own size.
	Published,
	/// Where a layer's source shows elsewhere, sharing its look, and a copy
	/// of its own to edit apart.
	Linked,
	/// A room guests join from a link: Settings, Guests and Add's Guest.
	Guests,
}

/// A mod as it is saved, by its name, or one since removed: read as a
/// [`Mod`], it would lose every mod saved beside it.
#[derive(serde::Deserialize)]
#[serde(field_identifier)]
pub enum Saved {
	Name(String),
}

/// The mods `saved` holds, without those since removed.
pub fn kept(saved: Vec<Saved>) -> Vec<Mod> {
	let mods = saved.into_iter().map(|Saved::Name(name)| {
		let name: serde::de::value::StringDeserializer<Error> = name.into_deserializer();
		Mod::deserialize(name)
	});
	mods.filter_map(Result::ok).collect()
}

impl Mod {
	/// Each mod, in the order the MODS page lists them.
	pub const ALL: [Self; 7] = [
		Self::Guests,
		Self::Audio,
		Self::Review,
		Self::Layout,
		Self::Formats,
		Self::Published,
		Self::Linked,
	];

	pub fn name(self) -> &'static str {
		match self {
			Self::Audio => "Audio scenes & routes",
			Self::Review => "Replay & review",
			Self::Layout => "Smart layout",
			Self::Formats => "Both formats",
			Self::Published => "Published scenes",
			Self::Linked => "Linked layers",
			Self::Guests => "Guest rooms",
		}
	}

	/// Who it is for, in a line under its name.
	pub fn who(self) -> &'static str {
		match self {
			Self::Audio => "For shows whose headphones or recording need a mix of their own.",
			Self::Review => "For gaming and sports streams that replay the big moment.",
			Self::Layout => "For talk shows whose guests come and go.",
			Self::Formats => "For streaming to phones in portrait, alone or beside landscape.",
			Self::Published => "For feeding other apps and studios a scene or source of their own.",
			Self::Linked => "For shows reusing a camera across many scenes.",
			Self::Guests => "For podcasts and interviews with people joining from a browser.",
		}
	}

	/// The picture of what it adds, a still of the window with it on, as
	/// `just mod-pictures` renders it.
	pub fn picture(self) -> &'static [u8] {
		match self {
			Self::Audio => include_bytes!("../mods/audio.webp"),
			Self::Review => include_bytes!("../mods/review.webp"),
			Self::Layout => include_bytes!("../mods/layout.webp"),
			Self::Formats => include_bytes!("../mods/formats.webp"),
			Self::Published => include_bytes!("../mods/published.webp"),
			Self::Linked => include_bytes!("../mods/linked.webp"),
			Self::Guests => include_bytes!("../mods/guests.webp"),
		}
	}

	/// What it adds, in a line under its name.
	pub fn help(self) -> &'static str {
		match self {
			Self::Audio => {
				"Separate mixes for the stream, headphones, and the recording, on a MIX page with sends and routes."
			}
			Self::Review => "A REVIEW page: replay the last moments, save clips, and mark moments of the stream.",
			Self::Layout => "Slots that tile a scene's guests, and layers that keep out of the way of what matters.",
			Self::Formats => "A portrait show, or a portrait picture for phones beside the landscape one.",
			Self::Published => {
				"Scenes and sources as broadcasts of their own, at their own size, with their own virtual camera."
			}
			Self::Linked => {
				"Where else a layer's source shows, sharing its look, and a copy of its own to edit it apart."
			}
			Self::Guests => "A room on your relay that guests join from a link, and a Guest button in Add.",
		}
	}

	/// What else the palette finds it by.
	pub fn words(self) -> &'static [&'static str] {
		match self {
			Self::Audio => &["mix", "bus", "sends", "headphones", "monitor"],
			Self::Review => &["replay", "clip", "marker", "instant"],
			Self::Layout => &["slots", "keep out of the way", "dodge", "tile"],
			Self::Formats => &["portrait", "vertical", "dual", "phones"],
			Self::Published => &["publish", "broadcast", "scene size", "virtual camera"],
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
		mods.set(Mod::Linked, true);
		mods.set(Mod::Review, false);
		let on: Vec<Mod> = Mod::ALL.into_iter().filter(|which| mods.on(*which)).collect();
		assert_eq!(on, [Mod::Linked]);
	}

	#[test]
	fn load_replaces() {
		let mods = Mods::default();
		mods.set(Mod::Layout, true);
		mods.load(&[Mod::Formats, Mod::Guests]);
		assert_eq!(
			mods.saved(),
			[Mod::Guests, Mod::Formats],
			"only those, in the page's order"
		);
	}

	/// Mods survive being saved, and one since removed goes alone.
	#[test]
	fn a_removed_mod_goes_alone() {
		#[derive(serde::Serialize)]
		enum Before {
			Studio,
			Guests,
		}
		let mut storage = crate::hotkeys::tests::Memory::default();
		eframe::set_value(&mut storage, "mods", &Mod::ALL.to_vec());
		assert_eq!(eframe::get_value(&storage, "mods").map(kept), Some(Mod::ALL.to_vec()));
		eframe::set_value(&mut storage, "mods", &vec![Before::Studio, Before::Guests]);
		assert_eq!(eframe::get_value(&storage, "mods").map(kept), Some(vec![Mod::Guests]));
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
