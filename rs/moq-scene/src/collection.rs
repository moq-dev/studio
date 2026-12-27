//! The scene graph, and the TOML file a [`Collection`] saves to.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::Error;
use crate::format::{Format, Placement};
use crate::text::Text;

/// Everything a studio composes: the program's canvas, the sources, and the
/// scenes that place them.
///
/// Saved with [`to_toml`](Self::to_toml) and loaded with
/// [`from_toml`](Self::from_toml). The file names devices, files, and broadcast
/// paths, never a relay URL or a token, so it is safe to commit and share.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collection {
	/// The size and frame rate shared by every scene.
	pub canvas: Canvas,
	/// Whether the show goes out in portrait too, beside the landscape
	/// canvas. Every scene is drawn again on the turned canvas, each item
	/// at its [portrait](Item::portrait) place. Only a landscape canvas turns.
	#[serde(default, skip_serializing_if = "is_false")]
	pub portrait: bool,
	/// How a scene is taken to program, short of a cut.
	#[serde(default)]
	pub transition: Transition,
	/// Every source, by its unique name. Scenes refer to sources by that name,
	/// so one camera can appear in many scenes while being opened once.
	#[serde(default)]
	pub sources: BTreeMap<String, Source>,
	/// The gain, mute, and sync delay of each source with sound, by source
	/// name, in every audio scene that holds it. A source without an entry
	/// plays at unity.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	pub audio: BTreeMap<String, Audio>,
	/// The filters on each picture-carrying source, by source name, applied
	/// wherever the source is placed. A source without an entry is unfiltered.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	pub video: BTreeMap<String, Video>,
	/// The scenes, in the order the scene list shows them.
	#[serde(default)]
	pub scenes: Vec<Scene>,
	/// The audio scenes, in the order the scene list shows them after the
	/// scenes: one on program, and any others for recordings, headphones, or to nest.
	#[serde(default = "AudioScene::defaults", skip_serializing_if = "AudioScene::are_default")]
	pub audio_scenes: Vec<AudioScene>,
	/// The top layer: items drawn over whichever scene is on program, and in
	/// the off-air stage, back to front, so they stay on
	/// across scene switches (a downstream keyer). They do not fade with a
	/// transition.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub top: Vec<Item>,
}

impl Collection {
	/// The scene file format version this build reads and writes.
	///
	/// A file names its version, and loading any other one fails rather than
	/// guessing at fields whose meaning changed.
	pub const VERSION: u32 = 1;

	/// An empty collection with one blank scene on a 1080p, 30 fps canvas.
	pub fn new() -> Self {
		Self {
			canvas: Canvas::default(),
			portrait: false,
			transition: Transition::default(),
			sources: BTreeMap::new(),
			audio: BTreeMap::new(),
			video: BTreeMap::new(),
			scenes: vec![Scene::new("Scene")],
			audio_scenes: AudioScene::defaults(),
			top: Vec::new(),
		}
	}

	/// Parse and validate a scene file.
	pub fn from_toml(text: &str) -> Result<Self, Error> {
		let table = versioned(text)?;
		let collection = Self::deserialize(table).map_err(|err| Error::Format(err.to_string()))?;
		collection.validate()?;
		Ok(collection)
	}

	/// Serialize to the scene file format, `version` first.
	pub fn to_toml(&self) -> Result<String, Error> {
		self.validate()?;
		let body = toml::to_string(self).map_err(|err| Error::Format(err.to_string()))?;
		Ok(format!("version = {}\n\n{body}", Self::VERSION))
	}

	/// The scene called `name`.
	pub fn scene(&self, name: &str) -> Option<&Scene> {
		self.scenes.iter().find(|scene| scene.name == name)
	}

	/// The scene `id` names, under whatever name it has now, or `None` once it
	/// is removed.
	pub fn scene_by_id(&self, id: SceneId) -> Option<&Scene> {
		self.scenes.iter().find(|scene| scene.id == id)
	}

	/// The identity of the scene called `name`, to follow it by from now on.
	pub fn scene_id(&self, name: &str) -> Option<SceneId> {
		self.scene(name).map(|scene| scene.id)
	}

	/// The items of `layer`, or `None` for a scene that does not exist.
	pub fn items(&self, layer: &Layer) -> Option<&[Item]> {
		match &layer.scene {
			Some(scene) => self.scene(scene).map(|scene| scene.items.as_slice()),
			None => Some(&self.top),
		}
	}

	/// The items of `layer`, or `None` once its scene is removed.
	pub fn items_by_id(&self, layer: LayerId) -> Option<&[Item]> {
		match layer {
			LayerId::Scene(scene) => self.scene_by_id(scene).map(|scene| scene.items.as_slice()),
			LayerId::Top => Some(&self.top),
		}
	}

	/// The item `id` names in `layer`, wherever it is there now.
	pub fn item_by_id(&self, layer: LayerId, id: Id) -> Option<&Item> {
		self.items_by_id(layer)?.iter().find(|item| item.id == id)
	}

	/// Where the item `id` names is in `layer` now, back to front.
	pub fn index_of_item(&self, layer: LayerId, id: Id) -> Option<usize> {
		self.items_by_id(layer)?.iter().position(|item| item.id == id)
	}

	/// The layer holding the item `id` names.
	pub fn layer_of_item(&self, id: Id) -> Option<LayerId> {
		let scenes = self.scenes.iter().map(|scene| LayerId::Scene(scene.id));
		let mut layers = scenes.chain([LayerId::Top]);
		layers.find(|layer| self.item_by_id(*layer, id).is_some())
	}

	/// `layer` by the name it has now, as an [`Edit`](crate::Edit) names it,
	/// or `None` once its scene is removed.
	pub fn layer_by_id(&self, layer: LayerId) -> Option<Layer> {
		match layer {
			LayerId::Scene(scene) => self.scene_by_id(scene).map(|scene| Layer::scene(&scene.name)),
			LayerId::Top => Some(Layer::top()),
		}
	}

	/// Run `edit` on the items of `layer`, or return `None` for a scene that
	/// does not exist.
	pub(crate) fn edit_items<T>(&mut self, layer: &Layer, edit: impl FnOnce(&mut Vec<Item>) -> T) -> Option<T> {
		match &layer.scene {
			None => Some(edit(&mut self.top)),
			Some(name) => {
				let scene = self.scenes.iter_mut().find(|scene| &scene.name == name)?;
				Some(edit(&mut scene.items))
			}
		}
	}

	/// Every layer: the scenes in order, then the top layer.
	pub fn layers(&self) -> impl Iterator<Item = (Layer, &[Item])> {
		let scenes = self
			.scenes
			.iter()
			.map(|scene| (Layer::scene(&scene.name), scene.items.as_slice()));
		scenes.chain([(Layer::top(), self.top.as_slice())])
	}

	/// The scene recordings hold, or `None` for the program.
	pub fn recorded(&self) -> Option<&Scene> {
		self.scenes.iter().find(|scene| scene.recorded)
	}

	/// The scene the panic key cuts to, if one is marked safe.
	pub fn safe(&self) -> Option<&Scene> {
		self.scenes.iter().find(|scene| scene.safe)
	}

	/// The audio scene called `name`.
	pub fn audio_scene(&self, name: &str) -> Option<&AudioScene> {
		self.audio_scenes.iter().find(|scene| scene.name == name)
	}

	/// The audio scene the program broadcast carries. Only an invalid
	/// collection, such as one an edit is part way through, has none.
	pub fn program_audio(&self) -> Option<&str> {
		let program = self.audio_scenes.iter().find(|scene| scene.program);
		program.map(|scene| scene.name.as_str())
	}

	/// The audio scene recordings hold: the one picked for them, or the one
	/// on program.
	pub fn recorded_audio(&self) -> Option<&str> {
		let recorded = self.audio_scenes.iter().find(|scene| scene.recorded);
		recorded
			.map(|scene| scene.name.as_str())
			.or_else(|| self.program_audio())
	}

	/// The sources whose sound the audio scene called `scene` plays: those it
	/// holds, and those of the audio scenes it holds, and so on, each once.
	pub fn heard(&self, scene: &str) -> BTreeSet<&str> {
		let mut heard = BTreeSet::new();
		for scene in self.reached_audio(scene) {
			heard.extend(scene.sounds.iter().map(String::as_str));
		}
		heard
	}

	/// Whether the audio scene called `scene` holds the one called `nested`,
	/// directly or through others.
	pub fn nests(&self, scene: &str, nested: &str) -> bool {
		let mut reached = self.reached_audio(scene).into_iter();
		reached.any(|scene| scene.scenes.contains(nested))
	}

	/// The audio scene called `scene` and every one it holds, directly or
	/// through others, each once.
	fn reached_audio(&self, scene: &str) -> Vec<&AudioScene> {
		let mut scenes = vec![scene];
		let mut seen = BTreeSet::new();
		let mut reached = Vec::new();
		while let Some(scene) = scenes.pop() {
			let Some(scene) = self.audio_scene(scene).filter(|scene| seen.insert(&scene.name)) else {
				continue;
			};
			scenes.extend(scene.scenes.iter().map(String::as_str));
			reached.push(scene);
		}
		reached
	}

	/// A scene can go on program if it exists.
	pub fn takes(&self, scene: SceneId) -> Result<(), Error> {
		match self.refuses(scene) {
			Some(why) => Err(Error::Invalid(why)),
			None => Ok(()),
		}
	}

	/// Why `scene` cannot go on program, if it cannot, as its pad says.
	pub fn refuses(&self, scene: SceneId) -> Option<String> {
		self.scene_by_id(scene).is_none().then(|| "the scene is gone".into())
	}

	/// Join each file a source reads onto `dir`, the scene file's directory,
	/// so a copy of the collection kept anywhere else reads the same files.
	pub fn root(&mut self, dir: &std::path::Path) {
		for source in self.sources.values_mut() {
			if let Some(path) = source.path_mut() {
				*path = dir.join(&path);
			}
		}
	}

	/// The scene drawn by this source, if any.
	pub fn nested(&self, name: &str) -> Option<&str> {
		match self.sources.get(name)? {
			Source::Scene { scene } => Some(scene),
			_ => None,
		}
	}

	/// The visible items `layers` draw in `format`'s picture, then those of
	/// each scene they draw through a scene source, and so on, each scene
	/// once, leaving out those shown only in the other picture.
	pub fn drawn(&self, layers: impl IntoIterator<Item = LayerId>, format: Format) -> Vec<&Item> {
		if format == Format::Portrait && !self.portrait {
			return Vec::new();
		}
		self.visible(layers, Some(format))
	}

	/// Follow nested scenes, using the visibility already resolved by
	/// [`Self::formatted`] when no format is specified.
	pub(crate) fn visible(&self, layers: impl IntoIterator<Item = LayerId>, format: Option<Format>) -> Vec<&Item> {
		let shown = |item: &&Item| item.visible && format.is_none_or(|format| item.shown_in(format));
		let mut items = Vec::new();
		for layer in layers {
			let found = self.items_by_id(layer).unwrap_or_default();
			items.extend(found.iter().filter(shown));
		}
		let mut nested = BTreeSet::new();
		let mut next = 0;
		while let Some(item) = items.get(next) {
			if let Some(name) = self.nested(&item.source)
				&& let Some(scene) = self.scene(name)
				&& nested.insert(name)
			{
				items.extend(scene.items.iter().filter(shown));
			}
			next += 1;
		}
		items
	}

	/// Refuse a scene that draws itself, directly or through other scenes,
	/// shown or hidden, since it would never finish drawing.
	fn validate_nesting(&self) -> Result<(), Error> {
		// Walked with a stack of its own rather than the call stack, which a
		// long enough chain of scenes would overflow.
		let mut done = BTreeSet::new();
		for root in &self.scenes {
			if done.contains(root.name.as_str()) {
				continue;
			}
			// The scenes drawing the one walked, each with how many of its
			// items are walked.
			let mut path = vec![(root, 0)];
			while let Some(&mut (scene, ref mut walked)) = path.last_mut() {
				let Some(item) = scene.items.get(*walked) else {
					done.insert(scene.name.as_str());
					path.pop();
					continue;
				};
				*walked += 1;
				let Some(nested) = self.nested(&item.source) else {
					continue;
				};
				let Some(nested) = self.scene(nested).filter(|nested| !done.contains(nested.name.as_str())) else {
					continue;
				};
				if let Some(at) = path.iter().position(|(on, _)| on.name == nested.name) {
					let through: Vec<String> = path[at + 1..].iter().map(|(on, _)| format!("`{}`", on.name)).collect();
					let mut err = format!("scene `{}` draws itself", nested.name);
					if !through.is_empty() {
						err = format!("{err} through {}", through.join(", "));
					}
					return Err(Error::Invalid(err));
				}
				path.push((nested, 0));
			}
		}

		Ok(())
	}

	/// The filters `item` draws through: its source's, then its own.
	pub fn filters<'a>(&'a self, item: &'a Item) -> impl Iterator<Item = &'a Filter> {
		let source = self.video.get(&item.source);
		let source = source.map(|video| video.filters.as_slice());
		source.unwrap_or_default().iter().chain(&item.filters)
	}

	/// What `item` shows of its source's picture: its source's crop, then its own.
	pub fn crop(&self, item: &Item) -> Crop {
		let source = self.video.get(&item.source).map(|video| video.crop);
		source.unwrap_or_default().then(&item.crop)
	}

	/// Check what the types cannot: the canvas can be encoded, names are
	/// unique, one scene at most is
	/// recorded and one at most safe, which can go on program, every item,
	/// audio and video entry names a source that exists, and every crop and
	/// filter's settings are in range.
	pub fn validate(&self) -> Result<(), Error> {
		self.canvas.validate()?;

		let mut names = BTreeSet::new();
		let mut ids = BTreeSet::new();
		for scene in &self.scenes {
			if scene.name.is_empty() {
				return Err(Error::Invalid("a scene has an empty name".into()));
			}
			// Only a bug copies a scene without a fresh identity; refused, it
			// never shares one scene's place on program with another.
			if !ids.insert(scene.id) {
				return Err(Error::Invalid(format!(
					"scene `{}` is another scene under the same identity",
					scene.name
				)));
			}
			if !names.insert(scene.name.as_str()) {
				return Err(Error::Invalid(format!("two scenes are named `{}`", scene.name)));
			}
		}
		let mut recorded = self.scenes.iter().filter(|scene| scene.recorded);
		if let (Some(first), Some(second)) = (recorded.next(), recorded.next()) {
			return Err(Error::Invalid(format!(
				"scenes `{}` and `{}` are both recorded, but recordings hold one",
				first.name, second.name
			)));
		}
		let mut safe = self.scenes.iter().filter(|scene| scene.safe);
		if let (Some(first), Some(second)) = (safe.next(), safe.next()) {
			return Err(Error::Invalid(format!(
				"scenes `{}` and `{}` are both safe, but the panic key cuts to one",
				first.name, second.name
			)));
		}
		let mut ids = BTreeSet::new();
		for (layer, items) in self.layers() {
			for item in items {
				// Only a bug copies a layer without a fresh identity; refused,
				// it never shares one layer's state with another.
				if !ids.insert(item.id) {
					return Err(Error::Invalid(format!(
						"`{}` in {layer} is another layer under the same identity",
						item.source
					)));
				}
				if !self.sources.contains_key(&item.source) {
					return Err(Error::Invalid(format!(
						"{layer} places `{}`, which is not a source",
						item.source
					)));
				}
				item.rect.validate(&layer, &item.source)?;
				let on = format!("`{}` in {layer}", item.source);
				item.shape
					.validate()
					.map_err(|err| Error::Invalid(format!("{on}: {err}")))?;
				item.crop
					.validate()
					.map_err(|err| Error::Invalid(format!("{on}: {err}")))?;
				validate_filters(&item.filters, &on)?;
			}
		}

		if let Some(name) = self.sources.keys().find(|name| name.is_empty()) {
			return Err(Error::Invalid(format!("a source has an empty name: `{name}`")));
		}
		let unnamed = |source: &Source| source.path().is_some_and(|path| path.as_os_str().is_empty());
		if let Some((name, _)) = self.sources.iter().find(|(_, source)| unnamed(source)) {
			return Err(Error::Invalid(format!("`{name}` names no file")));
		}
		for (name, source) in &self.sources {
			source.validate(name)?;
			if let Source::Scene { scene } = source
				&& self.scene(scene).is_none()
			{
				return Err(Error::Invalid(format!(
					"`{name}` draws scene `{scene}`, which is not a scene"
				)));
			}
		}

		for (name, video) in &self.video {
			if !self.sources.get(name).is_some_and(Source::has_video) {
				return Err(Error::Invalid(format!(
					"video settings for `{name}`, which is not a source with a picture"
				)));
			}
			let on = format!("`{name}`");
			video
				.crop
				.validate()
				.map_err(|err| Error::Invalid(format!("{on}: {err}")))?;
			validate_filters(&video.filters, &on)?;
		}

		self.validate_nesting()?;
		self.validate_formats()?;
		// Checked once the scenes it draws are, so a panic never finds out.
		if let Some(safe) = self.safe()
			&& let Some(why) = self.refuses(safe.id)
		{
			return Err(Error::Invalid(format!(
				"{why}, but it is the safe scene the panic key cuts to"
			)));
		}

		self.validate_audio_scenes()?;
		let filter_keys: BTreeMap<String, moq_audio::filter::Key> = self
			.sources
			.iter()
			.filter(|(_, source)| matches!(source, Source::Microphone { .. } | Source::SystemAudio))
			.map(|(name, _)| (name.clone(), moq_audio::filter::Chain::default().key()))
			.collect();
		for (name, audio) in &self.audio {
			let Some(source) = self.sources.get(name) else {
				return Err(Error::Invalid(format!(
					"audio settings for `{name}`, which is not a source"
				)));
			};
			if !audio.gain.is_finite() || audio.gain < 0.0 {
				return Err(Error::Invalid(format!("`{name}` has gain {}", audio.gain)));
			}
			if !(-1.0..=1.0).contains(&audio.pan) {
				return Err(Error::Invalid(format!(
					"`{name}` has pan {}, outside -1 to 1",
					audio.pan
				)));
			}
			if audio.delay > moq_audio::bus::MAX_DELAY {
				return Err(Error::Invalid(format!(
					"`{name}` is held back {:?}, past the longest, {:?}",
					audio.delay,
					moq_audio::bus::MAX_DELAY
				)));
			}
			if audio.filters.is_empty() {
				continue;
			}
			if !matches!(source, Source::Microphone { .. } | Source::SystemAudio) {
				return Err(Error::Invalid(format!(
					"audio filters for `{name}`, which is not a microphone or system-audio source"
				)));
			}
			let filters = audio
				.filters
				.iter()
				.map(|filter| {
					filter
						.runtime(name, &filter_keys)
						.map_err(|err| Error::Invalid(format!("audio filter on `{name}`: {err}")))
				})
				.collect::<Result<Vec<_>, _>>()?;
			moq_audio::filter::Chain::default()
				.set(filters)
				.map_err(|err| Error::Invalid(format!("audio filters on `{name}`: {err}")))?;
		}

		Ok(())
	}

	/// Check the audio scenes: each named once, one on program and one at
	/// most recorded, each holding sources with sound and other audio scenes
	/// but never itself, and each scene's pick naming one.
	fn validate_audio_scenes(&self) -> Result<(), Error> {
		let mut names = BTreeSet::new();
		for scene in &self.audio_scenes {
			if scene.name.is_empty() {
				return Err(Error::Invalid("an audio scene has an empty name".into()));
			}
			if !names.insert(scene.name.as_str()) {
				return Err(Error::Invalid(format!("two audio scenes are named `{}`", scene.name)));
			}
		}
		let flagged = |flag: fn(&AudioScene) -> bool| -> Vec<String> {
			let scenes = self.audio_scenes.iter().filter(|scene| flag(scene));
			scenes.map(|scene| format!("`{}`", scene.name)).collect()
		};
		let program = flagged(|scene| scene.program);
		if program.len() != 1 {
			let found = match program.is_empty() {
				true => "none".to_string(),
				false => program.join(" and "),
			};
			return Err(Error::Invalid(format!("one audio scene is on program, not {found}")));
		}
		let recorded = flagged(|scene| scene.recorded);
		if recorded.len() > 1 {
			return Err(Error::Invalid(format!(
				"audio scenes {} are recorded, but recordings hold one",
				recorded.join(" and ")
			)));
		}
		for scene in &self.audio_scenes {
			let on = &scene.name;
			let silent = |sound: &&String| !self.sources.get(*sound).is_some_and(Source::has_audio);
			if let Some(sound) = scene.sounds.iter().find(silent) {
				return Err(Error::Invalid(format!(
					"audio scene `{on}` holds `{sound}`, which is not a source with sound"
				)));
			}
			if let Some(nested) = scene.scenes.iter().find(|nested| !names.contains(nested.as_str())) {
				return Err(Error::Invalid(format!(
					"audio scene `{on}` holds `{nested}`, which is not an audio scene"
				)));
			}
			if self.nests(on, on) {
				return Err(Error::Invalid(format!("audio scene `{on}` holds itself")));
			}
		}
		Ok(())
	}
}

/// Parse a TOML file of this build's [`Collection::VERSION`], without its
/// `version` key: the scene file, and the clipboard format that carries its
/// sources and items.
pub(crate) fn versioned(text: &str) -> Result<toml::Table, Error> {
	let mut table: toml::Table = toml::from_str(text).map_err(|err| Error::Format(err.to_string()))?;
	let version = match table.remove("version") {
		Some(toml::Value::Integer(version)) => version,
		Some(other) => return Err(Error::Format(format!("`version` must be an integer, got {other}"))),
		None => return Err(Error::Format("missing `version`".into())),
	};
	if version != i64::from(Collection::VERSION) {
		return Err(Error::Version {
			found: version,
			supported: Collection::VERSION,
		});
	}
	Ok(table)
}

impl Default for Collection {
	fn default() -> Self {
		Self::new()
	}
}

/// The output picture: its size and how often it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Canvas {
	/// Width in pixels. Even, since the encoder subsamples chroma.
	pub width: u32,
	/// Height in pixels. Even, since the encoder subsamples chroma.
	pub height: u32,
	/// Pictures drawn and encoded per second.
	pub framerate: u32,
}

impl Canvas {
	/// The canvas size.
	pub fn size(&self) -> moq_video::Size {
		moq_video::Size::new(self.width, self.height)
	}

	/// How often a picture is drawn.
	pub fn framerate(&self) -> moq_video::FrameRate {
		moq_video::FrameRate::new(self.framerate, 1).expect("validated canvas framerate")
	}

	pub(crate) fn validate(&self) -> Result<(), Error> {
		if self.width == 0 || self.height == 0 || !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
			return Err(Error::Invalid(format!(
				"canvas {}x{} must be non-zero and even",
				self.width, self.height
			)));
		}
		moq_video::FrameRate::new(self.framerate, 1)
			.map_err(|err| Error::Invalid(format!("canvas framerate {}: {err}", self.framerate)))?;
		Ok(())
	}
}

impl Default for Canvas {
	fn default() -> Self {
		Self {
			width: 1920,
			height: 1080,
			framerate: 30,
		}
	}
}

/// How the program changes when a scene is taken to it, short of a cut.
///
/// A fade runs at an even pace; the slide and wipe ease in and out, so
/// motion starts and lands gently. One that takes no time is a cut.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Transition {
	/// The incoming scene fades in over the outgoing one.
	Fade {
		/// How long it takes.
		#[serde(with = "humantime_serde")]
		duration: Duration,
	},
	/// The incoming scene pushes the outgoing one off the canvas, both moving
	/// in `direction`.
	Slide {
		/// How long it takes.
		#[serde(with = "humantime_serde")]
		duration: Duration,
		/// Which way the scenes move.
		direction: Direction,
	},
	/// An edge sweeps across the canvas in `direction`, uncovering the
	/// incoming scene behind it.
	Wipe {
		/// How long it takes.
		#[serde(with = "humantime_serde")]
		duration: Duration,
		/// Which way the edge moves.
		direction: Direction,
	},
}

impl Transition {
	/// How long it takes.
	pub fn duration(&self) -> Duration {
		match *self {
			Self::Fade { duration } | Self::Slide { duration, .. } | Self::Wipe { duration, .. } => duration,
		}
	}

	/// How long it takes, to change.
	pub fn duration_mut(&mut self) -> &mut Duration {
		match self {
			Self::Fade { duration } | Self::Slide { duration, .. } | Self::Wipe { duration, .. } => duration,
		}
	}

	/// How far along it looks once `linear` of its time has passed, both from
	/// 0 to 1: as is for a fade, and eased in and out otherwise.
	pub(crate) fn progress(&self, linear: f32) -> f32 {
		match self {
			Self::Fade { .. } => Ease::Linear.apply(linear),
			Self::Slide { .. } | Self::Wipe { .. } => Ease::InOut.apply(linear),
		}
	}
}

/// How a change speeds up and slows down over its time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ease {
	/// At an even pace.
	Linear,
	/// Starting slowly (cubic).
	In,
	/// Landing slowly (cubic).
	Out,
	/// Starting and landing slowly (cubic).
	#[default]
	InOut,
}

impl Ease {
	/// Every curve.
	pub const ALL: [Self; 4] = [Self::Linear, Self::In, Self::Out, Self::InOut];

	/// How far along the change looks once `linear` of its time has passed,
	/// both from 0 to 1.
	pub(crate) fn apply(self, linear: f32) -> f32 {
		let linear = linear.clamp(0.0, 1.0);
		match self {
			Self::Linear => linear,
			Self::In => linear.powi(3),
			Self::Out => 1.0 - (1.0 - linear).powi(3),
			Self::InOut if linear < 0.5 => 4.0 * linear.powi(3),
			Self::InOut => 1.0 - (2.0 - 2.0 * linear).powi(3) / 2.0,
		}
	}
}

impl Default for Transition {
	fn default() -> Self {
		Self::Fade {
			duration: Duration::from_millis(300),
		}
	}
}

/// Which way a [`Transition`] moves across the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
	/// Toward the left edge.
	Left,
	/// Toward the right edge.
	Right,
	/// Toward the top edge.
	Up,
	/// Toward the bottom edge.
	Down,
}

impl Direction {
	/// Every direction.
	pub const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Up, Self::Down];
}

/// One arrangement of sources on the show's canvas.
///
/// Two scenes equal when all but their [`id`](Self::id) does, as two
/// [`Item`]s do.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
	/// Who it is while the studio runs, whatever it is called: a clone, and so
	/// an edit or a rename made to it or an undo putting it back, is the same
	/// scene, while a copy that is another, such as a duplicate, takes a
	/// [fresh](SceneId::fresh) one. The scene file never saves it, so loading
	/// one makes each fresh.
	#[serde(skip, default = "SceneId::fresh")]
	pub id: SceneId,
	/// Unique among the collection's scenes.
	pub name: String,
	/// Whether recordings hold it rather than the program. One scene at most
	/// is recorded.
	#[serde(default, skip_serializing_if = "is_false")]
	pub recorded: bool,
	/// Whether the panic key cuts to it. One scene at most is safe, and it
	/// must be able to go on program.
	#[serde(default, skip_serializing_if = "is_false")]
	pub safe: bool,
	/// What the scene draws, back to front.
	#[serde(default)]
	pub items: Vec<Item>,
}

impl PartialEq for Scene {
	fn eq(&self, other: &Self) -> bool {
		// Listed whole, as an item's are.
		let Self {
			id: _,
			name,
			recorded,
			safe,
			items,
		} = self;
		*name == other.name && *recorded == other.recorded && *safe == other.safe && *items == other.items
	}
}

/// A [`Scene`]'s identity while the studio runs, unique among every scene
/// made since it started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SceneId(u64);

impl SceneId {
	/// One no scene has had yet.
	pub fn fresh() -> Self {
		static NEXT: AtomicU64 = AtomicU64::new(0);
		Self(NEXT.fetch_add(1, Ordering::Relaxed))
	}
}

/// Where a list of items lives, as a [`Layer`] is, by the scene's identity
/// rather than its name, so it is still that scene's once renamed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LayerId {
	/// A scene.
	Scene(SceneId),
	/// The top layer over the program.
	Top,
}

impl Scene {
	/// An empty scene.
	pub fn new(name: impl Into<String>) -> Self {
		Self {
			id: SceneId::fresh(),
			name: name.into(),
			recorded: false,
			safe: false,
			items: Vec::new(),
		}
	}
}

/// Where a list of items lives: a scene, or the top layer over the program.
/// It names the scene as it is called at one moment, as an
/// [`Edit`](crate::Edit) does; hold a [`LayerId`] to follow it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
	/// The scene, or `None` for the top layer.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub scene: Option<String>,
}

impl Layer {
	/// The scene called `name`.
	pub fn scene(name: impl Into<String>) -> Self {
		Self {
			scene: Some(name.into()),
		}
	}

	/// The top layer.
	pub fn top() -> Self {
		Self::default()
	}
}

impl fmt::Display for Layer {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match &self.scene {
			Some(name) => write!(f, "scene `{name}`"),
			None => write!(f, "the always-on-top layers"),
		}
	}
}

/// A source placed in a scene or the top layer.
///
/// Items naming the same source share its capture, crop and filters.
/// Each item applies its own crop and filters on top.
///
/// Two items equal when all but their [`id`](Self::id) does, so a change
/// check reads the file's content alone.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
	/// Who it is while the studio runs, so an edit made to it or an undo
	/// putting it back is the same item, while a copy that is another, such as
	/// a duplicate or a paste, takes a [fresh](Id::fresh) one. The scene file
	/// never saves it, so loading one makes each fresh.
	#[serde(skip, default = "Id::fresh")]
	pub id: Id,
	/// The [`Collection::sources`] entry to draw.
	pub source: String,
	/// Where on the canvas, stretched to fill it.
	pub rect: Rect,
	/// The one format it is shown in, or `None` for both, while the show goes
	/// out in [portrait](Collection::portrait).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub format: Option<Format>,
	/// Where it is drawn in the portrait picture, or `None` where it sits on
	/// the landscape one, scaled to fit, as [`Collection::placement`] has it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub portrait: Option<Placement>,
	/// Whether the item is drawn. A hidden item keeps its place.
	#[serde(default = "yes")]
	pub visible: bool,
	/// Whether the item stays where it is: an editor's pointer passes through
	/// it, so what is in front of a backdrop is never missed for it. It draws
	/// as any other item does.
	#[serde(default, skip_serializing_if = "is_false")]
	pub locked: bool,
	/// The outline it is cut to and the border along it, applied to its rect
	/// before every filter, so a shadow follows the shape.
	#[serde(default, skip_serializing_if = "Shape::is_square")]
	pub shape: Shape,
	/// Trimmed from what its source's crop leaves, before every filter.
	#[serde(default, skip_serializing_if = "Crop::is_none")]
	pub crop: Crop,
	/// This item's own filters, applied after its source's.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub filters: Vec<Filter>,
}

impl PartialEq for Item {
	fn eq(&self, other: &Self) -> bool {
		// Listed whole, so a field added later is compared or left out on
		// purpose.
		let Self {
			id: _,
			source,
			rect,
			format,
			portrait,
			visible,
			locked,
			shape,
			crop,
			filters,
		} = self;
		*source == other.source
			&& *rect == other.rect
			&& *format == other.format
			&& *portrait == other.portrait
			&& *visible == other.visible
			&& *locked == other.locked
			&& *shape == other.shape
			&& *crop == other.crop
			&& *filters == other.filters
	}
}

/// An [`Item`]'s identity while the studio runs, unique among every item
/// made since it started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id(u64);

impl Id {
	/// One no item has had yet.
	pub fn fresh() -> Self {
		static NEXT: AtomicU64 = AtomicU64::new(0);
		Self(NEXT.fetch_add(1, Ordering::Relaxed))
	}
}

impl Item {
	/// `source` shown, uncropped, unfiltered, and still, at `rect`: a new
	/// item.
	pub fn new(source: impl Into<String>, rect: Rect) -> Self {
		Self {
			id: Id::fresh(),
			source: source.into(),
			rect,
			format: None,
			portrait: None,
			visible: true,
			locked: false,
			shape: Shape::default(),
			crop: Crop::default(),
			filters: Vec::new(),
		}
	}

	/// Resize it, in both pictures, as the picture it
	/// shows goes from `was` to `is` in pixels, from its top left corner, so
	/// it is stretched no more than it was.
	pub fn resize(&mut self, was: (u32, u32), is: (u32, u32)) {
		let side = |side: &mut f32, was: u32, is: u32| {
			let (was, is) = (was as f32, is as f32);
			// One at its own size stays exactly so, however often it is resized.
			*side = if (*side - was).abs() < 0.01 {
				is
			} else {
				*side * is / was
			};
		};
		let portrait = self.portrait.as_mut().map(|portrait| &mut portrait.rect);
		for rect in std::iter::once(&mut self.rect).chain(portrait) {
			side(&mut rect.width, was.0, is.0);
			side(&mut rect.height, was.1, is.1);
		}
	}
}

/// The outline an item is cut to, and a border drawn inside it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shape {
	/// How round each corner is, top-left, top-right, bottom-right, then
	/// bottom-left, as a fraction of the item's shorter side: 0 is square,
	/// and 0.5 on every corner makes a square item a circle.
	#[serde(default, skip_serializing_if = "is_square")]
	pub corners: [f32; 4],
	/// How wide the border is in canvas pixels, inside the outline; 0 for none.
	#[serde(default, skip_serializing_if = "is_zero")]
	pub border: f32,
	/// The border's color.
	#[serde(default = "white", skip_serializing_if = "is_white")]
	pub color: Rgba,
}

impl Default for Shape {
	fn default() -> Self {
		Self {
			corners: [0.0; 4],
			border: 0.0,
			color: white(),
		}
	}
}

impl Shape {
	/// Square corners and no border, as an item is cut by default.
	pub fn is_square(&self) -> bool {
		is_square(&self.corners) && self.border == 0.0
	}

	fn validate(&self) -> Result<(), String> {
		if !self.corners.iter().all(|corner| (0.0..=0.5).contains(corner)) {
			return Err(format!(
				"its corners are {:?}; each must be from 0 to 0.5 of its shorter side",
				self.corners
			));
		}
		if !self.border.is_finite() || self.border < 0.0 {
			return Err(format!("its border is {} pixels wide", self.border));
		}
		Ok(())
	}
}

fn is_square(corners: &[f32; 4]) -> bool {
	*corners == [0.0; 4]
}

fn white() -> Rgba {
	Rgba([u8::MAX; 4])
}

fn is_white(color: &Rgba) -> bool {
	*color == white()
}

fn is_zero(value: &f32) -> bool {
	*value == 0.0
}

fn yes() -> bool {
	true
}

fn is_false(value: &bool) -> bool {
	!value
}

/// What a source or item is drawn through, in order.
///
/// Every filter is a pure function of the picture, so every host that composes
/// a scene with moq-scene draws it the same way. The CSS ones mean what the CSS Filter Effects
/// function of the same name does, in the gamma-encoded sRGB the canvas holds,
/// with lengths in canvas pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Filter {
	/// CSS `opacity()`: 0 is transparent and 1 leaves the picture as it is.
	Opacity {
		/// From 0 to 1.
		amount: f32,
	},
	/// CSS `brightness()`: each color channel times `amount`.
	Brightness {
		/// 0 or more: 0 is black and 1 leaves the picture as it is.
		amount: f32,
	},
	/// CSS `contrast()`: each color channel pushed away from middle gray.
	Contrast {
		/// 0 or more: 0 is gray and 1 leaves the picture as it is.
		amount: f32,
	},
	/// CSS `saturate()`.
	Saturate {
		/// 0 or more: 0 is gray, 1 leaves the picture as it is, and more
		/// oversaturates.
		amount: f32,
	},
	/// CSS `grayscale()`.
	Grayscale {
		/// From 0 to 1, where 1 is fully gray.
		amount: f32,
	},
	/// CSS `sepia()`.
	Sepia {
		/// From 0 to 1, where 1 is fully sepia.
		amount: f32,
	},
	/// CSS `invert()`.
	Invert {
		/// From 0 to 1, where 1 is a negative.
		amount: f32,
	},
	/// CSS `hue-rotate()`.
	HueRotate {
		/// The angle around the color wheel.
		degrees: f32,
	},
	/// CSS `blur()`: a Gaussian blur whose edges fade into transparency.
	Blur {
		/// The standard deviation, in canvas pixels; 0 or more.
		radius: f32,
	},
	/// CSS `drop-shadow()`: the picture's shape, offset, blurred, and filled
	/// with `color`, drawn under it.
	DropShadow {
		/// Offset right, in canvas pixels.
		x: f32,
		/// Offset down, in canvas pixels.
		y: f32,
		/// The blur's standard deviation, in canvas pixels; 0 or more.
		blur: f32,
		/// The shadow's color.
		color: Rgba,
	},
	/// Make what is close to `color` transparent, as a green screen is keyed.
	///
	/// Closeness is the distance between the Rec. 709 chroma (Cb, Cr) of a
	/// pixel and of `color`, so a shadow on the screen keys like its lit part.
	/// Within `similarity` a pixel is transparent, and over the next
	/// `smoothness` it fades in. Within `similarity + spill`, the key color
	/// bleeding onto the subject is desaturated away.
	ChromaKey {
		/// The screen's color.
		color: Rgba,
		/// From 0 to 1.
		similarity: f32,
		/// From 0 to 1.
		smoothness: f32,
		/// From 0 to 1.
		spill: f32,
	},
}

impl Filter {
	fn validate(&self) -> Result<(), String> {
		fn check(ok: bool, err: impl FnOnce() -> String) -> Result<(), String> {
			if ok { Ok(()) } else { Err(err()) }
		}
		let unit = |name: &str, value: f32| {
			check((0.0..=1.0).contains(&value), || {
				format!("{name} {value} is not between 0 and 1")
			})
		};
		let positive = |name: &str, value: f32| {
			check(value.is_finite() && value >= 0.0, || {
				format!("{name} {value} is not 0 or more")
			})
		};
		let finite = |name: &str, value: f32| check(value.is_finite(), || format!("{name} {value} is not a number"));

		match *self {
			Self::Opacity { amount } => unit("opacity", amount),
			Self::Brightness { amount } => positive("brightness", amount),
			Self::Contrast { amount } => positive("contrast", amount),
			Self::Saturate { amount } => positive("saturation", amount),
			Self::Grayscale { amount } => unit("grayscale", amount),
			Self::Sepia { amount } => unit("sepia", amount),
			Self::Invert { amount } => unit("invert", amount),
			Self::HueRotate { degrees } => finite("hue rotation", degrees),
			Self::Blur { radius } => positive("blur", radius),
			Self::DropShadow { x, y, blur, .. } => {
				finite("shadow x", x)?;
				finite("shadow y", y)?;
				positive("shadow blur", blur)
			}
			Self::ChromaKey {
				similarity,
				smoothness,
				spill,
				..
			} => {
				unit("similarity", similarity)?;
				unit("smoothness", smoothness)?;
				unit("spill", spill)
			}
		}
	}
}

/// The fraction of a picture trimmed from each edge, the rest stretched to
/// fill the item, as CSS `object-view-box: inset()` does.
///
/// Fractions rather than pixels, so a crop keeps its framing when the
/// picture's resolution changes, such as a viewer picking another rendition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Crop {
	/// From the left edge.
	#[serde(default)]
	pub left: f32,
	/// From the top edge.
	#[serde(default)]
	pub top: f32,
	/// From the right edge.
	#[serde(default)]
	pub right: f32,
	/// From the bottom edge.
	#[serde(default)]
	pub bottom: f32,
}

impl Crop {
	/// Whether the crop trims nothing.
	pub fn is_none(&self) -> bool {
		*self == Self::default()
	}

	/// `inner` applied to the picture this crop leaves, as one crop.
	pub fn then(&self, inner: &Self) -> Self {
		let width = 1.0 - self.left - self.right;
		let height = 1.0 - self.top - self.bottom;
		Self {
			left: self.left + inner.left * width,
			top: self.top + inner.top * height,
			right: self.right + inner.right * width,
			bottom: self.bottom + inner.bottom * height,
		}
	}

	/// The even crop that shows a picture shaped `shown` (width over height)
	/// in a frame shaped `wanted` without stretching it; none for a shape
	/// that is not a positive number.
	pub fn covering(shown: f32, wanted: f32) -> Self {
		if !shown.is_finite() || shown <= 0.0 || !wanted.is_finite() || wanted <= 0.0 {
			return Self::default();
		}
		if shown > wanted {
			let trim = (1.0 - wanted / shown) / 2.0;
			Self {
				left: trim,
				right: trim,
				..Self::default()
			}
		} else {
			let trim = (1.0 - shown / wanted) / 2.0;
			Self {
				top: trim,
				bottom: trim,
				..Self::default()
			}
		}
	}

	pub(crate) fn validate(&self) -> Result<(), String> {
		let edges = [self.left, self.top, self.right, self.bottom];
		if edges.iter().any(|edge| !(0.0..1.0).contains(edge))
			|| self.left + self.right >= 1.0
			|| self.top + self.bottom >= 1.0
		{
			return Err(format!("{self:?} leaves nothing of the picture"));
		}
		Ok(())
	}
}

pub(crate) fn validate_filters(filters: &[Filter], on: &str) -> Result<(), Error> {
	for filter in filters {
		filter
			.validate()
			.map_err(|err| Error::Invalid(format!("{on}: {err}")))?;
	}
	Ok(())
}

/// How one source's picture is processed wherever it is placed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Video {
	/// Trimmed before every filter and each item's own crop.
	#[serde(default, skip_serializing_if = "Crop::is_none")]
	pub crop: Crop,
	/// Applied in order, before each item's own.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub filters: Vec<Filter>,
}

/// A rectangle in canvas pixels, from the top-left corner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rect {
	/// Left edge.
	pub x: f32,
	/// Top edge.
	pub y: f32,
	/// Width.
	pub width: f32,
	/// Height.
	pub height: f32,
}

impl Rect {
	/// The whole of `canvas`.
	pub fn fill(canvas: &Canvas) -> Self {
		Self {
			x: 0.0,
			y: 0.0,
			width: canvas.width as f32,
			height: canvas.height as f32,
		}
	}

	pub(crate) fn validate(&self, layer: &Layer, source: &str) -> Result<(), Error> {
		let finite = [self.x, self.y, self.width, self.height].iter().all(|v| v.is_finite());
		if !finite || self.width < 0.0 || self.height < 0.0 {
			return Err(Error::Invalid(format!(
				"{layer} places `{source}` at {self:?}, which is not a rectangle"
			)));
		}
		Ok(())
	}
}

/// Where a source's picture or sound comes from.
///
/// Device ids are the ones the matching `moq_video::capture` and
/// `moq_audio::capture` listings report; `None` means the system default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
	/// A camera.
	Camera {
		/// The camera's id, or the default camera.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		id: Option<String>,
	},
	/// A whole display.
	Display {
		/// The display's id, or the main display.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		id: Option<String>,
	},
	/// One window.
	Window {
		/// The window's id.
		id: String,
	},
	/// A whole display the user picks in the system's screen-sharing picker,
	/// as a Wayland desktop has no other way to share one. The file records
	/// only that it is picked; this machine's [`Grants`](crate::Grants)
	/// remember the grant, so it reopens without the picker. Linux only.
	PickedDisplay,
	/// One window the user picks in the system's screen-sharing picker, as
	/// [`Source::PickedDisplay`] is.
	PickedWindow,
	/// A microphone or other audio input.
	Microphone {
		/// The input's id, or the default input.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		id: Option<String>,
	},
	/// Everything the machine plays, where the platform can capture it.
	SystemAudio,
	/// A PNG or JPEG still.
	Image {
		/// The file, relative to the scene file's directory unless absolute.
		path: PathBuf,
	},
	/// A video or audio file, such as an intro clip or a music bed, played on
	/// the program clock from its start, and again whenever
	/// [`Feed::play`](crate::source::Feed::play) asks.
	Media {
		/// The file, relative to the scene file's directory unless absolute.
		path: PathBuf,
		/// Whether it starts over at its end, rather than holding its last
		/// picture and going silent.
		#[serde(default, rename = "loop", skip_serializing_if = "std::ops::Not::not")]
		looping: bool,
		/// Whether it plays from its start each time it goes on program.
		#[serde(default, skip_serializing_if = "std::ops::Not::not")]
		restart: bool,
	},
	/// A solid color.
	Color {
		/// The color, as `#rrggbb` or `#rrggbbaa`.
		color: Rgba,
	},
	/// A broadcast subscribed from the relay the studio is connected to.
	Broadcast {
		/// The broadcast path on that relay.
		path: String,
	},
	/// A web page, such as an alert box, chat widget, or animated graphic, with its
	/// sound. Desktop only: viewers cannot render one, so it reaches them
	/// only as pixels.
	Browser {
		/// The page's address.
		url: String,
		/// The page's viewport width in pixels, independent of where it is
		/// placed.
		width: u32,
		/// The page's viewport height in pixels.
		height: u32,
	},
	/// Plain text, such as a title or lower third, drawn by the studio itself
	/// at the size the text comes to. Anything richer is a web page's.
	Text(Text),
	/// Another scene, drawn whole as a picture.
	/// A scene cannot draw itself, even through other scenes.
	Scene {
		/// The scene drawn.
		scene: String,
	},
}

impl Source {
	/// Whether the source has a picture to place in a scene.
	pub fn has_video(&self) -> bool {
		!matches!(self, Self::Microphone { .. } | Self::SystemAudio)
	}

	/// The file an image or media source reads.
	pub(crate) fn path(&self) -> Option<&std::path::Path> {
		match self {
			Self::Image { path } | Self::Media { path, .. } => Some(path),
			_ => None,
		}
	}

	/// The file the source reads, to resolve or relativize it.
	pub(crate) fn path_mut(&mut self) -> Option<&mut PathBuf> {
		match self {
			Self::Image { path } | Self::Media { path, .. } => Some(path),
			_ => None,
		}
	}

	/// Whether the source opens a capture, file, or subscription of its own,
	/// rather than showing another source's or a scene.
	pub fn opens(&self) -> bool {
		!matches!(self, Self::Scene { .. })
	}

	/// Whether the source feeds the program audio.
	pub fn has_audio(&self) -> bool {
		matches!(
			self,
			Self::Microphone { .. }
				| Self::SystemAudio
				| Self::Media { .. }
				| Self::Broadcast { .. }
				| Self::Browser { .. }
		)
	}

	/// The size in pixels of a picture the source itself sets: a page's
	/// viewport, or what a text comes to. `None` for any other, whose picture
	/// says once it arrives.
	pub fn size(&self) -> Option<(u32, u32)> {
		match self {
			Self::Browser { width, height, .. } => Some((*width, *height)),
			Self::Text(text) => text.bounds().ok(),
			_ => None,
		}
	}

	fn validate(&self, name: &str) -> Result<(), Error> {
		match self {
			Self::Browser { url, width, height } => {
				if url.trim().is_empty() {
					return Err(Error::Invalid(format!("browser source `{name}` has no url")));
				}
				let max = crate::browser::MAX_SIDE;
				if *width == 0 || *height == 0 || *width > max || *height > max {
					return Err(Error::Invalid(format!(
						"browser source `{name}` is {width}x{height}; each side must be 1 to {max} pixels"
					)));
				}
				Ok(())
			}
			Self::Text(text) => match text.bounds() {
				Ok(_) => Ok(()),
				Err(err) => Err(Error::Invalid(format!("source `{name}`: {err}"))),
			},
			_ => Ok(()),
		}
	}
}

/// An audio-only scene: the sum of the sounds it holds, as their sources
/// play them, and of the audio scenes it holds. A sound it reaches more than
/// one way plays in it once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioScene {
	/// Unique among the collection's audio scenes.
	pub name: String,
	/// Whether the program broadcast carries it, as exactly one does.
	#[serde(default, skip_serializing_if = "is_false")]
	pub program: bool,
	/// Whether recordings hold it rather than the one on program. One at
	/// most is recorded.
	#[serde(default, skip_serializing_if = "is_false")]
	pub recorded: bool,
	/// The sources whose sound it holds, by name.
	#[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
	pub sounds: BTreeSet<String>,
	/// The other audio scenes it holds, by name, never itself, even through
	/// others.
	#[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
	pub scenes: BTreeSet<String>,
}

impl AudioScene {
	/// The audio scene a new collection has on program.
	pub const DEFAULT: &str = "Program";

	/// An audio scene holding nothing, neither on program nor recorded.
	pub fn new(name: impl Into<String>) -> Self {
		Self {
			name: name.into(),
			program: false,
			recorded: false,
			sounds: BTreeSet::new(),
			scenes: BTreeSet::new(),
		}
	}

	/// What a collection has without audio scenes of its own: one on
	/// program, holding nothing.
	pub fn defaults() -> Vec<Self> {
		vec![Self {
			program: true,
			..Self::new(Self::DEFAULT)
		}]
	}

	fn are_default(scenes: &Vec<Self>) -> bool {
		*scenes == Self::defaults()
	}
}

/// The gain, mute, pan, and sync delay of one source with sound, in every audio
/// scene that holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audio {
	/// Linear gain: 1.0 is unity.
	pub gain: f32,
	/// Whether the source is silenced in every audio scene, keeping its gain.
	#[serde(default)]
	pub muted: bool,
	/// Where the source sits between left (`-1.0`) and right (`1.0`), as
	/// [`Strip::set_pan`](moq_audio::bus::Strip::set_pan) places it.
	#[serde(default, skip_serializing_if = "is_center")]
	pub pan: f32,
	/// How long the source is held back in every audio scene, so a microphone lines up
	/// with a camera that lags it. At most the bus's
	/// [`MAX_DELAY`](moq_audio::bus::MAX_DELAY).
	#[serde(default, with = "humantime_serde", skip_serializing_if = "Duration::is_zero")]
	pub delay: Duration,
	/// The capture filters, in processing order. Only microphones and system audio
	/// run these filters. Other sounds stay unfiltered.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub filters: Vec<AudioFilter>,
}

impl Default for Audio {
	fn default() -> Self {
		Self {
			gain: 1.0,
			muted: false,
			pan: 0.0,
			delay: Duration::ZERO,
			filters: Vec::new(),
		}
	}
}

/// One built-in filter on a microphone or system-audio capture source.
///
/// The scene file stores the settings and the name a ducking filter listens to.
/// Runtime filter chains resolve that name to the other source's activity key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AudioFilter {
	/// Remove background noise.
	Suppress,
	/// Silence a source while it is below a level.
	Gate {
		/// The level that opens the gate, in dBFS.
		open_db: f32,
		/// The level below which the gate starts closing, in dBFS.
		close_db: f32,
		/// How long opening fades in.
		#[serde(with = "humantime_serde")]
		attack: Duration,
		/// How long the level must stay low before closing.
		#[serde(with = "humantime_serde")]
		hold: Duration,
		/// How long closing fades out.
		#[serde(with = "humantime_serde")]
		release: Duration,
	},
	/// Even out a source's level.
	Compressor {
		/// The level compression starts at, in dBFS.
		threshold_db: f32,
		/// dB in per dB out above the threshold.
		ratio: f32,
		/// How fast it turns down a level crossing the threshold.
		#[serde(with = "humantime_serde")]
		attack: Duration,
		/// How fast it lets go once the level falls back.
		#[serde(with = "humantime_serde")]
		release: Duration,
		/// Gain added after compression, in dB.
		makeup_db: f32,
	},
	/// Never let a source past a ceiling.
	Limiter {
		/// The ceiling, in dBFS.
		threshold_db: f32,
		/// How fast the gain recovers after a peak.
		#[serde(with = "humantime_serde")]
		release: Duration,
	},
	/// Turn this source down while another capture source is active.
	Duck {
		/// The microphone or system-audio source whose activity triggers ducking.
		under: String,
		/// The level that counts as active, in dBFS.
		threshold_db: f32,
		/// How far this source goes down while active, in dB.
		depth_db: f32,
		/// How fast it goes down.
		#[serde(with = "humantime_serde")]
		attack: Duration,
		/// How fast it comes back up.
		#[serde(with = "humantime_serde")]
		release: Duration,
	},
}

impl AudioFilter {
	/// Resolve a scene filter into the matching moq-audio filter.
	pub(crate) fn runtime(
		&self,
		source: &str,
		keys: &BTreeMap<String, moq_audio::filter::Key>,
	) -> Result<moq_audio::filter::Filter, String> {
		use moq_audio::filter::{Compressor, Duck, Filter, Gate, Limiter, Suppress};

		match self {
			Self::Suppress => Ok(Filter::Suppress(Suppress::default())),
			Self::Gate {
				open_db,
				close_db,
				attack,
				hold,
				release,
			} => {
				let mut gate = Gate::default();
				gate.open_db = *open_db;
				gate.close_db = *close_db;
				gate.attack = *attack;
				gate.hold = *hold;
				gate.release = *release;
				Ok(Filter::Gate(gate))
			}
			Self::Compressor {
				threshold_db,
				ratio,
				attack,
				release,
				makeup_db,
			} => {
				let mut compressor = Compressor::default();
				compressor.threshold_db = *threshold_db;
				compressor.ratio = *ratio;
				compressor.attack = *attack;
				compressor.release = *release;
				compressor.makeup_db = *makeup_db;
				Ok(Filter::Compressor(compressor))
			}
			Self::Limiter { threshold_db, release } => {
				let mut limiter = Limiter::default();
				limiter.threshold_db = *threshold_db;
				limiter.release = *release;
				Ok(Filter::Limiter(limiter))
			}
			Self::Duck {
				under,
				threshold_db,
				depth_db,
				attack,
				release,
			} => {
				if under == source {
					return Err(format!("`{source}` cannot duck under itself"));
				}
				let key = keys
					.get(under)
					.ok_or_else(|| format!("`{source}` ducks under unknown capture source `{under}`"))?;
				let mut duck = Duck::new(key.clone());
				duck.threshold_db = *threshold_db;
				duck.depth_db = *depth_db;
				duck.attack = *attack;
				duck.release = *release;
				Ok(Filter::Duck(duck))
			}
		}
	}
}

fn is_center(pan: &f32) -> bool {
	*pan == 0.0
}

/// An sRGB color with straight alpha, written `#rrggbb` or `#rrggbbaa`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SerializeDisplay, DeserializeFromStr)]
pub struct Rgba(pub [u8; 4]);

impl fmt::Display for Rgba {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let [r, g, b, a] = self.0;
		if a == u8::MAX {
			write!(f, "#{r:02x}{g:02x}{b:02x}")
		} else {
			write!(f, "#{r:02x}{g:02x}{b:02x}{a:02x}")
		}
	}
}

impl FromStr for Rgba {
	type Err = Error;

	fn from_str(text: &str) -> Result<Self, Self::Err> {
		let invalid = || Error::Invalid(format!("`{text}` is not a #rrggbb or #rrggbbaa color"));
		let hex = text.strip_prefix('#').ok_or_else(invalid)?;
		if !matches!(hex.len(), 6 | 8) || !hex.is_ascii() {
			return Err(invalid());
		}
		let mut rgba = [u8::MAX; 4];
		for (channel, pair) in rgba.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
			let pair = std::str::from_utf8(pair).map_err(|_| invalid())?;
			*channel = u8::from_str_radix(pair, 16).map_err(|_| invalid())?;
		}
		Ok(Self(rgba))
	}
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod tests {
	use super::*;

	/// Rooting names each file a source reads from `dir`.
	#[test]
	fn roots_files() {
		let mut collection = Collection::new();
		let image = |path: &str| Source::Image { path: path.into() };
		collection.sources.insert("logo".into(), image("logo.png"));
		collection
			.sources
			.insert("text".into(), Source::Text(Text::new("Hello")));
		collection.root(std::path::Path::new("/show"));
		assert_eq!(collection.sources["logo"], image("/show/logo.png"));
		assert_eq!(collection.sources["text"], Source::Text(Text::new("Hello")));
	}

	fn example() -> Collection {
		let mut collection = Collection::new();
		collection.sources.insert(
			"camera".into(),
			Source::Camera {
				id: Some("/dev/video0".into()),
			},
		);
		collection.sources.insert(
			"logo".into(),
			Source::Image {
				path: "logo.png".into(),
			},
		);
		collection.sources.insert(
			"background".into(),
			Source::Color {
				color: Rgba([0x10, 0x20, 0x30, 0xff]),
			},
		);
		collection.sources.insert("mic".into(), Source::Microphone { id: None });
		collection.sources.insert(
			"guest".into(),
			Source::Broadcast {
				path: "studio/guest".into(),
			},
		);
		collection.sources.insert(
			"intro".into(),
			Source::Media {
				path: "intro.mkv".into(),
				looping: false,
				restart: true,
			},
		);
		collection.sources.insert(
			"chat".into(),
			Source::Browser {
				url: "https://example.com/chat".into(),
				width: 400,
				height: 800,
			},
		);
		collection.sources.insert(
			"title".into(),
			Source::Text(Text {
				size: 64,
				background: Some(Rgba([0, 0, 0, 0x99])),
				padding: 24,
				radius: 12,
				..Text::new("Ada Lovelace\nLive")
			}),
		);
		collection.audio_scenes = vec![
			AudioScene {
				program: true,
				sounds: ["mic".to_string()].into(),
				..AudioScene::new("Stream")
			},
			AudioScene {
				recorded: true,
				sounds: ["intro".to_string()].into(),
				scenes: ["Stream".to_string()].into(),
				..AudioScene::new("Recording")
			},
		];
		collection.audio.insert(
			"mic".into(),
			Audio {
				gain: 0.5,
				muted: true,
				pan: 0.25,
				delay: Duration::from_millis(80),
				filters: Vec::new(),
			},
		);
		collection.video.insert(
			"camera".into(),
			Video {
				filters: vec![Filter::Opacity { amount: 0.5 }],
				..Default::default()
			},
		);
		collection.top.push(Item::new("logo", Rect::fill(&collection.canvas)));

		let canvas = collection.canvas;
		let scene = &mut collection.scenes[0];
		scene.items.push(Item::new("background", Rect::fill(&canvas)));
		let rect = Rect {
			x: 100.0,
			y: 50.0,
			width: 640.0,
			height: 360.0,
		};
		scene.items.push(Item {
			visible: false,
			crop: Crop {
				left: 0.25,
				..Crop::default()
			},
			..Item::new("camera", rect)
		});
		collection
	}

	#[test]
	fn round_trips() {
		let collection = example();
		let text = collection.to_toml().unwrap();
		assert!(text.starts_with("version = 1\n"), "{text}");
		assert_eq!(Collection::from_toml(&text).unwrap(), collection);
	}

	#[test]
	fn audio_filters_round_trip_and_reject_invalid_targets() {
		let mut collection = Collection::new();
		collection.sources.insert("mic".into(), Source::Microphone { id: None });
		collection.sources.insert("music".into(), Source::SystemAudio);
		collection.audio.insert(
			"mic".into(),
			Audio {
				filters: vec![AudioFilter::Gate {
					open_db: -26.0,
					close_db: -32.0,
					attack: Duration::from_millis(25),
					hold: Duration::from_millis(200),
					release: Duration::from_millis(150),
				}],
				..Default::default()
			},
		);
		collection.audio.insert(
			"music".into(),
			Audio {
				filters: vec![AudioFilter::Duck {
					under: "mic".into(),
					threshold_db: -40.0,
					depth_db: 15.0,
					attack: Duration::from_millis(50),
					release: Duration::from_millis(500),
				}],
				..Default::default()
			},
		);
		let text = collection.to_toml().unwrap();
		assert!(text.contains("kind = \"duck\""), "{text}");
		assert_eq!(Collection::from_toml(&text).unwrap(), collection);

		let mut invalid = collection.clone();
		invalid.audio.get_mut("music").unwrap().filters = vec![AudioFilter::Duck {
			under: "missing".into(),
			threshold_db: -40.0,
			depth_db: 15.0,
			attack: Duration::from_millis(50),
			release: Duration::from_millis(500),
		}];
		assert!(
			matches!(invalid.validate(), Err(Error::Invalid(message)) if message.contains("unknown capture source"))
		);

		invalid.audio.remove("music");
		invalid.sources.insert(
			"guest".into(),
			Source::Broadcast {
				path: "room/guest".into(),
			},
		);
		invalid.audio.insert(
			"guest".into(),
			Audio {
				filters: vec![AudioFilter::Suppress],
				..Default::default()
			},
		);
		assert!(
			matches!(invalid.validate(), Err(Error::Invalid(message)) if message.contains("not a microphone or system-audio"))
		);
	}

	/// The file is meant to be read and diffed by people, so pin what it looks like.
	#[test]
	fn reads_a_handwritten_file() {
		let text = r##"
version = 1

[canvas]
width = 1280
height = 720
framerate = 60

[transition]
kind = "slide"
duration = "500ms"
direction = "up"

[sources.cam]
kind = "camera"

[sources.bg]
kind = "color"
color = "#ff000080"

[audio.cam2]
gain = 2.0
delay = "120ms"

[sources.cam2]
kind = "broadcast"
path = "room/alice"

[video.cam]
filters = [{ kind = "opacity", amount = 0.5 }]

[[scenes]]
name = "Main"
safe = true
items = [
	{ source = "bg", rect = { x = 0, y = 0, width = 1280, height = 720 } },
	{ source = "cam", rect = { x = 10, y = 10, width = 320, height = 180 }, visible = false },
	{ source = "cam", rect = { x = 0, y = 0, width = 640, height = 360 }, filters = [{ kind = "opacity", amount = 0.8 }] },
	{ source = "cam", rect = { x = 0, y = 0, width = 640, height = 360 }, crop = { left = 0.1, right = 0.1 }, filters = [
		{ kind = "chroma_key", color = "#00ff00", similarity = 0.4, smoothness = 0.08, spill = 0.1 },
		{ kind = "drop_shadow", x = 4, y = 4, blur = 8, color = "#00000080" },
	] },
]

[[scenes]]
name = "Portrait"
recorded = true
items = [{ source = "cam", rect = { x = 0, y = 0, width = 720, height = 1280 } }]

[[audio_scenes]]
name = "Guests"
sounds = ["cam2"]

[[audio_scenes]]
name = "Stream"
program = true
scenes = ["Guests"]

[[audio_scenes]]
name = "Recording"
recorded = true
scenes = ["Stream", "Guests"]

[[top]]
source = "bg"
rect = { x = 0, y = 680, width = 1280, height = 40 }
"##;
		let collection = Collection::from_toml(text).unwrap();
		assert_eq!(collection.canvas.framerate, 60);
		assert_eq!(
			collection.transition,
			Transition::Slide {
				duration: Duration::from_millis(500),
				direction: Direction::Up
			}
		);
		assert_eq!(collection.sources["cam"], Source::Camera { id: None });
		assert_eq!(
			collection.sources["bg"],
			Source::Color {
				color: Rgba([255, 0, 0, 128])
			}
		);
		assert_eq!(
			collection.audio["cam2"],
			Audio {
				gain: 2.0,
				muted: false,
				pan: 0.0,
				delay: Duration::from_millis(120),
				filters: Vec::new(),
			}
		);
		assert_eq!(collection.program_audio(), Some("Stream"));
		assert_eq!(collection.recorded_audio(), Some("Recording"));
		// Reached two ways, played once.
		assert_eq!(collection.heard("Recording"), ["cam2"].into());
		assert_eq!(called(collection.recorded()), Some("Portrait"));
		let main = collection.scene("Main").unwrap();
		assert!(main.items[0].visible);
		assert!(!main.items[1].visible);
		assert_eq!(main.items[1].source, main.items[2].source);
		let filters: Vec<_> = collection.filters(&main.items[2]).collect();
		assert_eq!(
			filters,
			[&Filter::Opacity { amount: 0.5 }, &Filter::Opacity { amount: 0.8 }],
			"the source's filters, then the item's"
		);
		let keyed = &main.items[3];
		assert_eq!(keyed.crop.right, 0.1);
		assert!(matches!(
			keyed.filters.as_slice(),
			[Filter::ChromaKey { .. }, Filter::DropShadow { .. }]
		));
		assert_eq!(collection.top[0].source, "bg");
	}

	#[test]
	fn refuses_another_version() {
		let text = example().to_toml().unwrap().replacen("version = 1", "version = 2", 1);
		let err = Collection::from_toml(&text).unwrap_err();
		assert!(matches!(err, Error::Version { found: 2, supported: 1 }), "{err}");

		let text = example().to_toml().unwrap().replacen("version = 1", "", 1);
		assert!(matches!(Collection::from_toml(&text), Err(Error::Format(_))));
	}

	/// A typo or a field from a newer build fails instead of being dropped on the
	/// next save.
	#[test]
	fn refuses_unknown_fields() {
		let text = example()
			.to_toml()
			.unwrap()
			.replacen("[canvas]", "[canvas]\ndepth = 3", 1);
		assert!(matches!(Collection::from_toml(&text), Err(Error::Format(_))));

		let text = example()
			.to_toml()
			.unwrap()
			.replacen("kind = \"camera\"", "kind = \"camera\"\nzoom = 2", 1);
		assert!(matches!(Collection::from_toml(&text), Err(Error::Format(_))));

		let text = example()
			.to_toml()
			.unwrap()
			.replacen("kind = \"camera\"", "kind = \"hologram\"", 1);
		assert!(matches!(Collection::from_toml(&text), Err(Error::Format(_))));
	}

	#[test]
	fn refuses_dangling_references() {
		let mut collection = example();
		collection.sources.remove("camera");
		assert!(matches!(collection.to_toml(), Err(Error::Invalid(_))));

		let mut collection = example();
		collection.audio.insert("nobody".into(), Audio::default());
		assert!(matches!(collection.validate(), Err(Error::Invalid(_))));
	}

	/// One audio scene is on program and one at most recorded, each named
	/// once, holding sources with sound and audio scenes that exist, never
	/// itself; and a source is held back no longer than the bus can.
	#[test]
	fn refuses_audio_scenes_that_do_not_add_up() {
		let refused = |edit: fn(&mut Collection)| {
			let mut collection = example();
			edit(&mut collection);
			matches!(collection.validate(), Err(Error::Invalid(_)))
		};
		fn scene<'a>(collection: &'a mut Collection, name: &str) -> &'a mut AudioScene {
			let mut scenes = collection.audio_scenes.iter_mut();
			scenes.find(|scene| scene.name == name).unwrap()
		}
		assert!(!refused(|_| {}));
		assert!(refused(|collection| scene(collection, "Stream").program = false));
		assert!(refused(|collection| scene(collection, "Recording").program = true));
		assert!(refused(|collection| scene(collection, "Stream").recorded = true));
		assert!(refused(|collection| collection
			.audio_scenes
			.push(AudioScene::new("Stream"))));
		assert!(refused(|collection| collection.audio_scenes.push(AudioScene::new(""))));
		assert!(refused(|collection| {
			scene(collection, "Stream").sounds.insert("nobody".into());
		}));
		// A picture without sound.
		assert!(refused(|collection| {
			scene(collection, "Stream").sounds.insert("camera".into());
		}));
		assert!(refused(|collection| {
			scene(collection, "Stream").scenes.insert("Monitor".into());
		}));
		assert!(refused(|collection| {
			scene(collection, "Stream").scenes.insert("Stream".into());
		}));
		// Through `Recording`, which holds `Stream`.
		assert!(refused(|collection| {
			scene(collection, "Stream").scenes.insert("Recording".into());
		}));
		assert!(refused(|collection| {
			let mic = collection.audio.get_mut("mic").unwrap();
			mic.delay = moq_audio::bus::MAX_DELAY + Duration::from_millis(1);
		}));
		assert!(!refused(|collection| {
			let mic = collection.audio.get_mut("mic").unwrap();
			mic.delay = moq_audio::bus::MAX_DELAY;
		}));
	}

	/// Only a picture can have filters.
	#[test]
	fn refuses_a_filter_with_nothing_to_show() {
		let mut collection = example();
		collection.video.insert("mic".into(), Video::default());
		assert!(matches!(collection.validate(), Err(Error::Invalid(_))));

		let mut collection = example();
		collection.top.push(Item::new("nobody", Rect::fill(&collection.canvas)));
		assert!(matches!(collection.validate(), Err(Error::Invalid(_))));

		let media = Source::Media {
			path: "".into(),
			looping: true,
			restart: false,
		};
		for source in [Source::Image { path: "".into() }, media] {
			let mut collection = example();
			collection.sources.insert("blank".into(), source.clone());
			assert!(matches!(collection.validate(), Err(Error::Invalid(_))), "{source:?}");
		}
	}

	/// Loading an old show must never silently change what reaches viewers.
	#[test]
	fn rejects_removed_output_settings() {
		for (field, settings) in [
			("published", "[published.cam]"),
			("published", "[[scenes]]\nname = 'Main'\npublished = true"),
			(
				"size",
				"[[scenes]]\nname = 'Main'\nsize = { width = 720, height = 1280 }",
			),
			("audio", "[[scenes]]\nname = 'Main'\naudio = 'Stream'"),
		] {
			let err = Collection::from_toml(&format!("version = 1\n{settings}")).unwrap_err();
			assert!(matches!(&err, Error::Format(why) if why.contains(field)), "{err}");
		}
	}

	/// Refuse obsolete settings instead of silently showing a background
	/// the streamer expected to hide or dropping a capture warning.
	#[test]
	fn rejects_removed_video_settings() {
		let mut collection = Collection::new();
		collection.sources.insert("cam".into(), Source::Camera { id: None });
		let text = collection.to_toml().unwrap();
		for setting in [r#"background = "remove""#, "expect_dark = true"] {
			let scene = format!("{text}\n[video.cam]\n{setting}");
			assert!(
				matches!(Collection::from_toml(&scene), Err(Error::Format(_))),
				"{setting}"
			);
		}
	}

	#[test]
	fn refuses_a_filter_out_of_range() {
		let red = Rgba([255, 0, 0, 255]);
		let bad = [
			Filter::Opacity { amount: 1.5 },
			Filter::Opacity { amount: f32::NAN },
			Filter::Brightness { amount: -0.1 },
			Filter::Saturate { amount: f32::INFINITY },
			Filter::Invert { amount: 2.0 },
			Filter::HueRotate { degrees: f32::NAN },
			Filter::Blur { radius: -1.0 },
			Filter::DropShadow {
				x: f32::INFINITY,
				y: 0.0,
				blur: 0.0,
				color: red,
			},
			Filter::ChromaKey {
				color: red,
				similarity: 1.5,
				smoothness: 0.1,
				spill: 0.1,
			},
		];
		for filter in bad {
			let mut collection = example();
			collection.scenes[0].items[0].filters = vec![filter.clone()];
			assert!(matches!(collection.validate(), Err(Error::Invalid(_))), "{filter:?}");
		}
	}

	#[test]
	fn refuses_a_crop_that_leaves_nothing() {
		let crops = [
			Crop {
				left: 0.6,
				right: 0.4,
				..Crop::default()
			},
			Crop {
				top: -0.1,
				..Crop::default()
			},
			Crop {
				bottom: f32::NAN,
				..Crop::default()
			},
		];
		for crop in crops {
			let mut collection = example();
			collection.scenes[0].items[0].crop = crop;
			assert!(matches!(collection.validate(), Err(Error::Invalid(_))), "{crop:?}");
		}
	}

	/// An item's lock and shape are written only when set, read back, and
	/// refused out of range.
	#[test]
	fn an_item_keeps_its_lock_and_shape() {
		let mut collection = example();
		let plain = collection.to_toml().unwrap();
		assert!(!plain.contains("locked") && !plain.contains("shape"), "{plain}");

		let item = &mut collection.scenes[0].items[0];
		item.locked = true;
		item.shape = Shape {
			corners: [0.5, 0.5, 0.06, 0.06],
			border: 4.0,
			..Shape::default()
		};
		let text = collection.to_toml().unwrap();
		assert!(text.contains("locked = true"), "{text}");
		let shape = text
			.lines()
			.find(|line| line.contains("corners"))
			.expect("the shape is written");
		assert!(!shape.contains("color"), "a white border's color is left out: {shape}");
		assert_eq!(Collection::from_toml(&text).unwrap(), collection);

		let item = &collection.scenes[0].items[0];
		for shape in [
			Shape {
				corners: [0.6, 0.0, 0.0, 0.0],
				..item.shape
			},
			Shape {
				border: -1.0,
				..item.shape
			},
			Shape {
				border: f32::NAN,
				..item.shape
			},
		] {
			let mut wrong = collection.clone();
			wrong.scenes[0].items[0].shape = shape;
			assert!(matches!(wrong.validate(), Err(Error::Invalid(_))), "{shape:?}");
		}
	}

	/// A source's crop then an item's is one crop of the original picture.
	#[test]
	fn crops_compose() {
		let source = Crop {
			left: 0.5,
			..Crop::default()
		};
		let item = Crop {
			left: 0.5,
			bottom: 0.25,
			..Crop::default()
		};
		assert_eq!(
			source.then(&item),
			Crop {
				left: 0.75,
				bottom: 0.25,
				..Crop::default()
			}
		);
		assert_eq!(Crop::default().then(&item), item);
	}

	#[test]
	fn refuses_duplicate_scenes() {
		let mut collection = example();
		collection.scenes.push(Scene::new("Scene"));
		assert!(matches!(collection.validate(), Err(Error::Invalid(_))));
	}

	/// `example()` with scenes `A`, `B`, and `C`, where `A` shows `B` through
	/// the scene source `b`.
	fn nesting() -> Collection {
		let mut collection = example();
		let fill = Rect::fill(&collection.canvas);
		for (name, source) in [("a", "A"), ("b", "B"), ("c", "C")] {
			let scene = Source::Scene { scene: source.into() };
			collection.sources.insert(name.into(), scene);
			collection.scenes.push(Scene::new(source));
		}
		collection.scenes[1].items.push(Item::new("b", fill));
		collection.validate().unwrap();
		collection
	}

	/// A scene source reads as written.
	#[test]
	fn reads_a_scene_source() {
		let text = "version = 1\n\n\
			[canvas]\nwidth = 1920\nheight = 1080\nframerate = 30\n\n\
			[sources.wide]\nkind = \"scene\"\nscene = \"Wide\"\n\n\
			[[scenes]]\nname = \"Wide\"\n";
		let collection = Collection::from_toml(text).unwrap();
		assert_eq!(collection.sources["wide"], Source::Scene { scene: "Wide".into() });
		assert_eq!(
			Collection::from_toml(&collection.to_toml().unwrap()).unwrap(),
			collection
		);
		assert_eq!(collection.nested("wide"), Some("Wide"));
	}

	/// A scene source names a scene, and no scene draws itself, even through
	/// others, shown or hidden.
	#[test]
	fn refuses_a_scene_drawing_itself() {
		let fill = Rect::fill(&Canvas::default());
		let refused = |edit: &dyn Fn(&mut Collection), wanted: &str| {
			let mut collection = nesting();
			edit(&mut collection);
			let err = collection.validate().unwrap_err().to_string();
			assert!(err.contains(wanted), "{err}");
		};
		refused(
			&|collection| {
				collection
					.sources
					.insert("gone".into(), Source::Scene { scene: "Gone".into() });
			},
			"`gone` draws scene `Gone`, which is not a scene",
		);
		refused(
			&|collection| {
				collection.scenes[1].items.push(Item {
					visible: false,
					..Item::new("a", fill)
				});
			},
			"scene `A` draws itself",
		);
		refused(
			&|collection| {
				collection.scenes[2].items.push(Item::new("c", fill));
				collection.scenes[3].items.push(Item::new("a", fill));
			},
			"scene `A` draws itself through `B`, `C`",
		);

		// Showing a scene is not drawing it: `B` and `C` both show `C`.
		let mut collection = nesting();
		collection.scenes[2].items.push(Item::new("c", fill));
		collection.scenes[1].items.push(Item::new("c", fill));
		collection.top.push(Item::new("c", fill));
		collection.validate().unwrap();
	}

	/// What layers draw reaches through the scenes they show, each once, and
	/// leaves hidden items out.
	#[test]
	fn drawn_reaches_through_scenes() {
		let fill = Rect::fill(&Canvas::default());
		let mut collection = nesting();
		collection.scenes[1].items.push(Item::new("b", fill));
		collection.scenes[2].items = vec![Item::new("logo", fill), Item::new("c", fill)];
		collection.scenes[3].items = vec![
			Item::new("background", fill),
			Item {
				visible: false,
				..Item::new("logo", fill)
			},
		];
		collection.validate().unwrap();
		let drawn = |collection: &Collection, format| -> Vec<String> {
			let drawn = collection.drawn([LayerId::Scene(collection.scene_id("A").unwrap())], format);
			drawn.into_iter().map(|item| item.source.clone()).collect()
		};
		assert_eq!(
			drawn(&collection, Format::Landscape),
			["b", "b", "logo", "c", "background"]
		);
		assert!(drawn(&collection, Format::Portrait).is_empty(), "no portrait picture");

		// While the show goes out in both, each picture draws the layers
		// shown in it, in a scene drawn whole or through a scene source,
		// which shows its portrait picture in the portrait one.
		let turned = Rect::fill(&collection.canvas.turned());
		let portrait_only = |source| Item {
			format: Some(Format::Portrait),
			portrait: Some(Placement {
				rect: turned,
				crop: Crop::default(),
			}),
			..Item::new(source, fill)
		};
		collection.portrait = true;
		collection.scenes[1].items.push(portrait_only("camera"));
		collection.scenes[3].items.push(portrait_only("guest"));
		collection.validate().unwrap();
		assert_eq!(
			drawn(&collection, Format::Landscape),
			["b", "b", "logo", "c", "background"]
		);
		assert_eq!(
			drawn(&collection, Format::Portrait),
			["b", "b", "camera", "logo", "c", "background", "guest"]
		);

		// Shown only in landscape, B draws what it shows only in portrait in
		// neither picture.
		let mut landscape_only = collection.clone();
		for item in &mut landscape_only.scenes[1].items[..2] {
			item.format = Some(Format::Landscape);
		}
		landscape_only.validate().unwrap();
		assert_eq!(
			drawn(&landscape_only, Format::Landscape),
			["b", "b", "logo", "c", "background"]
		);
		assert_eq!(drawn(&landscape_only, Format::Portrait), ["camera"]);
	}

	/// What `scene` is called, if there is one.
	fn called(scene: Option<&Scene>) -> Option<&str> {
		scene.map(|scene| scene.name.as_str())
	}

	/// Recordings hold one scene at most.
	#[test]
	fn records_one_scene() {
		let mut collection = example();
		collection.scenes.push(Scene::new("Tall"));
		collection.takes(collection.scenes[0].id).unwrap();
		assert!(collection.takes(SceneId::fresh()).is_err(), "gone");

		assert_eq!(collection.recorded(), None, "the program");
		collection.scenes[1].recorded = true;
		assert_eq!(called(collection.recorded()), Some("Tall"));
		collection.scenes[0].recorded = true;
		assert!(matches!(collection.validate(), Err(Error::Invalid(_))), "two recorded");
	}

	/// One scene at most is safe, and it must be able to go on program.
	/// Marking another moves the mark, and the file names it once.
	#[test]
	fn the_safe_scene_goes_on_program() {
		let mut collection = example();
		assert_eq!(collection.safe(), None);
		collection.scenes.push(Scene::new("Break"));
		let mut draft = collection.draft("Mark `Break` safe");
		draft.set_safe(Some("Break")).unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		assert_eq!(called(collection.safe()), Some("Break"));
		let text = collection.to_toml().unwrap();
		assert_eq!(text.matches("safe = true").count(), 1, "{text}");
		assert_eq!(Collection::from_toml(&text).unwrap(), collection);

		let mut draft = collection.draft("Mark `Scene` safe");
		draft.set_safe(Some("Scene")).unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		assert_eq!(called(collection.safe()), Some("Scene"), "the mark moves");
		let mut draft = collection.draft("Mark no scene safe");
		draft.set_safe(None).unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		assert_eq!(collection.safe(), None);
		assert!(collection.draft("").set_safe(Some("Nowhere")).is_err());

		let refused = |edit: fn(&mut Collection)| {
			let mut collection = example();
			collection.scenes.push(Scene {
				safe: true,
				..Scene::new("Break")
			});
			collection.validate().unwrap();
			edit(&mut collection);
			matches!(collection.validate(), Err(Error::Invalid(_)))
		};
		assert!(refused(|collection| collection.scenes[0].safe = true), "two safe");
	}

	#[test]
	fn refuses_a_canvas_the_encoder_cannot_take() {
		for (width, height, framerate) in [(1921, 1080, 30), (0, 1080, 30), (1920, 1080, 0)] {
			let mut collection = example();
			collection.canvas = Canvas {
				width,
				height,
				framerate,
			};
			assert!(
				matches!(collection.validate(), Err(Error::Invalid(_))),
				"{width}x{height}@{framerate}"
			);
		}
	}

	#[test]
	fn refuses_a_degenerate_rect() {
		let mut collection = example();
		collection.scenes[0].items[0].rect.width = f32::NAN;
		assert!(matches!(collection.validate(), Err(Error::Invalid(_))));
	}

	/// A page needs an address and a size the helper can paint and the socket
	/// can carry.
	#[test]
	fn refuses_a_degenerate_page() {
		let page = |url: &str, width, height| {
			let mut collection = example();
			collection.sources.insert(
				"chat".into(),
				Source::Browser {
					url: url.into(),
					width,
					height,
				},
			);
			collection.validate()
		};
		assert!(page("https://example.com", 4096, 1).is_ok());
		for (url, width, height) in [
			(" ", 400, 800),
			("https://example.com", 0, 800),
			("https://example.com", 400, 4097),
		] {
			assert!(
				matches!(page(url, width, height), Err(Error::Invalid(_))),
				"{url:?} {width}x{height}"
			);
		}
	}

	#[test]
	fn colors_parse_and_print() {
		assert_eq!("#102030".parse::<Rgba>().unwrap(), Rgba([0x10, 0x20, 0x30, 0xff]));
		assert_eq!("#10203040".parse::<Rgba>().unwrap().to_string(), "#10203040");
		assert_eq!(Rgba([1, 2, 3, 255]).to_string(), "#010203");
		for bad in ["102030", "#1020", "#gg0000", "#ééé"] {
			assert!(bad.parse::<Rgba>().is_err(), "{bad}");
		}
	}
}
