//! Edits to a [`Collection`], and the history that undoes and redoes them.
//!
//! Every change to a collection is an [`Edit`]: a labelled list of
//! [`Change`]s, each naming what it replaces as well as what replaces it. That
//! makes an edit its own undo ([`Edit::inverse`]) and lets it refuse to apply
//! to a collection that no longer holds what it expects.
//!
//! Build an edit with a [`Draft`], which reads what each change replaces from
//! the collection as the earlier changes left it.

use std::collections::{BTreeMap, VecDeque};

use crate::Error;
use crate::collection::{
	Audio, AudioFilter, AudioScene, Canvas, Collection, Item, Layer, Scene, SceneId, Source, Transition, Video,
};
use crate::text::Text;

/// One part of a collection, before and after an edit.
///
/// `None` is absent: a change from `None` adds, and one to `None` removes.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
	/// A [`Collection::sources`] entry.
	Source {
		name: String,
		before: Option<Source>,
		after: Option<Source>,
	},
	/// A [`Collection::audio`] entry.
	Audio {
		name: String,
		before: Option<Audio>,
		after: Option<Audio>,
	},
	/// A [`Collection::video`] entry.
	Video {
		name: String,
		before: Option<Video>,
		after: Option<Video>,
	},
	/// The scene at `index` of [`Collection::scenes`]. Adding one inserts it
	/// there, shifting the later ones back, and replacing one with another
	/// name renames it.
	Scene {
		index: usize,
		before: Option<Scene>,
		after: Option<Scene>,
	},
	/// The item at `index` of `layer`. Adding one inserts it there, in front of
	/// the ones before it. Boxed, as an item is far larger than any other
	/// change.
	Item {
		layer: Layer,
		index: usize,
		before: Option<Box<Item>>,
		after: Option<Box<Item>>,
	},
	/// [`Collection::transition`].
	Transition { before: Transition, after: Transition },
	/// [`Collection::canvas`].
	Canvas { before: Canvas, after: Canvas },
	/// [`Collection::portrait`].
	Portrait { before: bool, after: bool },
	/// [`Collection::audio_scenes`], whole.
	AudioScenes {
		before: Vec<AudioScene>,
		after: Vec<AudioScene>,
	},
}

impl Change {
	/// The change that puts back what this one replaced.
	pub fn inverse(&self) -> Self {
		match self.clone() {
			Self::Source { name, before, after } => Self::Source {
				name,
				before: after,
				after: before,
			},
			Self::Audio { name, before, after } => Self::Audio {
				name,
				before: after,
				after: before,
			},
			Self::Video { name, before, after } => Self::Video {
				name,
				before: after,
				after: before,
			},
			Self::Scene { index, before, after } => Self::Scene {
				index,
				before: after,
				after: before,
			},
			Self::Item {
				layer,
				index,
				before,
				after,
			} => Self::Item {
				layer,
				index,
				before: after,
				after: before,
			},
			Self::Transition { before, after } => Self::Transition {
				before: after,
				after: before,
			},
			Self::Canvas { before, after } => Self::Canvas {
				before: after,
				after: before,
			},
			Self::Portrait { before, after } => Self::Portrait {
				before: after,
				after: before,
			},
			Self::AudioScenes { before, after } => Self::AudioScenes {
				before: after,
				after: before,
			},
		}
	}

	/// The name of the source, audio, or video entry the change makes.
	fn entry(&self) -> Option<&str> {
		match self {
			Self::Source { name, .. } | Self::Audio { name, .. } | Self::Video { name, .. } => Some(name),
			Self::Scene { .. }
			| Self::Item { .. }
			| Self::Transition { .. }
			| Self::Canvas { .. }
			| Self::Portrait { .. }
			| Self::AudioScenes { .. } => None,
		}
	}

	/// Whether the change leaves its part as it was.
	fn is_noop(&self) -> bool {
		match self {
			Self::Source { before, after, .. } => before == after,
			Self::Audio { before, after, .. } => before == after,
			Self::Video { before, after, .. } => before == after,
			Self::Scene { before, after, .. } => before == after,
			Self::Item { before, after, .. } => before == after,
			Self::Transition { before, after } => before == after,
			Self::Canvas { before, after } => before == after,
			Self::Portrait { before, after } => before == after,
			Self::AudioScenes { before, after } => before == after,
		}
	}

	/// `self` then `newer`, as one change, if both change the same part.
	fn merge(&self, newer: &Self) -> Option<Self> {
		let merged = match (self.clone(), newer) {
			(
				Self::Source { name, before, after },
				Self::Source {
					name: n,
					before: b,
					after: a,
				},
			) if name == *n && after == *b => Self::Source {
				name,
				before,
				after: a.clone(),
			},
			(
				Self::Audio { name, before, after },
				Self::Audio {
					name: n,
					before: b,
					after: a,
				},
			) if name == *n && after == *b => Self::Audio {
				name,
				before,
				after: a.clone(),
			},
			(
				Self::Video { name, before, after },
				Self::Video {
					name: n,
					before: b,
					after: a,
				},
			) if name == *n && after == *b => Self::Video {
				name,
				before,
				after: a.clone(),
			},
			// Only a replacement in place, so an index means the same scene or
			// item on both sides.
			(
				Self::Scene {
					index,
					before: Some(before),
					after: Some(after),
				},
				Self::Scene {
					index: i,
					before: Some(b),
					after: Some(a),
				},
			) if index == *i && after == *b => Self::Scene {
				index,
				before: Some(before),
				after: Some(a.clone()),
			},
			(
				Self::Item {
					layer,
					index,
					before: Some(before),
					after: Some(after),
				},
				Self::Item {
					layer: l,
					index: i,
					before: Some(b),
					after: Some(a),
				},
			) if layer == *l && index == *i && after == *b => Self::Item {
				layer,
				index,
				before: Some(before),
				after: Some(a.clone()),
			},
			(Self::Transition { before, after }, Self::Transition { before: b, after: a }) if after == *b => {
				Self::Transition {
					before,
					after: a.clone(),
				}
			}
			(Self::Canvas { before, after }, Self::Canvas { before: b, after: a }) if after == *b => {
				Self::Canvas { before, after: *a }
			}
			(Self::Portrait { before, after }, Self::Portrait { before: b, after: a }) if after == *b => {
				Self::Portrait { before, after: *a }
			}
			(Self::AudioScenes { before, after }, Self::AudioScenes { before: b, after: a }) if after == *b => {
				Self::AudioScenes {
					before,
					after: a.clone(),
				}
			}
			_ => return None,
		};
		Some(merged)
	}

	/// Make the change, if `collection` holds what it replaces. Validation is
	/// the caller's, once every change of an edit is made.
	fn apply(&self, collection: &mut Collection) -> Result<(), Error> {
		match self {
			Self::Source { name, before, after } => replace(&mut collection.sources, name, before, after, "source"),
			Self::Audio { name, before, after } => replace(&mut collection.audio, name, before, after, "audio"),
			Self::Video { name, before, after } => replace(&mut collection.video, name, before, after, "video"),
			Self::Scene { index, before, after } => {
				let (before, after) = (before.as_ref(), after.as_ref());
				splice(&mut collection.scenes, *index, before, after).map_err(|err| conflict(format!("scene {err}")))
			}
			Self::Item {
				layer,
				index,
				before,
				after,
			} => {
				let (before, after) = (before.as_deref(), after.as_deref());
				let spliced = collection.edit_items(layer, |items| splice(items, *index, before, after));
				let spliced = spliced.ok_or_else(|| conflict(format!("there is no {layer}")))?;
				spliced.map_err(|err| conflict(format!("layer {err} in {layer}")))
			}
			Self::Transition { before, after } => {
				if collection.transition != *before {
					return Err(conflict("the transition changed".into()));
				}
				collection.transition = after.clone();
				Ok(())
			}
			Self::Canvas { before, after } => {
				if collection.canvas != *before {
					return Err(conflict("the canvas changed".into()));
				}
				collection.canvas = *after;
				Ok(())
			}
			Self::Portrait { before, after } => {
				if collection.portrait != *before {
					return Err(conflict("whether the show goes out in portrait changed".into()));
				}
				collection.portrait = *after;
				Ok(())
			}
			Self::AudioScenes { before, after } => {
				if collection.audio_scenes != *before {
					return Err(conflict("the audio scenes changed".into()));
				}
				collection.audio_scenes = after.clone();
				Ok(())
			}
		}
	}
}

/// `older` then `newer`, as the changes of one edit, as
/// [`History::record`] joins them, or `None` if they stay apart.
fn join(older: &[Change], newer: &[Change]) -> Option<Vec<Change>> {
	// One that adds or removes an item moves the items another change names.
	let in_place = |change: &Change| {
		matches!(
			change,
			Change::Source {
				before: Some(_),
				after: Some(_),
				..
			} | Change::Item {
				before: Some(_),
				after: Some(_),
				..
			}
		)
	};
	if (older.len(), newer.len()) != (1, 1) && !older.iter().chain(newer).all(in_place) {
		return None;
	}
	let mut joined = older.to_vec();
	let mut shared = false;
	for change in newer {
		let merged = joined
			.iter()
			.enumerate()
			.find_map(|(at, older)| Some((at, older.merge(change)?)));
		match merged {
			Some((at, merged)) => {
				joined[at] = merged;
				shared = true;
			}
			None => joined.push(change.clone()),
		}
	}
	joined.retain(|change| !change.is_noop());
	shared.then_some(joined)
}

fn conflict(reason: String) -> Error {
	Error::Conflict(reason)
}

fn replace<T: Clone + PartialEq>(
	map: &mut std::collections::BTreeMap<String, T>,
	name: &str,
	before: &Option<T>,
	after: &Option<T>,
	what: &str,
) -> Result<(), Error> {
	if map.get(name) != before.as_ref() {
		return Err(conflict(format!("the {what} entry `{name}` changed")));
	}
	match after {
		Some(after) => map.insert(name.to_string(), after.clone()),
		None => map.remove(name),
	};
	Ok(())
}

/// Insert, remove, or replace `list[index]`, given what it holds now.
fn splice<T: Clone + PartialEq>(
	list: &mut Vec<T>,
	index: usize,
	before: Option<&T>,
	after: Option<&T>,
) -> Result<(), String> {
	match (before, after) {
		(None, Some(after)) if index <= list.len() => list.insert(index, after.clone()),
		(Some(before), _) if list.get(index) == Some(before) => match after {
			Some(after) => list[index] = after.clone(),
			None => {
				list.remove(index);
			}
		},
		_ => return Err(format!("{index} changed")),
	}
	Ok(())
}

/// A labelled set of changes that is applied, undone, and redone whole.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
	/// What the edit does, as the history lists it.
	pub label: String,
	/// Made in order.
	pub changes: Vec<Change>,
}

impl Edit {
	/// The edit that undoes this one.
	pub fn inverse(&self) -> Self {
		Self {
			label: self.label.clone(),
			changes: self.changes.iter().rev().map(Change::inverse).collect(),
		}
	}
}

impl Collection {
	/// Make every change of `edit`, or none: an edit that does not apply to
	/// what the collection holds, or that leaves it invalid, changes nothing.
	pub fn apply(&mut self, edit: &Edit) -> Result<(), Error> {
		let mut next = self.clone();
		for change in &edit.changes {
			change.apply(&mut next)?;
		}
		next.validate()?;
		*self = next;
		Ok(())
	}

	/// Start an edit labelled `label` against this collection.
	pub fn draft(&self, label: impl Into<String>) -> Draft {
		let drawing = self.sources.iter().filter_map(|(name, source)| match source {
			Source::Scene { scene } => Some((name.clone(), self.only_scene(scene)?)),
			_ => None,
		});
		Draft {
			collection: self.clone(),
			edit: Edit {
				label: label.into(),
				changes: Vec::new(),
			},
			drawing: drawing.collect(),
		}
	}

	/// The scene called `name`, unless no scene or more than one is, as an
	/// edit part way through can leave them.
	fn only_scene(&self, name: &str) -> Option<SceneId> {
		let mut called = self.scenes.iter().filter(|scene| scene.name == name);
		match (called.next(), called.next()) {
			(Some(scene), None) => Some(scene.id),
			_ => None,
		}
	}
}

/// An [`Edit`] being built: each change is made to a copy of the collection,
/// so the next one reads what it replaces from the result.
pub struct Draft {
	collection: Collection,
	edit: Edit,
	/// The scene each scene source draws, so renaming or removing one reaches
	/// its own sources even while another scene has the name it had or takes.
	drawing: BTreeMap<String, SceneId>,
}

impl Draft {
	/// The collection as the changes so far leave it.
	pub fn collection(&self) -> &Collection {
		&self.collection
	}

	/// Make `change` and record it.
	pub fn change(&mut self, change: Change) -> Result<(), Error> {
		change.apply(&mut self.collection)?;
		if let Change::Source { name, after, .. } = &change {
			// A source still naming the scene it follows keeps following it;
			// otherwise it follows the one scene by the name it gives.
			let kept = |id: &SceneId| {
				let drawn = self.collection.scene_by_id(*id);
				matches!((after, drawn), (Some(Source::Scene { scene }), Some(drawn)) if drawn.name == *scene)
			};
			if !self.drawing.get(name).is_some_and(kept) {
				let id = match after {
					Some(Source::Scene { scene }) => self.collection.only_scene(scene),
					_ => None,
				};
				match id {
					Some(id) => self.drawing.insert(name.clone(), id),
					None => self.drawing.remove(name),
				};
			}
		}
		self.edit.changes.push(change);
		Ok(())
	}

	/// Add, replace, or remove (`None`) the source called `name`, and nothing
	/// else: see [`remove_source`](Self::remove_source) for what refers to it.
	pub fn set_source(&mut self, name: &str, source: Option<Source>) -> Result<(), Error> {
		let before = self.collection.sources.get(name).cloned();
		self.change(Change::Source {
			name: name.to_string(),
			before,
			after: source,
		})
	}

	/// Replace the text of the text source called `name`, and resize every
	/// layer showing it by as much as its picture grew or shrank, in both
	/// pictures, from its top left corner, so no edit stretches it.
	pub fn set_text(&mut self, name: &str, text: Text) -> Result<(), Error> {
		let Some(Source::Text(before)) = self.collection.sources.get(name) else {
			return Err(Error::Conflict(format!("`{name}` is no longer text")));
		};
		let (was, is) = (before.bounds()?, text.bounds()?);
		self.set_source(name, Some(Source::Text(text)))?;
		let mut showing = Vec::new();
		for (layer, items) in self.collection.layers() {
			for (index, item) in items.iter().enumerate() {
				if item.source != name {
					continue;
				}
				let mut item = item.clone();
				item.resize(was, is);
				showing.push((layer.clone(), index, item));
			}
		}
		for (layer, index, item) in showing {
			self.set_item(&layer, index, item)?;
		}
		Ok(())
	}

	/// Set or clear the gain, mute, pan, delay, and filters of the source called `name`.
	pub fn set_audio(&mut self, name: &str, audio: Option<Audio>) -> Result<(), Error> {
		let before = self.collection.audio.get(name).cloned();
		self.change(Change::Audio {
			name: name.to_string(),
			before,
			after: audio,
		})
	}

	/// Set or clear the filters of the source called `name`.
	pub fn set_video(&mut self, name: &str, video: Option<Video>) -> Result<(), Error> {
		let before = self.collection.video.get(name).cloned();
		let after = video.filter(|video| *video != Video::default());
		self.change(Change::Video {
			name: name.to_string(),
			before,
			after,
		})
	}

	/// Remove a source, all its items and settings, and its sound from audio scenes.
	pub fn remove_source(&mut self, name: &str) -> Result<(), Error> {
		let placed: Vec<(Layer, usize)> = self
			.collection
			.layers()
			.flat_map(|(layer, items)| {
				let at = items.iter().enumerate().filter(|(_, item)| item.source == name);
				at.map(move |(index, _)| (layer.clone(), index)).collect::<Vec<_>>()
			})
			.collect();
		// Back to front, so each index still names the item found.
		for (layer, index) in placed.into_iter().rev() {
			self.remove_item(&layer, index)?;
		}

		if self.collection.audio.contains_key(name) {
			self.set_audio(name, None)?;
		}
		let filtered: Vec<_> = self
			.collection
			.audio
			.iter()
			.filter_map(|(source, audio)| {
				let mut audio = audio.clone();
				let before = audio.filters.len();
				audio
					.filters
					.retain(|filter| !matches!(filter, AudioFilter::Duck { under, .. } if under == name));
				(before != audio.filters.len()).then(|| (source.clone(), audio))
			})
			.collect();
		for (source, audio) in filtered {
			self.set_audio(&source, Some(audio))?;
		}
		let mut scenes = self.collection.audio_scenes.clone();
		for scene in &mut scenes {
			scene.sounds.remove(name);
		}
		self.set_audio_scenes(scenes)?;
		if self.collection.video.contains_key(name) {
			self.set_video(name, None)?;
		}
		self.set_source(name, None)
	}

	/// Insert `scene` at `index`.
	pub fn insert_scene(&mut self, index: usize, scene: Scene) -> Result<(), Error> {
		self.change(Change::Scene {
			index,
			before: None,
			after: Some(scene),
		})
	}

	/// Remove the scene at `index`, with its items, and every scene source
	/// drawing it, as [`remove_source`](Self::remove_source) removes one.
	pub fn remove_scene(&mut self, index: usize) -> Result<(), Error> {
		self.scene_at(index)?;
		let drawing = self.drawing(index);
		// Taken first, so the items its sources' removal finds by scene name
		// are another scene's, even one that took its name in this draft.
		self.take_scene(index)?;
		for source in drawing {
			self.remove_source(&source)?;
		}
		Ok(())
	}

	/// Take the scene at `index` out, leaving what refers to it.
	fn take_scene(&mut self, index: usize) -> Result<Scene, Error> {
		let before = self.scene_at(index)?;
		self.change(Change::Scene {
			index,
			before: Some(before.clone()),
			after: None,
		})?;
		Ok(before)
	}

	/// The scene sources drawing the scene at `index`.
	fn drawing(&self, index: usize) -> Vec<String> {
		let id = self.collection.scenes[index].id;
		let drawing = self.drawing.iter().filter(|(_, drawn)| **drawn == id);
		drawing.map(|(name, _)| name.clone()).collect()
	}

	/// Replace the scene at `index`.
	pub fn set_scene(&mut self, index: usize, scene: Scene) -> Result<(), Error> {
		let before = self.scene_at(index)?;
		self.change(Change::Scene {
			index,
			before: Some(before),
			after: Some(scene),
		})
	}

	/// Rename the scene at `index`, keeping what it shows, and every scene
	/// source drawing it.
	pub fn rename_scene(&mut self, index: usize, name: impl Into<String>) -> Result<(), Error> {
		let before = self.scene_at(index)?;
		let name = name.into();
		self.set_scene(
			index,
			Scene {
				name: name.clone(),
				..before
			},
		)?;
		for source in self.drawing(index) {
			let scene = name.clone();
			self.set_source(&source, Some(Source::Scene { scene }))?;
		}
		Ok(())
	}

	/// Move the scene at `from` to `to`, counted after its removal.
	pub fn move_scene(&mut self, from: usize, to: usize) -> Result<(), Error> {
		let scene = self.take_scene(from)?;
		self.insert_scene(to, scene)
	}

	pub(crate) fn scene_at(&self, index: usize) -> Result<Scene, Error> {
		let scene = self.collection.scenes.get(index).cloned();
		scene.ok_or_else(|| conflict(format!("there is no scene {index}")))
	}

	/// Insert `item` at `index` of `layer`.
	pub fn insert_item(&mut self, layer: &Layer, index: usize, item: Item) -> Result<(), Error> {
		self.change(Change::Item {
			layer: layer.clone(),
			index,
			before: None,
			after: Some(Box::new(item)),
		})
	}

	/// Remove the item at `index` of `layer`, returning it.
	pub fn remove_item(&mut self, layer: &Layer, index: usize) -> Result<Item, Error> {
		let before = self.item_at(layer, index)?;
		self.change(Change::Item {
			layer: layer.clone(),
			index,
			before: Some(Box::new(before.clone())),
			after: None,
		})?;
		Ok(before)
	}

	/// Replace the item at `index` of `layer`.
	pub fn set_item(&mut self, layer: &Layer, index: usize, item: Item) -> Result<(), Error> {
		let before = self.item_at(layer, index)?;
		self.change(Change::Item {
			layer: layer.clone(),
			index,
			before: Some(Box::new(before)),
			after: Some(Box::new(item)),
		})
	}

	/// Move the item at `from` of `layer` to `to`, counted after its removal.
	pub fn move_item(&mut self, layer: &Layer, from: usize, to: usize) -> Result<(), Error> {
		let item = self.remove_item(layer, from)?;
		self.insert_item(layer, to, item)
	}

	fn item_at(&self, layer: &Layer, index: usize) -> Result<Item, Error> {
		let item = self.collection.items(layer).and_then(|items| items.get(index)).cloned();
		item.ok_or_else(|| conflict(format!("there is no layer {index} in {layer}")))
	}

	/// Set how a scene is taken to program, short of a cut.
	pub fn set_transition(&mut self, transition: Transition) -> Result<(), Error> {
		let before = self.collection.transition.clone();
		self.change(Change::Transition {
			before,
			after: transition,
		})
	}

	/// Set the show's size and frame rate. Items keep their place in canvas pixels.
	pub fn set_canvas(&mut self, canvas: Canvas) -> Result<(), Error> {
		let before = self.collection.canvas;
		self.change(Change::Canvas { before, after: canvas })
	}

	/// Have recordings hold the scene called `scene`, or the program with
	/// `None`, rather than the one they hold now.
	pub fn set_recorded(&mut self, scene: Option<&str>) -> Result<(), Error> {
		let scenes = self.collection.scenes.iter().enumerate();
		let changed: Vec<(usize, Scene)> = scenes
			.filter(|(_, at)| at.recorded != (Some(at.name.as_str()) == scene))
			.map(|(index, at)| (index, at.clone()))
			.collect();
		if let Some(scene) = scene
			&& self.collection.scene(scene).is_none()
		{
			return Err(conflict(format!("there is no scene `{scene}`")));
		}
		for (index, at) in changed {
			let recorded = !at.recorded;
			self.set_scene(index, Scene { recorded, ..at })?;
		}
		Ok(())
	}

	/// Have the panic key cut to the scene called `scene`, or to none with
	/// `None`, rather than the one it cuts to now.
	pub fn set_safe(&mut self, scene: Option<&str>) -> Result<(), Error> {
		if let Some(scene) = scene
			&& self.collection.scene(scene).is_none()
		{
			return Err(conflict(format!("there is no scene `{scene}`")));
		}
		let scenes = self.collection.scenes.iter().enumerate();
		let changed: Vec<(usize, Scene)> = scenes
			.filter(|(_, at)| at.safe != (Some(at.name.as_str()) == scene))
			.map(|(index, at)| (index, at.clone()))
			.collect();
		for (index, at) in changed {
			let safe = !at.safe;
			self.set_scene(index, Scene { safe, ..at })?;
		}
		Ok(())
	}

	/// Set the audio scenes, and nothing else: see
	/// [`rename_audio_scene`](Self::rename_audio_scene) and
	/// [`remove_audio_scene`](Self::remove_audio_scene) for what refers to one.
	pub fn set_audio_scenes(&mut self, scenes: Vec<AudioScene>) -> Result<(), Error> {
		let before = self.collection.audio_scenes.clone();
		self.change(Change::AudioScenes { before, after: scenes })
	}

	/// Have the audio scene on program hold the sound of the source called
	/// `name`, as a source added by hand does, so it is heard at once.
	pub fn hear(&mut self, name: &str) -> Result<(), Error> {
		let mut scenes = self.collection.audio_scenes.clone();
		let program = scenes.iter_mut().find(|scene| scene.program);
		let program = program.ok_or_else(|| conflict("no audio scene is on program".into()))?;
		program.sounds.insert(name.to_string());
		self.set_audio_scenes(scenes)
	}

	/// Rename the audio scene `from` to `to`, keeping its place, what it
	/// holds, whether the program or recordings carry it, and every audio
	/// scene holding it and scene carrying it.
	pub fn rename_audio_scene(&mut self, from: &str, to: &str) -> Result<(), Error> {
		self.retarget_audio_scene(from, Some(to))
	}

	/// Remove the audio scene `name`, taking it out of every audio scene
	/// holding it. A scene carrying it goes back to the one on program, as
	/// do recordings holding it. The one on program cannot be removed.
	pub fn remove_audio_scene(&mut self, name: &str) -> Result<(), Error> {
		self.retarget_audio_scene(name, None)
	}

	/// Rename the audio scene `from` to `to`, or remove it with `None`, and
	/// every reference to it.
	fn retarget_audio_scene(&mut self, from: &str, to: Option<&str>) -> Result<(), Error> {
		let mut scenes = self.collection.audio_scenes.clone();
		let index = scenes.iter().position(|scene| scene.name == from);
		let index = index.ok_or_else(|| conflict(format!("there is no audio scene `{from}`")))?;
		match to {
			Some(to) => scenes[index].name = to.to_string(),
			None => {
				scenes.remove(index);
			}
		}
		for scene in &mut scenes {
			if scene.scenes.remove(from)
				&& let Some(to) = to
			{
				scene.scenes.insert(to.to_string());
			}
		}
		self.set_audio_scenes(scenes)
	}

	/// The edit, once the collection it leaves is valid. Changes that ended up
	/// replacing something with itself are left out.
	pub fn finish(mut self) -> Result<Edit, Error> {
		self.collection.validate()?;
		self.edit.changes.retain(|change| !change.is_noop());
		Ok(self.edit)
	}
}

/// What a collection was edited by, to undo and redo.
///
/// Holds at most [`LIMIT`](Self::LIMIT) edits, dropping the oldest.
#[derive(Clone, Debug, Default)]
pub struct History {
	entries: VecDeque<Entry>,
	/// How many entries, from the oldest, the collection reflects; the rest
	/// can be redone.
	position: usize,
}

#[derive(Clone, Debug)]
struct Entry {
	edit: Edit,
	/// The interaction that made it, so a drag is one entry.
	gesture: Option<u64>,
}

impl History {
	/// The most edits a history holds.
	pub const LIMIT: usize = 100;

	/// Nothing to undo or redo.
	pub fn new() -> Self {
		Self::default()
	}

	/// Every edit, oldest first.
	pub fn entries(&self) -> impl ExactSizeIterator<Item = &Edit> {
		self.entries.iter().map(|entry| &entry.edit)
	}

	/// How many [`entries`](Self::entries), from the oldest, the collection
	/// reflects. The rest can be redone.
	pub fn position(&self) -> usize {
		self.position
	}

	/// Record `edit`, which was just applied, dropping whatever could be redone.
	///
	/// An edit carrying the `gesture` of the newest entry, such as the next
	/// step of the same drag, joins that entry when both change the same part,
	/// so the gesture undoes at once: that part alone, or with it only sources
	/// and items replaced where they are, such as a text and the layers that
	/// grow with it.
	pub fn record(&mut self, edit: Edit, gesture: Option<u64>) {
		if edit.changes.is_empty() {
			return;
		}
		self.entries.truncate(self.position);
		if let Some(gesture) = gesture
			&& let Some(last) = self.entries.back_mut()
			&& last.gesture == Some(gesture)
			&& let Some(joined) = join(&last.edit.changes, &edit.changes)
		{
			if joined.is_empty() {
				self.entries.pop_back();
			} else {
				last.edit.changes = joined;
			}
			self.position = self.entries.len();
			return;
		}

		self.entries.push_back(Entry { edit, gesture });
		while self.entries.len() > Self::LIMIT {
			self.entries.pop_front();
		}
		self.position = self.entries.len();
	}

	/// Undo the newest edit `collection` reflects. Returns it, or `None` when
	/// there is nothing to undo.
	pub fn undo(&mut self, collection: &mut Collection) -> Result<Option<&Edit>, Error> {
		if self.position == 0 {
			return Ok(None);
		}
		self.seek(collection, self.position - 1)?;
		Ok(Some(&self.entries[self.position].edit))
	}

	/// Redo the oldest edit undone. Returns it, or `None` when there is
	/// nothing to redo.
	pub fn redo(&mut self, collection: &mut Collection) -> Result<Option<&Edit>, Error> {
		if self.position == self.entries.len() {
			return Ok(None);
		}
		self.seek(collection, self.position + 1)?;
		Ok(Some(&self.entries[self.position - 1].edit))
	}

	/// Undo or redo until `collection` reflects the oldest `position` entries,
	/// all at once or not at all.
	pub fn seek(&mut self, collection: &mut Collection, position: usize) -> Result<(), Error> {
		if position > self.entries.len() {
			return Err(conflict(format!("the history has no entry {position}")));
		}
		let mut next = collection.clone();
		if position < self.position {
			for entry in self.entries.range(position..self.position).rev() {
				next.apply(&entry.edit.inverse())?;
			}
		} else {
			for entry in self.entries.range(self.position..position) {
				next.apply(&entry.edit)?;
			}
		}
		*collection = next;
		self.position = position;
		// A gesture continues only the entry it made.
		for entry in &mut self.entries {
			entry.gesture = None;
		}
		Ok(())
	}

	/// Make `edit` to `collection` without recording it, for a change the
	/// user did not make, such as a guest joining. It is not undone, and every
	/// edit here still undoes and redoes around it.
	///
	/// So it must commute with each of them: it may only add source, audio,
	/// and video entries, under names no edit here changes, and nothing that
	/// names a scene which an edit could
	/// remove. Anything else is refused.
	pub fn apply_outside(&self, collection: &mut Collection, edit: &Edit) -> Result<(), Error> {
		for change in &edit.changes {
			let name = match change {
				Change::Source {
					name,
					before: None,
					after: Some(source),
				} if source.opens() => name,
				Change::Audio {
					name,
					before: None,
					after: Some(_),
				} => name,
				Change::Video {
					name,
					before: None,
					after: Some(_),
				} => name,
				_ => {
					return Err(Error::Invalid(format!(
						"`{}` changes more than adding a source's own entries",
						edit.label
					)));
				}
			};
			if self.touches(name) {
				return Err(conflict(format!("the history edits `{name}`")));
			}
		}
		collection.apply(edit)
	}

	/// Whether any edit here, done or undone, changes the source, audio, or
	/// video entry called `name`.
	pub fn touches(&self, name: &str) -> bool {
		let mut changes = self.entries().flat_map(|edit| &edit.changes);
		changes.any(|change| change.entry() == Some(name))
	}

	/// `base`, or `base 2`, `base 3`, and so on: the first name no source of
	/// `collection` has and no edit here changes, for
	/// [`apply_outside`](Self::apply_outside) to add.
	pub fn unused_name(&self, collection: &Collection, base: &str) -> String {
		std::iter::once(base.to_string())
			.chain((2..).map(|n| format!("{base} {n}")))
			.find(|name| !collection.sources.contains_key(name) && !self.touches(name))
			.expect("an unused name")
	}
}

#[cfg(test)]
mod tests {

	use super::*;
	use crate::collection::{Filter, Rect, Rgba};

	fn color(rgba: [u8; 4]) -> Source {
		Source::Color { color: Rgba(rgba) }
	}

	fn main() -> Layer {
		Layer::scene("Scene")
	}

	/// A collection with a red source shown in the one scene.
	fn collection() -> Collection {
		let mut collection = Collection::new();
		collection.sources.insert("red".into(), color([255, 0, 0, 255]));
		collection.scenes[0]
			.items
			.push(Item::new("red", Rect::fill(&collection.canvas)));
		collection
	}

	fn commit(collection: &mut Collection, history: &mut History, draft: Draft, gesture: Option<u64>) {
		let edit = draft.finish().unwrap();
		collection.apply(&edit).unwrap();
		history.record(edit, gesture);
	}

	/// What `scene` is called, if there is one.
	fn called(scene: Option<&Scene>) -> Option<&str> {
		scene.map(|scene| scene.name.as_str())
	}

	/// Move red to `x`.
	fn drag(collection: &mut Collection, history: &mut History, x: f32, gesture: Option<u64>) {
		let mut draft = collection.draft("Move red");
		let mut item = collection.scenes[0].items[0].clone();
		item.rect.x = x;
		draft.set_item(&main(), 0, item).unwrap();
		commit(collection, history, draft, gesture);
	}

	/// Editing a text resizes each layer showing it with its picture, at the
	/// scale each is drawn at and in both pictures, and nothing else, as one
	/// edit; text the face cannot draw changes nothing.
	#[test]
	fn an_edited_text_is_never_stretched() {
		let mut collection = collection();
		collection.portrait = true;
		let was = Text::new("Live");
		let (width, height) = was.bounds().unwrap();
		let place = |scale: f32| Rect {
			x: 64.0,
			y: 32.0,
			width: width as f32 * scale,
			height: height as f32 * scale,
		};
		collection.sources.insert("title".into(), Source::Text(was));
		collection.scenes[0].items.push(Item {
			portrait: Some(crate::Placement {
				rect: place(2.0),
				..Default::default()
			}),
			..Item::new("title", place(1.0))
		});
		collection.top.push(Item::new("title", place(0.5)));
		collection.validate().unwrap();

		let text = Text::new("Live from the studio\nBack soon");
		let is = text.bounds().unwrap();
		assert!(is.0 > width && is.1 > height);
		let mut draft = collection.draft("Edit the text");
		draft.set_text("title", text).unwrap();
		let edit = draft.finish().unwrap();
		let mut edited = collection.clone();
		edited.apply(&edit).unwrap();
		let at = |scale: f32| (64.0, 32.0, is.0 as f32 * scale, is.1 as f32 * scale);
		let place = |rect: Rect| (rect.x, rect.y, rect.width, rect.height);
		let title = &edited.scenes[0].items[1];
		assert_eq!(place(title.rect), at(1.0));
		assert_eq!(place(title.portrait.unwrap().rect), at(2.0));
		assert_eq!(place(edited.top[0].rect), at(0.5));
		assert_eq!(edited.scenes[0].items[0], collection.scenes[0].items[0]);

		edited.apply(&edit.inverse()).unwrap();
		assert_eq!(edited, collection);

		let mut draft = collection.draft("Edit the text");
		let err = draft.set_text("title", Text::new("日本")).unwrap_err();
		assert!(err.to_string().contains("`日`"), "{err}");
		assert_eq!(*draft.collection(), collection);
	}

	/// Typing a text, its lines growing or not, is one entry, which undoes back
	/// to the text before it and redoes to the last typed; typing it back is
	/// none.
	#[test]
	fn typing_a_text_is_one_entry() {
		let mut start = collection();
		let text = Text::new("a longer line\n");
		let (width, height) = text.bounds().unwrap();
		let place = Rect {
			x: 64.0,
			y: 64.0,
			width: width as f32,
			height: height as f32,
		};
		start.sources.insert("title".into(), Source::Text(text));
		start.scenes[0].items.push(Item::new("title", place));
		let mut collection = start.clone();
		let mut history = History::new();
		let type_text = |collection: &mut Collection, history: &mut History, text: &str| {
			let mut draft = collection.draft("Edit the text");
			draft.set_text("title", Text::new(text)).unwrap();
			commit(collection, history, draft, Some(1));
		};
		for text in [
			"a longer line\nA",
			"a longer line\nAd",
			"a longer line\nAda, on a longer one",
		] {
			type_text(&mut collection, &mut history, text);
		}
		let typed = collection.clone();
		assert_ne!(typed.scenes[0].items[1].rect, start.scenes[0].items[1].rect);
		assert_eq!(history.entries().len(), 1);
		history.undo(&mut collection).unwrap();
		assert_eq!(collection, start);
		history.redo(&mut collection).unwrap();
		assert_eq!(collection, typed);

		let (mut collection, mut history) = (start.clone(), History::new());
		type_text(&mut collection, &mut history, "a longer line\nA");
		type_text(&mut collection, &mut history, "a longer line\n");
		assert_eq!((collection, history.entries().len()), (start, 0));
	}

	/// Undo walks back through every edit to the start and redo walks forward
	/// again, and a new edit drops what could be redone.
	#[test]
	fn undoes_and_redoes_every_edit() {
		let start = collection();
		let mut collection = start.clone();
		let mut history = History::new();

		let mut draft = collection.draft("Add blue");
		draft.set_source("blue", Some(color([0, 0, 255, 255]))).unwrap();
		draft
			.insert_item(&main(), 1, Item::new("blue", Rect::fill(&collection.canvas)))
			.unwrap();
		commit(&mut collection, &mut history, draft, None);
		let added = collection.clone();
		drag(&mut collection, &mut history, 10.0, None);
		let moved_once = collection.clone();

		assert_eq!(history.undo(&mut collection).unwrap().unwrap().label, "Move red");
		assert_eq!(collection, added);
		assert_eq!(history.undo(&mut collection).unwrap().unwrap().label, "Add blue");
		assert_eq!(collection, start);
		assert!(history.undo(&mut collection).unwrap().is_none());

		history.redo(&mut collection).unwrap();
		history.redo(&mut collection).unwrap();
		assert_eq!(collection, moved_once);
		assert!(history.redo(&mut collection).unwrap().is_none());

		history.seek(&mut collection, 1).unwrap();
		drag(&mut collection, &mut history, 20.0, None);
		assert_eq!(history.entries().len(), 2);
		assert!(history.redo(&mut collection).unwrap().is_none());
	}

	/// Removing a shared source removes all its items and settings.
	/// One undo puts all of it back.
	#[test]
	fn removing_a_source_cascades_and_undoes_whole() {
		let mut collection = collection();
		collection.video.insert(
			"red".into(),
			Video {
				filters: vec![Filter::Opacity { amount: 0.5 }],
				..Default::default()
			},
		);
		collection.top.push(Item::new("red", Rect::fill(&collection.canvas)));
		collection.scenes[0]
			.items
			.push(Item::new("red", Rect::fill(&collection.canvas)));
		collection.validate().unwrap();
		let before = collection.clone();

		let mut history = History::new();
		let mut draft = collection.draft("Remove red");
		draft.remove_source("red").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert!(collection.sources.is_empty());
		assert!(collection.video.is_empty());
		assert!(collection.top.is_empty());
		assert!(collection.scenes[0].items.is_empty());

		history.undo(&mut collection).unwrap();
		assert_eq!(collection, before);
	}

	/// A scene source follows its scene through a rename and a move, and goes
	/// with it, with the items showing it, when it is removed, all undone whole.
	#[test]
	fn a_scene_source_follows_its_scene() {
		let mut collection = collection();
		let fill = Rect::fill(&collection.canvas);
		collection.scenes.push(Scene {
			items: vec![Item::new("red", fill)],
			..Scene::new("Inner")
		});
		let inner = Source::Scene { scene: "Inner".into() };
		collection.sources.insert("inner".into(), inner);
		collection.scenes[0].items.push(Item::new("inner", fill));
		collection.validate().unwrap();
		let mut history = History::new();

		let mut draft = collection.draft("Rename `Inner`");
		draft.rename_scene(1, "Nested").unwrap();
		draft.move_scene(1, 0).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(collection.sources["inner"], Source::Scene { scene: "Nested".into() });
		assert_eq!(collection.scenes[0].name, "Nested");
		let renamed = collection.clone();

		let mut draft = collection.draft("Remove `Nested`");
		draft.remove_scene(0).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert!(!collection.sources.contains_key("inner"));
		assert_eq!(collection.scenes[0].items.len(), 1, "the item showing it went too");

		history.undo(&mut collection).unwrap();
		assert_eq!(collection, renamed);
	}

	/// An edit that leaves the collection invalid is refused whole.
	#[test]
	fn refuses_an_edit_that_leaves_it_invalid() {
		let collection = collection();
		let mut draft = collection.draft("Remove red alone");
		draft.set_source("red", None).unwrap();
		assert!(matches!(draft.finish(), Err(Error::Invalid(_))));

		let edit = Edit {
			label: "Dangling".into(),
			changes: vec![Change::Source {
				name: "red".into(),
				before: Some(color([255, 0, 0, 255])),
				after: None,
			}],
		};
		let mut applied = collection.clone();
		assert!(applied.apply(&edit).is_err());
		assert_eq!(applied, collection, "nothing changed");
	}

	/// The steps of one drag are one entry, a later drag is another, and a drag
	/// back to where it started leaves nothing to undo.
	#[test]
	fn a_gesture_is_one_entry() {
		let mut collection = collection();
		let mut history = History::new();
		for x in [1.0, 2.0, 3.0] {
			drag(&mut collection, &mut history, x, Some(7));
		}
		assert_eq!(history.entries().len(), 1);
		for x in [4.0, 5.0] {
			drag(&mut collection, &mut history, x, Some(8));
		}
		assert_eq!(history.entries().len(), 2);
		history.undo(&mut collection).unwrap();
		assert_eq!(collection.scenes[0].items[0].rect.x, 3.0);

		// An undo ends the gesture, so the same id starts a new entry.
		drag(&mut collection, &mut history, 6.0, Some(7));
		assert_eq!(history.entries().len(), 2);

		drag(&mut collection, &mut history, 9.0, Some(9));
		drag(&mut collection, &mut history, 6.0, Some(9));
		assert_eq!(history.entries().len(), 2, "a drag back to the start is no edit");
	}

	/// A rename keeps the scene's identity, items, and place, and a move its
	/// name, even through names the edit frees and reuses, as the scene
	/// sources drawing it follow it.
	#[test]
	fn renames_and_reorders_scenes() {
		let mut collection = collection();
		collection.scenes.push(Scene::new("Other"));
		let (first, second) = (collection.scenes[0].id, collection.scenes[1].id);
		for (source, scene) in [("first", "Scene"), ("second", "Other")] {
			let scene = scene.to_string();
			collection.sources.insert(source.into(), Source::Scene { scene });
		}
		let draws = |collection: &Collection, source: &str| match collection.sources.get(source) {
			Some(Source::Scene { scene }) => Some(scene.clone()),
			_ => None,
		};
		let scenes = |collection: &Collection| -> Vec<(SceneId, String)> {
			let scenes = collection.scenes.iter();
			scenes.map(|scene| (scene.id, scene.name.clone())).collect()
		};
		let start = collection.clone();
		let mut history = History::new();

		let mut draft = collection.draft("Swap names");
		draft.rename_scene(0, "swap").unwrap();
		draft.rename_scene(1, "Scene").unwrap();
		draft.rename_scene(0, "Other").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(scenes(&collection), [(first, "Other".into()), (second, "Scene".into())]);
		assert_eq!(collection.scenes[0].items, start.scenes[0].items);
		assert_eq!(draws(&collection, "first").as_deref(), Some("Other"));
		assert_eq!(draws(&collection, "second").as_deref(), Some("Scene"));

		let mut draft = collection.draft("Move `Other` down");
		draft.move_scene(0, 1).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(scenes(&collection), [(second, "Scene".into()), (first, "Other".into())]);
		assert_eq!(collection.scenes[1].items, start.scenes[0].items);

		history.seek(&mut collection, 0).unwrap();
		assert_eq!(collection, start);
		assert_eq!(scenes(&collection), scenes(&start), "each scene is itself again");

		// The second rename takes the name the first freed.
		let mut draft = collection.draft("Chain");
		draft.rename_scene(0, "Other").unwrap();
		draft.rename_scene(1, "Next").unwrap();
		let new = Scene::new("New");
		let added = new.id;
		draft.insert_scene(0, new).unwrap();
		let edit = draft.finish().unwrap();
		collection.apply(&edit).unwrap();
		assert_eq!(
			scenes(&collection),
			[(added, "New".into()), (first, "Other".into()), (second, "Next".into())]
		);
		assert_eq!(draws(&collection, "first").as_deref(), Some("Other"));
		assert_eq!(draws(&collection, "second").as_deref(), Some("Next"));
		let mut undone = collection.clone();
		undone.apply(&edit.inverse()).unwrap();
		assert_eq!(scenes(&undone), scenes(&start));

		// A removed scene is gone, even when another takes its name.
		let mut draft = collection.draft("Replace");
		draft.remove_scene(1).unwrap();
		draft.rename_scene(1, "Other").unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		assert_eq!(scenes(&collection), [(added, "New".into()), (second, "Other".into())]);
		assert_eq!(draws(&collection, "first"), None, "it went with its scene");
		assert_eq!(draws(&collection, "second").as_deref(), Some("Other"));

		// Names stay unique and non-empty.
		for name in ["Other", ""] {
			let mut draft = collection.draft("Rename");
			draft.rename_scene(0, name).unwrap();
			assert!(matches!(draft.finish(), Err(Error::Invalid(_))), "{name:?}");
		}

		// Removing a scene whose name another just took removes only its own
		// scene sources, and the items showing them from the other.
		let scene = "New".to_string();
		collection.sources.insert("third".into(), Source::Scene { scene });
		let fill = Rect::fill(&collection.canvas);
		collection.scenes[1].items.push(Item::new("third", fill));
		let mut draft = collection.draft("Take over");
		draft.rename_scene(1, "New").unwrap();
		draft.remove_scene(0).unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		assert_eq!(draws(&collection, "third"), None);
		assert_eq!(draws(&collection, "second").as_deref(), Some("New"));
		assert!(collection.scenes[0].items.is_empty());
	}

	/// The canvas and the transition are edits like any other: a drag of one
	/// undoes as one step, and a canvas the encoder cannot take is refused.
	#[test]
	fn the_canvas_and_transition_undo() {
		let mut collection = collection();
		let start = collection.clone();
		let mut history = History::new();
		for millis in [400, 500, 600] {
			let mut draft = collection.draft("Set the transition");
			draft
				.set_transition(Transition::Fade {
					duration: std::time::Duration::from_millis(millis),
				})
				.unwrap();
			commit(&mut collection, &mut history, draft, Some(1));
		}
		let canvas = Canvas {
			width: 1280,
			height: 720,
			framerate: 60,
		};
		let mut draft = collection.draft("Resize the canvas");
		draft.set_canvas(canvas).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(history.entries().len(), 2);
		assert_eq!(collection.canvas, canvas);
		assert_eq!(
			collection.scenes[0].items[0].rect,
			Rect::fill(&start.canvas),
			"items keep their pixels"
		);

		history.undo(&mut collection).unwrap();
		assert_eq!(collection.canvas, start.canvas);
		history.undo(&mut collection).unwrap();
		assert_eq!(collection, start);

		let mut draft = collection.draft("Resize the canvas");
		draft.set_canvas(Canvas { width: 1279, ..canvas }).unwrap();
		assert!(matches!(draft.finish(), Err(Error::Invalid(_))));
	}

	/// The scene recordings hold is kept through a rename. Recording another
	/// scene moves the pick, and removing the recorded scene sends recordings
	/// back to the program, undoing whole.
	#[test]
	fn recording_follows_a_scene() {
		let mut collection = collection();
		collection.scenes.push(Scene::new("Tall"));
		collection.validate().unwrap();
		let start = collection.clone();
		let mut history = History::new();

		let mut draft = collection.draft("Record a scene");
		draft.set_recorded(Some("Tall")).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(called(collection.recorded()), Some("Tall"));

		let mut draft = collection.draft("Rename");
		draft.rename_scene(1, "Portrait").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(called(collection.recorded()), Some("Portrait"));

		let mut draft = collection.draft("Record Scene");
		draft.set_recorded(Some("Scene")).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(called(collection.recorded()), Some("Scene"), "one scene at most");
		assert!(collection.draft("Record none").set_recorded(Some("None")).is_err());

		let mut draft = collection.draft("Record the program");
		draft.set_recorded(None).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(collection.recorded(), None);
		history.undo(&mut collection).unwrap();
		assert_eq!(called(collection.recorded()), Some("Scene"));
		history.redo(&mut collection).unwrap();
		assert_eq!(collection.recorded(), None);
		history.undo(&mut collection).unwrap();

		let mut draft = collection.draft("Remove");
		draft.remove_scene(0).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(collection.recorded(), None, "the program");

		history.seek(&mut collection, 0).unwrap();
		assert_eq!(collection, start);
	}

	/// A renamed audio scene keeps its place, the program's and recordings'
	/// picks, and every audio scene holding it and scene carrying it; a
	/// removed one leaves those, sends recordings and the scene back to the
	/// one on program, and undoes whole; the one on program stays; and a
	/// removed source leaves every audio scene.
	#[test]
	fn an_audio_scene_renames_and_removes_with_its_references() {
		let mut collection = collection();
		collection.sources.insert(
			"guest".into(),
			Source::Broadcast {
				path: "room/guest".into(),
			},
		);
		collection.audio_scenes = vec![
			AudioScene::new("Program"),
			AudioScene {
				program: true,
				sounds: ["guest".to_string()].into(),
				..AudioScene::new("Stream")
			},
			AudioScene {
				recorded: true,
				scenes: ["Stream".to_string()].into(),
				..AudioScene::new("Full")
			},
		];
		collection.validate().unwrap();
		let start = collection.clone();
		let mut history = History::new();
		let names = |collection: &Collection| -> Vec<String> {
			collection.audio_scenes.iter().map(|scene| scene.name.clone()).collect()
		};

		let mut draft = collection.draft("Rename audio scene");
		draft.rename_audio_scene("Stream", "Live").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(names(&collection), ["Program", "Live", "Full"]);
		assert_eq!(collection.program_audio(), Some("Live"));
		assert_eq!(collection.audio_scenes[2].scenes, ["Live".to_string()].into());
		assert_eq!(collection.heard("Full"), ["guest"].into());

		let mut draft = collection.draft("Rename audio scene");
		draft.rename_audio_scene("Full", "Everything").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(collection.recorded_audio(), Some("Everything"));

		let mut draft = collection.draft("Remove audio scene");
		draft.remove_audio_scene("Everything").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(collection.recorded_audio(), Some("Live"), "the one on program");

		let mut draft = collection.draft("Remove audio scene");
		draft.remove_audio_scene("Live").unwrap();
		assert!(
			matches!(draft.finish(), Err(Error::Invalid(_))),
			"the program carries it"
		);

		let mut draft = collection.draft("Remove guest");
		draft.remove_source("guest").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert!(collection.heard("Live").is_empty());

		for _ in 0..4 {
			history.undo(&mut collection).unwrap();
		}
		assert_eq!(collection, start);
	}

	#[test]
	fn removing_a_capture_source_removes_ducks_that_listen_to_it() {
		let mut collection = Collection::new();
		collection.sources.insert("mic".into(), Source::Microphone { id: None });
		collection.sources.insert("music".into(), Source::SystemAudio);
		collection.audio.insert(
			"music".into(),
			Audio {
				filters: vec![AudioFilter::Duck {
					under: "mic".into(),
					threshold_db: -40.0,
					depth_db: 15.0,
					attack: std::time::Duration::from_millis(50),
					release: std::time::Duration::from_millis(500),
				}],
				..Default::default()
			},
		);
		collection.validate().unwrap();

		let mut history = History::new();
		let mut draft = collection.draft("Remove microphone");
		draft.remove_source("mic").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert!(collection.audio["music"].filters.is_empty());
		collection.validate().unwrap();
	}

	#[test]
	fn holds_at_most_the_limit() {
		let mut collection = collection();
		let mut history = History::new();
		for x in 0..History::LIMIT + 5 {
			drag(&mut collection, &mut history, x as f32 + 1.0, None);
		}
		assert_eq!(history.entries().len(), History::LIMIT);
		assert_eq!(history.position(), History::LIMIT);
		while history.undo(&mut collection).unwrap().is_some() {}
		assert_eq!(collection.scenes[0].items[0].rect.x, 5.0);
	}

	/// Over many edits of the scene list, two swapping names among them, each
	/// scene is still the one it was under whatever name it has, and an undo
	/// or a redo back to any point brings back the scenes it had.
	#[test]
	fn every_point_of_a_history_keeps_its_scenes() {
		let mut collection = collection();
		collection.scenes.push(Scene::new("Other"));
		let mut history = History::new();
		let scenes = |collection: &Collection| -> Vec<(SceneId, String)> {
			let scenes = collection.scenes.iter();
			scenes.map(|scene| (scene.id, scene.name.clone())).collect()
		};
		let mut seed = 11u64;
		let mut next = |below: usize| {
			seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
			(seed >> 33) as usize % below
		};
		// What each edit should leave, kept beside the collection.
		let mut expected = scenes(&collection);
		let mut seen = vec![expected.clone()];
		for step in 0..100 {
			let at = next(expected.len());
			let mut draft = collection.draft("Edit");
			match next(5) {
				0 => {
					let scene = Scene::new(format!("scene {step}"));
					let to = next(expected.len() + 1);
					expected.insert(to, (scene.id, scene.name.clone()));
					draft.insert_scene(to, scene).unwrap();
				}
				1 if expected.len() > 1 => {
					expected.remove(at);
					draft.remove_scene(at).unwrap();
				}
				2 => {
					let to = next(expected.len());
					let moved = expected.remove(at);
					expected.insert(to, moved);
					draft.move_scene(at, to).unwrap();
				}
				3 => {
					let other = next(expected.len());
					let (one, two) = (expected[at].1.clone(), expected[other].1.clone());
					draft.rename_scene(at, "swap").unwrap();
					draft.rename_scene(other, one.clone()).unwrap();
					draft.rename_scene(at, two.clone()).unwrap();
					expected[other].1 = one;
					expected[at].1 = two;
				}
				_ => {
					expected[at].1 = format!("renamed {step}");
					draft.rename_scene(at, &expected[at].1).unwrap();
				}
			}
			commit(&mut collection, &mut history, draft, None);
			assert_eq!(scenes(&collection), expected);
			seen.truncate(history.position());
			seen.push(expected.clone());

			let to = next(seen.len());
			history.seek(&mut collection, to).unwrap();
			expected = scenes(&collection);
			assert_eq!(expected, seen[history.position()]);
			for (id, name) in &expected {
				assert_eq!(collection.scene_id(name), Some(*id));
				assert_eq!(collection.scene_by_id(*id).map(|scene| &scene.name), Some(name));
			}
		}
	}

	/// Over many edits of one layer, alike and not, moves, swaps, and changes
	/// of source among them, an undo or a redo back to
	/// any point brings back the items it had, each under its own identity.
	#[test]
	fn every_point_of_a_history_keeps_its_identities() {
		let mut collection = collection();
		collection.sources.insert("blue".into(), color([0, 0, 255, 255]));
		let mut history = History::new();
		let ids = |collection: &Collection| -> Vec<crate::Id> {
			collection.scenes[0].items.iter().map(|item| item.id).collect()
		};
		let mut seed = 7u64;
		let mut next = |below: usize| {
			seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
			(seed >> 33) as usize % below
		};
		let mut seen = vec![ids(&collection)];
		for _ in 0..60 {
			let items = &collection.scenes[0].items;
			let at = next(items.len());
			let mut draft = collection.draft("Edit");
			match next(6) {
				// A copy, alike but another.
				0 => {
					let copy = Item {
						id: crate::Id::fresh(),
						..items[at].clone()
					};
					draft.insert_item(&main(), next(items.len() + 1), copy).unwrap();
				}
				1 if items.len() > 1 => {
					draft.remove_item(&main(), at).unwrap();
				}
				2 => {
					let to = next(items.len());
					draft.move_item(&main(), at, to).unwrap();
				}
				// Two swapped by replacing each with the other, changed.
				3 => {
					let other = next(items.len());
					let (mut one, mut two) = (items[other].clone(), items[at].clone());
					one.rect.y = next(4) as f32;
					two.rect.y = next(4) as f32;
					draft.set_item(&main(), at, one).unwrap();
					draft.set_item(&main(), other, two).unwrap();
				}
				// Another source, as making a layer's copy its own does.
				4 => {
					let mut item = items[at].clone();
					item.source = if item.source == "red" { "blue" } else { "red" }.into();
					draft.set_item(&main(), at, item).unwrap();
				}
				_ => {
					let mut item = items[at].clone();
					item.rect.x = next(4) as f32;
					draft.set_item(&main(), at, item).unwrap();
				}
			}
			commit(&mut collection, &mut history, draft, None);
			seen.truncate(history.position());
			seen.push(ids(&collection));
		}
		let total = history.entries().len();
		for _ in 0..40 {
			let to = next(total + 1);
			history.seek(&mut collection, to).unwrap();
			assert_eq!(ids(&collection), seen[to], "at {to}");
		}
	}

	/// A change from outside, such as a guest joining, drops nothing to redo,
	/// and undo and redo pass over it.
	#[test]
	fn an_outside_edit_keeps_the_history_around_it() {
		let mut collection = collection();
		let mut history = History::new();
		drag(&mut collection, &mut history, 1.0, None);
		drag(&mut collection, &mut history, 2.0, None);
		history.undo(&mut collection).unwrap();

		let mut draft = collection.draft("Add guest");
		draft.set_source("guest", Some(color([0, 255, 0, 255]))).unwrap();
		draft.set_audio("guest", Some(Audio::default())).unwrap();
		history
			.apply_outside(&mut collection, &draft.finish().unwrap())
			.unwrap();
		assert_eq!((history.position(), history.entries().len()), (1, 2));

		history.redo(&mut collection).unwrap();
		assert_eq!(collection.scenes[0].items[0].rect.x, 2.0);
		history.seek(&mut collection, 0).unwrap();
		assert_eq!(collection.scenes[0].items[0].rect.x, 0.0);
		assert!(collection.sources.contains_key("guest"));
	}

	/// An outside change that an edit's undo or redo would collide with, or
	/// that moves what an edit names by index, is refused.
	#[test]
	fn refuses_an_outside_edit_the_history_could_not_pass_over() {
		let mut collection = collection();
		let mut history = History::new();
		let mut draft = collection.draft("Add blue");
		draft.set_source("blue", Some(color([0, 0, 255, 255]))).unwrap();
		commit(&mut collection, &mut history, draft, None);
		history.undo(&mut collection).unwrap();
		let before = collection.clone();

		let mut taken = collection.draft("Add guest");
		taken.set_source("blue", Some(color([0, 0, 255, 255]))).unwrap();
		let mut nested = collection.draft("Add a scene source");
		nested
			.set_source("main", Some(Source::Scene { scene: "Scene".into() }))
			.unwrap();
		let mut placed = collection.draft("Add guest");
		placed.set_source("guest", Some(color([0, 255, 0, 255]))).unwrap();
		let item = Item::new("guest", Rect::fill(&collection.canvas));
		placed.insert_item(&main(), 0, item).unwrap();
		let mut removed = collection.draft("Remove red");
		removed.remove_source("red").unwrap();
		for draft in [taken, nested, placed, removed] {
			let edit = draft.finish().unwrap();
			assert!(history.apply_outside(&mut collection, &edit).is_err(), "{edit:?}");
		}
		assert_eq!(collection, before);
		assert_eq!(history.unused_name(&collection, "blue"), "blue 2");
		assert_eq!(history.unused_name(&collection, "red"), "red 2");
	}
}
