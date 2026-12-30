//! The scene graph, and the TOML file a [`Collection`] saves to.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroU32;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::Error;
use crate::text::Text;

/// A relative path to an asset used by an image or media source.
///
/// Asset paths are deliberately independent of the host filesystem. They are
/// validated while a scene is parsed, then resolved against the launch-time
/// media root by [`crate::source::MediaRoot`].
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, SerializeDisplay, DeserializeFromStr)]
pub struct AssetPath(PathBuf);

impl AssetPath {
	/// Validate and normalize an asset path.
	pub fn new(path: &Path) -> Result<Self, String> {
		let text = path
			.to_str()
			.ok_or_else(|| "asset path is not valid UTF-8".to_owned())?;
		if text.chars().any(|ch| ch.is_control()) {
			return Err("asset path contains a control character".into());
		}
		// On Unix, Windows prefixes are normal path components. Reject them
		// explicitly so the same scene has the same meaning on every host.
		if text.contains('\\')
			|| text
				.as_bytes()
				.get(1)
				.is_some_and(|colon| *colon == b':' && text.as_bytes()[0].is_ascii_alphabetic())
		{
			return Err("asset path must be relative".into());
		}

		let mut normalized = PathBuf::new();
		for component in path.components() {
			match component {
				Component::CurDir => {}
				Component::Normal(part) => normalized.push(part),
				Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
					return Err("asset path must not escape its media root".into());
				}
			}
		}
		if normalized.as_os_str().is_empty() {
			return Err("asset path must not be empty".into());
		}
		Ok(Self(normalized))
	}

	/// The normalized path.
	pub fn as_path(&self) -> &Path {
		&self.0
	}
}

impl std::ops::Deref for AssetPath {
	type Target = Path;

	fn deref(&self) -> &Self::Target {
		self.as_path()
	}
}

impl AsRef<Path> for AssetPath {
	fn as_ref(&self) -> &Path {
		self.as_path()
	}
}

impl std::fmt::Display for AssetPath {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&self.0.to_string_lossy().replace('\\', "/"))
	}
}

impl FromStr for AssetPath {
	type Err = String;

	fn from_str(text: &str) -> Result<Self, Self::Err> {
		Self::new(Path::new(text))
	}
}

impl TryFrom<PathBuf> for AssetPath {
	type Error = String;

	fn try_from(path: PathBuf) -> Result<Self, Self::Error> {
		Self::new(&path)
	}
}

impl From<&str> for AssetPath {
	fn from(text: &str) -> Self {
		text.parse().expect("asset path literal must be relative and non-empty")
	}
}

impl From<String> for AssetPath {
	fn from(text: String) -> Self {
		text.parse().expect("asset path must be relative and non-empty")
	}
}

/// Everything a studio composes: the program's canvas, the sources, and the
/// scenes that place them.
///
/// Saved with [`to_toml`](Self::to_toml) and loaded with
/// [`from_toml`](Self::from_toml). The file names files and broadcast
/// paths, never a relay URL or a token, so it is safe to commit and share.
///
/// Read through the accessors and edit with [`draft`](Self::draft) and
/// [`apply`](Self::apply). Only a complete, validated graph can be rendered.
#[derive(Clone, Debug, Serialize)]
#[serde(transparent)]
pub struct Collection {
	graph: Graph,
	#[serde(skip)]
	version: u64,
}

// Deserialization and multi-step edits can temporarily break references
// (e.g. when two scenes swap names). Keep those states out of Collection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename = "Collection", deny_unknown_fields)]
pub(crate) struct Graph {
	pub(crate) canvas: Canvas,
	#[serde(default)]
	pub(crate) transition: Transition,
	#[serde(default)]
	pub(crate) sources: BTreeMap<String, Source>,
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	pub(crate) audio: BTreeMap<String, Audio>,
	#[serde(default)]
	pub(crate) scenes: Vec<Scene>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub(crate) top: Vec<Item>,
}

impl PartialEq for Collection {
	fn eq(&self, other: &Self) -> bool {
		self.graph == other.graph
	}
}

impl<'de> Deserialize<'de> for Collection {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		let graph = Graph::deserialize(deserializer)?;
		Self::from_graph(graph, Self::next_version()).map_err(serde::de::Error::custom)
	}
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
			graph: Graph {
				canvas: Canvas::default(),
				transition: Transition::default(),
				sources: BTreeMap::new(),
				audio: BTreeMap::new(),
				scenes: vec![Scene::new("Scene")],
				top: Vec::new(),
			},
			version: Self::next_version(),
		}
	}

	// Shared across all collections, including branches of the same draft.
	// The stamp identifies a snapshot, it does not synchronize access to it.
	pub(crate) fn next_version() -> u64 {
		static NEXT: AtomicU64 = AtomicU64::new(1);
		NEXT.fetch_add(1, Ordering::Relaxed)
	}

	pub(crate) fn version(&self) -> u64 {
		self.version
	}

	pub(crate) fn graph(&self) -> &Graph {
		&self.graph
	}

	pub(crate) fn from_graph(graph: Graph, version: u64) -> Result<Self, Error> {
		graph.validate()?;
		Ok(Self { graph, version })
	}

	/// Parse and validate a scene file.
	pub fn from_toml(text: &str) -> Result<Self, Error> {
		let table = versioned(text)?;
		let graph = Graph::deserialize(table).map_err(|err| Error::Format(err.to_string()))?;
		Self::from_graph(graph, Self::next_version())
	}

	/// Serialize to the scene file format, `version` first.
	pub fn to_toml(&self) -> Result<String, Error> {
		let body = toml::to_string(self).map_err(|err| Error::Format(err.to_string()))?;
		Ok(format!("version = {}\n\n{body}", Self::VERSION))
	}

	/// The size and frame rate shared by every scene.
	pub fn canvas(&self) -> Canvas {
		self.graph.canvas
	}

	/// How a scene is taken to program, short of a cut.
	pub fn transition(&self) -> &Transition {
		&self.graph.transition
	}

	/// Every source by its unique name, shared across scenes.
	pub fn sources(&self) -> &BTreeMap<String, Source> {
		&self.graph.sources
	}

	/// Saved program audio settings by source name.
	pub fn audio(&self) -> &BTreeMap<String, Audio> {
		&self.graph.audio
	}

	/// The scenes in display order.
	pub fn scenes(&self) -> &[Scene] {
		&self.graph.scenes
	}

	/// Items drawn over the program and off-air scenes, back to front.
	/// They stay on across switches and do not fade with a transition.
	pub fn top(&self) -> &[Item] {
		&self.graph.top
	}

	/// The scene called `name`.
	pub fn scene(&self, name: &str) -> Option<&Scene> {
		self.graph.scene(name)
	}

	/// The scene `id` names, under whatever name it has now, or `None` once it
	/// is removed.
	pub fn scene_by_id(&self, id: SceneId) -> Option<&Scene> {
		self.graph.scene_by_id(id)
	}

	/// The identity of the scene called `name`, to follow it by from now on.
	pub fn scene_id(&self, name: &str) -> Option<SceneId> {
		self.graph.scene_id(name)
	}

	/// The items of `layer`, or `None` for a scene that does not exist.
	pub fn items(&self, layer: &Layer) -> Option<&[Item]> {
		match &layer.scene {
			Some(scene) => self.scene(scene).map(|scene| scene.items.as_slice()),
			None => Some(self.top()),
		}
	}

	/// The items of `layer`, or `None` once its scene is removed.
	pub fn items_by_id(&self, layer: LayerId) -> Option<&[Item]> {
		self.graph.items_by_id(layer)
	}

	/// The item `id` names in `layer`, wherever it is there now.
	pub fn item_by_id(&self, layer: LayerId, id: Id) -> Option<&Item> {
		self.items_by_id(layer)?.iter().find(|item| item.id == id)
	}

	/// Where the item `id` names is in `layer` now, back to front.
	pub fn index_of_item(&self, layer: LayerId, id: Id) -> Option<usize> {
		self.graph.index_of_item(layer, id)
	}

	/// The layer holding the item `id` names.
	pub fn layer_of_item(&self, id: Id) -> Option<LayerId> {
		let scenes = self.scenes().iter().map(|scene| LayerId::Scene(scene.id));
		let mut layers = scenes.chain([LayerId::Top]);
		layers.find(|layer| self.item_by_id(*layer, id).is_some())
	}

	/// `layer` by the name it has now,
	/// or `None` once its scene is removed.
	pub fn layer_by_id(&self, layer: LayerId) -> Option<Layer> {
		match layer {
			LayerId::Scene(scene) => self.scene_by_id(scene).map(|scene| Layer::scene(&scene.name)),
			LayerId::Top => Some(Layer::top()),
		}
	}

	/// Every layer: the scenes in order, then the top layer.
	pub fn layers(&self) -> impl Iterator<Item = (Layer, &[Item])> {
		self.graph.layers()
	}

	/// A scene can go on program if it exists.
	pub fn takes(&self, scene: SceneId) -> Result<(), Error> {
		if self.scene_by_id(scene).is_none() {
			return Err(Error::Invalid("the scene is gone".into()));
		}
		Ok(())
	}

	/// The scene drawn by this source, if any.
	pub fn nested(&self, name: &str) -> Option<&str> {
		self.graph.nested(name)
	}

	/// The visible items in these layers, followed by those they draw
	/// through nested scene sources, visiting each nested scene once.
	pub fn drawn(&self, layers: impl IntoIterator<Item = LayerId>) -> Vec<&Item> {
		let shown = |item: &&Item| item.visible;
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

	/// The filters `item` draws through, in order.
	pub fn filters<'a>(&'a self, item: &'a Item) -> impl Iterator<Item = &'a Filter> {
		item.filters.iter()
	}

	/// What `item` shows of its source's picture, after its own crop.
	pub fn crop(&self, item: &Item) -> Crop {
		item.crop
	}

	/// Check the graph invariants enforced when loading and editing.
	pub fn validate(&self) -> Result<(), Error> {
		self.graph.validate()
	}
}

impl Graph {
	pub(crate) fn scene(&self, name: &str) -> Option<&Scene> {
		self.scenes.iter().find(|scene| scene.name == name)
	}

	pub(crate) fn scene_by_id(&self, id: SceneId) -> Option<&Scene> {
		self.scenes.iter().find(|scene| scene.id == id)
	}

	pub(crate) fn scene_id(&self, name: &str) -> Option<SceneId> {
		self.scene(name).map(|scene| scene.id)
	}

	pub(crate) fn items_by_id(&self, layer: LayerId) -> Option<&[Item]> {
		match layer {
			LayerId::Scene(scene) => self.scene_by_id(scene).map(|scene| scene.items.as_slice()),
			LayerId::Top => Some(&self.top),
		}
	}

	pub(crate) fn index_of_item(&self, layer: LayerId, id: Id) -> Option<usize> {
		self.items_by_id(layer)?.iter().position(|item| item.id == id)
	}

	pub(crate) fn edit_items_by_id<T>(&mut self, layer: LayerId, edit: impl FnOnce(&mut Vec<Item>) -> T) -> Option<T> {
		match layer {
			LayerId::Top => Some(edit(&mut self.top)),
			LayerId::Scene(id) => Some(edit(&mut self.scenes.iter_mut().find(|scene| scene.id == id)?.items)),
		}
	}

	pub(crate) fn layers(&self) -> impl Iterator<Item = (Layer, &[Item])> {
		let scenes = self
			.scenes
			.iter()
			.map(|scene| (Layer::scene(&scene.name), scene.items.as_slice()));
		scenes.chain([(Layer::top(), self.top.as_slice())])
	}

	pub(crate) fn nested(&self, name: &str) -> Option<&str> {
		match self.sources.get(name)? {
			Source::Scene { scene } => Some(scene),
			_ => None,
		}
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

	/// Check the canvas, names, references, nesting and source settings.
	fn validate(&self) -> Result<(), Error> {
		self.canvas.validate()?;
		self.transition.validate()?;

		let mut names = BTreeSet::new();
		let mut ids = BTreeSet::new();
		for scene in &self.scenes {
			if scene.name.trim().is_empty() || scene.name.chars().any(char::is_control) {
				return Err(Error::Invalid(format!(
					"scene `{}` has a blank or control-character name",
					scene.name
				)));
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

		if let Some(name) = self
			.sources
			.keys()
			.find(|name| name.trim().is_empty() || name.chars().any(char::is_control))
		{
			return Err(Error::Invalid(format!(
				"a source has a blank or control-character name: `{name}`"
			)));
		}
		let unnamed = |source: &Source| source.path().is_some_and(|path| path.as_os_str().is_empty());
		if let Some((name, _)) = self.sources.iter().find(|(_, source)| unnamed(source)) {
			return Err(Error::Invalid(format!("`{name}` names no file")));
		}
		if let Some((name, source)) = self
			.sources
			.iter()
			.find(|(_, source)| source.path().is_some_and(Path::is_absolute))
		{
			return Err(Error::Invalid(format!(
				"`{name}` names an absolute asset path in {source:?}"
			)));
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

		self.validate_nesting()?;
		for (name, audio) in &self.audio {
			if !self.sources.get(name).is_some_and(Source::has_audio) {
				return Err(Error::Invalid(format!(
					"audio settings for `{name}`, which is not a source with sound"
				)));
			}
			audio
				.validate()
				.map_err(|err| Error::Invalid(format!("`{name}`: {err}")))?;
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
#[serde(try_from = "RawCanvas")]
pub struct Canvas {
	/// Width in pixels. Even, since the encoder subsamples chroma.
	pub(crate) width: u32,
	/// Height in pixels. Even, since the encoder subsamples chroma.
	pub(crate) height: u32,
	/// Pictures drawn and encoded per second.
	pub(crate) framerate: u32,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCanvas {
	width: u32,
	height: u32,
	framerate: u32,
}

impl Canvas {
	/// Make an output canvas, rejecting dimensions and frame rates the encoder
	/// cannot represent.
	pub fn new(width: u32, height: u32, framerate: u32) -> Result<Self, Error> {
		let canvas = Self {
			width,
			height,
			framerate,
		};
		canvas.validate()?;
		Ok(canvas)
	}

	/// Width in pixels.
	pub const fn width(&self) -> u32 {
		self.width
	}

	/// Height in pixels.
	pub const fn height(&self) -> u32 {
		self.height
	}

	/// The canvas size.
	pub fn size(&self) -> moq_video::Size {
		moq_video::Size::new(self.width, self.height)
	}

	/// Frame rate as an integer number of pictures per second.
	pub const fn framerate_value(&self) -> u32 {
		self.framerate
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
		if !(1..=240).contains(&self.framerate) {
			return Err(Error::Invalid(format!(
				"canvas framerate {} must be between 1 and 240",
				self.framerate
			)));
		}
		moq_video::FrameRate::new(self.framerate, 1)
			.map_err(|err| Error::Invalid(format!("canvas framerate {}: {err}", self.framerate)))?;
		Ok(())
	}
}

impl TryFrom<RawCanvas> for Canvas {
	type Error = String;

	fn try_from(raw: RawCanvas) -> Result<Self, Self::Error> {
		let canvas = Self {
			width: raw.width,
			height: raw.height,
			framerate: raw.framerate,
		};
		canvas.validate().map_err(|err| err.to_string())?;
		Ok(canvas)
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition(TransitionKind);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum TransitionKind {
	/// The incoming scene fades in over the outgoing one.
	Fade {
		#[serde(with = "humantime_serde")]
		duration: Duration,
	},
	/// The incoming scene pushes the outgoing one off the canvas.
	Slide {
		#[serde(with = "humantime_serde")]
		duration: Duration,
		direction: Direction,
	},
	/// An edge sweeps across the canvas, uncovering the incoming scene.
	Wipe {
		#[serde(with = "humantime_serde")]
		duration: Duration,
		direction: Direction,
	},
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum RawTransition {
	Fade {
		#[serde(with = "humantime_serde")]
		duration: Duration,
	},
	Slide {
		#[serde(with = "humantime_serde")]
		duration: Duration,
		direction: Direction,
	},
	Wipe {
		#[serde(with = "humantime_serde")]
		duration: Duration,
		direction: Direction,
	},
}

impl TryFrom<RawTransition> for Transition {
	type Error = String;

	fn try_from(raw: RawTransition) -> Result<Self, Self::Error> {
		let transition = match raw {
			RawTransition::Fade { duration } => Self(TransitionKind::Fade { duration }),
			RawTransition::Slide { duration, direction } => Self(TransitionKind::Slide { duration, direction }),
			RawTransition::Wipe { duration, direction } => Self(TransitionKind::Wipe { duration, direction }),
		};
		transition.validate().map_err(|err| err.to_string())?;
		Ok(transition)
	}
}

impl Serialize for Transition {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		self.0.serialize(serializer)
	}
}

impl<'de> Deserialize<'de> for Transition {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		let raw = RawTransition::deserialize(deserializer)?;
		Self::try_from(raw).map_err(serde::de::Error::custom)
	}
}

/// The longest transition accepted by the scene format.
pub const MAX_TRANSITION: Duration = Duration::from_secs(60);

impl Transition {
	/// Make a fade after checking its duration.
	pub fn fade(duration: Duration) -> Result<Self, Error> {
		Self(TransitionKind::Fade { duration }).checked()
	}

	/// Make a slide after checking its duration.
	pub fn slide(duration: Duration, direction: Direction) -> Result<Self, Error> {
		Self(TransitionKind::Slide { duration, direction }).checked()
	}

	/// Make a wipe after checking its duration.
	pub fn wipe(duration: Duration, direction: Direction) -> Result<Self, Error> {
		Self(TransitionKind::Wipe { duration, direction }).checked()
	}

	/// Whether this transition moves the incoming scene across the canvas.
	pub const fn is_slide(&self) -> bool {
		matches!(self.0, TransitionKind::Slide { .. })
	}

	/// Whether this transition uncovers the incoming scene with an edge.
	pub const fn is_wipe(&self) -> bool {
		matches!(self.0, TransitionKind::Wipe { .. })
	}

	/// The direction of a slide or wipe, if it has one.
	pub const fn direction(&self) -> Option<Direction> {
		match self.0 {
			TransitionKind::Fade { .. } => None,
			TransitionKind::Slide { direction, .. } | TransitionKind::Wipe { direction, .. } => Some(direction),
		}
	}

	/// Validate a transition assembled from one of the public variants.
	pub fn checked(self) -> Result<Self, Error> {
		self.validate()?;
		Ok(self)
	}

	/// How long it takes.
	pub fn duration(&self) -> Duration {
		match self.0 {
			TransitionKind::Fade { duration }
			| TransitionKind::Slide { duration, .. }
			| TransitionKind::Wipe { duration, .. } => duration,
		}
	}

	/// Return this transition with a different duration when it is within the
	/// scene format's bound.
	pub fn with_duration(self, duration: Duration) -> Result<Self, Error> {
		if duration > MAX_TRANSITION {
			return Err(Error::Invalid(format!(
				"transition duration {duration:?} exceeds {MAX_TRANSITION:?}"
			)));
		}
		Ok(match self.0 {
			TransitionKind::Fade { .. } => Self(TransitionKind::Fade { duration }),
			TransitionKind::Slide { direction, .. } => Self(TransitionKind::Slide { duration, direction }),
			TransitionKind::Wipe { direction, .. } => Self(TransitionKind::Wipe { duration, direction }),
		})
	}

	pub(crate) fn validate(&self) -> Result<(), Error> {
		if self.duration() > MAX_TRANSITION {
			return Err(Error::Invalid(format!(
				"transition duration {:?} exceeds {:?}",
				self.duration(),
				MAX_TRANSITION
			)));
		}
		Ok(())
	}

	/// How far along it looks once `linear` of its time has passed, both from
	/// 0 to 1: as is for a fade, and eased in and out otherwise.
	pub(crate) fn progress(&self, linear: f32) -> f32 {
		let linear = linear.clamp(0.0, 1.0);
		match self.0 {
			TransitionKind::Fade { .. } => linear,
			TransitionKind::Slide { .. } | TransitionKind::Wipe { .. } if linear < 0.5 => 4.0 * linear.powi(3),
			TransitionKind::Slide { .. } | TransitionKind::Wipe { .. } => 1.0 - (2.0 - 2.0 * linear).powi(3) / 2.0,
		}
	}
}

impl Default for Transition {
	fn default() -> Self {
		Self::fade(Duration::from_millis(300)).expect("the default transition is valid")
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
	pub(crate) id: SceneId,
	/// Unique among the collection's scenes.
	pub name: String,
	/// What the scene draws, back to front.
	#[serde(default)]
	pub items: Vec<Item>,
}

impl PartialEq for Scene {
	fn eq(&self, other: &Self) -> bool {
		// Listed whole, as an item's are.
		let Self { id: _, name, items, .. } = self;
		*name == other.name && *items == other.items
	}
}

/// A [`Scene`]'s identity while the studio runs, unique among every scene
/// made since it started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SceneId(u64);

impl SceneId {
	/// The process-stable numeric identity used by control APIs.
	pub const fn as_u64(self) -> u64 {
		self.0
	}

	/// Reconstitute an identity received from a control API.
	///
	/// Callers should only use this for an identity previously returned by
	/// [`as_u64`](Self::as_u64). Collection lookups remain the authority for
	/// whether the scene exists.
	pub const fn from_u64(id: u64) -> Self {
		Self(id)
	}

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
			items: Vec::new(),
		}
	}

	/// The scene's process-local identity.
	pub const fn id(&self) -> SceneId {
		self.id
	}

	/// Duplicate this scene under a fresh identity and the supplied name.
	pub fn duplicate(&self, name: impl Into<String>) -> Self {
		let mut scene = self.clone();
		scene.id = SceneId::fresh();
		scene.name = name.into();
		scene.items = self.items.iter().map(Item::duplicate).collect();
		scene
	}
}

/// Where a list of items lives: a scene, or the top layer over the program.
/// It names the scene as it is called at one moment, while edits follow a [`LayerId`].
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
/// Items naming the same source share its picture.
/// Each item applies its own crop and filters.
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
	pub(crate) id: Id,
	/// The [`Collection::sources`] entry to draw.
	pub source: String,
	/// Where on the canvas, stretched to fill it.
	pub rect: Rect,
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
	/// Trimmed from the source picture, before every filter.
	#[serde(default, skip_serializing_if = "Crop::is_none")]
	pub crop: Crop,
	/// Filters applied to this item in order.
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
			visible,
			locked,
			shape,
			crop,
			filters,
			..
		} = self;
		*source == other.source
			&& *rect == other.rect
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
	/// The process-stable numeric identity used by control APIs.
	pub const fn as_u64(self) -> u64 {
		self.0
	}

	/// Reconstitute an identity received from a control API.
	///
	/// Collection lookups remain the authority for whether the item exists.
	pub const fn from_u64(id: u64) -> Self {
		Self(id)
	}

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
			visible: true,
			locked: false,
			shape: Shape::default(),
			crop: Crop::default(),
			filters: Vec::new(),
		}
	}

	/// The item's process-local identity.
	pub const fn id(&self) -> Id {
		self.id
	}

	/// Duplicate this item under a fresh identity.
	pub fn duplicate(&self) -> Self {
		let mut item = self.clone();
		item.id = Id::fresh();
		item
	}

	/// Scale this item from its top left as its source changes size.
	pub fn resize(&mut self, was: (NonZeroU32, NonZeroU32), is: (NonZeroU32, NonZeroU32)) {
		let side = |side: &mut f32, was: NonZeroU32, is: NonZeroU32| {
			let (was, is) = (was.get() as f32, is.get() as f32);
			// One at its own size stays exactly so, however often it is resized.
			*side = if (*side - was).abs() < 0.01 {
				is
			} else {
				*side * is / was
			};
		};
		side(&mut self.rect.width, was.0, is.0);
		side(&mut self.rect.height, was.1, is.1);
	}
}

/// The outline an item is cut to, and a border drawn inside it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawShape")]
pub struct Shape {
	/// How round each corner is, top-left, top-right, bottom-right, then
	/// bottom-left, as a fraction of the item's shorter side: 0 is square,
	/// and 0.5 on every corner makes a square item a circle.
	#[serde(default, skip_serializing_if = "is_square")]
	pub(crate) corners: [f32; 4],
	/// How wide the border is in canvas pixels, inside the outline; 0 for none.
	#[serde(default, skip_serializing_if = "is_zero")]
	pub(crate) border: f32,
	/// The border's color.
	#[serde(default = "white", skip_serializing_if = "is_white")]
	pub(crate) color: Rgba,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawShape {
	#[serde(default, skip_serializing_if = "is_square")]
	corners: [f32; 4],
	#[serde(default, skip_serializing_if = "is_zero")]
	border: f32,
	#[serde(default = "white", skip_serializing_if = "is_white")]
	color: Rgba,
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
	/// Make a shape after checking corner radii and border width.
	pub fn new(corners: [f32; 4], border: f32, color: Rgba) -> Result<Self, Error> {
		let shape = Self { corners, border, color };
		shape.validate().map_err(Error::Invalid)?;
		Ok(shape)
	}

	/// Square corners and no border, as an item is cut by default.
	pub fn is_square(&self) -> bool {
		is_square(&self.corners) && self.border == 0.0
	}

	/// The corner radii in clockwise order from the top left.
	pub const fn corners(&self) -> [f32; 4] {
		self.corners
	}

	/// The border width in canvas pixels.
	pub const fn border(&self) -> f32 {
		self.border
	}

	/// The border color.
	pub const fn color(&self) -> Rgba {
		self.color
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

impl TryFrom<RawShape> for Shape {
	type Error = String;

	fn try_from(raw: RawShape) -> Result<Self, Self::Error> {
		let shape = Self {
			corners: raw.corners,
			border: raw.border,
			color: raw.color,
		};
		shape.validate()?;
		Ok(shape)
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
#[derive(Clone, Debug, PartialEq)]
pub struct Filter(pub(crate) FilterKind);

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum FilterKind {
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

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum RawFilter {
	Opacity {
		amount: f32,
	},
	Brightness {
		amount: f32,
	},
	Contrast {
		amount: f32,
	},
	Saturate {
		amount: f32,
	},
	Grayscale {
		amount: f32,
	},
	Sepia {
		amount: f32,
	},
	Invert {
		amount: f32,
	},
	HueRotate {
		degrees: f32,
	},
	Blur {
		radius: f32,
	},
	DropShadow {
		x: f32,
		y: f32,
		blur: f32,
		color: Rgba,
	},
	ChromaKey {
		color: Rgba,
		similarity: f32,
		smoothness: f32,
		spill: f32,
	},
}

impl TryFrom<RawFilter> for Filter {
	type Error = String;

	fn try_from(raw: RawFilter) -> Result<Self, Self::Error> {
		let filter = Self(match raw {
			RawFilter::Opacity { amount } => FilterKind::Opacity { amount },
			RawFilter::Brightness { amount } => FilterKind::Brightness { amount },
			RawFilter::Contrast { amount } => FilterKind::Contrast { amount },
			RawFilter::Saturate { amount } => FilterKind::Saturate { amount },
			RawFilter::Grayscale { amount } => FilterKind::Grayscale { amount },
			RawFilter::Sepia { amount } => FilterKind::Sepia { amount },
			RawFilter::Invert { amount } => FilterKind::Invert { amount },
			RawFilter::HueRotate { degrees } => FilterKind::HueRotate { degrees },
			RawFilter::Blur { radius } => FilterKind::Blur { radius },
			RawFilter::DropShadow { x, y, blur, color } => FilterKind::DropShadow { x, y, blur, color },
			RawFilter::ChromaKey {
				color,
				similarity,
				smoothness,
				spill,
			} => FilterKind::ChromaKey {
				color,
				similarity,
				smoothness,
				spill,
			},
		});
		filter.validate()?;
		Ok(filter)
	}
}

impl<'de> Deserialize<'de> for Filter {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		let raw = RawFilter::deserialize(deserializer)?;
		Self::try_from(raw).map_err(serde::de::Error::custom)
	}
}

impl Serialize for Filter {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		self.0.serialize(serializer)
	}
}

impl Filter {
	pub(crate) const fn raw(kind: FilterKind) -> Self {
		Self(kind)
	}

	/// Make an opacity filter after checking its amount.
	pub fn opacity(amount: f32) -> Result<Self, Error> {
		Self::raw(FilterKind::Opacity { amount }).checked()
	}

	/// Make a brightness filter after checking its amount.
	pub fn brightness(amount: f32) -> Result<Self, Error> {
		Self::raw(FilterKind::Brightness { amount }).checked()
	}

	/// Make a contrast filter after checking its amount.
	pub fn contrast(amount: f32) -> Result<Self, Error> {
		Self::raw(FilterKind::Contrast { amount }).checked()
	}

	/// Make a saturation filter after checking its amount.
	pub fn saturate(amount: f32) -> Result<Self, Error> {
		Self::raw(FilterKind::Saturate { amount }).checked()
	}

	/// Make a grayscale filter after checking its amount.
	pub fn grayscale(amount: f32) -> Result<Self, Error> {
		Self::raw(FilterKind::Grayscale { amount }).checked()
	}

	/// Make a sepia filter after checking its amount.
	pub fn sepia(amount: f32) -> Result<Self, Error> {
		Self::raw(FilterKind::Sepia { amount }).checked()
	}

	/// Make an invert filter after checking its amount.
	pub fn invert(amount: f32) -> Result<Self, Error> {
		Self::raw(FilterKind::Invert { amount }).checked()
	}

	/// Make a hue-rotation filter after checking its angle.
	pub fn hue_rotate(degrees: f32) -> Result<Self, Error> {
		Self::raw(FilterKind::HueRotate { degrees }).checked()
	}

	/// Make a blur filter after checking its radius.
	pub fn blur(radius: f32) -> Result<Self, Error> {
		Self::raw(FilterKind::Blur { radius }).checked()
	}

	/// Make a drop-shadow filter after checking its offsets and blur.
	pub fn drop_shadow(x: f32, y: f32, blur: f32, color: Rgba) -> Result<Self, Error> {
		Self::raw(FilterKind::DropShadow { x, y, blur, color }).checked()
	}

	/// Make a chroma-key filter after checking all its fractions.
	pub fn chroma_key(color: Rgba, similarity: f32, smoothness: f32, spill: f32) -> Result<Self, Error> {
		Self::raw(FilterKind::ChromaKey {
			color,
			similarity,
			smoothness,
			spill,
		})
		.checked()
	}

	/// Validate a filter assembled from one of the public variants.
	pub fn checked(self) -> Result<Self, Error> {
		self.validate().map_err(Error::Invalid)?;
		Ok(self)
	}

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

		match self.0 {
			FilterKind::Opacity { amount } => unit("opacity", amount),
			FilterKind::Brightness { amount } => positive("brightness", amount),
			FilterKind::Contrast { amount } => positive("contrast", amount),
			FilterKind::Saturate { amount } => positive("saturation", amount),
			FilterKind::Grayscale { amount } => unit("grayscale", amount),
			FilterKind::Sepia { amount } => unit("sepia", amount),
			FilterKind::Invert { amount } => unit("invert", amount),
			FilterKind::HueRotate { degrees } => finite("hue rotation", degrees),
			FilterKind::Blur { radius } => positive("blur", radius),
			FilterKind::DropShadow { x, y, blur, .. } => {
				finite("shadow x", x)?;
				finite("shadow y", y)?;
				positive("shadow blur", blur)
			}
			FilterKind::ChromaKey {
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
#[serde(deny_unknown_fields, try_from = "RawCrop")]
pub struct Crop {
	/// From the left edge.
	#[serde(default)]
	pub(crate) left: f32,
	/// From the top edge.
	#[serde(default)]
	pub(crate) top: f32,
	/// From the right edge.
	#[serde(default)]
	pub(crate) right: f32,
	/// From the bottom edge.
	#[serde(default)]
	pub(crate) bottom: f32,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCrop {
	#[serde(default)]
	left: f32,
	#[serde(default)]
	top: f32,
	#[serde(default)]
	right: f32,
	#[serde(default)]
	bottom: f32,
}

impl Crop {
	/// Make a crop after checking that a positive part of the source remains.
	pub fn new(left: f32, top: f32, right: f32, bottom: f32) -> Result<Self, Error> {
		let crop = Self {
			left,
			top,
			right,
			bottom,
		};
		crop.validate().map_err(Error::Invalid)?;
		Ok(crop)
	}
	/// Whether the crop trims nothing.
	pub fn is_none(&self) -> bool {
		*self == Self::default()
	}

	/// The fraction trimmed from the left edge.
	pub const fn left(&self) -> f32 {
		self.left
	}

	/// The fraction trimmed from the top edge.
	pub const fn top(&self) -> f32 {
		self.top
	}

	/// The fraction trimmed from the right edge.
	pub const fn right(&self) -> f32 {
		self.right
	}

	/// The fraction trimmed from the bottom edge.
	pub const fn bottom(&self) -> f32 {
		self.bottom
	}

	/// `inner` applied to the picture this crop leaves, as one crop.
	pub fn then(&self, inner: &Self) -> Self {
		let width = 1.0 - self.left - self.right;
		let height = 1.0 - self.top - self.bottom;
		Self::new(
			self.left + inner.left * width,
			self.top + inner.top * height,
			self.right + inner.right * width,
			self.bottom + inner.bottom * height,
		)
		.expect("composing validated crops preserves the crop invariant")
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

impl TryFrom<RawCrop> for Crop {
	type Error = String;

	fn try_from(raw: RawCrop) -> Result<Self, Self::Error> {
		let crop = Self {
			left: raw.left,
			top: raw.top,
			right: raw.right,
			bottom: raw.bottom,
		};
		crop.validate()?;
		Ok(crop)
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

/// A rectangle in canvas pixels, from the top-left corner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawRect")]
pub struct Rect {
	/// Left edge.
	pub(crate) x: f32,
	/// Top edge.
	pub(crate) y: f32,
	/// Width.
	pub(crate) width: f32,
	/// Height.
	pub(crate) height: f32,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRect {
	x: f32,
	y: f32,
	width: f32,
	height: f32,
}

impl Rect {
	/// Make a rectangle after checking all values are finite and dimensions are
	/// non-negative.
	pub fn new(x: f32, y: f32, width: f32, height: f32) -> Result<Self, Error> {
		let rect = Self { x, y, width, height };
		if ![x, y, width, height].iter().all(|value| value.is_finite()) || width < 0.0 || height < 0.0 {
			return Err(Error::Invalid(format!("{rect:?} is not a rectangle")));
		}
		Ok(rect)
	}

	/// The whole of `canvas`.
	pub fn fill(canvas: &Canvas) -> Self {
		Self {
			x: 0.0,
			y: 0.0,
			width: canvas.width as f32,
			height: canvas.height as f32,
		}
	}

	/// The left edge in canvas pixels.
	pub const fn x(&self) -> f32 {
		self.x
	}

	/// The top edge in canvas pixels.
	pub const fn y(&self) -> f32 {
		self.y
	}

	/// The width in canvas pixels.
	pub const fn width(&self) -> f32 {
		self.width
	}

	/// The height in canvas pixels.
	pub const fn height(&self) -> f32 {
		self.height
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

impl TryFrom<RawRect> for Rect {
	type Error = String;

	fn try_from(raw: RawRect) -> Result<Self, Self::Error> {
		Self::new(raw.x, raw.y, raw.width, raw.height).map_err(|err| err.to_string())
	}
}

/// Where a source's picture or sound comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
	/// A PNG or JPEG still.
	Image {
		/// The file, relative to the configured media root.
		path: AssetPath,
	},
	/// A video or audio file, such as an intro clip or a music bed, played on
	/// the program clock from its start, and again whenever
	/// [`Feed::play`](crate::source::Feed::play) asks.
	Media {
		/// The file, relative to the configured media root.
		path: AssetPath,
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
		path: BroadcastPath,
	},
	/// Plain text, such as a title or lower third, drawn by the studio itself
	/// at the size the text comes to.
	Text(Text),
	/// Another scene, drawn whole as a picture.
	/// A scene cannot draw itself, even through other scenes.
	Scene {
		/// The scene drawn.
		scene: String,
	},
}

/// A validated, relay-relative broadcast path.
///
/// Credentials and URL syntax are deliberately rejected so a scene file can
/// be shared without leaking a relay token.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BroadcastPath(moq_net::Path);

impl BroadcastPath {
	/// Parse and validate a relay-relative path.
	pub fn new(path: impl AsRef<str>) -> Result<Self, Error> {
		let text = path.as_ref();
		if text.is_empty() {
			return Err(Error::Invalid("a broadcast path cannot be empty".into()));
		}
		if text.contains("://") {
			return Err(Error::Invalid("a broadcast path cannot contain a URL scheme".into()));
		}
		if text.contains('?') || text.contains('#') {
			return Err(Error::Invalid(
				"a broadcast path cannot contain a query or fragment".into(),
			));
		}
		if text.chars().any(char::is_control) {
			return Err(Error::Invalid(
				"a broadcast path cannot contain control characters".into(),
			));
		}
		if text
			.split('/')
			.any(|segment| segment.is_empty() || segment == "." || segment == "..")
		{
			return Err(Error::Invalid(
				"a broadcast path cannot contain empty or dot segments".into(),
			));
		}
		let path =
			moq_net::Path::new(text).map_err(|_| Error::Invalid("a broadcast path has invalid syntax".into()))?;
		if path.is_empty() {
			return Err(Error::Invalid("a broadcast path is empty".into()));
		}
		Ok(Self(path))
	}

	/// The underlying MoQ path.
	pub fn as_path(&self) -> &moq_net::Path {
		&self.0
	}
}

impl AsRef<str> for BroadcastPath {
	fn as_ref(&self) -> &str {
		self.0.as_str()
	}
}

impl fmt::Display for BroadcastPath {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.0.fmt(f)
	}
}

impl FromStr for BroadcastPath {
	type Err = Error;

	fn from_str(path: &str) -> Result<Self, Self::Err> {
		Self::new(path)
	}
}

impl TryFrom<String> for BroadcastPath {
	type Error = Error;

	fn try_from(path: String) -> Result<Self, Self::Error> {
		Self::new(path)
	}
}

impl Serialize for BroadcastPath {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		serializer.serialize_str(self.as_ref())
	}
}

impl<'de> Deserialize<'de> for BroadcastPath {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		let path = String::deserialize(deserializer)?;
		Self::new(path).map_err(serde::de::Error::custom)
	}
}

impl Source {
	/// The file an image or media source reads.
	pub(crate) fn path(&self) -> Option<&Path> {
		match self {
			Self::Image { path } | Self::Media { path, .. } => Some(path.as_path()),
			_ => None,
		}
	}

	/// Whether the source needs its own feed.
	pub fn opens(&self) -> bool {
		!matches!(self, Self::Scene { .. })
	}

	/// Whether the source feeds the program audio.
	pub fn has_audio(&self) -> bool {
		matches!(self, Self::Media { .. } | Self::Broadcast { .. })
	}

	/// The size of a text source in pixels, known before its picture arrives.
	pub fn size(&self) -> Option<(u32, u32)> {
		match self {
			Self::Text(text) => {
				let (width, height) = text.bounds();
				Some((width.get(), height.get()))
			}
			_ => None,
		}
	}

	fn validate(&self, name: &str) -> Result<(), Error> {
		let _ = name;
		Ok(())
	}
}

/// `heard` is the saved producer choice. The mixer can also route a source
/// for the current run when it appears on program, while `muted` always wins.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, try_from = "RawAudio")]
pub struct Audio {
	/// Include this source in the program unless muted. Defaults to false.
	pub(crate) heard: bool,
	/// Linear gain, with 1.0 for unity.
	pub(crate) gain: f32,
	/// Silence the source even when it appears on program again.
	pub(crate) muted: bool,
	/// Where the source sits between left (`-1.0`) and right (`1.0`), as
	/// [`Strip::set_pan`](moq_audio::bus::Strip::set_pan) places it.
	#[serde(default, skip_serializing_if = "is_center")]
	pub(crate) pan: f32,
	/// How long to hold back the source, up to [`moq_audio::bus::MAX_DELAY`].
	#[serde(default, with = "humantime_serde", skip_serializing_if = "Duration::is_zero")]
	pub(crate) delay: Duration,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawAudio {
	heard: bool,
	gain: f32,
	muted: bool,
	#[serde(default, skip_serializing_if = "is_center")]
	pan: f32,
	#[serde(default, with = "humantime_serde", skip_serializing_if = "Duration::is_zero")]
	delay: Duration,
}

impl Default for RawAudio {
	fn default() -> Self {
		Self {
			heard: false,
			gain: 1.0,
			muted: false,
			pan: 0.0,
			delay: Duration::ZERO,
		}
	}
}

impl Default for Audio {
	fn default() -> Self {
		Self {
			gain: 1.0,
			muted: false,
			heard: false,
			pan: 0.0,
			delay: Duration::ZERO,
		}
	}
}

impl Audio {
	/// Make audio settings after checking gain, pan, and delay bounds.
	pub fn new(heard: bool, gain: f32, muted: bool, pan: f32, delay: Duration) -> Result<Self, Error> {
		let audio = Self {
			heard,
			gain,
			muted,
			pan,
			delay,
		};
		audio.validate()?;
		Ok(audio)
	}

	/// Whether this source is routed into the program mix.
	pub const fn heard(&self) -> bool {
		self.heard
	}

	/// Change whether this source is routed into the program mix.
	pub fn set_heard(&mut self, heard: bool) {
		self.heard = heard;
	}

	/// Return these settings with a different routing decision.
	pub fn with_heard(mut self, heard: bool) -> Self {
		self.set_heard(heard);
		self
	}

	/// The linear gain applied to this source.
	pub const fn gain(&self) -> f32 {
		self.gain
	}

	/// Change the linear gain, preserving the audio invariant.
	pub fn set_gain(&mut self, gain: f32) -> Result<(), Error> {
		let before = self.gain;
		self.gain = gain;
		if let Err(err) = self.validate() {
			self.gain = before;
			return Err(err);
		}
		Ok(())
	}

	/// Return these settings with a different gain.
	pub fn with_gain(mut self, gain: f32) -> Result<Self, Error> {
		self.set_gain(gain)?;
		Ok(self)
	}

	/// Whether this source is muted from the program mix.
	pub const fn muted(&self) -> bool {
		self.muted
	}

	/// Change whether this source is muted from the program mix.
	pub fn set_muted(&mut self, muted: bool) {
		self.muted = muted;
	}

	/// Return these settings with a different mute state.
	pub fn with_muted(mut self, muted: bool) -> Self {
		self.set_muted(muted);
		self
	}

	/// The pan from full left to full right.
	pub const fn pan(&self) -> f32 {
		self.pan
	}

	/// Change the pan, preserving the audio invariant.
	pub fn set_pan(&mut self, pan: f32) -> Result<(), Error> {
		let before = self.pan;
		self.pan = pan;
		if let Err(err) = self.validate() {
			self.pan = before;
			return Err(err);
		}
		Ok(())
	}

	/// Return these settings with a different pan.
	pub fn with_pan(mut self, pan: f32) -> Result<Self, Error> {
		self.set_pan(pan)?;
		Ok(self)
	}

	/// The source's playout delay.
	pub const fn delay(&self) -> Duration {
		self.delay
	}

	/// Change the playout delay, preserving the audio invariant.
	pub fn set_delay(&mut self, delay: Duration) -> Result<(), Error> {
		let before = self.delay;
		self.delay = delay;
		if let Err(err) = self.validate() {
			self.delay = before;
			return Err(err);
		}
		Ok(())
	}

	/// Return these settings with a different playout delay.
	pub fn with_delay(mut self, delay: Duration) -> Result<Self, Error> {
		self.set_delay(delay)?;
		Ok(self)
	}

	pub(crate) fn validate(&self) -> Result<(), Error> {
		if !self.gain.is_finite() || self.gain < 0.0 {
			return Err(Error::Invalid(format!(
				"gain {} is not finite and non-negative",
				self.gain
			)));
		}
		if !(-1.0..=1.0).contains(&self.pan) {
			return Err(Error::Invalid(format!("pan {} is outside -1 to 1", self.pan)));
		}
		if self.delay > moq_audio::bus::MAX_DELAY {
			return Err(Error::Invalid(format!(
				"delay {:?} exceeds {:?}",
				self.delay,
				moq_audio::bus::MAX_DELAY
			)));
		}
		Ok(())
	}
}

impl TryFrom<RawAudio> for Audio {
	type Error = String;

	fn try_from(raw: RawAudio) -> Result<Self, Self::Error> {
		let audio = Self {
			heard: raw.heard,
			gain: raw.gain,
			muted: raw.muted,
			pan: raw.pan,
			delay: raw.delay,
		};
		audio.validate().map_err(|err| err.to_string())?;
		Ok(audio)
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

	/// Asset paths normalize harmless current-directory components while
	/// refusing paths that could escape their media root.
	#[test]
	fn validates_asset_paths() {
		assert_eq!(
			"./assets/logo.png".parse::<AssetPath>().unwrap().as_path(),
			Path::new("assets/logo.png")
		);
		for path in ["", ".", "..", "../secret", "/etc/passwd", "C:\\secret", "logo\n.png"] {
			assert!(path.parse::<AssetPath>().is_err(), "{path:?}");
		}
	}

	fn example() -> Collection {
		let mut collection = Collection::new();
		let mut draft = collection.draft("Example");
		draft
			.set_source(
				"camera",
				Some(Source::Broadcast {
					path: "room/camera".parse().unwrap(),
				}),
			)
			.unwrap();
		draft
			.set_source(
				"logo",
				Some(Source::Image {
					path: "logo.png".into(),
				}),
			)
			.unwrap();
		draft
			.set_source(
				"background",
				Some(Source::Color {
					color: Rgba([0x10, 0x20, 0x30, 0xff]),
				}),
			)
			.unwrap();
		draft
			.set_source(
				"guest",
				Some(Source::Broadcast {
					path: "studio/guest".parse().unwrap(),
				}),
			)
			.unwrap();
		draft
			.set_source(
				"intro",
				Some(Source::Media {
					path: "intro.mkv".into(),
					looping: false,
					restart: true,
				}),
			)
			.unwrap();
		draft
			.set_source(
				"title",
				Some(Source::Text(Text {
					size: 64,
					background: Some(Rgba([0, 0, 0, 0x99])),
					padding: 24,
					radius: 12,
					..Text::new("Ada Lovelace\nLive")
				})),
			)
			.unwrap();
		draft
			.set_audio(
				"camera",
				Some(Audio {
					heard: true,
					gain: 0.5,
					muted: true,
					pan: 0.25,
					delay: Duration::from_millis(80),
				}),
			)
			.unwrap();
		let canvas = collection.canvas();
		draft
			.insert_item(&Layer::top(), 0, Item::new("logo", Rect::fill(&canvas)))
			.unwrap();
		draft.push_item(0, Item::new("background", Rect::fill(&canvas)));
		let rect = Rect {
			x: 100.0,
			y: 50.0,
			width: 640.0,
			height: 360.0,
		};
		draft.push_item(
			0,
			Item {
				visible: false,
				filters: vec![Filter::raw(FilterKind::Opacity { amount: 0.5 })],
				crop: Crop {
					left: 0.25,
					..Crop::default()
				},
				..Item::new("camera", rect)
			},
		);
		collection.apply(&draft.finish().unwrap()).unwrap();
		collection
	}

	#[test]
	fn round_trips() {
		let collection = example();
		let text = collection.to_toml().unwrap();
		assert!(text.starts_with("version = 1\n"), "{text}");
		assert_eq!(Collection::from_toml(&text).unwrap(), collection);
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
kind = "broadcast"
path = "room/camera"

[sources.bg]
kind = "color"
color = "#ff000080"

[audio.cam2]
gain = 2.0
delay = "120ms"

[sources.cam2]
kind = "broadcast"
path = "room/alice"

[[scenes]]
name = "Main"
items = [
	{ source = "bg", rect = { x = 0, y = 0, width = 1280, height = 720 } },
	{ source = "cam", rect = { x = 10, y = 10, width = 320, height = 180 }, visible = false },
	{ source = "cam", rect = { x = 0, y = 0, width = 640, height = 360 }, filters = [{ kind = "opacity", amount = 0.8 }] },
	{ source = "cam", rect = { x = 0, y = 0, width = 640, height = 360 }, crop = { left = 0.1, right = 0.1 }, filters = [
		{ kind = "chroma_key", color = "#00ff00", similarity = 0.4, smoothness = 0.08, spill = 0.1 },
		{ kind = "drop_shadow", x = 4, y = 4, blur = 8, color = "#00000080" },
	] },
]

[[top]]
source = "bg"
rect = { x = 0, y = 680, width = 1280, height = 40 }
"##;
		let collection = Collection::from_toml(text).unwrap();
		assert_eq!(collection.canvas().framerate, 60);
		assert_eq!(
			*collection.transition(),
			Transition::slide(Duration::from_millis(500), Direction::Up).unwrap()
		);
		assert_eq!(
			collection.sources()["cam"],
			Source::Broadcast {
				path: "room/camera".parse().unwrap()
			}
		);
		assert_eq!(
			collection.sources()["bg"],
			Source::Color {
				color: Rgba([255, 0, 0, 128])
			}
		);
		assert_eq!(
			collection.audio()["cam2"],
			Audio {
				gain: 2.0,
				muted: false,
				pan: 0.0,
				delay: Duration::from_millis(120),
				heard: false,
			}
		);
		let main = collection.scene("Main").unwrap();
		assert!(main.items[0].visible);
		assert!(!main.items[1].visible);
		assert_eq!(main.items[1].source, main.items[2].source);
		let filters: Vec<_> = collection.filters(&main.items[2]).collect();
		assert_eq!(filters, [&Filter::raw(FilterKind::Opacity { amount: 0.8 })]);
		let keyed = &main.items[3];
		assert_eq!(keyed.crop.right, 0.1);
		assert_eq!(keyed.filters.len(), 2);
		assert!(matches!(keyed.filters[0].0, FilterKind::ChromaKey { .. }));
		assert!(matches!(keyed.filters[1].0, FilterKind::DropShadow { .. }));
		assert_eq!(collection.top()[0].source, "bg");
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
			.replacen("kind = \"broadcast\"", "kind = \"broadcast\"\nzoom = 2", 1);
		assert!(matches!(Collection::from_toml(&text), Err(Error::Format(_))));

		let text = example()
			.to_toml()
			.unwrap()
			.replacen("kind = \"broadcast\"", "kind = \"hologram\"", 1);
		assert!(matches!(Collection::from_toml(&text), Err(Error::Format(_))));
	}

	#[test]
	fn refuses_dangling_references() {
		let collection = example();
		let mut draft = collection.draft("Orphan a placed item");
		draft.set_source("logo", None).unwrap();
		assert!(matches!(draft.finish(), Err(Error::Invalid(_))));

		let mut draft = collection.draft("Unknown source");
		draft.set_audio("nobody", Some(Audio::default())).unwrap();
		assert!(matches!(draft.finish(), Err(Error::Invalid(_))));
	}

	#[test]
	fn refuses_invalid_audio_settings() {
		let collection = example();
		let mut draft = collection.draft("Audio on an image");
		draft.set_audio("logo", Some(Audio::default())).unwrap();
		assert!(matches!(draft.finish(), Err(Error::Invalid(_))));
		for (delay, valid) in [
			(moq_audio::bus::MAX_DELAY, true),
			(moq_audio::bus::MAX_DELAY + Duration::from_millis(1), false),
		] {
			let mut draft = collection.draft("Set delay");
			let mut camera = collection.audio()["camera"].clone();
			camera.delay = delay;
			draft.set_audio("camera", Some(camera)).unwrap();
			assert_eq!(draft.finish().is_ok(), valid);
		}
	}

	#[test]
	fn transition_progress_keeps_fade_linear_and_slide_wipe_eased() {
		let fade = Transition::fade(Duration::from_secs(1)).unwrap();
		let slide = Transition::slide(Duration::from_secs(1), Direction::Left).unwrap();
		let wipe = Transition::wipe(Duration::from_secs(1), Direction::Right).unwrap();
		assert_eq!(fade.progress(0.25), 0.25);
		assert_eq!(fade.progress(0.75), 0.75);
		for transition in [&slide, &wipe] {
			assert_eq!(transition.progress(0.25), 0.0625);
			assert_eq!(transition.progress(0.5), 0.5);
			assert_eq!(transition.progress(0.75), 0.9375);
		}
	}

	/// Only a picture can have filters.
	#[test]
	fn refuses_a_filter_with_nothing_to_show() {
		let collection = example();
		let mut draft = collection.draft("Filter a missing source");
		draft
			.insert_item(
				&Layer::top(),
				0,
				Item {
					filters: vec![Filter::raw(FilterKind::Opacity { amount: 0.5 })],
					..Item::new("nobody", Rect::fill(&collection.canvas()))
				},
			)
			.unwrap();
		assert!(matches!(draft.finish(), Err(Error::Invalid(_))));
	}

	#[test]
	fn refuses_invalid_asset_paths_in_toml() {
		for path in ["", ".", "../secret", "/etc/passwd", "logo\n.png"] {
			let text = format!(
				"version = 1\ncanvas = {{ width = 2, height = 2, framerate = 30 }}\n[sources.logo]\nkind = 'image'\npath = {path:?}\n"
			);
			assert!(Collection::from_toml(&text).is_err(), "{path:?}");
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

	/// Refuse obsolete settings instead of silently changing a scene.
	#[test]
	fn rejects_removed_video_settings() {
		let mut collection = Collection::new();
		collection.put_source(
			"cam",
			Source::Broadcast {
				path: "room/camera".parse().unwrap(),
			},
		);
		let text = collection.to_toml().unwrap();
		for setting in [r#"background = "remove""#, "expect_dark = true"] {
			let scene = format!("{text}\n[video.cam]\n{setting}");
			assert!(
				matches!(Collection::from_toml(&scene), Err(Error::Format(_))),
				"{setting}"
			);
		}
	}

	fn invalid_item(change: impl FnOnce(&mut Item)) -> bool {
		let collection = example();
		let mut item = collection.scenes()[0].items[0].clone();
		change(&mut item);
		let mut draft = collection.draft("Invalid item");
		draft.set_item(&Layer::scene("Scene"), 0, item).unwrap();
		matches!(draft.finish(), Err(Error::Invalid(_)))
	}

	#[test]
	fn refuses_a_filter_out_of_range() {
		let red = Rgba([255, 0, 0, 255]);
		let bad = [
			Filter::raw(FilterKind::Opacity { amount: 1.5 }),
			Filter::raw(FilterKind::Opacity { amount: f32::NAN }),
			Filter::raw(FilterKind::Brightness { amount: -0.1 }),
			Filter::raw(FilterKind::Saturate { amount: f32::INFINITY }),
			Filter::raw(FilterKind::Invert { amount: 2.0 }),
			Filter::raw(FilterKind::HueRotate { degrees: f32::NAN }),
			Filter::raw(FilterKind::Blur { radius: -1.0 }),
			Filter::raw(FilterKind::DropShadow {
				x: f32::INFINITY,
				y: 0.0,
				blur: 0.0,
				color: red,
			}),
			Filter::raw(FilterKind::ChromaKey {
				color: red,
				similarity: 1.5,
				smoothness: 0.1,
				spill: 0.1,
			}),
		];
		for filter in bad {
			assert!(invalid_item(|item| item.filters = vec![filter.clone()]), "{filter:?}");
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
			assert!(invalid_item(|item| item.crop = crop), "{crop:?}");
		}
	}

	/// An item's lock and shape are written only when set, read back, and
	/// refused out of range.
	#[test]
	fn an_item_keeps_its_lock_and_shape() {
		let mut collection = example();
		let plain = collection.to_toml().unwrap();
		assert!(!plain.contains("locked") && !plain.contains("shape"), "{plain}");

		collection.edit_item(0, 0, |item| {
			item.locked = true;
			item.shape = Shape {
				corners: [0.5, 0.5, 0.06, 0.06],
				border: 4.0,
				..Shape::default()
			};
		});
		let text = collection.to_toml().unwrap();
		assert!(text.contains("locked = true"), "{text}");
		let shape = text
			.lines()
			.find(|line| line.contains("corners"))
			.expect("the shape is written");
		assert!(!shape.contains("color"), "a white border's color is left out: {shape}");
		assert_eq!(Collection::from_toml(&text).unwrap(), collection);

		let item = &collection.scenes()[0].items[0];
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
			assert!(invalid_item(|item| item.shape = shape), "{shape:?}");
		}
	}

	/// Crops compose into one crop of the original picture.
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
		let mut draft = example().draft("Duplicate name");
		draft.push_scene(Scene::new("Scene"));
		assert!(matches!(draft.finish(), Err(Error::Invalid(_))));
	}

	/// `example()` with scenes `A`, `B`, and `C`, where `A` shows `B`.
	fn nesting() -> Collection {
		let mut collection = example();
		let fill = Rect::fill(&collection.canvas());
		let mut draft = collection.draft("Nested scenes");
		for (name, source) in [("a", "A"), ("b", "B"), ("c", "C")] {
			let scene = Source::Scene { scene: source.into() };
			draft.set_source(name, Some(scene)).unwrap();
			draft.push_scene(Scene::new(source));
		}
		draft.push_item(1, Item::new("b", fill));
		collection.apply(&draft.finish().unwrap()).unwrap();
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
		assert_eq!(collection.sources()["wide"], Source::Scene { scene: "Wide".into() });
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
		let refused = |edit: &dyn Fn(&mut crate::Draft), wanted: &str| {
			let mut draft = nesting().draft("Invalid nesting");
			edit(&mut draft);
			let err = draft.finish().unwrap_err().to_string();
			assert!(err.contains(wanted), "{err}");
		};
		refused(
			&|draft| {
				draft
					.set_source("gone", Some(Source::Scene { scene: "Gone".into() }))
					.unwrap()
			},
			"`gone` draws scene `Gone`, which is not a scene",
		);
		refused(
			&|draft| {
				draft.push_item(
					1,
					Item {
						visible: false,
						..Item::new("a", fill)
					},
				)
			},
			"scene `A` draws itself",
		);
		refused(
			&|draft| {
				draft.push_item(2, Item::new("c", fill));
				draft.push_item(3, Item::new("a", fill));
			},
			"scene `A` draws itself through `B`, `C`",
		);

		// Two scenes and the top layer can all show C.
		let mut collection = nesting();
		let mut draft = collection.draft("Share C");
		draft.push_item(2, Item::new("c", fill));
		draft.push_item(1, Item::new("c", fill));
		draft.insert_item(&Layer::top(), 1, Item::new("c", fill)).unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
	}

	/// What layers draw reaches through the scenes they show, each once, and
	/// leaves hidden items out.
	#[test]
	fn drawn_reaches_through_scenes() {
		let fill = Rect::fill(&Canvas::default());
		let mut collection = nesting();
		let mut draft = collection.draft("Nested layers");
		draft.push_item(1, Item::new("b", fill));
		draft.replace_items(2, vec![Item::new("logo", fill), Item::new("c", fill)]);
		draft.replace_items(
			3,
			vec![
				Item::new("background", fill),
				Item {
					visible: false,
					..Item::new("logo", fill)
				},
			],
		);
		collection.apply(&draft.finish().unwrap()).unwrap();
		let drawn = collection.drawn([LayerId::Scene(collection.scene_id("A").unwrap())]);
		let sources: Vec<_> = drawn.iter().map(|item| item.source.as_str()).collect();
		assert_eq!(sources, ["b", "b", "logo", "c", "background"]);
	}

	#[test]
	fn refuses_a_canvas_the_encoder_cannot_take() {
		for (width, height, framerate) in [(1921, 1080, 30), (0, 1080, 30), (1920, 1080, 0), (1920, 1080, 241)] {
			let mut draft = example().draft("Invalid canvas");
			draft
				.set_canvas(Canvas {
					width,
					height,
					framerate,
				})
				.unwrap();
			assert!(
				matches!(draft.finish(), Err(Error::Invalid(_))),
				"{width}x{height}@{framerate}"
			);
		}
	}

	#[test]
	fn refuses_a_degenerate_rect() {
		assert!(invalid_item(|item| item.rect.width = f32::NAN));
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

	#[test]
	fn leaf_values_reject_invalid_construction_and_deserialization() {
		assert!(Canvas::new(0, 1080, 30).is_err());
		assert!(Canvas::new(1920, 1080, 0).is_err());
		assert!(Canvas::new(1920, 1080, 241).is_err());
		assert!(toml::from_str::<Canvas>("width = 1921\nheight = 1080\nframerate = 30").is_err());
		assert!(Rect::new(0.0, 0.0, f32::NAN, 1.0).is_err());
		assert!(toml::from_str::<Rect>("x = 0.0\ny = 0.0\nwidth = -1.0\nheight = 1.0").is_err());
		assert!(Crop::new(0.8, 0.0, 0.3, 0.0).is_err());
		assert!(toml::from_str::<Crop>("left = 0.8\nright = 0.3").is_err());
		assert!(Shape::new([0.6; 4], 0.0, white()).is_err());
		assert!(toml::from_str::<Shape>("corners = [0.0, 0.0, 0.0, 0.6]").is_err());
		assert!(toml::from_str::<Filter>("kind = \"opacity\"\namount = 2.0").is_err());
		assert!(toml::from_str::<Audio>("gain = -1.0").is_err());
		assert!(Text::try_new("bad\u{0000}").is_err());
		assert!(toml::from_str::<Text>("text = \"bad\\u0000\"").is_err());
	}

	#[test]
	fn broadcast_paths_are_relative_and_credential_free() {
		for bad in [
			"",
			"room/../camera",
			"room/./camera",
			"https://relay/show",
			"room/cam?jwt=secret",
			"room\u{0007}cam",
		] {
			assert!(BroadcastPath::new(bad).is_err(), "{bad:?}");
		}
		let path = BroadcastPath::new("room/camera").unwrap();
		assert_eq!(path.as_ref(), "room/camera");
		assert_eq!(path.as_path().as_str(), "room/camera");
		let error = BroadcastPath::new("https://relay.example/show?jwt=secret").unwrap_err();
		assert!(!error.to_string().contains("secret"), "{error}");
	}

	#[test]
	fn transitions_are_bounded_and_duplicates_are_fresh() {
		let fade = Transition::fade(Duration::from_secs(1)).unwrap();
		assert!(
			fade.clone()
				.with_duration(MAX_TRANSITION + Duration::from_nanos(1))
				.is_err()
		);
		assert!(toml::from_str::<Transition>("kind = \"fade\"\nduration = \"61s\"").is_err());
		let mut scene = Scene::new("Scene");
		scene.items.push(Item::new("source", Rect::default()));
		assert_ne!(scene.id(), scene.duplicate("Copy").id());
		assert_ne!(scene.items[0].id(), scene.duplicate("Copy").items[0].id());
		let item = Item::new("source", Rect::new(0.0, 0.0, 1.0, 1.0).unwrap());
		assert_ne!(item.id(), item.duplicate().id());
	}

	#[test]
	fn names_cannot_be_blank_or_controlled() {
		let mut draft = Collection::new().draft("Blank name");
		draft.rename_scene(0, "   ").unwrap();
		assert!(draft.finish().is_err());
		let mut draft = Collection::new().draft("Control character");
		draft.set_source("\n", Some(Source::Color { color: white() })).unwrap();
		assert!(draft.finish().is_err());
	}
}
