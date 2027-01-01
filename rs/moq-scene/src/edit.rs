//! Edits to a [`Collection`], and the history that undoes and redoes them.
//!
//! Every change to a collection is an [`Edit`]: a labelled list of
//! [`Change`]s, each naming what it replaces as well as what replaces it. That
//! makes an edit its own undo ([`Edit::inverse`]) and lets it refuse to apply
//! to a collection that no longer holds what it expects.
//!
//! Build an edit with a [`Draft`], which reads what each change replaces from
//! the collection as the earlier changes left it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::Error;
use crate::collection::{
	Audio, Canvas, Collection, Graph, Id, Item, Layer, LayerId, Scene, SceneId, Source, Transition,
};
use crate::text::Text;

mod project;
#[cfg(test)]
mod property;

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
	/// Insert or remove a scene. Positions name the next sibling, or None at the end.
	Scene {
		scene: Scene,
		next: Option<SceneId>,
		insert: bool,
	},
	RenameScene {
		id: SceneId,
		before: String,
		after: String,
	},
	MoveScene {
		id: SceneId,
		before: Option<SceneId>,
		after: Option<SceneId>,
	},
	/// A placement. The successor is used only when restoring or inserting the item.
	Item {
		layer: LayerId,
		id: Id,
		next: Option<Id>,
		before: Option<Box<Item>>,
		after: Option<Box<Item>>,
	},
	MoveItem {
		layer: LayerId,
		id: Id,
		before: Option<Id>,
		after: Option<Id>,
	},
	/// [`Collection::transition`].
	Transition {
		before: Transition,
		after: Transition,
	},
	/// [`Collection::canvas`].
	Canvas {
		before: Canvas,
		after: Canvas,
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
			Self::Scene { scene, next, insert } => Self::Scene {
				scene,
				next,
				insert: !insert,
			},
			Self::RenameScene { id, before, after } => Self::RenameScene {
				id,
				before: after,
				after: before,
			},
			Self::MoveScene { id, before, after } => Self::MoveScene {
				id,
				before: after,
				after: before,
			},
			Self::MoveItem {
				layer,
				id,
				before,
				after,
			} => Self::MoveItem {
				layer,
				id,
				before: after,
				after: before,
			},
			Self::Item {
				layer,
				id,
				next,
				before,
				after,
			} => Self::Item {
				layer,
				id,
				next,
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
		}
	}

	/// The name of the source or audio entry the change makes.
	fn entry(&self) -> Option<&str> {
		match self {
			Self::Source { name, .. } | Self::Audio { name, .. } => Some(name),
			_ => None,
		}
	}

	/// Whether the change leaves its part as it was.
	fn is_noop(&self) -> bool {
		match self {
			Self::Source { before, after, .. } => before == after,
			Self::Audio { before, after, .. } => before == after,
			Self::Scene { .. } => false,
			Self::RenameScene { before, after, .. } => before == after,
			Self::MoveScene { before, after, .. } => before == after,
			Self::MoveItem { before, after, .. } => before == after,
			Self::Item { before, after, .. } => before == after,
			Self::Transition { before, after } => before == after,
			Self::Canvas { before, after } => before == after,
		}
	}

	fn is_visual(&self) -> bool {
		!matches!(self, Self::Audio { .. })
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
				Self::Item {
					layer,
					id,
					next,
					before: Some(before),
					after: Some(after),
				},
				Self::Item {
					layer: l,
					id: other,
					before: Some(b),
					after: Some(a),
					..
				},
			) if layer == *l && id == *other && after == *b => Self::Item {
				layer,
				id,
				next,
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
			_ => return None,
		};
		Some(merged)
	}

	/// Make the change, if `collection` holds what it replaces. Validation is
	/// the caller's, once every change of an edit is made.
	fn apply(&self, collection: &mut Graph) -> Result<(), Error> {
		match self {
			Self::Source { name, before, after } => replace(&mut collection.sources, name, before, after, "source"),
			Self::Audio { name, before, after } => replace(&mut collection.audio, name, before, after, "audio"),
			Self::Scene { scene, next, insert } => {
				if *insert {
					let at = position(&collection.scenes, *next, |s| s.id)?;
					collection.scenes.insert(at, scene.clone());
				} else {
					let at = position(&collection.scenes, Some(scene.id), |s| s.id)?;
					collection.scenes.remove(at);
				}
				Ok(())
			}
			Self::RenameScene { id, before, after } => {
				let at = position(&collection.scenes, Some(*id), |s| s.id)?;
				if collection.scenes[at].name != *before {
					return Err(conflict("scene name changed".into()));
				}
				collection.scenes[at].name.clone_from(after);
				Ok(())
			}
			Self::MoveScene { id, before, after } => {
				let at = position(&collection.scenes, Some(*id), |scene| scene.id)?;
				if collection.scenes.get(at + 1).map(|scene| scene.id) != *before {
					return Err(conflict("scene order changed".into()));
				}
				reorder(&mut collection.scenes, *id, *after, |scene| scene.id)
			}
			Self::MoveItem {
				layer,
				id,
				before,
				after,
			} => collection
				.edit_items_by_id(*layer, |items| {
					let at = position(items, Some(*id), |item| item.id)?;
					if items.get(at + 1).map(|item| item.id) != *before {
						return Err(conflict("item order changed".into()));
					}
					reorder(items, *id, *after, |item| item.id)
				})
				.ok_or_else(|| conflict("layer is gone".into()))?,
			Self::Item {
				layer,
				id,
				next,
				before,
				after,
			} => {
				if before.iter().chain(after).any(|item| item.id != *id) {
					return Err(conflict("item identity changed".into()));
				}
				collection
					.edit_items_by_id(*layer, |items| {
						match (before.as_deref(), after.as_deref()) {
							(None, Some(item)) => {
								let at = position(items, *next, |i| i.id)?;
								items.insert(at, item.clone());
							}
							(Some(_), None) => {
								let at = position(items, Some(*id), |i| i.id)?;
								items.remove(at);
							}
							(Some(old), Some(new)) => {
								let at = position(items, Some(*id), |i| i.id)?;
								if old == new && items[at] != *old {
									return Err(conflict("item changed".into()));
								}
								patch_item(&mut items[at], old, new)?;
							}
							(None, None) => return Err(conflict("empty item change".into())),
						}
						Ok(())
					})
					.ok_or_else(|| conflict("layer is gone".into()))?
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
		}
	}
}

/// Only fields touched by an edit belong to its inverse. Check all
/// preconditions before writing, including when called directly by a draft.
fn patch_item(item: &mut Item, old: &Item, new: &Item) -> Result<(), Error> {
	macro_rules! fields {
		($($field:ident),*) => {
			$(if old.$field != new.$field && item.$field != old.$field {
				return Err(conflict(concat!("item ", stringify!($field), " changed").into()));
			})*
			$(if old.$field != new.$field {
				item.$field.clone_from(&new.$field);
			})*
		}
	}
	fields!(source, rect, visible, locked, shape, crop, filters);
	Ok(())
}

/// `older` then `newer`, as the changes of one edit, as
/// [`History::record`] joins them, or `None` if they stay apart.
fn join(older: &[Change], newer: &[Change]) -> Option<Vec<Change>> {
	// Keep compound structural edits in their original order.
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
	let compound_create_place = |changes: &[Change]| {
		changes.iter().all(|change| {
			matches!(
				change,
				Change::Source {
					before: None,
					after: Some(_),
					..
				} | Change::Item {
					before: None,
					after: Some(_),
					..
				}
			)
		})
	};
	let is_create_place = older.len() == 1
		&& newer.len() == 1
		&& compound_create_place(older)
		&& compound_create_place(newer)
		&& matches!(
			(&older[0], &newer[0]),
			(Change::Source { .. }, Change::Item { .. }) | (Change::Item { .. }, Change::Source { .. })
		);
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
	(shared || is_create_place).then_some(joined)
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

fn position<T, I: Eq>(list: &[T], id: Option<I>, key: impl Fn(&T) -> I) -> Result<usize, Error> {
	let Some(id) = id else { return Ok(list.len()) };
	list.iter()
		.position(|entry| key(entry) == id)
		.ok_or_else(|| conflict("missing target or sibling".into()))
}

fn reorder<T, I: Eq>(list: &mut [T], id: I, next: Option<I>, key: impl Fn(&T) -> I) -> Result<(), Error> {
	let from = position(list, Some(id), &key)?;
	let to = position(list, next, key)?;
	if from < to {
		list[from..to].rotate_left(1);
	} else {
		list[to..=from].rotate_right(1);
	}
	Ok(())
}

/// Translate a UI drop index once, skipping the entry being moved.
fn successor<T, I>(list: &[T], index: usize, moving: Option<usize>, key: impl Fn(&T) -> I) -> Result<Option<I>, Error> {
	let at = index
		.checked_add(usize::from(moving.is_some_and(|from| from <= index)))
		.filter(|at| *at <= list.len())
		.ok_or_else(|| conflict("position out of bounds".into()))?;
	Ok(list.get(at).map(key))
}

/// The version and visual version after `changes`, from those before. A visual
/// change takes the new version as both, so the visual one never passes it.
fn bump((version, visual): (u64, u64), changes: &[Change]) -> (u64, u64) {
	let mut made = changes.iter().filter(|change| !change.is_noop()).peekable();
	if made.peek().is_none() {
		return (version, visual);
	}
	let version = Collection::next_version();
	(version, if made.any(Change::is_visual) { version } else { visual })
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
		if edit.changes.is_empty() {
			return Ok(());
		}
		let mut next = self.graph().clone();
		for change in &edit.changes {
			change.apply(&mut next)?;
		}
		let (version, visual_version) = bump((self.version(), self.visual_version()), &edit.changes);
		*self = Self::from_graph(next, version, visual_version)?;
		Ok(())
	}

	/// Start an edit labelled `label` against this collection.
	pub fn draft(&self, label: impl Into<String>) -> Draft {
		let drawing = self.sources().iter().filter_map(|(name, source)| match source {
			Source::Scene { scene } => Some((name.clone(), self.scene_id(scene)?)),
			_ => None,
		});
		Draft {
			graph: self.graph().clone(),
			version: self.version(),
			visual_version: self.visual_version(),
			base_version: self.version(),
			base_visual_version: self.visual_version(),
			edit: Edit {
				label: label.into(),
				changes: Vec::new(),
			},
			drawing: drawing.collect(),
		}
	}
}

impl Graph {
	/// The scene called `name`, unless no scene or more than one is, as an
	/// edit part way through can leave them.
	fn only_scene(&self, name: &str) -> Option<SceneId> {
		let mut called = self.scenes.iter().filter(|scene| scene.name == name);
		match (called.next(), called.next()) {
			(Some(scene), None) => Some(scene.id()),
			_ => None,
		}
	}
}

/// An [`Edit`] being built: each change is made to a copy of the collection,
/// so the next one reads what it replaces from the result.
pub struct Draft {
	graph: Graph,
	version: u64,
	visual_version: u64,
	base_version: u64,
	base_visual_version: u64,
	edit: Edit,
	/// The scene each scene source draws, so renaming or removing one reaches
	/// its own sources even while another scene has the name it had or takes.
	drawing: BTreeMap<String, SceneId>,
}

impl Draft {
	/// A snapshot of the changes so far. A partial edit can still have
	/// dangling references or duplicate names, in which case this fails.
	pub fn collection(&self) -> Result<Collection, Error> {
		Collection::from_graph(self.graph.clone(), self.version, self.visual_version)
	}

	/// Make `change` and record it.
	pub fn change(&mut self, change: Change) -> Result<(), Error> {
		change.apply(&mut self.graph)?;
		(self.version, self.visual_version) = bump((self.version, self.visual_version), std::slice::from_ref(&change));
		if let Change::Source { name, after, .. } = &change {
			// A source still naming the scene it follows keeps following it;
			// otherwise it follows the one scene by the name it gives.
			let kept = |id: &SceneId| {
				let drawn = self.graph.scene_by_id(*id);
				matches!((after, drawn), (Some(Source::Scene { scene }), Some(drawn)) if drawn.name == *scene)
			};
			if !self.drawing.get(name).is_some_and(kept) {
				let id = match after {
					Some(Source::Scene { scene }) => self.graph.only_scene(scene),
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
		let before = self.graph.sources.get(name).cloned();
		self.change(Change::Source {
			name: name.to_string(),
			before,
			after: source,
		})
	}

	/// Replace the text of the text source called `name`, and resize every
	/// layer showing it by as much as its picture grew or shrank, from its
	/// top left corner, so no edit stretches it.
	pub fn set_text(&mut self, name: &str, text: Text) -> Result<(), Error> {
		let Some(Source::Text(before)) = self.graph.sources.get(name) else {
			return Err(Error::Conflict(format!("`{name}` is no longer text")));
		};
		let (was, is) = (before.bounds(), text.bounds());
		self.set_source(name, Some(Source::Text(text)))?;
		let mut showing = Vec::new();
		for scene in &self.graph.scenes {
			for item in &scene.items {
				if item.source == name {
					let mut item = item.clone();
					item.resize(was, is);
					showing.push((LayerId::Scene(scene.id), item));
				}
			}
		}
		for item in &self.graph.top {
			if item.source == name {
				let mut item = item.clone();
				item.resize(was, is);
				showing.push((LayerId::Top, item));
			}
		}
		for (layer, item) in showing {
			self.set_item_by_id(layer, item)?;
		}
		Ok(())
	}

	/// Set or clear the source's program audio settings.
	pub fn set_audio(&mut self, name: &str, audio: Option<Audio>) -> Result<(), Error> {
		let before = self.graph.audio.get(name).cloned();
		self.change(Change::Audio {
			name: name.to_string(),
			before,
			after: audio,
		})
	}

	/// Remove a source, all its items and settings.
	pub fn remove_source(&mut self, name: &str) -> Result<(), Error> {
		let mut placed = Vec::new();
		for scene in &self.graph.scenes {
			for item in &scene.items {
				if item.source == name {
					placed.push((LayerId::Scene(scene.id), item.id));
				}
			}
		}
		for item in &self.graph.top {
			if item.source == name {
				placed.push((LayerId::Top, item.id));
			}
		}
		for (layer, id) in placed {
			self.remove_item_by_id(layer, id)?;
		}

		if self.graph.audio.contains_key(name) {
			self.set_audio(name, None)?;
		}
		self.set_source(name, None)
	}

	/// Insert `scene` at `index`.
	pub fn insert_scene(&mut self, index: usize, scene: Scene) -> Result<(), Error> {
		let next = successor(&self.graph.scenes, index, None, |s| s.id)?;
		self.change(Change::Scene {
			scene,
			next,
			insert: true,
		})
	}

	/// Remove the scene at `index`, with its items, and every scene source
	/// drawing it, as [`remove_source`](Self::remove_source) removes one.
	pub fn remove_scene(&mut self, index: usize) -> Result<(), Error> {
		let scene = self.scene_at(index)?;
		let drawing = self.drawing(index);
		// Taken first, so the items its sources' removal finds by scene name
		// are another scene's, even one that took its name in this draft.
		let next = self.graph.scenes.get(index + 1).map(|s| s.id);
		self.change(Change::Scene {
			scene,
			next,
			insert: false,
		})?;
		for source in drawing {
			self.remove_source(&source)?;
		}
		Ok(())
	}

	/// The scene sources drawing the scene at `index`.
	fn drawing(&self, index: usize) -> Vec<String> {
		let id = self.graph.scenes[index].id();
		let drawing = self.drawing.iter().filter(|(_, drawn)| **drawn == id);
		drawing.map(|(name, _)| name.clone()).collect()
	}

	/// Rename the scene at `index`, keeping what it shows, and every scene
	/// source drawing it.
	pub fn rename_scene(&mut self, index: usize, name: impl Into<String>) -> Result<(), Error> {
		let scene = self
			.graph
			.scenes
			.get(index)
			.ok_or_else(|| conflict("scene is gone".into()))?;
		let name = name.into();
		self.change(Change::RenameScene {
			id: scene.id,
			before: scene.name.clone(),
			after: name.clone(),
		})?;
		for source in self.drawing(index) {
			let scene = name.clone();
			self.set_source(&source, Some(Source::Scene { scene }))?;
		}
		Ok(())
	}

	/// Move the scene at `from` to `to`, counted after its removal.
	pub fn move_scene(&mut self, from: usize, to: usize) -> Result<(), Error> {
		let scenes = &self.graph.scenes;
		let id = scenes.get(from).ok_or_else(|| conflict("scene is gone".into()))?.id;
		let before = scenes.get(from + 1).map(|s| s.id);
		let after = successor(scenes, to, Some(from), |s| s.id)?;
		self.change(Change::MoveScene { id, before, after })
	}

	pub(crate) fn scene_at(&self, index: usize) -> Result<Scene, Error> {
		let scene = self.graph.scenes.get(index).cloned();
		scene.ok_or_else(|| conflict(format!("there is no scene {index}")))
	}

	/// Insert `item` at `index` of `layer`.
	pub fn insert_item(&mut self, layer: &Layer, index: usize, item: Item) -> Result<(), Error> {
		let layer = self.layer_id(layer)?;
		let items = self.graph.items_by_id(layer).expect("resolved layer");
		let next = successor(items, index, None, |i| i.id)?;
		self.change(Change::Item {
			layer,
			id: item.id,
			next,
			before: None,
			after: Some(Box::new(item)),
		})
	}

	/// Remove the item at `index` of `layer`, returning it.
	pub fn remove_item(&mut self, layer: &Layer, index: usize) -> Result<Item, Error> {
		let (layer, before, next) = self.item_at(layer, index)?;
		self.change(Change::Item {
			layer,
			id: before.id,
			next,
			before: Some(Box::new(before.clone())),
			after: None,
		})?;
		Ok(before)
	}

	fn remove_item_by_id(&mut self, layer: LayerId, id: Id) -> Result<Item, Error> {
		let items = self
			.graph
			.items_by_id(layer)
			.ok_or_else(|| conflict("layer is gone".into()))?;
		let index = items
			.iter()
			.position(|item| item.id == id)
			.ok_or_else(|| conflict("item is gone".into()))?;
		let before = items[index].clone();
		let next = items.get(index + 1).map(|item| item.id);
		self.change(Change::Item {
			layer,
			id,
			next,
			before: Some(Box::new(before.clone())),
			after: None,
		})?;
		Ok(before)
	}

	/// Replace the item at `index`. Swapping existing identities moves both placements.
	pub fn set_item(&mut self, layer: &Layer, index: usize, item: Item) -> Result<(), Error> {
		let (target, before, next) = self.item_at(layer, index)?;
		if before.id != item.id {
			if let Some(other) = self.graph.index_of_item(target, item.id) {
				let (lo, hi) = (index.min(other), index.max(other));
				self.move_item(layer, hi, lo)?;
				self.move_item(layer, lo + 1, hi)?;
				return self.set_item(layer, index, item);
			}
			self.remove_item(layer, index)?;
			return self.insert_item(layer, index, item);
		}

		self.change(Change::Item {
			layer: target,
			id: item.id,
			next,
			before: Some(Box::new(before)),
			after: Some(Box::new(item)),
		})
	}

	fn set_item_by_id(&mut self, layer: LayerId, item: Item) -> Result<(), Error> {
		let items = self
			.graph
			.items_by_id(layer)
			.ok_or_else(|| conflict("layer is gone".into()))?;
		let index = items
			.iter()
			.position(|before| before.id == item.id)
			.ok_or_else(|| conflict("item is gone".into()))?;
		let before = items[index].clone();
		let next = items.get(index + 1).map(|next| next.id);
		self.change(Change::Item {
			layer,
			id: item.id,
			next,
			before: Some(Box::new(before)),
			after: Some(Box::new(item)),
		})
	}

	/// Move the item at `from` of `layer` to `to`, counted after its removal.
	pub fn move_item(&mut self, layer: &Layer, from: usize, to: usize) -> Result<(), Error> {
		let (layer, item, before) = self.item_at(layer, from)?;
		let items = self.graph.items_by_id(layer).expect("resolved layer");
		let after = successor(items, to, Some(from), |i| i.id)?;
		self.change(Change::MoveItem {
			layer,
			id: item.id,
			before,
			after,
		})
	}

	fn layer_id(&self, layer: &Layer) -> Result<LayerId, Error> {
		match &layer.scene {
			None => Ok(LayerId::Top),
			Some(name) => self
				.graph
				.scene_id(name)
				.map(LayerId::Scene)
				.ok_or_else(|| conflict(format!("there is no {layer}"))),
		}
	}

	fn item_at(&self, layer: &Layer, index: usize) -> Result<(LayerId, Item, Option<Id>), Error> {
		let layer = self.layer_id(layer)?;
		let items = self.graph.items_by_id(layer).expect("resolved layer");
		let item = items
			.get(index)
			.ok_or_else(|| conflict(format!("there is no item {index}")))?;
		Ok((layer, item.clone(), items.get(index + 1).map(|i| i.id)))
	}

	/// Set how a scene is taken to program, short of a cut.
	pub fn set_transition(&mut self, transition: Transition) -> Result<(), Error> {
		let before = self.graph.transition.clone();
		self.change(Change::Transition {
			before,
			after: transition,
		})
	}

	/// Set the show's size and frame rate. Items keep their place in canvas pixels.
	pub fn set_canvas(&mut self, canvas: Canvas) -> Result<(), Error> {
		let before = self.graph.canvas;
		self.change(Change::Canvas { before, after: canvas })
	}

	/// The edit, once the collection it leaves is valid. Changes that ended up
	/// replacing something with itself are left out.
	pub fn finish(self) -> Result<Edit, Error> {
		self.into_parts().map(|(_, edit)| edit)
	}

	/// Return the validated result together with its undo step. The owner
	/// of the original collection can adopt the result without replaying it.
	pub fn into_parts(mut self) -> Result<(Collection, Edit), Error> {
		self.edit.changes.retain(|change| !change.is_noop());
		let (version, visual_version) = if self.edit.changes.is_empty() {
			(self.base_version, self.base_visual_version)
		} else {
			(self.version, self.visual_version)
		};
		let collection = Collection::from_graph(self.graph, version, visual_version)?;
		Ok((collection, self.edit))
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
	/// The live routes this edit changed, separate from saved audio and
	/// from the preconditions for applying the edit to a collection.
	routes: BTreeMap<String, bool>,
	/// The interaction that made it, so a drag is one entry.
	gesture: Option<u64>,
}

impl Entry {
	fn is_empty(&self) -> bool {
		self.edit.changes.is_empty() && self.routes.is_empty()
	}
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
		self.record_routed(edit, gesture, BTreeMap::new());
	}

	/// Record a producer edit and the new state of each live route it flipped.
	pub fn record_routed(&mut self, edit: Edit, gesture: Option<u64>, routes: BTreeMap<String, bool>) {
		if edit.changes.is_empty() && routes.is_empty() {
			return;
		}
		self.entries.truncate(self.position);
		if let Some(gesture) = gesture
			&& let Some(last) = self.entries.back_mut()
			&& last.gesture == Some(gesture)
			&& let Some(joined) = join(&last.edit.changes, &edit.changes)
		{
			last.edit.changes = joined;
			for (name, heard) in routes {
				if last.routes.get(&name) == Some(&!heard) {
					last.routes.remove(&name);
				} else {
					last.routes.insert(name, heard);
				}
			}
			if last.is_empty() {
				self.entries.pop_back();
			}
			self.position = self.entries.len();
			return;
		}

		self.entries.push_back(Entry { edit, gesture, routes });
		while self.entries.len() > Self::LIMIT {
			self.entries.pop_front();
		}
		self.position = self.entries.len();
	}

	/// Seek with live audio. Only routes changed by the intervening edits
	/// are restored, preserving independent routes from later cuts.
	pub fn seek_routed(
		&mut self,
		collection: &mut Collection,
		heard: &mut BTreeSet<String>,
		position: usize,
	) -> Result<(), Error> {
		let previous = self.position;
		self.seek(collection, position)?;
		let restore = |entry: &Entry, forward: bool, heard: &mut BTreeSet<String>| {
			for (name, enabled) in &entry.routes {
				if *enabled == forward {
					heard.insert(name.clone());
				} else {
					heard.remove(name);
				}
			}
		};
		if position < previous {
			for entry in self.entries.range(position..previous).rev() {
				restore(entry, false, heard);
			}
		} else {
			for entry in self.entries.range(previous..position) {
				restore(entry, true, heard);
			}
		}
		Ok(())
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
	/// So it must commute with each of them: it may only add source and audio
	/// entries, under names no edit here changes, and nothing that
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

	/// Whether any edit here, done or undone, changes the source or audio entry called `name`.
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
			.find(|name| !collection.sources().contains_key(name) && !self.touches(name))
			.expect("an unused name")
	}
}

// Keep test fixtures on the same validation and versioning path as real shows.
#[cfg(test)]
impl Collection {
	pub(crate) fn put_source(&mut self, name: &str, source: Source) {
		let mut draft = self.draft("Set source");
		draft.set_source(name, Some(source)).unwrap();
		self.apply(&draft.finish().unwrap()).unwrap();
	}

	pub(crate) fn edit_item(&mut self, scene: usize, index: usize, edit: impl FnOnce(&mut Item)) {
		let scene = &self.scenes()[scene];
		let mut item = scene.items[index].clone();
		edit(&mut item);
		let mut draft = self.draft("Edit item");
		draft.set_item(&Layer::scene(&scene.name), index, item).unwrap();
		self.apply(&draft.finish().unwrap()).unwrap();
	}
}

#[cfg(test)]
impl Draft {
	pub(crate) fn push_scene(&mut self, scene: Scene) {
		self.insert_scene(self.graph.scenes.len(), scene).unwrap();
	}

	pub(crate) fn push_item(&mut self, scene: usize, item: Item) {
		let scene = &self.graph.scenes[scene];
		self.insert_item(&Layer::scene(&scene.name), scene.items.len(), item)
			.unwrap();
	}

	pub(crate) fn replace_items(&mut self, scene: usize, items: Vec<Item>) {
		let scene = &self.graph.scenes[scene];
		let layer = Layer::scene(&scene.name);
		for index in (0..scene.items.len()).rev() {
			self.remove_item(&layer, index).unwrap();
		}
		for (index, item) in items.into_iter().enumerate() {
			self.insert_item(&layer, index, item).unwrap();
		}
	}
}

#[cfg(test)]
mod tests {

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
		let mut draft = collection.draft("Set up test");
		draft.set_source("red", Some(color([255, 0, 0, 255]))).unwrap();
		draft.push_item(0, Item::new("red", Rect::fill(&collection.canvas())));
		collection.apply(&draft.finish().unwrap()).unwrap();
		collection
	}

	#[test]
	fn a_patch_follows_its_target_through_renames_and_insertions() {
		let mut show = collection();
		let item = show.scenes()[0].items[0].clone();
		let mut edit = show.draft("Lock");
		edit.set_item(
			&main(),
			0,
			Item {
				locked: true,
				..item.clone()
			},
		)
		.unwrap();
		let edit = edit.finish().unwrap();

		let mut other = show.draft("Rename, hide, and insert");
		other
			.set_item(
				&main(),
				0,
				Item {
					visible: false,
					..item.clone()
				},
			)
			.unwrap();
		other.insert_item(&main(), 0, Item::new("red", item.rect)).unwrap();
		other.rename_scene(0, "New name").unwrap();
		other.insert_scene(0, Scene::new("Scene")).unwrap();
		show.apply(&other.finish().unwrap()).unwrap();
		let before = show.clone();
		show.apply(&edit).unwrap();
		let items = &show.scenes()[1].items;
		assert!(!items[0].locked);
		assert_eq!(items[1].id, item.id);
		assert!(items[1].locked && !items[1].visible);
		assert!(matches!(show.apply(&edit), Err(Error::Conflict(_))));
		show.apply(&edit.inverse()).unwrap();
		assert_eq!(show, before);
	}

	#[test]
	fn moving_down_counts_the_target_after_removal() {
		let mut show = collection();
		let mut draft = show.draft("Set up test");
		draft.set_source("blue", Some(color([0, 0, 255, 255]))).unwrap();
		draft.set_source("green", Some(color([0, 255, 0, 255]))).unwrap();
		draft.push_item(0, Item::new("blue", Rect::fill(&show.canvas())));
		draft.push_item(0, Item::new("green", Rect::fill(&show.canvas())));
		show.apply(&draft.finish().unwrap()).unwrap();
		let ids: Vec<_> = show.scenes()[0].items.iter().map(|item| item.id).collect();
		let mut draft = show.draft("Move red between the other items");
		draft.move_item(&main(), 0, 1).unwrap();
		show.apply(&draft.finish().unwrap()).unwrap();
		assert_eq!(
			show.scenes()[0].items.iter().map(|item| item.id).collect::<Vec<_>>(),
			[ids[1], ids[0], ids[2]]
		);
	}

	#[test]
	fn placing_a_source_off_air_does_not_change_audio() {
		let mut collection = Collection::new();
		for name in ["unheard", "audible"] {
			collection.put_source(
				name,
				Source::Broadcast {
					path: format!("room/{name}").parse().unwrap(),
				},
			);
		}
		let mut draft = collection.draft("Set up test");
		draft.set_audio("unheard", Some(Audio::default())).unwrap();
		draft
			.set_audio(
				"audible",
				Some(Audio {
					heard: true,
					muted: true,
					..Audio::default()
				}),
			)
			.unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		let before = collection.audio().clone();
		let mut draft = collection.draft("Place guest off air");
		for (index, name) in ["unheard", "audible"].into_iter().enumerate() {
			draft
				.insert_item(
					&Layer::scene("Scene"),
					index,
					Item::new(name, Rect::fill(&collection.canvas())),
				)
				.unwrap();
		}
		collection.apply(&draft.finish().unwrap()).unwrap();
		assert_eq!(collection.audio(), &before);
	}

	#[test]
	fn hearing_a_source_preserves_mute() {
		let mut collection = Collection::new();
		collection.put_source(
			"guest",
			Source::Broadcast {
				path: "room/guest".parse().unwrap(),
			},
		);
		let mut draft = collection.draft("Hear guest");
		draft
			.set_audio(
				"guest",
				Some(Audio {
					muted: true,
					..Audio::default()
				}),
			)
			.unwrap();
		draft
			.set_audio(
				"guest",
				Some(Audio {
					heard: true,
					muted: true,
					..Audio::default()
				}),
			)
			.unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		assert!(collection.audio()["guest"].heard);
		assert!(collection.audio()["guest"].muted);
	}

	fn commit(collection: &mut Collection, history: &mut History, draft: Draft, gesture: Option<u64>) {
		let edit = draft.finish().unwrap();
		collection.apply(&edit).unwrap();
		history.record(edit, gesture);
	}

	/// Move red to `x`.
	fn drag(collection: &mut Collection, history: &mut History, x: f32, gesture: Option<u64>) {
		let mut draft = collection.draft("Move red");
		let mut item = collection.scenes()[0].items[0].clone();
		item.rect.x = x;
		draft.set_item(&main(), 0, item).unwrap();
		commit(collection, history, draft, gesture);
	}

	/// Editing a text resizes each layer showing it with its picture, at the
	/// scale each is drawn at, as one edit. Invalid text changes nothing.
	#[test]
	fn an_edited_text_is_never_stretched() {
		let mut collection = collection();
		let was = Text::new("Live").unwrap();
		let (width, height) = was.bounds();
		let place = |scale: f32| Rect {
			x: 64.0,
			y: 32.0,
			width: width.get() as f32 * scale,
			height: height.get() as f32 * scale,
		};
		let mut draft = collection.draft("Set up test");
		draft.set_source("title", Some(Source::Text(was))).unwrap();
		draft.push_item(0, Item::new("title", place(1.0)));
		draft
			.insert_item(&crate::Layer::top(), 0, Item::new("title", place(0.5)))
			.unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		collection.validate().unwrap();

		let text = Text::new("Live from the studio\nBack soon").unwrap();
		let is = text.bounds();
		assert!(is.0 > width && is.1 > height);
		let mut draft = collection.draft("Edit the text");
		draft.set_text("title", text).unwrap();
		let edit = draft.finish().unwrap();
		let mut edited = collection.clone();
		edited.apply(&edit).unwrap();
		let at = |scale: f32| (64.0, 32.0, is.0.get() as f32 * scale, is.1.get() as f32 * scale);
		let place = |rect: Rect| (rect.x, rect.y, rect.width, rect.height);
		let title = &edited.scenes()[0].items[1];
		assert_eq!(place(title.rect), at(1.0));
		assert_eq!(place(edited.top()[0].rect), at(0.5));
		assert_eq!(edited.scenes()[0].items[0], collection.scenes()[0].items[0]);

		edited.apply(&edit.inverse()).unwrap();
		assert_eq!(edited, collection);

		let draft = collection.draft("Edit the text");
		let err = Text::new("日本").unwrap_err();
		assert!(err.to_string().contains("`日`"), "{err}");
		assert_eq!(draft.collection().unwrap(), collection);
	}

	/// Typing a text, its lines growing or not, is one entry, which undoes back
	/// to the text before it and redoes to the last typed; typing it back is
	/// none.
	#[test]
	fn typing_a_text_is_one_entry() {
		let mut start = collection();
		let text = Text::new("a longer line\n").unwrap();
		let (width, height) = text.bounds();
		let place = Rect {
			x: 64.0,
			y: 64.0,
			width: width.get() as f32,
			height: height.get() as f32,
		};
		let mut draft = start.draft("Set up test");
		draft.set_source("title", Some(Source::Text(text))).unwrap();
		draft.push_item(0, Item::new("title", place));
		start.apply(&draft.finish().unwrap()).unwrap();
		let mut collection = start.clone();
		let mut history = History::new();
		let type_text = |collection: &mut Collection, history: &mut History, text: &str| {
			let mut draft = collection.draft("Edit the text");
			draft.set_text("title", Text::new(text).unwrap()).unwrap();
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
		assert_ne!(typed.scenes()[0].items[1].rect, start.scenes()[0].items[1].rect);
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
			.insert_item(&main(), 1, Item::new("blue", Rect::fill(&collection.canvas())))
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
		let mut draft = collection.draft("Set up test");
		draft
			.insert_item(
				&crate::Layer::top(),
				0,
				Item::new("red", Rect::fill(&collection.canvas())),
			)
			.unwrap();
		draft.push_item(0, Item::new("red", Rect::fill(&collection.canvas())));
		collection.apply(&draft.finish().unwrap()).unwrap();
		collection.validate().unwrap();
		let before = collection.clone();

		let mut history = History::new();
		let mut draft = collection.draft("Remove red");
		draft.remove_source("red").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert!(collection.sources().is_empty());
		assert!(collection.top().is_empty());
		assert!(collection.scenes()[0].items.is_empty());

		history.undo(&mut collection).unwrap();
		assert_eq!(collection, before);
	}

	/// A scene source follows its scene through a rename and a move, and goes
	/// with it, with the items showing it, when it is removed, all undone whole.
	#[test]
	fn a_scene_source_follows_its_scene() {
		let mut collection = collection();
		let fill = Rect::fill(&collection.canvas());
		let mut draft = collection.draft("Set up test");
		draft.push_scene(Scene {
			items: vec![Item::new("red", fill)],
			..Scene::new("Inner")
		});
		collection.apply(&draft.finish().unwrap()).unwrap();
		let inner = Source::Scene { scene: "Inner".into() };
		let mut draft = collection.draft("Set up test");
		draft.set_source("inner", Some(inner)).unwrap();
		draft.push_item(0, Item::new("inner", fill));
		collection.apply(&draft.finish().unwrap()).unwrap();
		collection.validate().unwrap();
		let mut history = History::new();

		let mut draft = collection.draft("Rename `Inner`");
		draft.rename_scene(1, "Nested").unwrap();
		draft.move_scene(1, 0).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(collection.sources()["inner"], Source::Scene { scene: "Nested".into() });
		assert_eq!(collection.scenes()[0].name, "Nested");
		let renamed = collection.clone();

		let mut draft = collection.draft("Remove `Nested`");
		draft.remove_scene(0).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert!(!collection.sources().contains_key("inner"));
		assert_eq!(collection.scenes()[0].items.len(), 1, "the item showing it went too");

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
		assert_eq!(collection.scenes()[0].items[0].rect.x, 3.0);

		// An undo ends the gesture, so the same id starts a new entry.
		drag(&mut collection, &mut history, 6.0, Some(7));
		assert_eq!(history.entries().len(), 2);

		drag(&mut collection, &mut history, 9.0, Some(9));
		drag(&mut collection, &mut history, 6.0, Some(9));
		assert_eq!(history.entries().len(), 2, "a drag back to the start is no edit");
	}

	/// A step that does not start where the gesture's last one ended stays its
	/// own entry, or undoing both at once would take back what came between.
	#[test]
	fn a_gesture_joins_only_adjacent_item_edits() {
		let base = collection();
		let moved = |from: f32, to: f32| {
			let mut show = base.clone();
			let at = |show: &Collection, x: f32| {
				let mut item = show.scenes()[0].items[0].clone();
				item.rect.x = x;
				item
			};
			let mut draft = show.draft("Move to start");
			draft.set_item(&main(), 0, at(&show, from)).unwrap();
			show.apply(&draft.finish().unwrap()).unwrap();
			let mut draft = show.draft("Move");
			draft.set_item(&main(), 0, at(&show, to)).unwrap();
			draft.finish().unwrap()
		};
		let (first, next, apart) = (moved(1.0, 2.0), moved(2.0, 3.0), moved(5.0, 6.0));
		let joined = first.changes[0].merge(&next.changes[0]).unwrap();
		assert_eq!(joined, moved(1.0, 3.0).changes[0]);
		assert_eq!(first.changes[0].merge(&apart.changes[0]), None);

		let mut history = History::new();
		history.record(first, Some(7));
		history.record(apart, Some(7));
		assert_eq!(history.entries().len(), 2);
	}

	/// A rename keeps the scene's identity, items, and place, and a move its
	/// name, even through names the edit frees and reuses, as the scene
	/// sources drawing it follow it.
	#[test]
	fn renames_and_reorders_scenes() {
		let mut collection = collection();
		let mut draft = collection.draft("Set up test");
		draft.push_scene(Scene::new("Other"));
		collection.apply(&draft.finish().unwrap()).unwrap();
		let (first, second) = (collection.scenes()[0].id(), collection.scenes()[1].id());
		for (source, scene) in [("first", "Scene"), ("second", "Other")] {
			let scene = scene.to_string();
			collection.put_source(source, Source::Scene { scene });
		}
		let draws = |collection: &Collection, source: &str| match collection.sources().get(source) {
			Some(Source::Scene { scene }) => Some(scene.clone()),
			_ => None,
		};
		let scenes = |collection: &Collection| -> Vec<(SceneId, String)> {
			let scenes = collection.scenes().iter();
			scenes.map(|scene| (scene.id(), scene.name.clone())).collect()
		};
		let start = collection.clone();
		let mut history = History::new();

		let mut draft = collection.draft("Swap names");
		draft.rename_scene(0, "swap").unwrap();
		draft.rename_scene(1, "Scene").unwrap();
		draft.rename_scene(0, "Other").unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(scenes(&collection), [(first, "Other".into()), (second, "Scene".into())]);
		assert_eq!(collection.scenes()[0].items, start.scenes()[0].items);
		assert_eq!(draws(&collection, "first").as_deref(), Some("Other"));
		assert_eq!(draws(&collection, "second").as_deref(), Some("Scene"));

		let mut draft = collection.draft("Move `Other` down");
		draft.move_scene(0, 1).unwrap();
		commit(&mut collection, &mut history, draft, None);
		assert_eq!(scenes(&collection), [(second, "Scene".into()), (first, "Other".into())]);
		assert_eq!(collection.scenes()[1].items, start.scenes()[0].items);

		history.seek(&mut collection, 0).unwrap();
		assert_eq!(collection, start);
		assert_eq!(scenes(&collection), scenes(&start), "each scene is itself again");

		// The second rename takes the name the first freed.
		let mut draft = collection.draft("Chain");
		draft.rename_scene(0, "Other").unwrap();
		draft.rename_scene(1, "Next").unwrap();
		let new = Scene::new("New");
		let added = new.id();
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
		collection.put_source("third", Source::Scene { scene });
		let fill = Rect::fill(&collection.canvas());
		let mut draft = collection.draft("Set up test");
		draft.push_item(1, Item::new("third", fill));
		collection.apply(&draft.finish().unwrap()).unwrap();
		let mut draft = collection.draft("Take over");
		draft.rename_scene(1, "New").unwrap();
		draft.remove_scene(0).unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		assert_eq!(draws(&collection, "third"), None);
		assert_eq!(draws(&collection, "second").as_deref(), Some("New"));
		assert!(collection.scenes()[0].items.is_empty());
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
				.set_transition(Transition::fade(std::time::Duration::from_millis(millis)).unwrap())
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
		assert_eq!(collection.canvas(), canvas);
		assert_eq!(
			collection.scenes()[0].items[0].rect,
			Rect::fill(&start.canvas()),
			"items keep their pixels"
		);

		history.undo(&mut collection).unwrap();
		assert_eq!(collection.canvas(), start.canvas());
		history.undo(&mut collection).unwrap();
		assert_eq!(collection, start);

		assert!(Canvas::new(1279, canvas.height, canvas.framerate).is_err());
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
		assert_eq!(collection.scenes()[0].items[0].rect.x, 5.0);
	}

	/// Over many edits of the scene list, two swapping names among them, each
	/// scene is still the one it was under whatever name it has, and an undo
	/// or a redo back to any point brings back the scenes it had.
	#[test]
	fn every_point_of_a_history_keeps_its_scenes() {
		let mut collection = collection();
		let mut draft = collection.draft("Set up test");
		draft.push_scene(Scene::new("Other"));
		collection.apply(&draft.finish().unwrap()).unwrap();
		let mut history = History::new();
		let scenes = |collection: &Collection| -> Vec<(SceneId, String)> {
			let scenes = collection.scenes().iter();
			scenes.map(|scene| (scene.id(), scene.name.clone())).collect()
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
					expected.insert(to, (scene.id(), scene.name.clone()));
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
		collection.put_source("blue", color([0, 0, 255, 255]));
		let mut history = History::new();
		let ids = |collection: &Collection| -> Vec<crate::Id> {
			collection.scenes()[0].items.iter().map(|item| item.id()).collect()
		};
		let mut seed = 7u64;
		let mut next = |below: usize| {
			seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
			(seed >> 33) as usize % below
		};
		let mut seen = vec![ids(&collection)];
		for _ in 0..60 {
			let items = &collection.scenes()[0].items;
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
		draft
			.set_source(
				"guest",
				Some(Source::Broadcast {
					path: "guest".parse().unwrap(),
				}),
			)
			.unwrap();
		draft.set_audio("guest", Some(Audio::default())).unwrap();
		history
			.apply_outside(&mut collection, &draft.finish().unwrap())
			.unwrap();
		assert_eq!((history.position(), history.entries().len()), (1, 2));

		history.redo(&mut collection).unwrap();
		assert_eq!(collection.scenes()[0].items[0].rect.x, 2.0);
		history.seek(&mut collection, 0).unwrap();
		assert_eq!(collection.scenes()[0].items[0].rect.x, 0.0);
		assert!(collection.sources().contains_key("guest"));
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
		let item = Item::new("guest", Rect::fill(&collection.canvas()));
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

	#[test]
	fn duplicate_scene_names_still_mutate_by_layer_id() {
		let mut show = collection();
		let mut setup = show.draft("Add a second scene and title");
		setup.push_scene(Scene::new("Other"));
		let title = Text::new("A").unwrap();
		setup.set_source("title", Some(Source::Text(title))).unwrap();
		setup.push_item(0, Item::new("title", Rect::fill(&show.canvas())));
		setup.push_item(1, Item::new("red", Rect::fill(&show.canvas())));
		setup.push_item(1, Item::new("title", Rect::fill(&show.canvas())));
		show.apply(&setup.finish().unwrap()).unwrap();
		let title_items: Vec<_> = show
			.scenes()
			.iter()
			.flat_map(|scene| scene.items.iter())
			.filter(|item| item.source == "title")
			.map(|item| (item.id, item.rect))
			.collect();

		let mut draft = show.draft("Edit while names collide");
		draft.rename_scene(1, "Scene").unwrap();
		draft
			.set_text("title", Text::new("A much longer title").unwrap())
			.unwrap();
		draft.remove_source("red").unwrap();
		assert!(draft.graph.scenes[0].items.iter().any(|item| item.source == "title"));
		assert!(draft.graph.scenes[1].items.iter().any(|item| item.source == "title"));
		for (id, rect) in title_items {
			let item = draft
				.graph
				.scenes
				.iter()
				.flat_map(|scene| scene.items.iter())
				.find(|item| item.id == id)
				.expect("title item keeps its identity");
			assert_ne!(item.rect, rect, "title item {id:?} was resized");
		}
		assert!(
			draft
				.graph
				.scenes
				.iter()
				.all(|scene| scene.items.iter().all(|item| item.source != "red"))
		);
	}
}
