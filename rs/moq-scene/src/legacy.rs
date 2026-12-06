//! Scene files from before sound was layers, whose audio scenes held the
//! sounds apart from cuts, loaded as layers.
//!
//! The program heard its audio scene's sounds whichever scene was on, so
//! each becomes a layer of every scene: a sound with no picture, or one no
//! layer places, gets a sound layer in each scene that lacks it, and one a
//! layer already shows plays where that layer is. Each layer of a sound the
//! program's or the recording's audio scene left out keeps out of that mix
//! by its toggle, and a sound neither held is muted. A stinger's clip needs
//! no layer: the program and the recording play it as it runs. Other audio
//! scenes, such as one for headphones, and the audio scene a published scene
//! picked, have no layer to become, so they go.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::{Collection, Error, Item, Mixdown, Rect};

/// One audio scene, as the file held it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scene {
	name: String,
	#[serde(default)]
	program: bool,
	#[serde(default)]
	recorded: bool,
	#[serde(default)]
	sounds: BTreeSet<String>,
	#[serde(default)]
	scenes: BTreeSet<String>,
}

/// A file's audio scenes, taken out of it before it loads.
pub(crate) struct Audio {
	scenes: Vec<Scene>,
}

impl Audio {
	/// Take the audio scenes out of a scene file's `table`, and each scene's
	/// pick of one, or `None` for a file without them.
	pub(crate) fn take(table: &mut toml::Table) -> Result<Option<Self>, Error> {
		if let Some(toml::Value::Array(scenes)) = table.get_mut("scenes") {
			for scene in scenes {
				if let toml::Value::Table(scene) = scene {
					scene.remove("audio");
				}
			}
		}
		let Some(scenes) = table.remove("audio_scenes") else {
			return Ok(None);
		};
		let scenes = Vec::<Scene>::deserialize(scenes).map_err(|err| Error::Format(format!("audio_scenes: {err}")))?;
		Ok(Some(Self { scenes }))
	}

	/// The sources the audio scene called `name` reaches, through the audio
	/// scenes it holds, each once.
	fn heard(&self, name: &str) -> BTreeSet<&str> {
		let by_name: BTreeMap<&str, &Scene> = self.scenes.iter().map(|scene| (scene.name.as_str(), scene)).collect();
		let mut next = vec![name];
		let mut seen = BTreeSet::new();
		let mut heard = BTreeSet::new();
		while let Some(name) = next.pop() {
			let Some(scene) = by_name.get(name).filter(|_| seen.insert(name)) else {
				continue;
			};
			heard.extend(scene.sounds.iter().map(String::as_str));
			next.extend(scene.scenes.iter().map(String::as_str));
		}
		heard
	}

	/// Make `collection`'s layers play what the audio scenes did.
	pub(crate) fn apply(self, collection: &mut Collection) {
		let program = self.scenes.iter().find(|scene| scene.program);
		let recorded = self.scenes.iter().find(|scene| scene.recorded).or(program);
		let stream: BTreeSet<String> = program
			.map(|scene| self.heard(&scene.name).into_iter().map(String::from).collect())
			.unwrap_or_default();
		let recording: BTreeSet<String> = recorded
			.map(|scene| self.heard(&scene.name).into_iter().map(String::from).collect())
			.unwrap_or_default();
		let sounds: Vec<String> = (collection.sources.iter())
			.filter(|(_, source)| source.has_audio())
			.map(|(name, _)| name.clone())
			.collect();
		for name in sounds {
			let (streamed, recorded) = (stream.contains(&name), recording.contains(&name));
			if !streamed && !recorded {
				collection.audio.entry(name).or_default().muted = true;
				continue;
			}
			// A stinger's clip plays on the program and the recording as it
			// runs, with no layer.
			if collection.transition.stinger() == Some(name.as_str()) {
				continue;
			}
			let placed = (collection.layers())
				.any(|(_, items)| items.iter().any(|item| collection.capture(&item.source) == name));
			let picture = collection.sources[&name].has_video();
			if !picture || !placed {
				// A file of this age has no toggles, so every layer streams.
				for at in 0..collection.scenes.len() {
					let layer = crate::Layer::scene(&collection.scenes[at].name);
					if !collection.heard([layer], Mixdown::Stream).contains(name.as_str()) {
						collection.scenes[at]
							.items
							.insert(0, Item::new(name.clone(), Rect::default()));
					}
				}
			}
			let scenes = collection.scenes.iter_mut().map(|scene| &mut scene.items);
			let lists: Vec<&mut Vec<Item>> = scenes.chain([&mut collection.top]).collect();
			for items in lists {
				for item in items.iter_mut() {
					if capture(&collection.sources, &item.source) == name {
						item.stream = streamed;
						item.recording = recorded;
					}
				}
			}
		}
	}
}

/// Whether a history file's `table` holds an edit from before sound was
/// layers: one to the audio scenes, or to a scene that picked one. None of
/// its entries can apply to the file loaded as layers, so they all drop.
pub(crate) fn stale(table: &toml::Table) -> bool {
	table.iter().any(|(key, value)| match value {
		toml::Value::String(target) => key == "target" && target == "audio_scenes",
		// A scene, which names its layers.
		toml::Value::Table(table) if table.contains_key("items") && table.contains_key("audio") => true,
		toml::Value::Table(table) => stale(table),
		toml::Value::Array(values) => values.iter().any(|value| match value {
			toml::Value::Table(table) => (table.contains_key("items") && table.contains_key("audio")) || stale(table),
			_ => false,
		}),
		_ => false,
	})
}

/// The source whose capture `name` shows, as [`Collection::capture`] finds
/// it, from `sources` alone, so the items can be borrowed beside them.
fn capture<'a>(sources: &'a BTreeMap<String, crate::Source>, name: &'a str) -> &'a str {
	let name = match sources.get(name) {
		Some(crate::Source::Role { source: Some(source) }) => source.as_str(),
		_ => name,
	};
	match sources.get(name) {
		Some(crate::Source::Clone { source }) => source,
		_ => name,
	}
}

#[cfg(test)]
mod tests {
	use crate::{Collection, Layer, Mixdown, Rect};

	/// A file with audio scenes loads as layers that play what its program's
	/// and its recording's audio scenes did, nested ones included; what
	/// neither held is muted; a stinger's clip gets no layer; and the scenes'
	/// picks and other audio scenes go.
	#[test]
	fn audio_scenes_load_as_layers() {
		let text = r#"
version = 1

[canvas]
width = 1920
height = 1080
framerate = 30

[sources.cam]
kind = "camera"

[sources.mic]
kind = "microphone"

[sources.music]
kind = "system_audio"

[sources.guest]
kind = "broadcast"
path = "room/guest"

[sources.sting]
kind = "media"
path = "sting.mkv"

[sources.clip]
kind = "media"
path = "clip.mkv"

[transition]
kind = "stinger"
source = "sting"
cut = "300ms"

[[scenes]]
name = "Main"
audio = "Headphones"
items = [
	{ source = "cam", rect = { x = 0, y = 0, width = 1920, height = 1080 } },
	{ source = "guest", rect = { x = 0, y = 0, width = 640, height = 360 } },
	{ source = "clip", rect = { x = 0, y = 0, width = 640, height = 360 } },
]

[[scenes]]
name = "Break"
items = [{ source = "cam", rect = { x = 0, y = 0, width = 1920, height = 1080 } }]

[[audio_scenes]]
name = "Voices"
sounds = ["mic", "guest"]

[[audio_scenes]]
name = "Stream"
program = true
sounds = ["music", "sting"]
scenes = ["Voices"]

[[audio_scenes]]
name = "Recording"
recorded = true
scenes = ["Voices"]

[[audio_scenes]]
name = "Headphones"
sounds = ["clip"]
"#;
		let collection = Collection::from_toml(text).unwrap();
		let heard = |scene: &str, mixdown| collection.heard([Layer::scene(scene)], mixdown);
		// The guest plays where they are placed; the sounds with no picture
		// everywhere; the clip only the headphones heard where placed, muted.
		assert_eq!(heard("Main", Mixdown::Stream), ["clip", "guest", "mic", "music"].into());
		assert_eq!(heard("Main", Mixdown::Recording), ["clip", "guest", "mic"].into());
		assert_eq!(heard("Break", Mixdown::Stream), ["mic", "music"].into());
		assert_eq!(heard("Break", Mixdown::Recording), ["mic"].into());
		let sound = |scene: &str, source: &str| {
			let items = &collection.scene(scene).unwrap().items;
			items.iter().filter(|item| item.source == source).count()
		};
		assert_eq!((sound("Main", "mic"), sound("Break", "mic")), (1, 1));
		assert_eq!(sound("Break", "guest"), 0);
		assert_eq!(sound("Main", "sting") + sound("Break", "sting"), 0, "no layer");
		let items = &collection.scene("Break").unwrap().items;
		let mic = items.iter().find(|item| item.source == "mic").unwrap();
		assert_eq!(mic.rect, Rect::default());
		assert_eq!(items.last().unwrap().source, "cam", "sound layers behind the pictures");
		assert!(collection.audio["clip"].muted, "only the headphones heard it");
		assert!(!collection.audio.get("mic").is_some_and(|audio| audio.muted));

		// A history of edits to the audio scenes drops whole, as the scene
		// file it went with no longer has them.
		let history = r#"
version = 1
position = 2

[[entries]]
label = "Add audio scene"
[[entries.changes]]
target = "audio_scenes"
before = []
after = [{ name = "Stream", program = true }]

[[entries]]
label = "Rename scene"
[[entries.changes]]
target = "scenes"
before = [{ name = "Main", audio = "Stream", items = [] }]
after = [{ name = "Live", audio = "Stream", items = [] }]
"#;
		let (history, dropped) = crate::History::from_toml(history, &collection).unwrap();
		assert_eq!((history.entries().len(), dropped), (0, 2));
		let table: toml::Table = toml::from_str("version = 1\nposition = 0\n").unwrap();
		assert!(!super::stale(&table));

		// It saves as layers, and loads back the same.
		let saved = collection.to_toml().unwrap();
		assert!(!saved.contains("audio_scenes") && !saved.contains("audio ="), "{saved}");
		assert_eq!(Collection::from_toml(&saved).unwrap(), collection);
	}
}
