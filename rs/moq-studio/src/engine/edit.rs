//! Semantic edits are resolved once, on the program thread.
use super::*;
use moq_scene::{Crop, Draft, Filter, Rect, Scene, Shape, Transition};
use serde::Deserialize;

#[derive(Debug)]
pub enum Mutation {
	CreateScene(CreateScene),
	PatchScene(SceneId, ScenePatch),
	DeleteScene(SceneId),
	AddItem(LayerId, Item),
	PatchItem { id: Id, top_only: bool, patch: ItemPatch },
	DeleteItem { id: Id, top_only: bool },
	PutSource(String, Source),
	DeleteSource(String),
	PatchAudio(String, AudioPatch),
	PatchShow(ShowPatch),
}

#[derive(Debug)]
pub enum Rejected {
	Missing,
	Revision,
}
impl std::fmt::Display for Rejected {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(match self {
			Self::Missing => "target not found",
			Self::Revision => "show revision changed",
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
pub struct ScenePatch {
	name: Option<String>,
	index: Option<usize>,
}
#[derive(Debug, Deserialize)]
pub struct CreateScene {
	name: String,
	#[serde(default)]
	index: Option<usize>,
}
#[derive(Debug, Deserialize, Default)]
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
		let scene = |id| show.scenes.iter().position(|s| s.id() == id).ok_or(Rejected::Missing);
		let item = |id, top_only: bool| -> anyhow::Result<_> {
			let layer = show
				.layer_of_item(id)
				.filter(|l| !top_only || *l == LayerId::Top)
				.ok_or(Rejected::Missing)?;
			let items = show.items_by_id(layer).ok_or(Rejected::Missing)?;
			let index = items.iter().position(|i| i.id() == id).ok_or(Rejected::Missing)?;
			Ok((show.layer_by_id(layer).ok_or(Rejected::Missing)?, items, index))
		};
		let draft = match self {
			Self::CreateScene(input) => {
				let mut draft = show.draft("Create scene");
				let end = show.scenes.len();
				draft.insert_scene(input.index.unwrap_or(end).min(end), Scene::new(input.name))?;
				draft
			}
			Self::PatchScene(id, patch) => {
				let at = scene(id)?;
				let mut draft = show.draft("Update scene");
				if let Some(name) = patch.name {
					draft.rename_scene(at, name)?;
				}
				if let Some(to) = patch.index {
					draft.move_scene(at, to.min(show.scenes.len() - 1))?;
				}
				draft
			}
			Self::DeleteScene(id) => {
				let mut draft = show.draft("Delete scene");
				draft.remove_scene(scene(id)?)?;
				draft
			}
			Self::AddItem(layer, item) => {
				let mut draft = show.draft(if layer == LayerId::Top {
					"Add always-on-top item"
				} else {
					"Add scene item"
				});
				let end = show.items_by_id(layer).ok_or(Rejected::Missing)?.len();
				draft.insert_item(&show.layer_by_id(layer).ok_or(Rejected::Missing)?, end, item)?;
				draft
			}
			Self::PatchItem { id, top_only, patch } => {
				let (layer, items, index) = item(id, top_only)?;
				gesture = patch.gesture;
				let mut draft = show.draft("Update item");
				let to = patch.index;
				draft.set_item(&layer, index, patch_item(items[index].clone(), patch))?;
				if let Some(to) = to {
					draft.move_item(&layer, index, to.min(items.len() - 1))?;
				}
				draft
			}
			Self::DeleteItem { id, top_only } => {
				let (layer, _, index) = item(id, top_only)?;
				let mut draft = show.draft("Delete item");
				draft.remove_item(&layer, index)?;
				draft
			}
			Self::PutSource(name, source) => {
				let mut draft = show.draft(format!("Set source `{name}`"));
				match (show.sources.get(&name), source) {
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
				let mut draft = show.draft(format!("Delete source `{name}`"));
				draft.remove_source(&name)?;
				draft
			}
			Self::PatchAudio(name, patch) => {
				gesture = patch.gesture;
				anyhow::ensure!(
					patch.heard != Some(false) || patch.muted == Some(true),
					"clearing heard requires muted=true"
				);
				let old = show.audio.get(&name).cloned().unwrap_or_default();
				let mut audio = old;
				if let Some(heard) = patch.heard {
					audio.set_heard(heard);
				}
				if let Some(gain) = patch.gain {
					audio.set_gain(gain)?;
				}
				if let Some(muted) = patch.muted {
					audio.set_muted(muted);
				}
				if let Some(pan) = patch.pan {
					audio.set_pan(pan)?;
				}
				if let Some(delay) = patch.delay {
					audio.set_delay(match delay {
						Delay::Milliseconds(ms) => Duration::from_millis(ms),
						Delay::Text(text) => humantime::parse_duration(&text)?,
					})?;
				}
				let mut draft = show.draft(format!("Set audio for `{name}`"));
				draft.set_audio(&name, Some(audio))?;
				draft
			}
			Self::PatchShow(patch) => {
				let mut draft = show.draft("Update show");
				let canvas = moq_scene::Canvas::new(
					patch.width.unwrap_or(show.canvas.width()),
					patch.height.unwrap_or(show.canvas.height()),
					patch.framerate.unwrap_or(show.canvas.framerate_value()),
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
