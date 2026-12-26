//! Edits to a [`Collection`], and the history that undoes and redoes them.
//!
//! Every change to a collection is an [`Edit`]: a labelled list of
//! [`Change`]s, each naming what it replaces as well as what replaces it. That
//! makes an edit its own undo ([`Edit::inverse`]) and lets it refuse to apply
//! to a collection that no longer holds what it expects, which is how a
//! history saved beside an edited file finds the entries it can still replay.
//!
//! Build an edit with a [`Draft`], which reads what each change replaces from
//! the collection as the earlier changes left it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::Error;
use crate::collection::{
	Audio, AudioScene, Canvas, Collection, Filter, Id, Item, Layer, Published, Scene, Source, Transition, Video, common,
};
use crate::text::Text;

/// One part of a collection, before and after an edit.
///
/// `None` is absent: a change from `None` adds, and one to `None` removes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
	/// A [`Collection::sources`] entry.
	Source {
		name: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		before: Option<Source>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		after: Option<Source>,
	},
	/// A [`Collection::audio`] entry.
	Audio {
		name: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		before: Option<Audio>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		after: Option<Audio>,
	},
	/// A [`Collection::video`] entry.
	Video {
		name: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		before: Option<Video>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		after: Option<Video>,
	},
	/// A [`Collection::published`] entry.
	Published {
		name: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		before: Option<Published>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		after: Option<Published>,
	},
	/// The scene at `index` of [`Collection::scenes`]. Adding one inserts it
	/// there, shifting the later ones back, and replacing one with another
	/// name renames it.
	Scene {
		index: usize,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		before: Option<Scene>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		after: Option<Scene>,
	},
	/// The item at `index` of `layer`. Adding one inserts it there, in front of
	/// the ones before it. Boxed, as an item is far larger than any other
	/// change.
	Item {
		layer: Layer,
		index: usize,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		before: Option<Box<Item>>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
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
			Self::Published { name, before, after } => Self::Published {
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
			Self::Source { name, .. }
			| Self::Audio { name, .. }
			| Self::Video { name, .. }
			| Self::Published { name, .. } => Some(name),
			Self::Scene { .. }
			| Self::Item { .. }
			| Self::Transition { .. }
			| Self::Canvas { .. }
			| Self::Portrait { .. }
			| Self::AudioScenes { .. } => None,
		}
	}

	/// The items it holds before, or after.
	fn items_on(&self, before: bool) -> Vec<&Item> {
		match self {
			Self::Item { before: b, after, .. } => {
				let side = if before { b } else { after };
				side.iter().map(|item| &**item).collect()
			}
			Self::Scene { before: b, after, .. } => {
				let side = if before { b } else { after };
				side.iter().flat_map(|scene| &scene.items).collect()
			}
			_ => Vec::new(),
		}
	}

	/// The items it holds before, then after, to give identities.
	fn sides_mut(&mut self) -> (Vec<&mut Item>, Vec<&mut Item>) {
		match self {
			Self::Item { before, after, .. } => (
				before.iter_mut().map(|item| &mut **item).collect(),
				after.iter_mut().map(|item| &mut **item).collect(),
			),
			Self::Scene { before, after, .. } => (
				before.iter_mut().flat_map(|scene| &mut scene.items).collect(),
				after.iter_mut().flat_map(|scene| &mut scene.items).collect(),
			),
			_ => (Vec::new(), Vec::new()),
		}
	}

	/// The identities `collection` holds where the items it replaces or
	/// removes are, in their order.
	fn held(&self, collection: &Collection) -> Vec<Id> {
		match self {
			Self::Item {
				layer,
				index,
				before: Some(_),
				..
			} => {
				let at = collection.items(layer).and_then(|items| items.get(*index));
				at.map(|item| item.id).into_iter().collect()
			}
			Self::Scene {
				index, before: Some(_), ..
			} => {
				let at = collection.scenes.get(*index);
				at.into_iter()
					.flat_map(|scene| &scene.items)
					.map(|item| item.id)
					.collect()
			}
			_ => Vec::new(),
		}
	}

	/// The items it holds, before and after.
	fn items(&self) -> Vec<&Item> {
		match self {
			Self::Item { before, after, .. } => before.iter().chain(after).map(|item| &**item).collect(),
			Self::Scene { before, after, .. } => before.iter().chain(after).flat_map(|scene| &scene.items).collect(),
			_ => Vec::new(),
		}
	}

	/// Whether the change leaves its part as it was.
	fn is_noop(&self) -> bool {
		match self {
			Self::Source { before, after, .. } => before == after,
			Self::Audio { before, after, .. } => before == after,
			Self::Video { before, after, .. } => before == after,
			Self::Published { before, after, .. } => before == after,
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
			(
				Self::Published { name, before, after },
				Self::Published {
					name: n,
					before: b,
					after: a,
				},
			) if name == *n && after == *b => Self::Published {
				name,
				before,
				after: *a,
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
			Self::Published { name, before, after } => {
				replace(&mut collection.published, name, before, after, "published")
			}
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
	/// What the edit does, as the history lists it.
	pub label: String,
	/// Made in order.
	pub changes: Vec<Change>,
}

impl Edit {
	/// Every item its changes hold, each change's before, then after.
	fn items_mut(&mut self) -> impl Iterator<Item = &mut Item> {
		self.changes.iter_mut().flat_map(|change| {
			let (befores, afters) = change.sides_mut();
			befores.into_iter().chain(afters)
		})
	}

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

	/// What becomes of each scene `edit` renames or removes, by its name here,
	/// before the edit: its new name, or `None` once removed. A scene is
	/// followed by its place in the list rather than by name, so an edit that
	/// reuses a name it just freed, such as renaming `A` to `B` and the old `B`
	/// to `C`, maps each scene to its own new name, and a scene taking a removed
	/// one's name is not mistaken for it. A scene removed and put back unchanged
	/// is the same one moved. Whatever follows a scene by name, such as the one
	/// in preview, looks its name up here once.
	pub fn renames(&self, edit: &Edit) -> BTreeMap<String, Option<String>> {
		let mut places = Places::new(self);
		for change in &edit.changes {
			places.change(change);
		}
		let now = self
			.scenes
			.iter()
			.enumerate()
			.map(|(id, scene)| (scene, places.name(id)));
		now.filter(|(scene, now)| *now != Some(scene.name.as_str()))
			.map(|(scene, now)| (scene.name.clone(), now.map(str::to_string)))
			.collect()
	}

	/// Start an edit labelled `label` against this collection.
	pub fn draft(&self, label: impl Into<String>) -> Draft {
		let places = Places::new(self);
		let drawing = self.sources.iter().filter_map(|(name, source)| match source {
			Source::Scene { scene } => Some((name.clone(), places.id(scene)?)),
			_ => None,
		});
		Draft {
			collection: self.clone(),
			edit: Edit {
				label: label.into(),
				changes: Vec::new(),
			},
			drawing: drawing.collect(),
			places,
		}
	}
}

/// Which scene each place of a collection's scene list holds through a run of
/// changes, by an id that follows it through renames and moves: its index in
/// the list the run started from, or one past those for a scene the run adds.
struct Places {
	/// The id and name of the scene at each place.
	scenes: Vec<(usize, String)>,
	/// Scenes taken out, until one is put back unchanged, which is then the
	/// same scene moved.
	removed: Vec<(usize, Scene)>,
	/// The id the next scene added takes.
	next: usize,
}

impl Places {
	fn new(collection: &Collection) -> Self {
		let scenes: Vec<_> = collection
			.scenes
			.iter()
			.map(|scene| scene.name.clone())
			.enumerate()
			.collect();
		Self {
			next: scenes.len(),
			scenes,
			removed: Vec::new(),
		}
	}

	/// Follow `change`, which leaves the places alone unless it is a scene's.
	fn change(&mut self, change: &Change) {
		let Change::Scene { index, before, after } = change else {
			return;
		};
		match (before, after) {
			(None, Some(after)) if *index <= self.scenes.len() => {
				let back = self.removed.iter().position(|(_, scene)| scene == after);
				let id = match back {
					Some(back) => self.removed.remove(back).0,
					None => {
						self.next += 1;
						self.next - 1
					}
				};
				self.scenes.insert(*index, (id, after.name.clone()));
			}
			(Some(before), None) if *index < self.scenes.len() => {
				let (id, _) = self.scenes.remove(*index);
				self.removed.push((id, before.clone()));
			}
			(Some(_), Some(after)) if *index < self.scenes.len() => self.scenes[*index].1 = after.name.clone(),
			_ => {}
		}
	}

	/// The name of scene `id`, or `None` once it is removed.
	fn name(&self, id: usize) -> Option<&str> {
		let scene = self.scenes.iter().find(|(at, _)| *at == id);
		scene.map(|(_, name)| name.as_str())
	}

	/// The id of the scene called `name`, unless no scene or more than one is.
	fn id(&self, name: &str) -> Option<usize> {
		let mut called = self.scenes.iter().filter(|(_, at)| at == name);
		match (called.next(), called.next()) {
			(Some((id, _)), None) => Some(*id),
			_ => None,
		}
	}
}

/// An [`Edit`] being built: each change is made to a copy of the collection,
/// so the next one reads what it replaces from the result.
pub struct Draft {
	collection: Collection,
	edit: Edit,
	places: Places,
	/// The scene each scene source draws, by its id in `places`, so renaming
	/// or removing one reaches its own sources even while another scene has
	/// the name it had or takes.
	drawing: BTreeMap<String, usize>,
}

impl Draft {
	/// The collection as the changes so far leave it.
	pub fn collection(&self) -> &Collection {
		&self.collection
	}

	/// Make `change` and record it.
	pub fn change(&mut self, change: Change) -> Result<(), Error> {
		change.apply(&mut self.collection)?;
		self.places.change(&change);
		if let Change::Source { name, after, .. } = &change {
			// A source still naming the scene it follows keeps following it;
			// otherwise it follows the one scene by the name it gives.
			let kept =
				|id: &usize| matches!(after, Some(Source::Scene { scene }) if self.places.name(*id) == Some(scene));
			if !self.drawing.get(name).is_some_and(kept) {
				let id = match after {
					Some(Source::Scene { scene }) => self.places.id(scene),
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
				if self.collection.capture(&item.source) != name {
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

	/// Set or clear the gain, mute, pan, and delay of the source called `name`.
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

	/// Publish the source called `name` independently, as `published` says
	/// viewers may treat it, or stop for `None`.
	pub fn set_published(&mut self, name: &str, published: Option<Published>) -> Result<(), Error> {
		self.change(Change::Published {
			name: name.to_string(),
			before: self.collection.published.get(name).copied(),
			after: published,
		})
	}

	/// Remove the source called `name` and everything that refers to it: its
	/// clones, the items showing either, their audio and video settings, the
	/// audio scenes holding its sound, the filters reading it, such as a mask,
	/// and a stinger playing it, which becomes the default fade. A role it
	/// fills is left unfilled.
	pub fn remove_source(&mut self, name: &str) -> Result<(), Error> {
		let clones: Vec<String> = self
			.collection
			.sources
			.iter()
			.filter(|(_, source)| matches!(source, Source::Clone { source } if source == name))
			.map(|(clone, _)| clone.clone())
			.collect();
		for clone in clones {
			self.remove_source(&clone)?;
		}
		// A role it fills is left unfilled, its slots closed up.
		let roles: Vec<String> = self
			.collection
			.sources
			.iter()
			.filter(|(_, source)| matches!(source, Source::Role { source: Some(source) } if source == name))
			.map(|(role, _)| role.clone())
			.collect();
		for role in roles {
			self.set_source(&role, Some(Source::Role { source: None }))?;
		}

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

		let reads = |filter: &Filter| filter.source() == Some(name);
		let items: Vec<(Layer, usize, Item)> = self
			.collection
			.layers()
			.flat_map(|(layer, items)| {
				let reading = items
					.iter()
					.enumerate()
					.filter(|(_, item)| item.filters.iter().any(reads));
				reading
					.map(move |(index, item)| (layer.clone(), index, item.clone()))
					.collect::<Vec<_>>()
			})
			.collect();
		for (layer, index, mut item) in items {
			item.filters.retain(|filter| !reads(filter));
			self.set_item(&layer, index, item)?;
		}
		let videos: Vec<(String, Video)> = self
			.collection
			.video
			.iter()
			.filter(|(_, video)| video.filters.iter().any(reads))
			.map(|(name, video)| (name.clone(), video.clone()))
			.collect();
		for (other, mut video) in videos {
			video.filters.retain(|filter| !reads(filter));
			self.set_video(&other, Some(video))?;
		}
		if self.collection.audio.contains_key(name) {
			self.set_audio(name, None)?;
		}
		let mut scenes = self.collection.audio_scenes.clone();
		for scene in &mut scenes {
			scene.sounds.remove(name);
		}
		self.set_audio_scenes(scenes)?;
		if self.collection.video.contains_key(name) {
			self.set_video(name, None)?;
		}
		if self.collection.transition.stinger() == Some(name) {
			self.set_transition(Transition::default())?;
		}
		self.set_published(name, None)?;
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
		let id = self.places.scenes[index].0;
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

	/// Set how the preview is taken to program, short of a cut.
	pub fn set_transition(&mut self, transition: Transition) -> Result<(), Error> {
		let before = self.collection.transition.clone();
		self.change(Change::Transition {
			before,
			after: transition,
		})
	}

	/// Set the program's size and frame rate, which every scene without a
	/// size of its own follows. Items keep their place in canvas pixels.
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
		self.set_audio_scenes(scenes)?;
		let carrying: Vec<(usize, Scene)> = self
			.collection
			.scenes
			.iter()
			.enumerate()
			.filter(|(_, scene)| scene.audio.as_deref() == Some(from))
			.map(|(index, scene)| (index, scene.clone()))
			.collect();
		for (index, scene) in carrying {
			let audio = to.map(str::to_string);
			self.set_scene(index, Scene { audio, ..scene })?;
		}
		Ok(())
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
/// Holds at most [`LIMIT`](Self::LIMIT) edits, dropping the oldest. Saved
/// with [`to_toml`](Self::to_toml) beside the scene file and loaded with
/// [`from_toml`](Self::from_toml), which keeps only the entries that still
/// replay against the collection the file holds.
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

/// The saved form of a [`History`].
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
	position: usize,
	/// The identity of each item of each entry, in the order
	/// [`Change::sides_mut`] lists them, as numbers that name one item
	/// within the file, so a load tells an item moved or swapped from another
	/// alike. A file without them loads each item as a new one.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	ids: Vec<Vec<u64>>,
	#[serde(default)]
	entries: Vec<Edit>,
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
	/// names another source, such as a clone or a mask, which an edit could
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
					after: Some(video),
				} if video.filters.iter().all(|filter| filter.source().is_none()) => name,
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

	/// Serialize to the history file format, in the scene file's version,
	/// since entries hold its sources, scenes, and items.
	pub fn to_toml(&self) -> Result<String, Error> {
		let mut entries: Vec<Edit> = self.entries().cloned().collect();
		let ids = entries
			.iter_mut()
			.map(|edit| edit.items_mut().map(|item| item.id.number()).collect())
			.collect();
		let file = File {
			position: self.position,
			ids,
			entries,
		};
		let body = toml::to_string(&file).map_err(|err| Error::Format(err.to_string()))?;
		Ok(format!("version = {}\n\n{body}", Collection::VERSION))
	}

	/// Parse a history file saved beside the scene file that holds `collection`.
	///
	/// Keeps the entries that still replay against `collection`: an entry to
	/// undo that no longer applies, such as after a hand edit of the scene
	/// file, is dropped with every older one, and an entry to redo that no
	/// longer applies is dropped with every newer one. Returns the history and
	/// how many entries were dropped. A file that is not a history of this
	/// version fails.
	pub fn from_toml(text: &str, collection: &Collection) -> Result<(Self, usize), Error> {
		let table = crate::collection::versioned(text)?;
		let mut file = File::deserialize(table).map_err(|err| Error::Format(err.to_string()))?;
		// Each number one item, under one new identity wherever it appears.
		let mut ids: HashMap<u64, Id> = HashMap::new();
		for (edit, numbers) in file.entries.iter_mut().zip(&file.ids) {
			for (item, number) in edit.items_mut().zip(numbers) {
				item.id = *ids.entry(*number).or_insert_with(Id::fresh);
			}
		}
		if file.position > file.entries.len() {
			return Err(Error::Format(format!(
				"position {} is past the history's {} entries",
				file.position,
				file.entries.len()
			)));
		}
		let total = file.entries.len();
		let (undo, redo) = file.entries.split_at(file.position);

		// Newest first, back to the first that no longer applies.
		let mut state = collection.clone();
		let undo = undo
			.iter()
			.rev()
			.take(Self::LIMIT)
			.take_while(|edit| state.apply(&edit.inverse()).is_ok())
			.collect::<Vec<_>>();
		let mut state = collection.clone();
		let redo = redo
			.iter()
			.take(Self::LIMIT - undo.len())
			.take_while(|edit| state.apply(edit).is_ok())
			.collect::<Vec<_>>();

		let entry = |edit: &Edit| Entry {
			edit: edit.clone(),
			gesture: None,
		};
		let mut history = Self {
			position: undo.len(),
			entries: undo.iter().rev().chain(&redo).map(|edit| entry(edit)).collect(),
		};
		history.align(collection);
		let dropped = total - history.entries.len();
		Ok((history, dropped))
	}

	/// Give the items each entry holds the [identities](Item::id) of the
	/// items of `collection` they are, as a loaded history, whose items are
	/// each fresh, needs, so an undo or a redo keeps each item's own: each
	/// item an entry replaces or removes takes the identity the collection
	/// has there, undone or redone to that entry, and so does every other
	/// mention of it. It stops at an entry that no longer applies.
	pub fn align(&mut self, collection: &Collection) {
		let mut renames: HashMap<Id, Id> = HashMap::new();
		let (undo, redo) = self.entries.make_contiguous().split_at_mut(self.position);
		let mut state = collection.clone();
		for entry in undo.iter().rev() {
			if aligned(&mut state, &entry.edit.inverse(), &mut renames).is_err() {
				break;
			}
		}
		let mut state = collection.clone();
		for entry in redo.iter() {
			if aligned(&mut state, &entry.edit, &mut renames).is_err() {
				break;
			}
		}
		for entry in &mut self.entries {
			for item in entry.edit.items_mut() {
				if let Some(&id) = renames.get(&item.id) {
					item.id = id;
				}
			}
		}
	}

	/// Give the items of each entry here that `before` holds too, alike,
	/// the identities they have there, as a reload of a history saved from
	/// `before`, already [aligned](Self::align) with its collection, needs
	/// for the items no layer shows, such as one removed, so an undo that
	/// brings it back brings back the same item. Entries are matched in
	/// order.
	pub fn recognize(&mut self, before: &History, collection: &Collection) {
		let shown: HashSet<Id> = collection
			.layers()
			.flat_map(|(_, items)| items)
			.map(|item| item.id)
			.collect();
		let now: Vec<usize> = (0..self.entries.len()).collect();
		let was: Vec<usize> = (0..before.entries.len()).collect();
		let pairs = common(&was, &now, |was, now| {
			before.entries[was].edit == self.entries[now].edit
		});
		let mut ids = HashMap::new();
		for (was, now) in pairs {
			let changes = before.entries[was]
				.edit
				.changes
				.iter()
				.zip(&self.entries[now].edit.changes);
			for (old, new) in changes {
				for side in [true, false] {
					for (old, new) in old.items_on(side).into_iter().zip(new.items_on(side)) {
						if !shown.contains(&new.id) {
							ids.insert(new.id, old.id);
						}
					}
				}
			}
		}
		for entry in &mut self.entries {
			for item in entry.edit.items_mut() {
				if let Some(&id) = ids.get(&item.id) {
					item.id = id;
				}
			}
		}
	}

	/// Every item an undo or a redo may put back.
	pub fn items(&self) -> impl Iterator<Item = &Item> {
		self.entries().flat_map(|edit| &edit.changes).flat_map(Change::items)
	}
}

/// Make `edit` to `state`, noting in `renames` the identity `state` has for
/// each item it replaces or removes that the edit names otherwise.
fn aligned(state: &mut Collection, edit: &Edit, renames: &mut HashMap<Id, Id>) -> Result<(), Error> {
	for change in &edit.changes {
		let mut change = change.clone();
		let held = change.held(state);
		let (befores, afters) = change.sides_mut();
		for (item, id) in befores.into_iter().zip(held) {
			// An item an earlier change put in place under the file's
			// identity, before a later one named it, is the item named.
			let id = renames.get(&id).copied().unwrap_or(id);
			let named = *renames.entry(item.id).or_insert(id);
			if named != id {
				return Err(conflict(format!("`{}` is two items", item.source)));
			}
			item.id = id;
		}
		for item in afters {
			if let Some(&id) = renames.get(&item.id) {
				item.id = id;
			}
		}
		change.apply(state)?;
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::*;
	use crate::collection::{Rect, Rgba};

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
		let copy = Source::Clone { source: "title".into() };
		collection.sources.insert("copy".into(), copy);
		// Growing by half from its first keyframe to its second.
		let keyframes = vec![
			crate::Keyframe::new(Duration::ZERO),
			crate::Keyframe {
				width: width as f32 / 2.0,
				height: height as f32 / 2.0,
				..crate::Keyframe::new(Duration::from_secs(1))
			},
		];
		collection.scenes[0].items.push(Item {
			portrait: Some(crate::Placement {
				rect: place(2.0),
				..Default::default()
			}),
			keyframes,
			..Item::new("title", place(1.0))
		});
		collection.top.push(Item::new("copy", place(0.5)));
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
		let grown = &title.keyframes[1];
		assert_eq!((grown.width, grown.height), (is.0 as f32 / 2.0, is.1 as f32 / 2.0));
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

	/// Removing a source removes its clones, every item showing either, and
	/// their settings, leaves a role it fills unfilled, and one undo puts all
	/// of it back.
	#[test]
	fn removing_a_source_cascades_and_undoes_whole() {
		let mut collection = collection();
		collection
			.sources
			.insert("red copy".into(), Source::Clone { source: "red".into() });
		let role = Source::Role {
			source: Some("red".into()),
		};
		collection.sources.insert("main".into(), role);
		collection.video.insert(
			"red copy".into(),
			Video {
				filters: vec![Filter::Opacity { amount: 0.5 }],
				..Default::default()
			},
		);
		collection
			.top
			.push(Item::new("red copy", Rect::fill(&collection.canvas)));
		collection.scenes[0]
			.items
			.push(Item::new("red", Rect::fill(&collection.canvas)));
		collection.validate().unwrap();
		let before = collection.clone();

		let mut history = History::new();
		let mut draft = collection.draft("Remove red");
		draft.remove_source("red").unwrap();
		commit(&mut collection, &mut history, draft, None);
		let unfilled = Source::Role { source: None };
		assert_eq!(collection.sources.values().collect::<Vec<_>>(), vec![&unfilled]);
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

	/// A removed source's filters go with it, from items and other sources
	/// alike, leaving their other filters.
	#[test]
	fn removing_a_source_removes_the_filters_reading_it() {
		let mut collection = collection();
		collection.sources.insert("matte".into(), color([0, 0, 0, 128]));
		collection.sources.insert(
			"grade".into(),
			Source::Lut {
				path: "grade.cube".into(),
			},
		);
		let mask = Filter::Mask {
			source: "matte".into(),
			mode: Default::default(),
		};
		let lut = Filter::Lut {
			source: "grade".into(),
			amount: 1.0,
		};
		collection.scenes[0].items[0].filters = vec![mask.clone(), lut.clone()];
		collection.video.insert(
			"red".into(),
			Video {
				filters: vec![lut.clone(), mask],
				..Default::default()
			},
		);
		collection.validate().unwrap();

		let mut draft = collection.draft("Remove matte");
		draft.remove_source("matte").unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		assert_eq!(collection.scenes[0].items[0].filters, std::slice::from_ref(&lut));
		assert_eq!(collection.video["red"].filters, [lut]);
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

	fn renamed(pairs: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
		pairs
			.iter()
			.map(|(was, now)| (was.to_string(), now.map(str::to_string)))
			.collect()
	}

	/// A rename keeps the scene's items and place, a move keeps its name, and
	/// each scene maps to its own new name, even through names the edit
	/// frees and reuses, as the scene sources drawing it follow it.
	#[test]
	fn renames_and_reorders_scenes() {
		let mut collection = collection();
		collection.scenes.push(Scene::new("Other"));
		for (source, scene) in [("first", "Scene"), ("second", "Other")] {
			let scene = scene.to_string();
			collection.sources.insert(source.into(), Source::Scene { scene });
		}
		let draws = |collection: &Collection, source: &str| match collection.sources.get(source) {
			Some(Source::Scene { scene }) => Some(scene.clone()),
			_ => None,
		};
		let start = collection.clone();
		let mut history = History::new();

		let mut draft = collection.draft("Swap names");
		draft.rename_scene(0, "swap").unwrap();
		draft.rename_scene(1, "Scene").unwrap();
		draft.rename_scene(0, "Other").unwrap();
		let edit = draft.finish().unwrap();
		let renames = collection.renames(&edit);
		assert_eq!(renames, renamed(&[("Scene", Some("Other")), ("Other", Some("Scene"))]));
		collection.apply(&edit).unwrap();
		history.record(edit, None);
		assert_eq!(collection.scenes[0].name, "Other");
		assert_eq!(collection.scenes[0].items, start.scenes[0].items);
		assert_eq!(draws(&collection, "first").as_deref(), Some("Other"));
		assert_eq!(draws(&collection, "second").as_deref(), Some("Scene"));

		let mut draft = collection.draft("Move `Other` down");
		draft.move_scene(0, 1).unwrap();
		let edit = draft.finish().unwrap();
		assert!(collection.renames(&edit).is_empty(), "a move is no rename");
		collection.apply(&edit).unwrap();
		history.record(edit, None);
		let names: Vec<_> = collection.scenes.iter().map(|scene| scene.name.as_str()).collect();
		assert_eq!(names, ["Scene", "Other"]);
		assert_eq!(collection.scenes[1].items, start.scenes[0].items);

		history.seek(&mut collection, 0).unwrap();
		assert_eq!(collection, start);

		// The second rename takes the name the first freed, so read one after
		// the other, `Scene` would land on `Next`, the other scene.
		let mut draft = collection.draft("Chain");
		draft.rename_scene(0, "Other").unwrap();
		draft.rename_scene(1, "Next").unwrap();
		draft.insert_scene(0, Scene::new("New")).unwrap();
		let edit = draft.finish().unwrap();
		assert_eq!(
			collection.renames(&edit),
			renamed(&[("Scene", Some("Other")), ("Other", Some("Next"))]),
			"an added scene renames nothing"
		);
		collection.apply(&edit).unwrap();
		assert_eq!(draws(&collection, "first").as_deref(), Some("Other"));
		assert_eq!(draws(&collection, "second").as_deref(), Some("Next"));
		assert_eq!(
			collection.renames(&edit.inverse()),
			renamed(&[("Other", Some("Scene")), ("Next", Some("Other")), ("New", None)]),
			"the undo maps each back and removes the added scene"
		);

		// A removed scene maps to nothing, even when another takes its name.
		let mut draft = collection.draft("Replace");
		draft.remove_scene(1).unwrap();
		draft.rename_scene(1, "Other").unwrap();
		let edit = draft.finish().unwrap();
		assert_eq!(
			collection.renames(&edit),
			renamed(&[("Other", None), ("Next", Some("Other"))])
		);
		collection.apply(&edit).unwrap();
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

	/// A stinger's clip and cut point are edits, it plays only a media source,
	/// and removing that source sets the default fade back, undoing whole.
	#[test]
	fn a_stinger_follows_its_source() {
		let mut collection = collection();
		let media = Source::Media {
			path: "sting.webm".into(),
			looping: false,
			restart: false,
		};
		collection.sources.insert("sting".into(), media);
		let start = collection.clone();
		let mut history = History::new();
		let stinger = |millis| Transition::Stinger {
			source: "sting".into(),
			cut: std::time::Duration::from_millis(millis),
		};
		for millis in [400, 500] {
			let mut draft = collection.draft("Set the transition");
			draft.set_transition(stinger(millis)).unwrap();
			commit(&mut collection, &mut history, draft, None);
		}
		assert_eq!(collection.transition, stinger(500));

		let mut draft = collection.draft("Set the transition");
		draft
			.set_transition(Transition::Stinger {
				source: "red".into(),
				cut: std::time::Duration::ZERO,
			})
			.unwrap();
		let err = draft.finish().unwrap_err().to_string();
		assert!(err.contains("not a media source"), "{err}");

		let removed = collection.clone();
		let mut draft = collection.draft("Remove sting");
		draft.remove_source("sting").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(collection.transition, Transition::default());
		history.undo(&mut collection).unwrap();
		assert_eq!(collection, removed);
		history.undo(&mut collection).unwrap();
		history.undo(&mut collection).unwrap();
		assert_eq!(collection, start);
	}

	/// A scene's size, whether it is published, and the scene recordings hold
	/// are edits like any other, kept through a rename. Recording another
	/// scene moves the pick, and removing the recorded scene sends recordings
	/// back to the program, undoing whole.
	#[test]
	fn a_scene_resizes_publishes_and_records() {
		let mut collection = collection();
		collection.scenes.push(Scene::new("Tall"));
		collection.validate().unwrap();
		let start = collection.clone();
		let mut history = History::new();

		let tall = collection.scenes[1].clone();
		let mut draft = collection.draft("Publish a portrait scene");
		let size = Some(crate::collection::Size {
			width: 1080,
			height: 1920,
		});
		draft
			.set_scene(
				1,
				Scene {
					size,
					published: true,
					..tall
				},
			)
			.unwrap();
		draft.set_recorded(Some("Tall")).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(collection.canvas(Some("Tall")).unwrap().height, 1920);
		assert_eq!(collection.recorded(), Some("Tall"));

		let mut draft = collection.draft("Rename");
		draft.rename_scene(1, "Portrait").unwrap();
		commit(&mut collection, &mut history, draft, None);
		let portrait = collection.scene("Portrait").unwrap();
		assert!(portrait.published && portrait.size == size);
		assert_eq!(collection.recorded(), Some("Portrait"));

		let mut draft = collection.draft("Record Scene");
		draft.set_recorded(Some("Scene")).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(collection.recorded(), Some("Scene"), "one scene at most");
		assert!(collection.draft("Record none").set_recorded(Some("None")).is_err());

		let mut draft = collection.draft("Record the program");
		draft.set_recorded(None).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(collection.recorded(), None);
		history.undo(&mut collection).unwrap();
		assert_eq!(collection.recorded(), Some("Scene"));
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
		collection.scenes[0].audio = Some("Full".into());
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
		assert_eq!(collection.scenes[0].audio.as_deref(), Some("Everything"));

		let mut draft = collection.draft("Remove audio scene");
		draft.remove_audio_scene("Everything").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(collection.recorded_audio(), Some("Live"), "the one on program");
		assert_eq!(collection.scenes[0].audio, None);
		assert_eq!(collection.published_audio("Scene"), Some("Live"));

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

	/// Publishing a source and how viewers may treat it undo apart, a drag of
	/// its priority is one entry, and removing the source stops publishing
	/// it, all through a saved history.
	#[test]
	fn publishing_undoes() {
		let mut collection = collection();
		let mut history = History::new();
		let mut draft = collection.draft("Publish red");
		draft.set_published("red", Some(Published::default())).unwrap();
		commit(&mut collection, &mut history, draft, None);
		let viewers = |priority| Published { priority, toggle: true };
		for priority in [1, 2, 3] {
			let mut draft = collection.draft("Set red's priority");
			draft.set_published("red", Some(viewers(priority))).unwrap();
			commit(&mut collection, &mut history, draft, Some(7));
		}
		assert_eq!(history.entries().len(), 2);
		let mut draft = collection.draft("Remove red");
		draft.remove_source("red").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert!(collection.published.is_empty());

		let text = history.to_toml().unwrap();
		let (mut loaded, dropped) = History::from_toml(&text, &collection).unwrap();
		assert_eq!(dropped, 0);
		loaded.undo(&mut collection).unwrap();
		assert_eq!(collection.published["red"], viewers(3));
		loaded.undo(&mut collection).unwrap();
		assert_eq!(collection.published["red"], Published::default());
		loaded.undo(&mut collection).unwrap();
		assert!(collection.published.is_empty());
	}

	/// A saved history reloads against the collection saved with it, undo and
	/// redo intact.
	#[test]
	fn round_trips() {
		let mut collection = collection();
		let mut history = History::new();
		for x in [1.0, 2.0, 3.0] {
			drag(&mut collection, &mut history, x, None);
		}
		let mut draft = collection.draft("Remove red");
		draft.remove_source("red").unwrap();
		commit(&mut collection, &mut history, draft, None);
		history.undo(&mut collection).unwrap();

		let text = history.to_toml().unwrap();
		assert!(text.starts_with("version = 1\n"), "{text}");
		let (mut loaded, dropped) = History::from_toml(&text, &collection).unwrap();
		assert_eq!(dropped, 0);
		assert_eq!(loaded.position(), 3);
		assert!(loaded.entries().eq(history.entries()));

		loaded.redo(&mut collection).unwrap();
		assert!(collection.sources.is_empty());
	}

	/// Over many edits of one layer, alike and not, moves, swaps, and changes
	/// of source among them, an undo or a redo back to
	/// any point brings back the items it had, each under its own identity,
	/// before a reload and after one, whose history keeps those it loads.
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
				// Two swapped by replacing each with the other, changed, as a
				// drop into a slot does.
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

		// After a reload every identity is new, but each item is still one
		// item: each point holds the items it held, under one new identity
		// each, an item moved or removed and put back included.
		let text = history.to_toml().unwrap();
		let mut collection = Collection::from_toml(&collection.to_toml().unwrap()).unwrap();
		let (mut loaded, _) = History::from_toml(&text, &collection).unwrap();
		let mut renamed: HashMap<crate::Id, crate::Id> = HashMap::new();
		let mut taken: HashSet<crate::Id> = HashSet::new();
		for _ in 0..80 {
			let to = next(total + 1);
			loaded.seek(&mut collection, to).unwrap();
			for (was, now) in seen[to].iter().zip(ids(&collection)) {
				match renamed.get(was) {
					Some(&had) => assert_eq!(had, now, "at {to} after a reload"),
					None => {
						assert!(taken.insert(now), "at {to}, two items under one identity");
						renamed.insert(*was, now);
					}
				}
			}
		}
	}

	/// A history loaded beside a reloaded scene file gives each item the
	/// identity its collection gives it, so an undo or a redo keeps it: a
	/// moved item stays itself, and a removed or added one comes back the
	/// same each time.
	#[test]
	fn a_loaded_history_keeps_each_identity() {
		let mut collection = collection();
		let mut history = History::new();
		drag(&mut collection, &mut history, 1.0, None);
		let mut draft = collection.draft("Add blue");
		draft.set_source("blue", Some(color([0, 0, 255, 255]))).unwrap();
		let blue = Item::new("blue", Rect::fill(&collection.canvas));
		draft.insert_item(&main(), 1, blue).unwrap();
		commit(&mut collection, &mut history, draft, None);
		let mut draft = collection.draft("Remove red");
		draft.remove_item(&main(), 0).unwrap();
		commit(&mut collection, &mut history, draft, None);
		history.undo(&mut collection).unwrap();

		let mut reloaded = Collection::from_toml(&collection.to_toml().unwrap()).unwrap();
		let (mut loaded, dropped) = History::from_toml(&history.to_toml().unwrap(), &reloaded).unwrap();
		assert_eq!(dropped, 0);
		let ids = |collection: &Collection| {
			collection.scenes[0]
				.items
				.iter()
				.map(|item| item.id)
				.collect::<Vec<_>>()
		};
		let (red, blue) = (ids(&reloaded)[0], ids(&reloaded)[1]);
		loaded.undo(&mut reloaded).unwrap();
		assert_eq!(ids(&reloaded), [red], "blue undone");
		loaded.undo(&mut reloaded).unwrap();
		assert_eq!(ids(&reloaded), [red], "the move undone");
		loaded.seek(&mut reloaded, 3).unwrap();
		assert_eq!(ids(&reloaded), [blue], "red removed, blue added back");
		loaded.undo(&mut reloaded).unwrap();
		assert_eq!(ids(&reloaded), [red, blue], "red back");
	}

	/// Aligning past a swap, whose first replacement puts an item in place
	/// before the second names it, goes on to the edits before it.
	#[test]
	fn a_loaded_history_aligns_past_a_swap() {
		let mut collection = collection();
		collection.sources.insert("blue".into(), color([0, 0, 255, 255]));
		let fill = Rect::fill(&collection.canvas);
		let items = &mut collection.scenes[0].items;
		items.push(Item::new("blue", fill));
		items.push(Item::new("red", Rect { x: 1.0, ..fill }));
		let mut history = History::new();
		let set = |collection: &mut Collection, history: &mut History, at: usize, x: f32| {
			let mut draft = collection.draft("Edit");
			let mut item = collection.scenes[0].items[at].clone();
			item.rect.y = x;
			draft.set_item(&main(), at, item).unwrap();
			commit(collection, history, draft, None);
		};
		set(&mut collection, &mut history, 2, 5.0);
		set(&mut collection, &mut history, 1, 5.0);
		let mut draft = collection.draft("Swap");
		let items = &collection.scenes[0].items;
		let (one, two) = (items[0].clone(), items[1].clone());
		draft.set_item(&main(), 0, Item { rect: one.rect, ..two }).unwrap();
		draft
			.set_item(
				&main(),
				1,
				Item {
					rect: Rect { y: 9.0, ..one.rect },
					..one
				},
			)
			.unwrap();
		commit(&mut collection, &mut history, draft, None);

		let mut reloaded = Collection::from_toml(&collection.to_toml().unwrap()).unwrap();
		let (mut loaded, _) = History::from_toml(&history.to_toml().unwrap(), &reloaded).unwrap();
		let third = reloaded.scenes[0].items[2].id;
		for _ in 0..3 {
			loaded.undo(&mut reloaded).unwrap();
		}
		assert_eq!(
			reloaded.scenes[0].items[2].id, third,
			"the first edit undone keeps its item"
		);
	}

	/// A history reloaded unchanged takes the identities of the items it
	/// held before that no layer shows, so an undo of a removal after a
	/// reload brings back the same item.
	#[test]
	fn a_reloaded_history_keeps_what_it_removed() {
		let mut collection = collection();
		let mut history = History::new();
		let red = collection.scenes[0].items[0].id;
		let mut draft = collection.draft("Remove red");
		draft.remove_item(&main(), 0).unwrap();
		commit(&mut collection, &mut history, draft, None);

		let mut reloaded = Collection::from_toml(&collection.to_toml().unwrap()).unwrap();
		reloaded.recognize(&collection);
		let (mut loaded, _) = History::from_toml(&history.to_toml().unwrap(), &reloaded).unwrap();
		loaded.recognize(&history, &reloaded);
		loaded.undo(&mut reloaded).unwrap();
		assert_eq!(reloaded.scenes[0].items[0].id, red);
	}

	/// After a hand edit, an entry the scene file no longer matches is dropped
	/// with everything older, and the newer ones still undo.
	#[test]
	fn drops_what_no_longer_replays() {
		let mut collection = collection();
		let mut history = History::new();
		drag(&mut collection, &mut history, 1.0, None);
		let mut draft = collection.draft("Add blue");
		draft.set_source("blue", Some(color([0, 0, 255, 255]))).unwrap();
		commit(&mut collection, &mut history, draft, None);
		let mut draft = collection.draft("Add green");
		draft.set_source("green", Some(color([0, 255, 0, 255]))).unwrap();
		commit(&mut collection, &mut history, draft, None);
		history.undo(&mut collection).unwrap();
		let text = history.to_toml().unwrap();

		// By hand: red moved again, and green added, so neither the first
		// entry nor the one to redo replays.
		let mut edited = collection.clone();
		edited.scenes[0].items[0].rect.x = 50.0;
		edited.sources.insert("green".into(), color([0, 255, 0, 255]));
		let (mut loaded, dropped) = History::from_toml(&text, &edited).unwrap();
		assert_eq!(dropped, 2);
		assert_eq!(loaded.position(), 1);
		assert_eq!(loaded.entries().next().unwrap().label, "Add blue");
		loaded.undo(&mut edited).unwrap();
		assert!(!edited.sources.contains_key("blue"));
	}

	/// A change from outside, such as a guest joining, drops nothing to redo,
	/// and undo and redo pass over it, here or after a reload.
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

		// The scene file now holds the guest, and the whole history still replays.
		let (mut loaded, dropped) = History::from_toml(&history.to_toml().unwrap(), &collection).unwrap();
		assert_eq!(dropped, 0);
		loaded.seek(&mut collection, 2).unwrap();
		assert_eq!(collection.scenes[0].items[0].rect.x, 2.0);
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
		let mut clone = collection.draft("Add guest");
		clone
			.set_source("clone", Some(Source::Clone { source: "red".into() }))
			.unwrap();
		let mut placed = collection.draft("Add guest");
		placed.set_source("guest", Some(color([0, 255, 0, 255]))).unwrap();
		let item = Item::new("guest", Rect::fill(&collection.canvas));
		placed.insert_item(&main(), 0, item).unwrap();
		let mut masked = collection.draft("Add guest");
		masked.set_source("guest", Some(color([0, 255, 0, 255]))).unwrap();
		let mask = Filter::Mask {
			source: "red".into(),
			mode: Default::default(),
		};
		let video = Video {
			filters: vec![mask],
			..Default::default()
		};
		masked.set_video("guest", Some(video)).unwrap();
		let mut removed = collection.draft("Remove red");
		removed.remove_source("red").unwrap();
		for draft in [taken, clone, placed, masked, removed] {
			let edit = draft.finish().unwrap();
			assert!(history.apply_outside(&mut collection, &edit).is_err(), "{edit:?}");
		}
		assert_eq!(collection, before);
		assert_eq!(history.unused_name(&collection, "blue"), "blue 2");
		assert_eq!(history.unused_name(&collection, "red"), "red 2");
	}

	#[test]
	fn refuses_a_file_that_is_not_a_history() {
		let collection = collection();
		for text in [
			"",
			"version = 2\nposition = 0",
			"version = 1\nposition = 1",
			"version = 1",
		] {
			assert!(History::from_toml(text, &collection).is_err(), "{text}");
		}
	}
}
