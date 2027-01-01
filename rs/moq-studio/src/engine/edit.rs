//! Semantic edits are resolved once, on the program thread.
use super::*;
use moq_scene::{Crop, Draft, Filter, Rect, Scene, Shape, Transition};
use serde::Deserialize;

#[derive(Debug)]
pub enum Mutation {
	CreateScene(CreateScene),
	DuplicateScene {
		id: SceneId,
		name: Option<String>,
		index: Option<usize>,
		gesture: Option<u64>,
	},
	PatchScene(SceneId, ScenePatch),
	DeleteScene(SceneId),
	AddItem(LayerId, Item, Option<usize>, Option<u64>),
	PatchItem(Id, ItemPatch),
	DeleteItem(Id),
	PutSource(String, Source, Option<u64>),
	DeleteSource(String),
	PatchAudio(String, AudioPatch),
	PatchShow(ShowPatch),
}

#[derive(Debug)]
pub enum Rejected {
	Missing,
	Revision,
	DuplicateScene,
	HeardMuted,
	InvalidAudio,
	NotMediaSource,
	RemovedGuest,
	StreamActive,
}
impl std::fmt::Display for Rejected {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(match self {
			Self::Missing => "target not found",
			Self::Revision => "show revision changed",
			Self::DuplicateScene => "a scene with that name already exists",
			Self::HeardMuted => "clearing heard requires muted=true",
			Self::InvalidAudio => "invalid audio settings",
			Self::NotMediaSource => "not a media source",
			Self::RemovedGuest => "the guest was removed",
			Self::StreamActive => "end the stream before changing the canvas",
		})
	}
}
impl std::error::Error for Rejected {}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum Delay {
	Milliseconds(u64),
	Text(String),
}
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ScenePatch {
	name: Option<String>,
	index: Option<usize>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateScene {
	name: String,
	#[serde(default)]
	index: Option<usize>,
}
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ItemPatch {
	source: Option<String>,
	rect: Option<Rect>,
	visible: Option<bool>,
	locked: Option<bool>,
	shape: Option<Shape>,
	crop: Option<Crop>,
	filters: Option<Vec<Filter>>,
	index: Option<usize>,
	/// Consecutive edits sharing this undo as one, such as the steps of a drag.
	gesture: Option<u64>,
}
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct AudioPatch {
	pub(super) heard: Option<bool>,
	pub(super) gain: Option<f32>,
	pub(super) muted: Option<bool>,
	pub(super) pan: Option<f32>,
	pub(super) delay: Option<Delay>,
	/// As an item's.
	pub(super) gesture: Option<u64>,
}
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ShowPatch {
	width: Option<u32>,
	height: Option<u32>,
	framerate: Option<u32>,
	transition: Option<Transition>,
}

fn patch_item(mut item: Item, patch: ItemPatch) -> Item {
	if let Some(value) = patch.source {
		item.source = value;
	}
	if let Some(value) = patch.rect {
		item.rect = value;
	}
	if let Some(value) = patch.visible {
		item.visible = value;
	}
	if let Some(value) = patch.locked {
		item.locked = value;
	}
	if let Some(value) = patch.shape {
		item.shape = value;
	}
	if let Some(value) = patch.crop {
		item.crop = value;
	}
	if let Some(value) = patch.filters {
		item.filters = value;
	}
	item
}

impl Mutation {
	pub(super) fn draft(self, show: &Collection) -> anyhow::Result<(Draft, Option<u64>)> {
		let mut gesture = None;
		let scene = |id| show.scenes().iter().position(|s| s.id() == id).ok_or(Rejected::Missing);
		let item = |id| -> anyhow::Result<_> {
			let layer = show.layer_of_item(id).ok_or(Rejected::Missing)?;
			let items = show.items_by_id(layer).ok_or(Rejected::Missing)?;
			let index = items.iter().position(|i| i.id() == id).ok_or(Rejected::Missing)?;
			Ok((show.layer_by_id(layer).ok_or(Rejected::Missing)?, items, index))
		};
		let draft = match self {
			Self::CreateScene(input) => {
				if show.scene(&input.name).is_some() {
					return Err(Rejected::DuplicateScene.into());
				}
				let mut draft = show.draft("Create scene");
				let end = show.scenes().len();
				draft.insert_scene(input.index.unwrap_or(end), Scene::new(input.name))?;
				draft
			}
			Self::DuplicateScene {
				id,
				name: requested_name,
				index,
				gesture: scene_gesture,
			} => {
				gesture = scene_gesture;
				let at = scene(id)?;
				let base = requested_name
					.filter(|name| !name.trim().is_empty())
					.unwrap_or_else(|| format!("{} copy", show.scenes()[at].name));
				let mut name = base.clone();
				let mut suffix = 2u32;
				while show.scene(&name).is_some() {
					name = format!("{base} {suffix}");
					suffix = suffix.saturating_add(1);
				}
				let source = show.scenes()[at].duplicate(name);
				let mut draft = show.draft("Duplicate scene");
				let to = index.unwrap_or(at.saturating_add(1));
				draft.insert_scene(to, source)?;
				draft
			}
			Self::PatchScene(id, patch) => {
				let at = scene(id)?;
				if let Some(name) = patch.name.as_deref()
					&& show.scene(name).is_some_and(|other| other.id() != id)
				{
					return Err(Rejected::DuplicateScene.into());
				}
				let mut draft = show.draft("Update scene");
				if let Some(name) = patch.name {
					draft.rename_scene(at, name)?;
				}
				if let Some(to) = patch.index {
					draft.move_scene(at, to)?;
				}
				draft
			}
			Self::DeleteScene(id) => {
				let mut draft = show.draft("Delete scene");
				draft.remove_scene(scene(id)?)?;
				draft
			}
			Self::AddItem(layer, item, item_index, item_gesture) => {
				gesture = item_gesture;
				let mut draft = show.draft(if layer == LayerId::Top {
					"Add always-on-top item"
				} else {
					"Add scene item"
				});
				let end = show.items_by_id(layer).ok_or(Rejected::Missing)?.len();
				draft.insert_item(
					&show.layer_by_id(layer).ok_or(Rejected::Missing)?,
					item_index.unwrap_or(end),
					item,
				)?;
				draft
			}
			Self::PatchItem(id, patch) => {
				let (layer, items, index) = item(id)?;
				gesture = patch.gesture;
				let mut draft = show.draft("Update item");
				let to = patch.index;
				draft.set_item(&layer, index, patch_item(items[index].clone(), patch))?;
				if let Some(to) = to {
					draft.move_item(&layer, index, to)?;
				}
				draft
			}
			Self::DeleteItem(id) => {
				let (layer, _, index) = item(id)?;
				let mut draft = show.draft("Delete item");
				draft.remove_item(&layer, index)?;
				draft
			}
			Self::PutSource(name, source, source_gesture) => {
				gesture = source_gesture;
				let mut draft = show.draft(format!("Set source `{name}`"));
				match (show.sources().get(&name), source) {
					(Some(Source::Text(_)), Source::Text(text)) => draft.set_text(&name, text)?,
					(_, source) => {
						if !source.has_audio() {
							draft.set_audio(&name, None)?;
						}
						draft.set_source(&name, Some(source))?;
					}
				}
				draft
			}
			Self::DeleteSource(name) => {
				if !show.sources().contains_key(&name) {
					return Err(Rejected::Missing.into());
				}
				let mut draft = show.draft(format!("Delete source `{name}`"));
				draft.remove_source(&name)?;
				draft
			}
			Self::PatchAudio(name, patch) => {
				gesture = patch.gesture;
				if !show.sources().contains_key(&name) {
					return Err(Rejected::Missing.into());
				}
				if patch.heard == Some(false) && patch.muted != Some(true) {
					return Err(Rejected::HeardMuted.into());
				}
				let old = show.audio().get(&name).cloned().unwrap_or_default();
				let mut audio = old;
				if let Some(heard) = patch.heard {
					audio.set_heard(heard);
				}
				if let Some(gain) = patch.gain {
					audio.set_gain(gain).map_err(|_| Rejected::InvalidAudio)?;
				}
				if let Some(muted) = patch.muted {
					audio.set_muted(muted);
				}
				if let Some(pan) = patch.pan {
					audio.set_pan(pan).map_err(|_| Rejected::InvalidAudio)?;
				}
				if let Some(delay) = patch.delay {
					audio
						.set_delay(match delay {
							Delay::Milliseconds(ms) => Duration::from_millis(ms),
							Delay::Text(text) => {
								humantime::parse_duration(&text).map_err(|_| Rejected::InvalidAudio)?
							}
						})
						.map_err(|_| Rejected::InvalidAudio)?;
				}
				let mut draft = show.draft(format!("Set audio for `{name}`"));
				draft.set_audio(&name, Some(audio))?;
				draft
			}
			Self::PatchShow(patch) => {
				let mut draft = show.draft("Update show");
				let canvas = moq_scene::Canvas::new(
					patch.width.unwrap_or(show.canvas().width()),
					patch.height.unwrap_or(show.canvas().height()),
					patch.framerate.unwrap_or(show.canvas().framerate_value()),
				)?;
				draft.set_canvas(canvas)?;
				if let Some(transition) = patch.transition {
					draft.set_transition(transition)?;
				}
				draft
			}
		};
		Ok((draft, gesture))
	}
}

#[cfg(test)]
mod test;
