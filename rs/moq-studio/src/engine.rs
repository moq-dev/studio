//! Everything behind the window: the GPU, the sources, the program clock that
//! draws the canvas and mixes the audio, and, while on air ([`air`]), the
//! broadcast it encodes into: the program, at the canvas size and at half of
//! it ([`crate::ladder`]), with optional portrait renditions. Recordings read
//! the program, on air or not.
//!
//! Threads:
//! - **program** draws the off-air stage and program once per canvas frame and hands each
//!   to each rendition's encoder its gate lets encode, scaled to the rendition
//!   and stamped with the program clock.
//! - **audio** advances the audio bus, and with it each audio scene's mix, on
//!   the same clock.
//! - **audio-record** encodes the audio scene recordings hold into the
//!   recording broadcast's own audio while a recording reads it.
//! - While on air, the program audio and each guest's mix-minus return
//!   feed encode on the tokio runtime.
//! - **encode**: one per program rendition, which waits for each program copy
//!   and encodes it. A new canvas size or frame rate starts new renditions.
//! - Recordings write their files on the tokio runtime.
//! - **vcam** waits for each copy of the program and hands it to the camera backend.
//! - **source-***: one per running source, since a capture stream may not
//!   leave the thread that opened it.
//! - **autosave** writes the collection to its scene file once edits to it
//!   settle, and never over an outside edit to the file.
//! - The UI runs on the main thread and edits [`State`] under its lock.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use anyhow::Context;
use bytes::Bytes;
use kio::clock::Instant;
use moq_net::bandwidth;
use moq_scene::publish::{Encoding, Sessions};
use moq_scene::source::{self, Driver, Sources, Status};
use moq_scene::{Canvas, Collection, Compositor, Draft, History, LayerId, Scaler, SceneId};
use moq_video::render::export::{Exporter, Pending, Route};
use tokio::sync::{oneshot::error::TryRecvError, watch};

use crate::autosave::{self, Autosave};
use crate::ladder::{self, Gate, Joins, Step};
use crate::sharing::Encode;
use crate::{health, mix, record};

pub mod air;
mod outputs;

pub use air::{Aired, Destination, OnAir};
pub use outputs::{NoEndpoint, Output};

/// A repaint request from work running outside the window thread.
///
/// The callback is installed by the window once it has an egui context. The
/// visibility flag keeps background work from starting a repaint loop while the
/// window is minimized or fully occluded.
#[derive(Default)]
pub(crate) struct Repaint {
	callback: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
	frame_callback: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
	visible: AtomicBool,
	frame_visible: AtomicBool,
}

impl Repaint {
	pub(crate) fn set_callback(&self, callback: Arc<dyn Fn() + Send + Sync>) {
		*self.callback.lock().unwrap() = Some(callback);
	}

	pub(crate) fn set_visible(&self, visible: bool) {
		self.visible.store(visible, Ordering::Release);
	}

	pub(crate) fn set_frame_callback(&self, callback: Arc<dyn Fn() + Send + Sync>) {
		*self.frame_callback.lock().unwrap() = Some(callback);
	}

	pub(crate) fn set_frame_visible(&self, visible: bool) {
		self.frame_visible.store(visible, Ordering::Release);
	}

	pub(crate) fn request(&self) {
		if !self.visible.load(Ordering::Acquire) {
			return;
		}
		let callback = self.callback.lock().unwrap().clone();
		if let Some(callback) = callback {
			callback();
		}
	}

	pub(crate) fn request_frame(&self) {
		if !self.frame_visible.load(Ordering::Acquire) || !self.visible.load(Ordering::Acquire) {
			return;
		}
		let callback = self.frame_callback.lock().unwrap().clone();
		if let Some(callback) = callback {
			callback();
		}
	}
}

/// The GPU everything shares: sources upload to it, the compositor draws on
/// it, the window presents from it, and the encoder reads the program from it.
#[derive(Clone)]
pub struct Gpu {
	pub instance: wgpu::Instance,
	pub adapter: wgpu::Adapter,
	pub device: wgpu::Device,
	pub queue: wgpu::Queue,
}

impl Gpu {
	/// The platform's native backend, whose frames its encoder reads. Linux
	/// also opens GL, which draws `--headless` where there is no Vulkan driver.
	pub const BACKENDS: wgpu::Backends = if cfg!(windows) {
		wgpu::Backends::DX12
	} else if cfg!(target_os = "macos") {
		wgpu::Backends::METAL
	} else if cfg!(target_os = "linux") {
		wgpu::Backends::VULKAN.union(wgpu::Backends::GL)
	} else {
		wgpu::Backends::VULKAN
	};

	fn adapter_sort_key(info: &wgpu::AdapterInfo) -> (bool, u8) {
		let gl = info.backend == wgpu::Backend::Gl;
		let device_type = match info.device_type {
			wgpu::DeviceType::DiscreteGpu => 0,
			wgpu::DeviceType::IntegratedGpu => 1,
			wgpu::DeviceType::VirtualGpu => 2,
			wgpu::DeviceType::Other => 3,
			wgpu::DeviceType::Cpu => 4,
		};
		(gl, device_type)
	}

	/// Open the best adapter among `backends`.
	pub async fn new(backends: wgpu::Backends) -> anyhow::Result<Self> {
		let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
			backends,
			..wgpu::InstanceDescriptor::new_without_display_handle()
		});
		// Lets a hardware-decoded or captured frame reach the compositor, and the
		// program reach the encoder, without a copy where the driver allows.
		let descriptor = wgpu::DeviceDescriptor {
			label: Some("moq-studio"),
			..Default::default()
		};
		let mut adapters = instance.enumerate_adapters(backends).await;
		adapters.sort_by_key(|adapter| Self::adapter_sort_key(&adapter.get_info()));
		if adapters.is_empty() {
			anyhow::bail!("no GPU adapter for {backends:?}");
		}
		let mut failures = Vec::new();
		for adapter in adapters {
			let info = adapter.get_info();
			match moq_video::render::request_device(&adapter, &descriptor).await {
				Ok((device, queue)) => {
					tracing::info!(adapter = %info.name, backend = %info.backend, "using GPU adapter");
					return Ok(Self {
						instance,
						adapter,
						device,
						queue,
					});
				}
				Err(error) => {
					tracing::warn!(adapter = %info.name, backend = %info.backend, %error, "skipping GPU adapter");
					failures.push(format!("{} ({}) => {error:#}", info.name, info.backend));
				}
			}
		}
		anyhow::bail!("cannot open any GPU adapter: {}", failures.join("; "))
	}

	/// Open wgpu's stub backend for tests that exercise the UI without drawing
	/// pixels. The no-op backend still provides a real adapter, device, queue,
	/// compositor, and egui render state, while requiring no display or driver.
	#[cfg(all(test, not(feature = "capture")))]
	pub async fn noop() -> anyhow::Result<Self> {
		let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
			backends: wgpu::Backends::NOOP,
			backend_options: wgpu::BackendOptions {
				noop: wgpu::NoopBackendOptions {
					enable: true,
					..Default::default()
				},
				..Default::default()
			},
			..wgpu::InstanceDescriptor::new_without_display_handle()
		});
		let adapter = instance
			.request_adapter(&wgpu::RequestAdapterOptions::default())
			.await
			.context("no noop GPU adapter")?;
		let descriptor = wgpu::DeviceDescriptor {
			label: Some("moq-studio-test"),
			..Default::default()
		};
		let (device, queue) = moq_video::render::request_device(&adapter, &descriptor)
			.await
			.context("cannot open the noop GPU")?;
		Ok(Self {
			instance,
			adapter,
			device,
			queue,
		})
	}

	/// egui's renderer on this device, so the window's off-air stage and program
	/// reach the screen without leaving the GPU.
	pub fn egui(&self) -> eframe::egui_wgpu::WgpuConfiguration {
		eframe::egui_wgpu::WgpuConfiguration {
			wgpu_setup: eframe::egui_wgpu::WgpuSetup::Existing(eframe::egui_wgpu::WgpuSetupExisting {
				instance: self.instance.clone(),
				adapter: self.adapter.clone(),
				device: self.device.clone(),
				queue: self.queue.clone(),
			}),
			..Default::default()
		}
	}

	/// A renderer on this device as the window's is, for drawing it
	/// off-screen.
	#[cfg(any(unix, test))]
	pub async fn render_state(&self) -> anyhow::Result<eframe::egui_wgpu::RenderState> {
		Ok(eframe::egui_wgpu::RenderState::create(
			&self.egui(),
			&self.instance,
			None,
			eframe::egui_wgpu::RendererOptions::PREDICTABLE,
		)
		.await?)
	}
}

/// What the UI edits and the program clock draws.
pub struct State {
	/// Changed only through [`commit`](Self::commit) and the history, so every
	/// edit can be undone.
	collection: Collection,
	history: History,
	/// Counts cuts and transitions so tests can detect duplicate takes.
	#[cfg(test)]
	pub takes: u64,
	pub sources: Sources,
	pub compositor: Compositor,
	camera: Option<crate::vcam::Camera>,
	/// Edited since the sources were last synced.
	stale: bool,
	/// For the autosave, which writes the collection once edits settle.
	edits: autosave::Edits,
	/// What became of each scene the edits, undos, and redos since the window
	/// last took them renamed or removed, one map per change as [`renames`]
	/// reads it, so what is saved by a scene's name, a hotkey, follows it.
	renamed: Vec<BTreeMap<String, Option<String>>>,
	/// Sources a view shows stalled for so long, as no camera or broadcast
	/// can be in a view's headless build.
	#[cfg(test)]
	pub stalled: BTreeMap<String, Duration>,
}

impl State {
	/// What has stalled on source `name` at `now`, per [`source::Feed::stalled`].
	pub fn stalled(&self, name: &str, now: Instant) -> Option<source::Stall> {
		#[cfg(test)]
		if let Some(stalled) = self.stalled.get(name) {
			return Some(source::Stall::Picture(*stalled));
		}
		self.sources.get(name)?.stalled(now)
	}

	/// Whether the picture from `name` has stalled at `now`.
	pub fn picture_stalled(&self, name: &str, now: Instant) -> bool {
		matches!(self.stalled(name, now), Some(source::Stall::Picture(_)))
	}

	/// How the program's virtual camera is doing, if enabled.
	pub fn camera(&self) -> Option<crate::vcam::Status> {
		self.camera.as_ref().map(crate::vcam::Camera::status)
	}

	pub fn collection(&self) -> &Collection {
		&self.collection
	}

	pub fn history(&self) -> &History {
		&self.history
	}

	/// Apply `draft` and record it in the history; the sources follow it on
	/// the next frame, and the files shortly after. `gesture` names the
	/// interaction that made it, so the steps of one drag undo together.
	pub fn commit(&mut self, draft: Draft, gesture: Option<u64>) -> anyhow::Result<()> {
		let edit = draft.finish()?;
		let mut collection = self.collection.clone();
		collection.apply(&edit)?;
		let renames = renames(&self.collection, &collection);
		self.adopt(collection, [renames])?;
		self.history.record(edit, gesture);
		self.edited();
		Ok(())
	}

	/// Apply `draft`, a change the user did not make, such as a guest joining,
	/// without recording it: it is not undone, and drops nothing that could be
	/// redone. See [`History::apply_outside`] for what it may change.
	pub fn apply_outside(&mut self, draft: Draft) -> anyhow::Result<()> {
		let edit = draft.finish()?;
		self.history.apply_outside(&mut self.collection, &edit)?;
		self.edited();
		Ok(())
	}

	/// Undo the newest edit, returning its label, or `None` with none left.
	pub fn undo(&mut self) -> anyhow::Result<Option<String>> {
		let Some(position) = self.history.position().checked_sub(1) else {
			return Ok(None);
		};
		let label = self.label(position);
		self.seek(position)?;
		Ok(label)
	}

	/// Redo the oldest undone edit, returning its label, or `None` with none left.
	pub fn redo(&mut self) -> anyhow::Result<Option<String>> {
		let position = self.history.position();
		let Some(label) = self.label(position) else {
			return Ok(None);
		};
		self.seek(position + 1)?;
		Ok(Some(label))
	}

	fn label(&self, index: usize) -> Option<String> {
		self.history.entries().nth(index).map(|edit| edit.label.clone())
	}

	/// Undo or redo to just after the history's `position`th entry.
	pub fn seek(&mut self, position: usize) -> anyhow::Result<()> {
		let mut history = self.history.clone();
		let mut collection = self.collection.clone();
		let renamed = seek(&mut history, &mut collection, position)?;
		self.adopt(collection, renamed)?;
		self.history = history;
		self.edited();
		Ok(())
	}

	/// Make `collection` the one drawn, once the compositor fits its canvas,
	/// by the changes that made `renames`, oldest first. Any scene it lacks is
	/// dropped from off-air and program. Refuse one that lacks a scene on air.
	fn adopt(
		&mut self,
		collection: Collection,
		renames: impl IntoIterator<Item = BTreeMap<String, Option<String>>>,
	) -> anyhow::Result<()> {
		keep_on_air(self.compositor.on_air(), &self.collection, &collection)?;
		self.compositor.fit(&collection)?;
		self.compositor.retain(&collection);
		self.collection = collection;
		self.renamed
			.extend(renames.into_iter().filter(|renames| !renames.is_empty()));
		Ok(())
	}

	/// The scene renames and removals since the last call, oldest first.
	pub fn take_renames(&mut self) -> Vec<BTreeMap<String, Option<String>>> {
		std::mem::take(&mut self.renamed)
	}

	/// What the renames not yet taken call `scene` now, or `None` if one
	/// removed it.
	fn follow(&self, scene: &str) -> Option<String> {
		let mut scene = scene.to_string();
		for renames in &self.renamed {
			match renames.get(&scene) {
				Some(Some(to)) => scene = to.clone(),
				Some(None) => return None,
				None => {}
			}
		}
		Some(scene)
	}

	/// The sources whose pictures program draws: those the
	/// scenes on air, including one leaving in a transition, and the top layer
	/// [`place`](Self::placed).
	fn on_program(&self) -> BTreeSet<String> {
		self.placed(self.compositor.on_air().map(LayerId::Scene).chain([LayerId::Top]))
	}

	/// A scene drawn beside program, off air, and the sources whose pictures it
	/// places.
	fn beside(&self) -> Vec<(SceneId, BTreeSet<String>)> {
		let on_air: Vec<SceneId> = self.compositor.on_air().collect();
		let scenes = self.compositor.live().filter(|scene| !on_air.contains(scene));
		scenes
			.map(|scene| (scene, self.placed([LayerId::Scene(scene)])))
			.collect()
	}

	/// The sources whose pictures `layers` place, including nested scenes.
	fn placed(&self, layers: impl IntoIterator<Item = LayerId>) -> BTreeSet<String> {
		let items = layers.into_iter().flat_map(|layer| self.drawn(layer));
		items.map(|item| item.source.clone()).collect()
	}

	/// The visible items `layer` draws where viewers see it, through the
	/// scenes they draw: in each picture the show goes out in for a scene on
	/// air or the top layer, and in the landscape one alone for a scene drawn
	/// beside program.
	fn drawn(&self, layer: LayerId) -> Vec<&moq_scene::Item> {
		let on_air = match layer {
			LayerId::Scene(scene) => self.compositor.on_air().any(|on| on == scene),
			LayerId::Top => true,
		};
		let formats = moq_scene::Format::ALL.into_iter();
		let formats = formats.filter(|format| on_air || *format == moq_scene::Format::Landscape);
		formats
			.flat_map(|format| self.collection.drawn([layer], format))
			.collect()
	}

	/// Put `scene` on program at once; see [`Compositor::cut`].
	pub fn cut(&mut self, scene: Option<SceneId>) -> anyhow::Result<()> {
		self.compositor.cut(&self.collection, scene)?;
		#[cfg(test)]
		{
			self.takes += 1;
		}
		Ok(())
	}

	/// Finish a transition under way where it is going, the scene on program
	/// staying as it is.
	pub fn end_transition(&mut self) {
		self.compositor.end_transition();
	}

	/// Take `scene` to program by `transition`, starting at `now`; see
	/// [`Compositor::transition`].
	pub fn transition(
		&mut self,
		scene: Option<SceneId>,
		transition: moq_scene::Transition,
		now: Instant,
	) -> anyhow::Result<()> {
		self.compositor.transition(&self.collection, scene, transition, now)?;
		#[cfg(test)]
		{
			self.takes += 1;
		}
		Ok(())
	}

	/// Take `scene` on program by the show's transition, as its pad or hotkey
	/// does. The scene on program stays as it is. Either way, no scene is left
	/// open [off air](Self::off_air).
	///
	/// Refused, changing nothing, unless the scene can go on program, as
	/// [`Collection::takes`] says.
	pub fn take(&mut self, scene: SceneId, now: Instant) -> anyhow::Result<()> {
		if self.compositor.program_scene() == Some(scene) {
			self.back_to_live();
			return Ok(());
		}
		self.collection.takes(scene)?;
		let transition = self.collection.transition.clone();
		self.transition(Some(scene), transition, now)
	}

	/// The scene open for editing off air, if one is.
	pub fn off_air(&self) -> Option<SceneId> {
		self.compositor.off_air()
	}

	/// Open `scene` for editing off air, even one that cannot go on program.
	/// The scene on program is never open off air: opening it goes
	/// [back to live](Self::back_to_live).
	pub fn open_off_air(&mut self, scene: SceneId) -> anyhow::Result<()> {
		anyhow::ensure!(self.collection.scene_by_id(scene).is_some(), "the scene is gone");
		self.compositor.set_off_air(Some(scene));
		Ok(())
	}

	/// Why viewers see `scene`, which is not on program, if they do, so an
	/// edit to it off air reaches them: it is leaving program in a transition,
	/// drawn through a scene source by a scene they see or by an always-on-top
	/// layer.
	pub fn seen(&self, scene: SceneId) -> Option<String> {
		let collection = &self.collection;
		let program = self.compositor.program_scene();
		if self.compositor.on_air().any(|on| on == scene) && program != Some(scene) {
			return Some("it is leaving program in a transition".into());
		}
		if self.compositor.live().any(|drawn| drawn == scene) {
			return Some("it is shown beside program".into());
		}
		let name = &collection.scene_by_id(scene)?.name;
		let shows = |item: &moq_scene::Item| collection.nested(&item.source) == Some(name.as_str());
		let roots = self.compositor.live().map(LayerId::Scene).chain([LayerId::Top]);
		for root in roots {
			if self.drawn(root).into_iter().any(shows) {
				return Some(match collection.layer_by_id(root)?.scene {
					Some(root) => format!("`{root}` shows it"),
					None => "an always-on-top layer shows it".into(),
				});
			}
		}
		None
	}

	/// Leave no scene open off air, back to editing the one on program.
	pub fn back_to_live(&mut self) {
		self.compositor.set_off_air(None);
	}

	/// The scene a saved name, such as a hotkey's, calls `scene`, following
	/// any rename the window has yet to move a key through.
	pub fn named(&self, scene: &str) -> anyhow::Result<SceneId> {
		self.follow(scene)
			.and_then(|scene| self.collection.scene_id(&scene))
			.with_context(|| format!("no scene is called `{scene}`"))
	}

	/// The panic key: mute every microphone and every guest of `rooms`, hide
	/// every item of the top layer, in one edit undo takes back, and cut at
	/// once to the scene the show marks safe, if it marks one. Says what it
	/// did, or fails saying what it did before it failed.
	pub fn panic(&mut self, rooms: &[moq_net::Path]) -> anyhow::Result<String> {
		let mut done = Vec::new();
		let (draft, muted, hidden) = silence(&self.collection, rooms)?;
		let named = |names: &[String]| {
			names
				.iter()
				.map(|name| format!("`{name}`"))
				.collect::<Vec<_>>()
				.join(", ")
		};
		match muted.is_empty() {
			true => done.push("no microphone or guest was on".to_string()),
			false => done.push(format!("muted {}", named(&muted))),
		}
		match hidden.is_empty() {
			true => done.push("no always-on-top layer was shown".to_string()),
			false => done.push(format!("hid {} from the always-on-top layers", named(&hidden))),
		}
		if !muted.is_empty() || !hidden.is_empty() {
			self.commit(draft, None)?;
		}
		let safe = self.collection.safe().map(|scene| (scene.id, scene.name.clone()));
		match safe {
			None => done.push("no scene is marked safe to cut to".into()),
			// A transition bringing it in still shows what it leaves, so that
			// cuts too.
			Some((safe, name)) if self.compositor.program_scene() == Some(safe) && !self.compositor.transitioning() => {
				done.push(format!("`{name}` is on program"));
			}
			Some((safe, name)) => {
				if let Err(err) = self.cut(Some(safe)) {
					anyhow::bail!("{}, but cannot cut to `{name}`: {err:#}", done.join(", "));
				}
				done.push(format!("cut to `{name}`"));
			}
		}
		Ok(done.join(", and "))
	}

	/// Restart the source called `name`, as an edit would, such as to reload a
	/// web page.
	pub fn restart(&mut self, name: &str) {
		self.sources.restart(name);
		self.stale = true;
	}

	/// After any change to the collection, which the autosave writes once it
	/// settles.
	fn edited(&mut self) {
		self.stale = true;
		self.edits.record();
	}
}

/// The edit panic makes: it mutes every microphone `collection` has, and
/// every source playing a guest of one of `rooms`, that is not muted, and hides every
/// visible item of the top layer, whatever it shows. Also the sources it
/// mutes, and the sources it hides, each once. Other broadcasts and media stay
/// on. The edit is empty when there is nothing to do.
fn silence(
	collection: &Collection,
	rooms: &[moq_net::Path],
) -> Result<(Draft, Vec<String>, Vec<String>), moq_scene::Error> {
	let voice = |source: &moq_scene::Source| {
		matches!(source, moq_scene::Source::Microphone { .. })
			|| rooms.iter().any(|room| crate::guests::plays_guest(room, source))
	};
	let muted: Vec<String> = collection
		.sources
		.iter()
		.filter(|(_, source)| voice(source))
		.map(|(name, _)| name)
		.filter(|name| !collection.audio.get(*name).is_some_and(|audio| audio.muted))
		.cloned()
		.collect();
	let mut draft = collection.draft("Panic: mute every microphone and guest, hide the always-on-top layers");
	for name in &muted {
		let audio = collection.audio.get(name).cloned().unwrap_or_default();
		draft.set_audio(name, Some(moq_scene::Audio { muted: true, ..audio }))?;
	}
	let mut hidden: Vec<String> = Vec::new();
	let top = moq_scene::Layer::top();
	for (index, item) in collection.top.iter().enumerate().filter(|(_, item)| item.visible) {
		draft.set_item(
			&top,
			index,
			moq_scene::Item {
				visible: false,
				..item.clone()
			},
		)?;
		if !hidden.contains(&item.source) {
			hidden.push(item.source.clone());
		}
	}
	Ok((draft, muted, hidden))
}

/// Refuse to go from the collection `before` to `after` where that lacks a
/// scene `on_air` program draws, so a slip cannot put black on air.
fn keep_on_air(
	on_air: impl IntoIterator<Item = SceneId>,
	before: &Collection,
	after: &Collection,
) -> anyhow::Result<()> {
	for scene in on_air {
		if after.scene_by_id(scene).is_none() {
			let was = before.scene_by_id(scene).map_or("the scene", |scene| &scene.name);
			anyhow::bail!("`{was}` is on air; cut to another scene before removing it");
		}
	}
	Ok(())
}

/// Take `collection` to just after `history`'s `position`th entry, and the
/// [`renames`] of each entry undone or redone on the way: one at a time, so a
/// name follows its scene to one it was removed at, and back.
pub(crate) fn seek(
	history: &mut History,
	collection: &mut Collection,
	position: usize,
) -> Result<Vec<BTreeMap<String, Option<String>>>, moq_scene::Error> {
	let mut made = Vec::new();
	while history.position() != position {
		let before = collection.clone();
		let next = match history.position() < position {
			true => history.position() + 1,
			false => history.position() - 1,
		};
		history.seek(collection, next)?;
		made.push(renames(&before, collection));
	}
	Ok(made)
}

/// What became of each scene called something else in `after` than in
/// `before`, by the name it had: the name it has, or `None` once removed.
pub(crate) fn renames(before: &Collection, after: &Collection) -> BTreeMap<String, Option<String>> {
	let now = |scene: &moq_scene::Scene| after.scene_by_id(scene.id).map(|scene| scene.name.clone());
	let scenes = before.scenes.iter().map(|scene| (&scene.name, now(scene)));
	scenes
		.filter(|(was, now)| now.as_ref() != Some(was))
		.map(|(was, now)| (was.clone(), now))
		.collect()
}

/// How the output is doing, for the stream panel.
#[derive(Default)]
pub struct Stats {
	/// Program frames drawn.
	pub rendered: AtomicU64,
	/// The program video.
	pub video: Arc<VideoStats>,
	/// The recording's own video of the program.
	pub recording: Arc<VideoStats>,
	/// Whether a live relay currently has a viewer of the shared full-size track.
	pub live_watched: AtomicBool,
	/// The portrait picture's renditions in the program's broadcast, while on
	/// air and the show goes out in both.
	portrait: Mutex<Option<Arc<VideoStats>>>,
	/// The video encoders open for program, recording and local sources.
	pub sessions: Sessions,
	/// Each program track's share of the connection's bandwidth, by name.
	grants: Mutex<BTreeMap<String, bandwidth::Consumer>>,
	/// Why the audio stopped, if it did.
	audio_error: Mutex<Option<String>>,
	/// Why the recording's audio stopped, if it did, which leaves the published
	/// audio running.
	recording_audio_error: Mutex<Option<String>>,
	/// Why the compositor failed to draw the program, until a later draw works.
	render_error: Mutex<Option<String>>,
}

/// How the program or recording video is doing.
#[derive(Default)]
pub struct VideoStats {
	/// What each of its video encoders costs: a published video's full size
	/// and half size, the recording's, or a destination's.
	pub renditions: [Load; 4],
	/// Whether the encoder reads the program on the GPU, rather than each frame
	/// being read back to the CPU.
	pub zero_copy: AtomicBool,
	/// Whether anyone subscribes to any of the video's renditions: a viewer
	/// through the relay, or a recording.
	pub watched: AtomicBool,
	/// Whether the program is handed to the canvas size's encoder now: not
	/// while on demand and unwatched, nor while a new rendition opens, nor
	/// while the grant cannot fund it.
	pub encoding: AtomicBool,
	/// How many sizes the video has now: the canvas size, and the half size
	/// unless the canvas is too small or its encoder refused it.
	pub sizes: std::sync::atomic::AtomicUsize,
	/// The encoder backend, once the current rendition opened one.
	encoder: Mutex<EncoderName>,
	/// Why the video stopped, if it did, until a new rendition starts.
	error: Mutex<Option<String>>,
	/// A new portrait encoder after a restart counts its frames afresh.
	generation: Generation,
}

/// A number no other [`VideoStats`] has.
struct Generation(u64);

impl Default for Generation {
	fn default() -> Self {
		static NEXT: AtomicU64 = AtomicU64::new(0);
		Self(NEXT.fetch_add(1, Ordering::Relaxed))
	}
}

/// What one of the program's renditions costs.
#[derive(Default)]
pub struct Load {
	/// Program frames handed to its encoder.
	pub copied: AtomicU64,
	/// Microseconds the last one waited on the GPU, and on a readback converted
	/// pixels.
	pub copy_us: AtomicU64,
	/// Program frames read back to the CPU for its encoder.
	pub read_back: AtomicU64,
	/// Program frames not encoded because its encoder still held every copy.
	pub dropped: AtomicU64,
	/// Program frames encoded.
	pub encoded: AtomicU64,
	/// Microseconds the last encode took.
	pub encode_us: AtomicU64,
	/// Why this encoder stopped, or could not start, while the canvas size
	/// carries on, until the next canvas. The canvas size's own failure stops
	/// the video, which [`VideoStats::error`] reports.
	error: Mutex<Option<String>>,
}

impl Load {
	/// Why this encoder stopped, if it did; see [`Load::error`].
	pub fn error(&self) -> Option<String> {
		self.error.lock().unwrap().clone()
	}

	fn fail(&self, err: impl std::fmt::Display) {
		tracing::warn!(%err, "a program rendition stopped");
		*self.error.lock().unwrap() = Some(err.to_string());
	}
}

/// The encoder backend the current rendition opened, if it has.
#[derive(Default)]
struct EncoderName {
	/// Counts the renditions, so one a resize retired while its encoder was
	/// still opening cannot report that encoder afterwards.
	rendition: u64,
	name: Option<String>,
}

impl VideoStats {
	/// The encoder backend, once the current rendition opened one.
	pub fn encoder(&self) -> Option<String> {
		self.encoder.lock().unwrap().name.clone()
	}

	/// The number of the current rendition, which its encode thread reports
	/// its encoder under.
	fn rendition(&self) -> u64 {
		self.encoder.lock().unwrap().rendition
	}

	/// Retire the current rendition, so its encoder is no longer reported, even
	/// one that opens afterwards.
	fn retire_encoder(&self) {
		let mut encoder = self.encoder.lock().unwrap();
		encoder.rendition += 1;
		encoder.name = None;
	}

	/// Report `name` as the encoder, unless `rendition` was retired.
	fn opened_encoder(&self, rendition: u64, name: &str) {
		let mut encoder = self.encoder.lock().unwrap();
		if encoder.rendition == rendition {
			encoder.name = Some(name.to_string());
		}
	}

	/// Why the video stopped, if it did.
	pub fn error(&self) -> Option<String> {
		self.error.lock().unwrap().clone()
	}

	fn fail(&self, err: impl std::fmt::Display) {
		tracing::error!(%err, "video stopped");
		*self.error.lock().unwrap() = Some(format!("video: {err}"));
	}
}

impl Stats {
	/// Record a compositor failure for the next health sample.
	fn render_failed(&self, err: impl std::fmt::Display) {
		*self.render_error.lock().unwrap() = Some(err.to_string());
	}

	/// Clear a compositor failure after a successful draw.
	fn render_succeeded(&self) {
		*self.render_error.lock().unwrap() = None;
	}

	/// Why the compositor failed to draw, if it did.
	fn render_error(&self) -> Option<String> {
		self.render_error.lock().unwrap().clone()
	}

	/// Each published track's share of the connection's bandwidth now, by name:
	/// `None` while the connection has no estimate.
	pub fn grants(&self) -> BTreeMap<String, Option<bandwidth::Rate>> {
		let grants = self.grants.lock().unwrap();
		grants
			.iter()
			.map(|(name, grant)| (name.clone(), grant.peek()))
			.collect()
	}

	/// The portrait picture's renditions, while on air and the show goes out
	/// in both.
	pub fn portrait(&self) -> Option<Arc<VideoStats>> {
		self.portrait.lock().unwrap().clone()
	}

	/// Why the program's output stopped, if it did.
	pub fn error(&self) -> Option<String> {
		let video = self.video.error();
		let audio = self.audio_error.lock().unwrap().clone();
		match (video, audio) {
			(Some(video), Some(audio)) => Some(format!("{video}; {audio}")),
			(video, audio) => video.or(audio),
		}
	}

	/// The recording's audio encoder failed, which stops what recordings hold but
	/// not the published program.
	fn fail_recording_audio(&self, err: impl std::fmt::Display) {
		tracing::error!(%err, "the recording's audio stopped");
		*self.recording_audio_error.lock().unwrap() = Some(format!("{err}"));
	}

	/// Why the recording's audio stopped, if it did.
	pub fn recording_audio_error(&self) -> Option<String> {
		self.recording_audio_error.lock().unwrap().clone()
	}

	fn fail_audio(&self, err: impl std::fmt::Display) {
		tracing::error!(%err, "audio stopped");
		*self.audio_error.lock().unwrap() = Some(format!("audio: {err}"));
	}
}

/// A relay the program is published to.
#[derive(Clone)]
pub struct Relay {
	pub client: moq_tokio::Client,
	pub url: url::Url,
}

/// What the program's broadcasts share for as long as the engine runs, on air
/// or not: the clock and the recording's own broadcast.
pub struct Program {
	/// The clock shared by the live and recording catalogs.
	clock: moq_mux::Clock,
	/// Where the program clock started on [`clock`](Self::clock).
	epoch: Duration,
	/// What a recording reads the program from, on the same clock.
	recording: moq_net::origin::Route,
	/// The recording broadcast's catalog, held for as long as the engine runs,
	/// so a recording still reading as the studio stops reads it to its end.
	recorded: moq_scene::publish::Catalog,
	/// The private program video line. Its canvas encoder can publish an
	/// attached copy to a live relay without opening another encoder session.
	recording_video: Renditions,
	/// The origin the studio's own broadcasts are read through, which no relay
	/// connection carries.
	local: moq_net::origin::Producer,
}

impl Program {
	/// Finish the recording's catalog, once every track it lists has ended, so
	/// a recording reading it reaches its end rather than a cut.
	fn finish(&self) {
		// Fails only once the catalog failed, which ended its tracks already.
		let _ = self.recorded.clone().finish();
	}
}

/// The running studio.
pub struct Engine {
	/// For opening the virtual camera, which reads the program back from it.
	gpu: Gpu,
	pub state: Mutex<State>,
	pub autosave: Autosave,
	pub stats: Arc<Stats>,
	/// The window wakeup, shared with background workers.
	pub(crate) repaint: Arc<Repaint>,
	/// How the stream is delivered, graded every [`health::INTERVAL`].
	pub health: Mutex<health::Report>,
	/// What grades it: the stream on air's delivery, or only the studio's
	/// own work while off air.
	sampler: Mutex<health::Sampler>,
	/// The audio scene the program audio carries, as the collection picks it.
	program_audio: mix::Pick,
	/// The audio scene recordings hold, as the collection picks it.
	recorded_audio: mix::Pick,
	/// Whether the live and recording audio scenes currently match.
	audio_match: tokio::sync::watch::Sender<bool>,
	/// Plays an audio scene to the speakers while the creator listens.
	monitor: Mutex<Option<mix::Monitor>>,
	/// The stream, while on air, going live, or ending.
	air: Mutex<air::Slot>,
	/// The last stream to go off air.
	aired: Mutex<Option<air::Aired>>,
	/// Whether the program is on air, for the window and for quitting, which
	/// waits out a stream going live or ending.
	on_air: tokio::sync::watch::Sender<OnAir>,
	/// What the program clock takes from going live and gives back on ending.
	handoff: Mutex<air::Handoff>,
	/// The program's broadcast on air, which guests' return feeds show.
	on_air_program: tokio::sync::watch::Sender<Option<moq_net::broadcast::Consumer>>,
	/// Records the program.
	pub recorder: record::Recorder,
	/// The room guests join, while the show has one, and what follows it.
	room: Mutex<Option<Joined>>,
	/// The path of every room followed this run, so the panic key still mutes
	/// a guest added from a room left since.
	rooms: Mutex<Vec<moq_net::Path>>,
	/// Each guest's return feed, once the studio's session in the room dials.
	feeds: Mutex<Option<crate::feed::Feeds>>,
	/// What the program's broadcasts share, on air or not.
	pub program: Program,
	/// Where broadcast sources and guests arrive from the
	/// relays the studio [watches](Self::watch), open even while none is.
	subscribe: moq_net::origin::Producer,
	/// A session to each relay set for the show, which only subscribes, so
	/// broadcast sources and guests are seen off air too.
	watching: Mutex<Vec<air::Watch>>,
	/// Set by [`stop`](Self::stop), which ends the program clock and the tasks
	/// that run only for as long as the engine does.
	stopped: tokio::sync::watch::Sender<bool>,
	/// Told each stage a go-live comes to, so a test can stop the studio there.
	#[cfg(test)]
	lifting: Mutex<Option<air::Lifting>>,
	/// The program clock's and the audio's threads, which [`stop`](Self::stop)
	/// waits on.
	threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
	/// Also used by edits and source drivers that can share the runtime.
	runtime: tokio::runtime::Handle,
	/// Each source thread's end, which [`close`](Self::close) waits on.
	running: Mutex<Vec<tokio::sync::oneshot::Receiver<()>>>,
	/// Never sent: its receivers see it close once the engine drops, which
	/// [`release`](Self::release) waits on. Last, so every other field, the
	/// GPU device among them, has dropped first.
	dropped: tokio::sync::watch::Sender<()>,
}

/// The audio the program publishes.
pub const AUDIO_BITRATE: moq_net::bandwidth::Rate = moq_net::bandwidth::Rate::from_kbps(128);

/// How often the audio thread advances the bus. Short enough that a block is never
/// close to the bus's buffering, long enough to cost nothing.
pub(crate) const AUDIO_PERIOD: Duration = Duration::from_millis(10);

/// Limit each mix buffer to one period, even after a delayed clock tick.
const MAX_ADVANCE_STEP: Duration = AUDIO_PERIOD;

/// Keep a whole burst within the audio reader's history before skipping it.
const MAX_CATCHUP: Duration = Duration::from_millis(200);

/// Count samples from the program clock's start, so rounding never accumulates.
fn advance_audio(mixer: &mut source::Mixer, elapsed: Duration, rate: u32) {
	let samples = |time: Duration| {
		u64::try_from(time.as_nanos() * u128::from(rate) / 1_000_000_000).expect("audio clock exceeds the bus position")
	};
	let due = samples(elapsed);
	let mut frames = due.saturating_sub(mixer.position());
	if frames > samples(MAX_CATCHUP) {
		mixer.skip(frames);
		tracing::warn!(
			frames,
			duration_ms = u128::from(frames) * 1_000 / u128::from(rate),
			"skipped audio after a clock jump"
		);
		return;
	}

	let limit = samples(MAX_ADVANCE_STEP).max(1);
	while frames > 0 {
		let step = frames.min(limit);
		mixer.advance(step as usize);
		frames -= step;
	}
}

/// The longest [`Engine::close`] waits for the sources to stop and the relays
/// to drain, so a source or relay that never answers cannot hold up quitting.
/// Each relay session bounds its own drain at about a second.
pub(crate) const CLOSE: Duration = Duration::from_secs(3);

/// The longest [`Engine::close`] then waits for the watching sessions to
/// close: about what each bounds its own close at.
const UNWATCH: Duration = Duration::from_secs(1);

/// Everything starting the engine takes besides the scene file.
#[derive(Clone)]
pub struct Launch {
	pub gpu: Gpu,
	/// The directory recordings are saved in.
	pub recordings: PathBuf,
	/// Where the video encoders count the encode sessions they hold.
	pub sessions: Sessions,
	/// Whether this engine owns a native window that should be excluded from
	/// its own display captures.
	pub windowed: bool,
}

/// The room the engine follows, until dropped: the guests who join it, their
/// renewals, and who has a return feed.
struct Joined {
	room: Arc<crate::guests::Room>,
	tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Joined {
	fn drop(&mut self) {
		for task in &self.tasks {
			task.abort();
		}
	}
}

impl Engine {
	/// Open `collection` on `launch.gpu`, start the program clock and the
	/// collection's sources, and save it to `autosave`'s file as it changes,
	/// starting at once. Recordings go into
	/// `launch.recordings`. Guests join once the engine [joins](Self::join) a
	/// room. Nothing is published until the studio [goes live](Self::go_live).
	///
	/// Call inside the tokio runtime that serves the relay connections.
	pub async fn start(launch: Launch, autosave: Autosave, collection: Collection) -> anyhow::Result<Arc<Self>> {
		let Launch {
			gpu,
			recordings,
			sessions,
			windowed,
		} = launch;
		let (bus, driver) = moq_audio::bus::Bus::new(Default::default())?;
		let subscribe = moq_tokio::origin::spawn();
		let sources = subscribe.consume();
		let stats = Arc::new(Stats {
			sessions,
			..Default::default()
		});

		// The program clock's start, from which the audio clock advances the
		// bus too, so the sources place their sound on it.
		let start = Instant::now();
		let (program, publish) = publish(&gpu, &stats, start).await?;
		// Nothing in either local broadcast refers to another.
		let local = |broadcast: moq_net::broadcast::Consumer| moq_mux::Source::new(program.local.consume(), broadcast);
		let inputs = record::Inputs {
			program: local(program.recording.broadcast().consume()),
			video_failed: publish.recording.video_failed.consume(),
		};
		let recorder = record::Recorder::new(inputs, &recordings, autosave.path())?;

		// Absolute, so a copied image names the same file in another collection.
		let dir = autosave.path().parent().filter(|dir| !dir.as_os_str().is_empty());
		let dir = std::path::absolute(dir.unwrap_or(Path::new(".")))?;
		let (mixer, mixed) = source::Mixer::new(driver, start);
		let mut sources = Sources::new(source::Context {
			bus: bus.clone(),
			mixed,
			origin: sources,
			dir,
			output: moq_video::render::output(&gpu.device),
			browser: browser(&gpu)?,
			grants: grants(autosave.path())?,
		});
		sources.set_display_exclude_self(cfg!(target_os = "macos") && windowed);
		let mut compositor = Compositor::new(&gpu.device, &gpu.queue, collection.canvas)?;
		compositor.fit(&collection)?;
		// The first scene that can go on program starts there.
		let first = collection
			.scenes
			.iter()
			.find(|scene| collection.takes(scene.id).is_ok());
		compositor.cut(&collection, first.map(|scene| scene.id))?;

		let epoch = program.epoch;
		let engine = Arc::new(Self {
			gpu,
			state: Mutex::new(State {
				collection,
				history: History::new(),
				#[cfg(test)]
				takes: 0,
				sources,
				compositor,
				camera: None,
				stale: false,
				edits: autosave.edits(),
				renamed: Vec::new(),
				#[cfg(test)]
				stalled: BTreeMap::new(),
			}),
			autosave,
			stats,
			repaint: Arc::new(Repaint::default()),
			health: Mutex::default(),
			sampler: Mutex::new(health::Sampler::new(None)),
			program_audio: mix::Pick::default(),
			recorded_audio: mix::Pick::default(),
			audio_match: tokio::sync::watch::Sender::new(false),
			monitor: Mutex::default(),
			air: Mutex::new(air::Slot::Off),
			aired: Mutex::default(),
			on_air: tokio::sync::watch::Sender::new(OnAir::Off),
			handoff: Mutex::default(),
			on_air_program: tokio::sync::watch::Sender::new(None),
			recorder,
			room: Mutex::default(),
			rooms: Mutex::default(),
			feeds: Mutex::default(),
			program,
			subscribe,
			watching: Mutex::default(),
			stopped: tokio::sync::watch::Sender::new(false),
			#[cfg(test)]
			lifting: Mutex::default(),
			threads: Mutex::default(),
			runtime: tokio::runtime::Handle::current(),
			running: Mutex::default(),
			dropped: tokio::sync::watch::Sender::new(()),
		});
		let Publish {
			recording,
			recorded_audio,
		} = publish;

		// Probed now, so a scene a recording cannot encode says so before
		// anyone records it, and opened before the program clock starts the
		// sources. It opens its session only once recorded.
		let recorded = engine.state.lock().unwrap().collection().canvas;
		let recording = Line::open(recording, recorded).await;
		// Each worker holds the engine, so one that cannot start stops those
		// already running, which would otherwise keep this engine and its
		// publication alive beside a retry's.
		let starting = Starting(Some(engine.clone()));
		// The audio clock first, so the bus keeps up with the program clock by
		// the time the sources start, whose sound otherwise waits for it.
		let mix = engine.clone();
		let config = bus.config().clone();
		let rate = config.sample_rate;
		let thread = clocked("audio".into(), async move || mix.run_audio(start, config, mixer).await)?;
		engine.threads.lock().unwrap().push(thread);
		// Before the program thread, so whoever holds the engine finds every
		// source running, however late that thread first runs.
		engine.sync(&mut engine.state.lock().unwrap());
		let program = engine.clone();
		let thread = clocked("program".into(), async move || {
			program.run_program(start, epoch, recording).await
		})?;
		engine.threads.lock().unwrap().push(thread);
		// On its own thread, so an encoder that falls behind skips its own
		// audio rather than holding up the bus.
		let encode = engine.clone();
		let follow = engine.recorded_audio.follow();
		let thread = clocked("audio-record".into(), async move || {
			encode.encode_audio(epoch, rate, follow, recorded_audio).await
		})?;
		engine.threads.lock().unwrap().push(thread);
		let save = engine.clone();
		let mut stopped = engine.stopped.subscribe();
		let thread = clocked("autosave".into(), async move || {
			tokio::select! {
				() = save.autosave.run(|| save.scene_file()) => {}
				// Its last write is the one quitting makes.
				_ = stopped.wait_for(|stopped| *stopped) => {}
			}
		})?;
		engine.threads.lock().unwrap().push(thread);
		starting.started();
		engine.until_stopped(engine.clone().grade());

		Ok(engine)
	}

	/// The room guests join, while the engine follows one.
	pub fn room(&self) -> Option<Arc<crate::guests::Room>> {
		let joined = self.room.lock().unwrap();
		joined.as_ref().map(|joined| joined.room.clone())
	}

	/// The path of every room followed this run, the one followed now
	/// included, and of every room [remembered](Self::remember_room).
	pub fn rooms(&self) -> Vec<moq_net::Path> {
		self.rooms.lock().unwrap().clone()
	}

	/// Keep `room` among the [rooms](Self::rooms) Panic mutes the guests of,
	/// as one the settings named, even if it could not be joined: a guest of
	/// it already in a scene may still play through the relays followed.
	pub fn remember_room(&self, room: &moq_net::Path) {
		let mut rooms = self.rooms.lock().unwrap();
		if !rooms.contains(room) {
			rooms.push(room.clone());
		}
	}

	/// Follow `joining`'s room in place of the one followed now, if any:
	/// add each guest who joins it as a source, renew their tokens through its
	/// session, and give each a return feed. `None` leaves the room. Guests
	/// already added stay sources, and a guest of the room left keeps their
	/// link until it expires, unrenewed.
	///
	/// Call inside the tokio runtime that serves the relay connections.
	pub fn join(self: &Arc<Self>, joining: Option<crate::guests::Joining>) -> anyhow::Result<()> {
		// Held throughout, as `close` takes it once `stop` has run, so a join
		// racing a close either ends before it, and is left, or finds the
		// engine stopped.
		let mut joined = self.room.lock().unwrap();
		// The room left stops renewing and feeding before the next starts, so
		// the two never publish at once.
		*joined = None;
		*self.feeds.lock().unwrap() = None;
		let Some(crate::guests::Joining { room, renewal }) = joining else {
			return Ok(());
		};
		anyhow::ensure!(!*self.stopped.borrow(), "the show is closing");
		// Every relay feeds `subscribe`, so a guest either one routes is seen.
		let announced = self
			.subscribe
			.consume()
			.scope(room.path(), &moq_auth::Prefix::all().into())
			.context("cannot follow the room")?;
		if let Some(origin) = room.origin() {
			let program = self.on_air_program.subscribe();
			let clock = self.program.clock.clone();
			let feeds = crate::feed::Feeds::new(room.clone(), origin.clone(), program, clock, self.program.epoch)?;
			*self.feeds.lock().unwrap() = Some(feeds);
		}
		// Each ends with the engine too, so none outlives a show closed.
		let mut tasks = vec![self.until_stopped(crate::guests::run(self.clone(), room.clone(), announced))];
		if let Some(renewal) = renewal {
			tasks.push(self.until_stopped(renewal.run()));
		}
		// Who has a return feed follows who is renewed, synced with the audio,
		// including any change made since the feeds started.
		let mut changes = room.changes();
		changes.mark_changed();
		let engine = Arc::downgrade(self);
		tasks.push(self.until_stopped(async move {
			while changes.changed().await.is_ok() {
				let Some(engine) = engine.upgrade() else { return };
				engine.state.lock().unwrap().stale = true;
			}
		}));
		self.remember_room(room.path());
		*joined = Some(Joined { room, tasks });
		Ok(())
	}

	/// Stop the program clock, then wait for each rendition's encoder, of
	/// every picture, to publish the copies on their way to it and what it
	/// still holds, and to end its video track, so quitting loses none of the
	/// program's last pictures.
	/// The audio ends its tracks too, and then the recording's catalog
	/// finishes, so a recording reading the program reaches its end. Then stop
	/// every source and the browser sources' helper, waiting for it to exit, so their profile is
	/// saved and free for the next launch. The autosave and the health grading
	/// end too, so a show closed without quitting leaves nothing running. A
	/// stream on air ends with [`close`](Self::close).
	pub fn stop(&self) {
		self.stopped.send_replace(true);
		let threads = std::mem::take(&mut *self.threads.lock().unwrap());
		for thread in threads {
			let name = thread.thread().name().unwrap_or_default().to_string();
			if thread.join().is_err() {
				tracing::error!(name, "the thread panicked");
			}
		}
		self.program.finish();
		// Taken out first, so the wait holds no lock the window draws with.
		let (camera, browser) = {
			let mut state = self.state.lock().unwrap();
			state.sources.stop();
			(state.camera.take(), state.sources.context().browser.clone())
		};
		// Include cameras already turned off in Settings. Only shutdown
		// waits for the threads to release their GPU readbacks.
		drop(camera);
		if !crate::vcam::drain_closing(CLOSE) {
			tracing::warn!(timeout = ?CLOSE, "quitting before the virtual camera stopped");
		}
		if let Some(browser) = browser {
			// A source thread may still be starting its page.
			browser.close();
		}
	}

	/// Install the window's repaint callback once its egui context exists.
	pub(crate) fn set_repaint_callback(&self, callback: Arc<dyn Fn() + Send + Sync>) {
		self.repaint.set_callback(callback);
	}

	/// Install the delayed callback used by visible program frames.
	pub(crate) fn set_frame_repaint_callback(&self, callback: Arc<dyn Fn() + Send + Sync>) {
		self.repaint.set_frame_callback(callback);
	}

	/// Enable or disable background repaint requests for the current viewport.
	pub(crate) fn set_repaint_visible(&self, visible: bool) {
		self.repaint.set_visible(visible);
	}

	/// Enable or disable frame-driven preview wakeups.
	pub(crate) fn set_frame_repaint(&self, visible: bool) {
		self.repaint.set_frame_visible(visible);
	}

	/// Wake the window after a background state transition.
	pub(crate) fn request_repaint(&self) {
		self.repaint.request();
	}

	/// Whether the engine has begun to [stop](Self::stop).
	pub fn is_stopped(&self) -> bool {
		*self.stopped.borrow()
	}

	/// Whether the engine has begun to [stop](Self::stop), as it changes.
	pub fn stopped_changes(&self) -> tokio::sync::watch::Receiver<bool> {
		self.stopped.subscribe()
	}

	/// Once [`stop`](Self::stop) has ended the tracks of every picture, end
	/// the stream on air as [`end_stream`](Self::end_stream) does, closing
	/// each relay session once the relay has their tails, so a viewer or a
	/// recording on the relay receives them rather than a cut; one going live
	/// or ending is waited out first. Meanwhile wait for each source's thread
	/// to end, all bounded at [`CLOSE`]. Then close the watching
	/// sessions, bounded at [`UNWATCH`] of their own, so nothing slower leaves
	/// them open. The studio's session in the guests' room ends too.
	pub async fn close(&self) {
		// Its session and followers hold the engine until they end.
		*self.room.lock().unwrap() = None;
		*self.feeds.lock().unwrap() = None;
		let running = std::mem::take(&mut *self.running.lock().unwrap());
		let sources = async {
			for ended in running {
				// Fails once the thread ends, which is all it says.
				let _ = ended.await;
			}
		};
		let stream = async {
			let mut on_air = self.on_air.subscribe();
			// Fails only once the engine is gone, which holds the sender.
			let _ = on_air
				.wait_for(|on_air| !matches!(on_air, OnAir::Starting | OnAir::Ending))
				.await;
			if let Err(err) = self.end_stream().await {
				tracing::debug!(error = format!("{err:#}"), "nothing on air to end");
			}
		};
		let closing = async { tokio::join!(sources, stream) };
		if kio::clock::timeout(CLOSE, closing).await.is_err() {
			tracing::warn!(timeout = ?CLOSE, "quitting before every source stopped and every relay drained");
		}
		// After the stream, which shares their clients.
		if kio::clock::timeout(UNWATCH, self.unwatch()).await.is_err() {
			tracing::warn!(timeout = ?UNWATCH, "quitting before every watched relay heard the close");
		}
	}

	/// Drop this reference to the engine, after [`close`](Self::close), and
	/// wait for the last one to drop, bounded at [`CLOSE`]. A thread or task
	/// left holding it would otherwise destroy what it holds, such as the GPU
	/// device, while the process exits. Fails if it outlived the bound.
	pub async fn release(self: Arc<Self>) -> anyhow::Result<()> {
		let mut dropped = self.dropped.subscribe();
		drop(self);
		// Fails only once the sender drops, as nothing sends.
		let closed = async { while dropped.changed().await.is_ok() {} };
		kio::clock::timeout(CLOSE, closed)
			.await
			.map_err(|_| anyhow::anyhow!("the studio was still held {CLOSE:?} after quitting"))
	}

	/// Run `task` on the runtime until [`stop`](Self::stop), for work that
	/// belongs to this engine and would otherwise outlive a show closed.
	fn until_stopped(&self, task: impl Future<Output = ()> + Send + 'static) -> tokio::task::JoinHandle<()> {
		let mut stopped = self.stopped.subscribe();
		tokio::spawn(async move {
			tokio::select! {
				() = task => {}
				_ = stopped.wait_for(|stopped| *stopped) => {}
			}
		})
	}

	/// Write the collection to its scene file, unless that holds it already.
	/// Fails if the file changed outside the studio, or cannot be written.
	pub fn save(&self) -> anyhow::Result<()> {
		self.autosave.save(|| self.scene_file())
	}

	/// The collection, as its scene file holds it.
	fn scene_file(&self) -> anyhow::Result<String> {
		Ok(self.state.lock().unwrap().collection.to_toml()?)
	}

	/// Play an audio scene to an output on `runtime`, from the next frame, or
	/// stop with `None`. A monitored audio scene that leaves the collection
	/// hands over to the one the program carries, and another output takes
	/// over from the old one.
	///
	/// Takes the `state` already locked, so an edit renaming the audio scene
	/// and the pick that follows it land before the next frame's sync.
	pub fn listen(
		&self,
		state: &mut State,
		runtime: &tokio::runtime::Handle,
		listen: Option<mix::Listen<'_>>,
	) -> anyhow::Result<()> {
		let mut monitor = self.monitor.lock().unwrap();
		match (listen, monitor.as_mut()) {
			(None, _) => *monitor = None,
			(Some(listen), Some(monitor)) if monitor.failed().is_none() => {
				monitor.set_name(listen.scene);
				monitor.set_solo(None);
				monitor.set_speaker(listen.speaker);
			}
			// Listening again after a failure starts over.
			(Some(listen), _) => *monitor = Some(mix::Monitor::start(runtime, listen.scene, listen.speaker)?),
		}
		state.sources.solo(None);
		// Synced on the next frame, which picks the audio scene by its name.
		state.stale = true;
		Ok(())
	}

	/// Play the source called `source` alone to the output `speaker`, or the
	/// system default, in place of any audio scene Listen plays, from the
	/// next frame; or stop with `None`, which stops only a source's.
	pub fn monitor_source(
		&self,
		state: &mut State,
		runtime: &tokio::runtime::Handle,
		source: Option<&str>,
		speaker: Option<&str>,
	) -> anyhow::Result<()> {
		let mut monitor = self.monitor.lock().unwrap();
		match (source, monitor.as_mut()) {
			(None, Some(playing)) if playing.solo().is_some() => *monitor = None,
			(None, _) => {}
			(Some(source), Some(playing)) if playing.failed().is_none() => {
				playing.set_solo(Some(source));
				playing.set_speaker(speaker);
			}
			(Some(source), _) => {
				let program = state.collection.program_audio().unwrap_or_default();
				let mut started = mix::Monitor::start(runtime, program, speaker)?;
				started.set_solo(Some(source));
				*monitor = Some(started);
			}
		}
		state.sources.solo(source);
		state.stale = true;
		Ok(())
	}

	/// The audio scene played to the speakers, and why it stopped if it did;
	/// `None` while a source plays alone.
	pub fn listening(&self) -> Option<(String, Option<String>)> {
		let monitor = self.monitor.lock().unwrap();
		monitor
			.as_ref()
			.filter(|monitor| monitor.solo().is_none())
			.map(|monitor| (monitor.name().to_string(), monitor.failed()))
	}

	/// The source played alone to the speakers, by name, and why it stopped
	/// if it did.
	pub fn soloing(&self) -> Option<(String, Option<String>)> {
		let monitor = self.monitor.lock().unwrap();
		let monitor = monitor.as_ref()?;
		Some((monitor.solo()?.to_string(), monitor.failed()))
	}

	/// Run exactly the sources `state`'s collection has, each on a thread of
	/// its own, and point the audio at its audio scenes.
	fn sync(&self, state: &mut State) {
		// A source played alone stops playing once it leaves the show.
		let mut monitor = self.monitor.lock().unwrap();
		if monitor
			.as_ref()
			.and_then(mix::Monitor::solo)
			.is_some_and(|solo| !state.collection.sources.contains_key(solo))
		{
			*monitor = None;
			state.sources.solo(None);
		}
		drop(monitor);
		let drivers = state.sources.sync(&state.collection);
		if !drivers.is_empty() {
			let mut running = self.running.lock().unwrap();
			// Forgets the threads that have ended.
			running.retain_mut(|ended| ended.try_recv() == Err(TryRecvError::Empty));
			running.extend(drivers.into_iter().map(|driver| spawn(&self.runtime, driver)));
		}
		self.pick_audio(state);
	}

	/// Point the program audio, the recorded audio, the monitor, and each
	/// guest's return feed at the audio scenes `state` now has.
	fn pick_audio(&self, state: &State) {
		let collection = &state.collection;
		let program = collection.program_audio().unwrap_or_default();
		match state.sources.mix(program) {
			Some(mix) => self.program_audio.set(mix.clone()),
			None => self.program_audio.clear(),
		}
		match collection.recorded_audio().and_then(|scene| state.sources.mix(scene)) {
			Some(mix) => self.recorded_audio.set(mix.clone()),
			None => self.recorded_audio.clear(),
		}
		let same = collection
			.program_audio()
			.zip(collection.recorded_audio())
			.is_some_and(|(program, recorded)| program == recorded);
		self.audio_match.send_if_modified(|current| {
			let changed = *current != same;
			*current = same;
			changed
		});
		// From the audio scene on program, which is what each guest follows.
		if let Some(feeds) = self.feeds.lock().unwrap().as_mut() {
			feeds.sync(collection, &state.sources);
		}
		if let Some(monitor) = self.monitor.lock().unwrap().as_mut() {
			if collection.audio_scene(monitor.name()).is_none() {
				monitor.set_name(program);
			}
			// Listen to an audio scene or a single source.
			let mix = match monitor.solo() {
				Some(_) => state.sources.soloed(),
				None => state.sources.mix(monitor.name()),
			};
			if let Some(mix) = mix {
				monitor.play(mix.clone());
			}
		}
	}

	/// Grade the stream's health every interval, for the Health panel.
	async fn grade(self: Arc<Self>) {
		let mut interval = kio::clock::interval(health::INTERVAL);
		interval.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
		loop {
			let now = interval.tick().await;
			self.grade_now(now);
		}
	}

	/// Grade immediately after a source transition, so the window never draws
	/// the pre-transition health state while it settles.
	pub(crate) fn grade_now(&self, now: Instant) {
		let local = self.local(now);
		let report = self.sampler.lock().unwrap().sample(now, local);
		*self.health.lock().unwrap() = report;
		self.request_repaint();
	}

	/// What only the studio knows about its stream at `now`.
	fn local(&self, now: Instant) -> health::Local {
		let stats = &self.stats;
		// A stalled picture matters where a live scene draws it: a scene on air,
		// including one leaving in a transition, the top layer over them, or a
		// scene beside program. Only the program mix goes out to viewers.
		let (stalled, stopped, uploaded) = {
			let state = self.state.lock().unwrap();
			let collection = &state.collection;
			let on_program = state.on_program();
			let beside = state.beside();
			let shown = |name: &str| health::Live {
				program: on_program.contains(name),
				scenes: beside
					.iter()
					.filter(|(_, placed)| placed.contains(name))
					.filter_map(|(scene, _)| Some(collection.scene_by_id(*scene)?.name.clone()))
					.collect(),
			};
			let program_audio = collection.program_audio();
			let heard = |name: &str| health::Live {
				program: program_audio.is_some_and(|audio| state.sources.plays(audio, name)),
				scenes: Vec::new(),
			};
			let stalled = state
				.sources
				.iter()
				.filter_map(|(name, _)| {
					let stall = state.stalled(name, now)?;
					let live = match stall {
						source::Stall::Picture(_) => shown(name),
						source::Stall::Sound(_) => heard(name),
					};
					live.any().then(|| (name.to_string(), stall, live))
				})
				.collect();
			let stopped = state
				.sources
				.iter()
				.filter_map(|(name, feed)| {
					let reach = health::Reach {
						shown: shown(name),
						heard: heard(name),
					};
					// A stalled source is reported so, as its layer's row says.
					if !reach.any() || state.picture_stalled(name, now) {
						return None;
					}
					// A picture that fails to draw fails the source as the Sources panel shows it.
					let status = match state.compositor.error(name) {
						Some(err) => Status::Failed(err.to_string()),
						None => feed.status(),
					};
					let stopped = matches!(status, Status::Ended | Status::Failed(_));
					stopped.then(|| (name.to_string(), status, reach))
				})
				.collect();
			let uploaded = state
				.sources
				.iter()
				.filter_map(|(name, feed)| match feed.page()?.paint()? {
					moq_scene::browser::Paint::Cpu(why) => {
						let live = shown(name);
						live.any().then(|| (name.to_string(), why, live))
					}
					moq_scene::browser::Paint::Gpu => None,
				})
				.collect();
			(stalled, stopped, uploaded)
		};
		let video = |video: &VideoStats, full: &Load, failed: Option<String>| health::Video {
			dropped: full.dropped.load(Ordering::Relaxed),
			encoded: full.encoded.load(Ordering::Relaxed),
			encoding: video.encoding.load(Ordering::Relaxed),
			watched: video.watched.load(Ordering::Relaxed),
			encoder: video.encoder(),
			failed,
			generation: video.generation.0,
		};
		// While live, the full-size track is the private program encoder shared
		// with the relay. Report that encoder to health instead of the half-size
		// ladder's canvas slot.
		let shared_program = matches!(self.on_air(), OnAir::Live(_) | OnAir::Starting | OnAir::Ending);
		let program_stats = if shared_program { &stats.recording } else { &stats.video };
		let program_load = if shared_program {
			&program_stats.renditions[Role::Program as usize]
		} else {
			&program_stats.renditions[Role::Canvas as usize]
		};
		let mut program = video(
			program_stats,
			program_load,
			program_load
				.error()
				.or_else(|| program_stats.error())
				.or_else(|| stats.error()),
		);
		if shared_program {
			program.watched = stats.live_watched.load(Ordering::Relaxed) || stats.video.watched.load(Ordering::Relaxed);
		}
		// The program's output stops with the audio too.
		health::Local {
			rendered: stats.rendered.load(Ordering::Relaxed),
			render_error: stats.render_error(),
			destinations: self.destinations(),
			program,
			portrait: stats
				.portrait()
				.map(|portrait| video(&portrait, &portrait.renditions[Role::Canvas as usize], portrait.error())),
			grants: stats.grants(),
			stalled,
			stopped,
			uploaded,
		}
	}

	/// Turn the program camera on or off. Only the camera thread waits
	/// for the system to open or close the device.
	pub fn set_camera(&self, on: bool) -> anyhow::Result<()> {
		let mut state = self.state.lock().unwrap();
		if on && state.camera.is_none() {
			state.camera = Some(crate::vcam::Camera::open(
				&self.gpu.device,
				&self.gpu.queue,
				state.compositor.canvas(),
				{
					let repaint = self.repaint.clone();
					Arc::new(move || repaint.request())
				},
			)?);
		} else if !on {
			state.camera = None;
		}
		drop(state);
		self.request_repaint();
		Ok(())
	}

	/// Draw the program once per tick and feed its active renditions on the
	/// same timeline. A recording can take the program or a scene of its own.
	/// The camera copies the program only while an app reads it.
	///
	/// Runs until the studio [stops](Self::stop), and returns once every
	/// rendition's encode thread has finished its track.
	async fn run_program(&self, start: Instant, epoch: Duration, mut recording: Line) {
		let mut framerate = self.state.lock().unwrap().compositor.canvas().framerate;
		let mut clock = program_clock(start, framerate);
		// The encoders of lines since ended, waited on as the studio stops so
		// each finishes its track.
		let mut retired: Vec<Ended> = Vec::new();
		// The encoders of the stream on air.
		let mut air: Option<air::Lines> = None;
		// One retry per private encoder outage, until it recovers or the
		// recording ends. A failed probe stays settled so a bad encoder cannot
		// spin a new probe every frame.
		let mut recording_retry_requested = false;

		loop {
			let tick = clock.tick().await;
			if *self.stopped.borrow() {
				// A stream handed over since is ended too, and one asked to end
				// finds nothing left to wait for.
				let (start, _end) = self.handoff.lock().unwrap().close();
				// Without a sender, each encoder publishes what it was sent and
				// still holds, then finishes its track.
				retired.push(recording.end());
				for lines in air.take().into_iter().chain(start) {
					retired.extend(lines.end());
				}
				for ended in retired {
					ended.join();
				}
				return;
			}
			retired.retain(|ended| !ended.is_finished());
			// Ended before another starts, so the two never hold encode sessions
			// at once.
			let (mut starting, end) = self.handoff.lock().unwrap().take();
			if let Some(reply) = end {
				// The stream on air, or one handed over since that never drew a
				// frame, such as one ended at once at a low frame rate.
				let mut ending = air
					.take()
					.or_else(|| starting.take())
					.map(air::Lines::end)
					.unwrap_or_default();
				// Wait for portrait encoders retired during this stream too.
				ending.append(&mut retired);
				if let Err(ending) = reply.send(ending) {
					retired.extend(ending);
				}
				self.stats.portrait.lock().unwrap().take();
			}
			if let Some(starting) = starting {
				air = Some(starting);
			}
			// Where this frame lands on the media clock.
			let at = epoch + tick.saturating_duration_since(start);
			let drawn = {
				let mut guard = self.state.lock().unwrap();
				let state = &mut *guard;
				if std::mem::take(&mut state.stale) {
					self.sync(state);
				}

				let portrait = state.collection.portrait_canvas();
				if let Some(air) = &mut air {
					let stats = &self.stats;
					retired.extend(air.set_portrait(portrait, || {
						let video = Arc::new(VideoStats::default());
						*stats.portrait.lock().unwrap() = Some(video.clone());
						video
					}));
					if portrait.is_none() {
						stats.portrait.lock().unwrap().take();
					}
				}
				// Recordings always hold the program canvas. Legacy `recorded = true`
				// scene flags remain readable but cannot start another encoder.
				state.compositor.set_outputs(BTreeMap::new());

				// Before drawing, so a media file that restarts going on program
				// is cleared in this frame rather than showing where it ended. A
				// scene beside program starting to draw restarts none: its
				// sound would start over in the program mix too.
				state.sources.set_on_program(&state.on_program());
				if let Err(err) = state.compositor.render(&state.collection, &state.sources, tick) {
					self.stats.render_failed(&err);
					tracing::error!(%err, "cannot draw the canvas");
					continue;
				}
				self.stats.render_succeeded();
				let compositor = &state.compositor;
				if let Some(camera) = &mut state.camera {
					camera.offer(compositor.program(), compositor.canvas());
				}
				let program = (compositor.program().clone(), compositor.canvas());
				Drawn {
					program_revision: compositor.program_revision(),
					portrait_revision: compositor.portrait_revision(),
					portrait: compositor.portrait().map(|(texture, canvas)| (texture.clone(), canvas)),
					program,
				}
			};
			let frame_rate = drawn.program.1.framerate;
			let rendered = self.stats.rendered.fetch_add(1, Ordering::Relaxed) + 1;
			// The program and encoders continue at the canvas rate. The UI only
			// needs a new frame at most 60 Hz.
			let wake_every = crate::ui::repaint::stage_stride(frame_rate);
			if rendered.is_multiple_of(wake_every) {
				self.repaint.request_frame();
			}

			let timestamp = moq_net::Timestamp::try_from(at).ok();
			// Every scene shares the program's frame rate.
			let (program, canvas) = drawn.program;
			if canvas.framerate != framerate {
				framerate = canvas.framerate;
				clock = program_clock(tick.saturating_add(period(framerate)), framerate);
			}
			let recording_active = self.recorder.is_active();
			if !recording_active || recording.renditions.control().is_some() {
				recording_retry_requested = false;
			} else if !recording_retry_requested {
				recording.renditions.request_retry();
				recording_retry_requested = true;
			}
			recording.feed(Some(&program), canvas, timestamp, drawn.program_revision);
			if let Some(air) = &mut air {
				air.main.feed(Some(&program), canvas, timestamp, drawn.program_revision);
				air.feed_shared();
				if let (Some(line), Some((texture, canvas))) = (&mut air.portrait, &drawn.portrait) {
					line.feed(
						Some(texture),
						*canvas,
						timestamp,
						drawn.portrait_revision.unwrap_or(drawn.program_revision),
					);
				}
				let landscape = (&program, drawn.program_revision);
				let tall = (canvas.height > canvas.width).then_some(landscape);
				let portrait = drawn
					.portrait
					.as_ref()
					.zip(drawn.portrait_revision)
					.map(|((texture, _), revision)| (texture, revision))
					.or(tall);
				air.outputs.feed(landscape, portrait, canvas.framerate, timestamp);
			}
		}
	}
	/// Advance the bus as the program clock advances, from `start`.
	///
	/// Runs without a relay too, so the meters move and sources never back up,
	/// until the studio [stops](Self::stop), which ends every mix, so each
	/// output reads its mix to the end.
	async fn run_audio(&self, start: Instant, config: moq_audio::bus::Config, mut mixer: source::Mixer) {
		let mut clock = kio::clock::interval_at(start, AUDIO_PERIOD);
		clock.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);

		loop {
			let tick = clock.tick().await;
			if *self.stopped.borrow() {
				drop(mixer);
				self.program_audio.close();
				self.recorded_audio.close();
				return;
			}
			advance_audio(&mut mixer, tick.saturating_duration_since(start), config.sample_rate);
		}
	}

	/// Encode the mix `follow` reads into the recording's own `audio`, stamped
	/// `epoch` past the bus's start at `rate`, until the bus stops, and finish
	/// the track.
	///
	/// It encodes only while a recording reads it, and marks the gap as the
	/// last one stops, so the next starts on the program clock rather than
	/// where the samples left off. Its failing leaves the published audio
	/// running, so it is the recording's to report.
	async fn encode_audio(
		&self,
		epoch: Duration,
		rate: u32,
		mut follow: mix::Follow,
		mut audio: moq_audio::encode::Producer,
	) {
		let fail = |err: moq_audio::Error| self.stats.fail_recording_audio(err);
		let rate = u128::from(rate);
		let mut next = None;
		let mut wanted = false;
		while let Some(block) = follow.read().await {
			let was = std::mem::replace(&mut wanted, audio.demand().wanted());
			if !wanted {
				if was && let Err(err) = audio.discontinuity() {
					fail(err);
					drop(audio);
					return;
				}
				next = None;
				continue;
			}
			// Audio this encoder fell too far behind to read leaves a gap in
			// the track rather than pulling what follows early.
			if next.is_some_and(|next| next != block.position) {
				audio.reanchor();
			}
			next = Some(block.position + block.frames() as u64);
			let position = u128::from(block.position);
			let micros = epoch.as_micros() + position * 1_000_000 / rate;
			let Ok(timestamp) = moq_net::Timestamp::from_micros(micros as u64) else {
				continue;
			};
			let data: Vec<u8> = block.data.iter().flat_map(|sample| sample.to_le_bytes()).collect();
			if let Err(err) = audio.write(&moq_audio::Frame::new(timestamp, Bytes::from(data))) {
				fail(err);
				// Dropped unfinished: nothing can attach the failure to the track.
				drop(audio);
				return;
			}
		}
		if let Err(err) = audio.finish() {
			fail(err);
		}
	}
}

/// An engine whose workers are starting. Unless every one
/// [started](Self::started), dropping it stops those that did, waiting for
/// them, which takes about a frame and the encoders' tails.
struct Starting(Option<Arc<Engine>>);

impl Starting {
	fn started(mut self) {
		self.0 = None;
	}
}

impl Drop for Starting {
	fn drop(&mut self) {
		if let Some(engine) = self.0.take() {
			engine.stop();
		}
	}
}

/// What starting the engine sets up for the program's broadcasts beside
/// [`Program`], handed to the threads that encode it.
struct Publish {
	/// Where the recording's own video goes, of the program or the scene it
	/// holds.
	recording: Renditions,
	/// The recording broadcast's own audio encoder.
	recorded_audio: moq_audio::encode::Producer,
}

/// Set up what the program's broadcasts share for as long as the engine runs:
/// the clock, with the program clock's `start` on it, and the recording's own
/// broadcast, which reads the program at `canvas` until a recording asks for another.
async fn publish(gpu: &Gpu, stats: &Arc<Stats>, start: Instant) -> anyhow::Result<(Program, Publish)> {
	// What a recording reads the program from: its own full-size encoder, of
	// the program or the scene it holds, at full quality whatever the grant,
	// and the mix it holds, in a broadcast no relay sees: announced on an
	// origin of its own, which no relay connection carries, so a recording
	// reads it as it would the published program.
	let local = moq_tokio::origin::spawn();
	let recording = local
		.route("recording", moq_net::origin::RouteOptions::hidden())
		.context("cannot create the recording broadcast")?;
	recording
		.announce()
		.context("cannot announce the recording broadcast")?;
	let mut recorder = recording.broadcast().clone();
	let config = moq_mux::catalog::Config::default().with_catalog(Default::default());
	let recorded = moq_scene::publish::Catalog::new(&mut recorder, config)?;
	// Every catalog shares the recording's clock, so a recording and the program
	// on air agree on when a frame was drawn.
	let clock = recorded.clock();
	// Where the program clock starts on the catalog's, so the wall time the
	// catalog advertises for a frame is when the program drew it.
	let epoch = Duration::try_from(clock.capture(start)?)?;

	let recorded_video = Renditions {
		gpu: gpu.clone(),
		broadcast: recorder.clone(),
		catalog: recorded.clone(),
		record: true,
		purpose: Purpose::Recorded,
		bandwidth: moq_net::bandwidth::Allocator::unlimited(),
		on_demand: true,
		live: false,
		stats: stats.clone(),
		video: stats.recording.clone(),
		preference: 0,
		recording_watched: Arc::default(),
		retry: Arc::default(),
		control: Arc::default(),
		control_ready: watch::Sender::new(None),
		startup_error: Arc::default(),
		forced: Arc::default(),
		generation: Arc::default(),
		video_failed: kio::Producer::default(),
	};
	let (input, options) = audio_options();
	let recorded_audio = moq_audio::encode::Producer::new(&recorder, recorded.clone(), input, &options)?;

	Ok((
		Program {
			clock,
			epoch,
			recording,
			recorded,
			recording_video: recorded_video.clone(),
			local,
		},
		Publish {
			recording: recorded_video,
			recorded_audio,
		},
	))
}
/// What the program and recording encode for audio:
/// the bus's mix, as Opus at [`AUDIO_BITRATE`] on a track called `audio`.
fn audio_options() -> (moq_audio::encode::Input, moq_audio::encode::Options) {
	let bus = moq_audio::bus::Config::default();
	let mut input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
	input.format = moq_audio::Format::F32;
	let mut options = moq_audio::encode::Options::default();
	options.track = Some("audio".into());
	options.config = moq_audio::encode::Config::from_input(moq_audio::encode::Codec::Opus, &input);
	options.config.bitrate = Some(AUDIO_BITRATE);
	(input, options)
}

/// What one of the program's video encoders is for, and its place in
/// [`Stats::renditions`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
	/// The canvas size, published.
	Canvas = 0,
	/// Half of it, published.
	Half = 1,
	/// The program canvas in the studio's private broadcast. A live relay may
	/// attach this already-encoded track, so recording and streaming share one
	/// video encoder.
	Program = 2,
	/// A destination's rendition, at the size and bitrate it requests.
	Sent = 3,
}

impl Role {
	/// Whether viewers on a relay see it.
	fn published(self) -> bool {
		matches!(self, Self::Canvas | Self::Half)
	}
}

/// What a rendition encodes its picture for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
	Published,
	/// The lower live rung, whose full-size track is attached to the private
	/// program encoder and rolled over separately.
	PublishedShared,
	Recorded,
	Sent(Encode),
}

enum EncoderCommand {
	Attach {
		id: u64,
		producer: Box<moq_video::encode::Publisher>,
		demand: moq_net::track::Demand,
		opened: Option<tokio::sync::oneshot::Sender<anyhow::Result<()>>>,
	},
	SetOutput {
		id: u64,
		enabled: bool,
		cut: bool,
	},
	SetBitrate {
		bitrate: Option<bandwidth::Rate>,
	},
	Detach {
		id: u64,
		done: Option<tokio::sync::oneshot::Sender<anyhow::Result<()>>>,
	},
}

#[derive(Clone)]
struct EncoderControl {
	wake: MailboxWake,
	generation: u64,
	config: moq_video::encode::Config,
	video: hang::catalog::VideoConfig,
}

fn next_shared_output() -> u64 {
	static NEXT: AtomicU64 = AtomicU64::new(0);
	NEXT.fetch_add(1, Ordering::Relaxed)
}

impl EncoderControl {
	fn alive(&self) -> bool {
		!self.wake.shared.0.lock().unwrap().consumer_gone
	}

	fn send(&self, command: EncoderCommand) -> anyhow::Result<()> {
		self.wake
			.send(Video::Command(command))
			.map_err(|_| anyhow::anyhow!("the program encoder stopped"))?;
		Ok(())
	}
}

/// Where the program's video is published, a canvas
/// at a time, each rendition its own track, since a track never changes what
/// it carries; or where the recording's own video goes, of the program or the
/// scene it holds.
#[derive(Clone)]
struct Renditions {
	gpu: Gpu,
	/// A published broadcast, or the recording's: one the studio keeps to
	/// itself, holding the recording's video and its own encoding of the mix
	/// it holds, listed in a catalog of its own on the program's clock.
	broadcast: moq_net::broadcast::Producer,
	/// The catalog listing every rendition. Each writes the program clock's
	/// timestamps verbatim, the catalog's clock, so a switch keeps the video in
	/// step with the audio.
	catalog: moq_mux::catalog::Producer,
	/// Whether this is the recording's: its one rendition the full size, at
	/// full quality whatever the grant, rather than the published full and
	/// half sizes.
	record: bool,
	/// The encoder's destination, including settings for an external output.
	purpose: Purpose,
	/// The connection's bandwidth, which each published rendition follows its
	/// share of.
	bandwidth: bandwidth::Allocator,
	/// Whether the canvas size encodes only while someone watches.
	on_demand: bool,
	/// Whether the program goes out on a relay, where viewers can watch it.
	live: bool,
	stats: Arc<Stats>,
	/// How this video is doing.
	video: Arc<VideoStats>,
	/// Each rendition's [preference](hang::catalog::VideoConfig::preference):
	/// zero, or lower for the portrait picture's, which shares the program's
	/// catalog, so a viewer without a viewport takes the show's main format.
	preference: i32,
	/// Control for the shared program encoder, when this is its private line.
	control: Arc<Mutex<Option<EncoderControl>>>,
	/// Notifies go-live callers when the private program encoder opens.
	control_ready: watch::Sender<Option<EncoderControl>>,
	/// The typed error from the most recent private encoder probe.
	startup_error: Arc<Mutex<Option<anyhow::Error>>>,
	/// A live relay can force the private program encoder to stay open while it
	/// receives the same encoded frames.
	forced: Arc<AtomicBool>,
	/// Whether the private recording track currently has a reader. This is
	/// separate from the live force, since a live output may keep the same
	/// encoder running while a recording is idle.
	recording_watched: Arc<AtomicBool>,
	/// A failed private encoder is retried only after an explicit recording or
	/// go-live demand asks for it.
	retry: Arc<AtomicBool>,
	/// Set while a private video probe or encoder has failed, so a recorder can
	/// fall back to audio only after video is known to be unavailable.
	video_failed: kio::Producer<bool>,
	/// Changes whenever a canvas resize replaces the private encoder thread.
	generation: Arc<AtomicU64>,
}

impl Renditions {
	fn control(&self) -> Option<EncoderControl> {
		self.control.lock().unwrap().clone()
	}

	fn set_control(&self, control: Option<EncoderControl>) {
		*self.control.lock().unwrap() = control.clone();
		if control.is_some() {
			self.startup_error.lock().unwrap().take();
		} else {
			self.control_ready.send_replace(None);
		}
	}

	fn set_startup_error(&self, error: anyhow::Error) {
		*self.startup_error.lock().unwrap() = Some(error);
		self.control_ready.send_replace(None);
	}

	fn set_forced(&self, forced: bool) {
		self.forced.store(forced, Ordering::Relaxed);
	}

	fn request_retry(&self) {
		self.set_video_failed(false);
		self.retry.store(true, Ordering::Release);
	}

	fn set_video_failed(&self, failed: bool) {
		if let Ok(mut state) = self.video_failed.write() {
			*state = failed;
		}
	}

	/// Probe for `canvas`'s renditions and [`start`](Self::start) them, waiting
	/// for the full size to open so any failure reaches the caller.
	async fn open(&self, canvas: Canvas) -> anyhow::Result<Ladder> {
		let result = async {
			let probe = Probe::new(self, canvas).await?;
			let (ladder, opened) = self.start(probe)?;
			opened.await.context("the encode thread stopped")??;
			Ok(ladder)
		}
		.await;
		match result {
			Ok(ladder) => Ok(ladder),
			Err(err) => {
				let message = format!("{err:#}");
				self.set_startup_error(err);
				self.set_video_failed(true);
				Err(anyhow::anyhow!("{message}"))
			}
		}
	}

	/// List each of `probe`'s renditions in its catalog under a new track, and
	/// start their encode threads. The receiver reports once the canvas size's
	/// encoder opens; the half size opens its own once watched, and the
	/// recording's once recorded.
	fn start(&self, probe: Probe) -> anyhow::Result<(Ladder, tokio::sync::oneshot::Receiver<anyhow::Result<()>>)> {
		self.set_video_failed(false);
		// Before the encode threads start, which report their own failures.
		*self.video.error.lock().unwrap() = None;
		for (role, load) in [Role::Half, Role::Program, Role::Sent]
			.into_iter()
			.map(|role| (role, &self.video.renditions[role as usize]))
		{
			let refused = probe.refused.iter().find(|(refused, _)| *refused == role);
			*load.error.lock().unwrap() = refused.map(|(_, reason)| reason.clone());
			if let Some((_, reason)) = refused {
				tracing::warn!(?role, %reason, "the encoder refused a rendition");
			}
		}
		// The published sizes, largest first, each funded over the next.
		let ceilings: Vec<_> = probe
			.rungs
			.iter()
			.filter(|probed| probed.role.published())
			.map(|probed| ladder::ceiling(probed.config.size(), probed.config.framerate))
			.collect();
		let (opened, open) = tokio::sync::oneshot::channel();
		let mut opened = Some(opened);
		let number = self.video.rendition();
		let published_ranks: Vec<_> = probe
			.rungs
			.iter()
			.filter(|probed| probed.role.published())
			.enumerate()
			.map(|(rank, probed)| (probed.role, rank))
			.collect();
		let mut started = StartGuard::new(self.stats.clone(), self.control.clone(), self.control_ready.clone());
		for probed in probe.rungs {
			let Probed {
				role,
				exporter,
				config,
				mut video,
			} = probed;
			video.preference = self.preference;
			let (broadcast, catalog) = (&self.broadcast, &self.catalog);
			let reserved = catalog.reserve().with_interval(config.effective_join());
			let suffix = moq_scene::publish::suffix(&video.codec)?;
			let published_rank = published_ranks
				.iter()
				.find_map(|(published_role, rank)| (*published_role == role).then_some(*rank));
			let priority = match role {
				Role::Program | Role::Sent => hang::catalog::PRIORITY.video,
				_ => ladder::priority(
					published_rank.expect("a published rendition has a ceiling"),
					ceilings.len(),
				),
			};
			let refresh = moq_net::track::Refresh::default().with_ratio(ladder::REFRESH);
			let info = reserved.track_info(priority).with_refresh(refresh);
			let track = broadcast.unique_track(suffix, info);
			let name = track.name().to_string();
			let control_video = video.clone();
			let producer = moq_video::encode::Publisher::new(track.clone(), reserved, video)?;
			let (gate, grant) = match role {
				// Reads nothing from the connection, so it always encodes at its
				// ceiling, and only while recorded.
				Role::Program => {
					let gate = Gate::with_force(
						&bandwidth::Allocator::unlimited(),
						producer.demand(),
						ladder::ceiling(config.size(), config.framerate),
						None,
						false,
						self.forced.clone(),
					);
					(gate, None)
				}
				Role::Sent => {
					let ceiling = ladder::ceiling(config.size(), config.framerate);
					let gate = Gate::new(
						&bandwidth::Allocator::unlimited(),
						producer.demand(),
						config.bitrate.unwrap_or(ceiling),
						None,
						false,
					);
					(gate, None)
				}
				_ => {
					let gate = Gate::new(
						&self.bandwidth,
						producer.demand(),
						ceilings[published_rank.expect("a published rendition has a ceiling")],
						published_rank.and_then(|rank| ceilings.get(rank + 1).copied()),
						role == Role::Canvas && !self.on_demand,
					);
					let grant = track.name().to_string();
					self.stats.grants.lock().unwrap().insert(grant.clone(), gate.grant());
					(gate, Some(grant))
				}
			};

			let (frames, pending) = mailbox();
			// Live, the canvas size holds its session from the start, so a
			// source past the GPU's session cap is the one that fails. Without
			// a relay nobody can watch it, so it opens nothing.
			let opened = match role {
				Role::Canvas if self.live => opened.take(),
				_ => None,
			};
			let mut ready = None;
			let mut startup_error = None;
			if role == Role::Program {
				let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
				let control = EncoderControl {
					wake: frames.wake(),
					generation,
					config: config.clone(),
					video: control_video,
				};
				self.set_control(Some(control.clone()));
				ready = Some((self.control_ready.clone(), control));
				startup_error = Some(self.startup_error.clone());
			}
			let job = Job {
				sessions: self.stats.sessions.clone(),
				video: self.video.clone(),
				role,
				rendition: matches!(role, Role::Canvas | Role::Program).then_some(number),
				zero_copy: exporter.route() == Route::Gpu,
				producer,
				track,
				config,
				ready,
				startup_error,
				// The canvas size holds its session while it skips frames.
				hold: role == Role::Canvas || (role == Role::Program && self.live),
				video_failed: self.video_failed.clone(),
			};
			let thread = std::thread::Builder::new()
				.name("encode".into())
				.spawn(move || encode(job, opened, pending))?;
			let scaler = matches!(role, Role::Half | Role::Sent)
				.then(|| Scaler::new(&self.gpu.device, &self.gpu.queue, exporter.size()));
			started.rungs.push(Rung {
				role,
				name,
				gate,
				grant,
				scaler,
				exporter,
				frames,
				skipped: None,
				thread,
			});
		}
		if let Some(opened) = opened {
			let _ = opened.send(Ok(()));
		}
		Ok((
			Ladder {
				rungs: started.finish(),
			},
			open,
		))
	}
}

/// Encoders proven to take this GPU's export of a canvas for each of its
/// renditions, before they are listed.
struct Probe {
	/// The canvas size first.
	rungs: Vec<Probed>,
	/// Why the encoder refused a rendition the program does without.
	refused: Vec<(Role, String)>,
}

/// One rendition of a [`Probe`].
struct Probed {
	role: Role,
	exporter: Exporter,
	config: moq_video::encode::Config,
	video: hang::catalog::VideoConfig,
}

impl Probe {
	/// [`open`](Self::open) `renditions` of `canvas`.
	async fn new(renditions: &Renditions, canvas: Canvas) -> anyhow::Result<Self> {
		Self::open(&renditions.gpu, canvas, renditions.purpose).await
	}

	/// Open a throwaway encoder of each of `canvas`'s renditions on what `gpu`
	/// exports, the published sizes or the recording's or destination's alone,
	/// which also settles whether the encoder reads the program on the GPU.
	/// The first picks the encoder, which the other uses too.
	async fn open(gpu: &Gpu, canvas: Canvas, purpose: Purpose) -> anyhow::Result<Self> {
		let framerate = canvas.framerate();
		let size = moq_video::Size::new(canvas.width, canvas.height);
		let roles: Vec<(Role, moq_video::Size)> = match purpose {
			Purpose::Sent(encode) => vec![(Role::Sent, encode.size())],
			Purpose::Recorded => vec![(Role::Program, size)],
			Purpose::PublishedShared => ladder::sizes(size)
				.into_iter()
				.skip(1)
				.map(|size| (Role::Half, size))
				.collect(),
			Purpose::Published => [Role::Canvas, Role::Half]
				.into_iter()
				.zip(ladder::sizes(size))
				.collect(),
		};
		let mut kind = moq_video::encode::Backend::Auto;
		let mut rungs = Vec::new();
		let mut refused = Vec::new();
		for (role, size) in roles {
			let mut config = moq_video::encode::Config::new(size.width, size.height, framerate);
			config.bitrate = Some(ladder::ceiling(size, framerate));
			config.backend = kind.clone();
			// The canvas is sRGB, so keep its BT.709 primaries and matrix when a
			// half-size rung crosses moq-video's standard-definition inference
			// boundary at 576 lines.
			config.color = Some(moq_video::Color::BT709);
			let what = match purpose {
				Purpose::Sent(encode) => {
					outputs::configure(&mut config, &encode);
					encode.codec.name()
				}
				_ => "canvas",
			};
			let probed = Exporter::new(&gpu.device, &gpu.queue, &config)
				.await
				.with_context(|| format!("cannot encode a {}x{} {what}", size.width, size.height));
			let (exporter, config, video) = match probed {
				Ok(probed) => probed,
				Err(err) if role != Role::Half => return Err(err),
				// The program goes on without it.
				Err(err) => {
					refused.push((role, format!("{err:#}")));
					continue;
				}
			};
			kind = config.backend.clone();
			rungs.push(Probed {
				role,
				exporter,
				config,
				video,
			});
		}
		Ok(Self { rungs, refused })
	}

	/// [`new`](Self::new) on a thread of its own, off the program clock, once
	/// the encode threads `ending` have closed their sessions.
	fn spawn(
		renditions: Renditions,
		canvas: Canvas,
		ending: Vec<std::thread::JoinHandle<()>>,
	) -> std::io::Result<std::thread::JoinHandle<anyhow::Result<Self>>> {
		std::thread::Builder::new().name("probe".into()).spawn(move || {
			for thread in ending {
				// One that panicked has closed its session all the same.
				let _ = thread.join();
			}
			let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
			runtime.block_on(Self::new(&renditions, canvas))
		})
	}
}

/// One canvas's program video as the program clock feeds it: the renditions
/// of the canvas it last drew, the probe opening the next, and the encoders
/// ending.
struct Line {
	renditions: Renditions,
	ladder: Option<Ladder>,
	/// The canvas `ladder` is for, or will be once probed.
	canvas: Canvas,
	/// One probe at a time, with the canvas it is for, since a GPU caps its
	/// encode sessions.
	probing: Option<(Canvas, std::thread::JoinHandle<anyhow::Result<Probe>>)>,
	/// The encode threads of renditions ended or failed since, whose sessions
	/// the next probe waits to be closed.
	ending: Vec<std::thread::JoinHandle<()>>,
	/// Whether the canvas drawn has its renditions, or failed to open them, so
	/// a failure is not retried until the canvas changes.
	settled: bool,
}

/// What a [`Line`] leaves running once ended, to wait on.
struct Ended {
	threads: Vec<std::thread::JoinHandle<()>>,
	/// Holds the encode threads it was waiting on.
	probe: Option<std::thread::JoinHandle<anyhow::Result<Probe>>>,
	/// Shared live outputs finish on the private encoder thread. The stream
	/// teardown waits for these acknowledgements before closing its relays.
	detached: Vec<tokio::sync::oneshot::Receiver<anyhow::Result<()>>>,
}

impl Ended {
	fn is_finished(&self) -> bool {
		self.threads.iter().all(std::thread::JoinHandle::is_finished)
			&& self.probe.as_ref().is_none_or(std::thread::JoinHandle::is_finished)
	}

	fn join(self) {
		for thread in self.threads {
			if thread.join().is_err() {
				tracing::error!("an encode thread panicked");
			}
		}
		if let Some(probe) = self.probe {
			let _ = probe.join();
		}
	}
}

impl Line {
	/// `renditions` of `canvas`, opened at once, as at startup. One whose
	/// encoder cannot open draws on without video, saying why.
	async fn open(renditions: Renditions, canvas: Canvas) -> Self {
		let ladder = renditions.open(canvas).await;
		let settled = ladder.is_ok();
		let ladder = ladder.inspect_err(|err| renditions.video.fail(format!("{err:#}")));
		Self::new(renditions, canvas, ladder.ok(), settled)
	}

	/// `renditions` of `canvas`: `ladder` when already open, or `None` to probe
	/// for them on the first feed unless `settled`, as a canvas that failed
	/// to open at startup is.
	fn new(renditions: Renditions, canvas: Canvas, ladder: Option<Ladder>, settled: bool) -> Self {
		if let Some(ladder) = &ladder {
			ladder.adopted(&renditions.video);
		}
		Self {
			renditions,
			ladder,
			canvas,
			probing: None,
			ending: Vec::new(),
			settled,
		}
	}

	fn has_role(&self, role: Role) -> bool {
		self.ladder
			.as_ref()
			.is_some_and(|ladder| ladder.rungs.iter().any(|rung| rung.role == role))
	}

	/// Hand `program`, drawn at `drawn`, to each rendition its gate lets
	/// encode, stamped `timestamp`; with no `program`, as for a scene not
	/// drawn since none [wanted](Self::wants) it, each skips the frame. A new
	/// canvas size or frame rate ends the renditions and probes for others,
	/// since a track never changes what it carries.
	fn feed(
		&mut self,
		program: Option<&wgpu::Texture>,
		drawn: Canvas,
		timestamp: Option<moq_net::Timestamp>,
		revision: u64,
	) {
		let renditions = &self.renditions;
		let video = &renditions.video;
		let requested = renditions.retry.load(Ordering::Acquire);
		if requested {
			self.settled = false;
		}
		if drawn != self.canvas {
			self.canvas = drawn;
			self.settled = false;
			renditions.set_video_failed(false);
			if renditions.record {
				renditions.set_control(None);
				renditions.request_retry();
			}
			// Ended before the next open, so the two never hold encode sessions
			// at once.
			self.ending
				.extend(self.ladder.take().into_iter().flat_map(|ladder| ladder.end(renditions)));
			video.retire_encoder();
		}
		// Probed beside the program clock, so drawing carries on.
		if let Some((probed, probe)) = self.probing.take_if(|(_, probe)| probe.is_finished()) {
			let probe = probe
				.join()
				.unwrap_or_else(|_| Err(anyhow::anyhow!("the encoder probe panicked")));
			// One for a canvas since left is dropped unlisted.
			if probed == self.canvas {
				// The current probe answered the pending demand. Do not let the
				// request survive into another redundant probe on the next frame.
				renditions.retry.store(false, Ordering::Release);
				match probe.and_then(|probe| renditions.start(probe)) {
					Ok((started, _)) => {
						self.settled = true;
						started.adopted(video);
						self.ladder = Some(started);
					}
					Err(err) => {
						// A failed probe is settled until a new recording or
						// go-live demand explicitly requests another attempt.
						self.settled = true;
						let message = format!("{err:#}");
						renditions.set_startup_error(err);
						renditions.set_video_failed(true);
						video.fail(message);
					}
				}
			}
		}
		if self.probing.is_none() && !self.settled {
			let requested = renditions.retry.swap(false, Ordering::AcqRel);
			if renditions.record
				&& !renditions.forced.load(Ordering::Acquire)
				&& !renditions.recording_watched.load(Ordering::Acquire)
				&& !requested
			{
				return;
			}
			let ending = std::mem::take(&mut self.ending);
			match Probe::spawn(renditions.clone(), self.canvas, ending) {
				Ok(probe) => self.probing = Some((self.canvas, probe)),
				Err(err) => {
					self.settled = true;
					let message = format!("cannot start an encoder probe: {err}");
					renditions.set_startup_error(anyhow::anyhow!("{message}"));
					renditions.set_video_failed(true);
					video.fail(message);
				}
			}
		}

		let Some(current) = &mut self.ladder else {
			video.watched.store(false, Ordering::Relaxed);
			video.encoding.store(false, Ordering::Relaxed);
			if renditions.record {
				renditions.recording_watched.store(false, Ordering::Release);
			}
			return;
		};
		let watched = current
			.rungs
			.iter()
			.any(|rung| (rung.role.published() || rung.role == Role::Program) && rung.gate.watched());
		video.watched.store(watched, Ordering::Relaxed);
		if renditions.record {
			let recording = current
				.rungs
				.iter()
				.any(|rung| rung.role == Role::Program && rung.gate.reader_wanted());
			renditions.recording_watched.store(recording, Ordering::Release);
		}
		let Some(timestamp) = timestamp else { return };
		let mut encoding = false;
		let mut failed = Vec::new();
		for (index, rung) in current.rungs.iter_mut().enumerate() {
			let role = rung.role;
			match rung.feed(&video.renditions[role as usize], program, timestamp, revision) {
				Some(step) => {
					encoding |= matches!(role, Role::Canvas | Role::Program) && matches!(step, Step::Encode(_))
				}
				None => failed.push((index, role)),
			}
		}
		video.encoding.store(encoding, Ordering::Relaxed);
		// An encoder stops only having reported why. Without the canvas size
		// the video stops; without another rendition it carries on.
		if failed.iter().any(|(_, role)| *role == Role::Canvas) {
			self.ending
				.extend(self.ladder.take().into_iter().flat_map(|ladder| ladder.end(renditions)));
		} else {
			for (index, role) in failed.into_iter().rev() {
				self.ending.push(current.remove(index, renditions));
				if role == Role::Program {
					self.renditions.set_control(None);
					// A running encoder failure is settled until a new recording,
					// go-live request, or canvas change explicitly asks for a probe.
					self.settled = true;
				}
			}
		}
	}

	/// Stop handing the renditions frames, so each encode thread publishes
	/// what it holds and finishes its track.
	fn end(mut self) -> Ended {
		let mut threads = std::mem::take(&mut self.ending);
		threads.extend(
			self.ladder
				.take()
				.into_iter()
				.flat_map(|ladder| ladder.end(&self.renditions)),
		);
		self.renditions.video.watched.store(false, Ordering::Relaxed);
		self.renditions.video.encoding.store(false, Ordering::Relaxed);
		Ended {
			threads,
			probe: self.probing.map(|(_, probe)| probe),
			detached: Vec::new(),
		}
	}
}

/// What one tick drew, for the encoders.
struct Drawn {
	/// The revision of the program texture in this frame.
	program_revision: u64,
	/// The revision of the portrait texture, if present.
	portrait_revision: Option<u64>,
	/// The program, at its canvas.
	program: (wgpu::Texture, Canvas),
	/// The portrait picture, at its canvas, while the show goes out in
	/// portrait.
	portrait: Option<(wgpu::Texture, Canvas)>,
}

/// The program video of one canvas: each of its renditions, the canvas size
/// first.
struct Ladder {
	rungs: Vec<Rung>,
}

impl Ladder {
	/// Report these renditions as the canvas's from now on.
	fn adopted(&self, video: &VideoStats) {
		let zero_copy = self
			.rungs
			.first()
			.is_some_and(|rung| rung.exporter.route() == Route::Gpu);
		video.zero_copy.store(zero_copy, Ordering::Relaxed);
		self.count(video);
	}

	/// Report how many sizes the canvas publishes.
	fn count(&self, video: &VideoStats) {
		let sizes = self.rungs.len();
		video.sizes.store(sizes, Ordering::Relaxed);
	}

	/// Stop handing the renditions frames, so each encode thread encodes those
	/// it holds, finishes its track, and returns.
	fn end(self, renditions: &Renditions) -> Vec<std::thread::JoinHandle<()>> {
		renditions.video.sizes.store(0, Ordering::Relaxed);
		let mut grants = renditions.stats.grants.lock().unwrap();
		self.rungs
			.into_iter()
			.map(|rung| {
				if let Some(grant) = &rung.grant {
					grants.remove(grant);
				}
				rung.thread
			})
			.collect()
	}

	/// Stop handing rendition `index` frames, as [`end`](Self::end) does.
	/// The canvas size left alone no longer disables below the half size,
	/// since no viewer has a smaller one to move to.
	fn remove(&mut self, index: usize, renditions: &Renditions) -> std::thread::JoinHandle<()> {
		let rung = self.rungs.remove(index);
		if let Some(grant) = &rung.grant {
			renditions.stats.grants.lock().unwrap().remove(grant);
		}
		self.count(&renditions.video);
		if rung.role == Role::Half {
			for canvas in self.rungs.iter_mut().filter(|rung| rung.role == Role::Canvas) {
				canvas.gate.alone();
			}
		}
		rung.thread
	}
}

/// One rendition of the program video, as the program clock feeds it: its
/// gate, the exporter it copies into, and the encode thread behind it.
struct Rung {
	role: Role,
	/// The catalog track name, used by destination senders.
	name: String,
	gate: Gate,
	/// Its grant's name in [`Stats::grants`]: a published rendition's alone.
	grant: Option<String>,
	/// Draws the program at the rendition's size; `None` at the canvas size.
	scaler: Option<Scaler>,
	exporter: Exporter,
	frames: MailboxSender,
	/// What the encoder was last told while skipping, so it is told once.
	skipped: Option<Step>,
	thread: std::thread::JoinHandle<()>,
}

/// Rolls back encode threads and bandwidth grants if a multi-rung startup
/// fails after one of its earlier threads has already opened.
struct StartGuard {
	rungs: Vec<Rung>,
	stats: Arc<Stats>,
	control: Arc<Mutex<Option<EncoderControl>>>,
	control_ready: watch::Sender<Option<EncoderControl>>,
	armed: bool,
}

impl StartGuard {
	fn new(
		stats: Arc<Stats>,
		control: Arc<Mutex<Option<EncoderControl>>>,
		control_ready: watch::Sender<Option<EncoderControl>>,
	) -> Self {
		Self {
			rungs: Vec::new(),
			stats,
			control,
			control_ready,
			armed: true,
		}
	}

	fn finish(mut self) -> Vec<Rung> {
		self.armed = false;
		std::mem::take(&mut self.rungs)
	}
}

impl Drop for StartGuard {
	fn drop(&mut self) {
		if !self.armed {
			return;
		}
		self.control_ready.send_replace(None);
		self.control.lock().unwrap().take();
		for rung in self.rungs.drain(..) {
			if let Some(grant) = rung.grant {
				self.stats.grants.lock().unwrap().remove(&grant);
			}
			drop(rung.frames);
			if rung.thread.join().is_err() {
				tracing::error!("an encode thread panicked during startup rollback");
			}
		}
	}
}

impl Rung {
	/// Hand the encoder `program` at `timestamp`, or tell it why not, counting
	/// in `load`: with no `program`, it hears nothing new. Returns what the gate decided,
	/// or `None` once the encoder stopped, having reported why.
	fn feed(
		&mut self,
		load: &Load,
		program: Option<&wgpu::Texture>,
		timestamp: moq_net::Timestamp,
		revision: u64,
	) -> Option<Step> {
		if self.frames.consumer_gone() {
			return None;
		}
		let step = self.gate.step();
		let message = match (step, program) {
			// Wanted only since the picture went undrawn, as when the
			// renditions opened this frame: the next frame is drawn, and
			// nothing is skipped meanwhile.
			(Step::Encode(_), None) => None,
			(Step::Encode(bitrate), Some(program)) => {
				self.skipped = None;
				let same =
					program.width() == self.exporter.size().width && program.height() == self.exporter.size().height;
				let texture = match &mut self.scaler {
					Some(_) if same => program,
					Some(scaler) if self.role == Role::Sent => scaler.fit(program, revision),
					Some(scaler) => scaler.scale(program, revision),
					None => program,
				};
				match self.exporter.copy(texture, timestamp) {
					// The pool bounds the frames in flight. Mailbox send is always
					// non-blocking, even when the encoder has not reached a skip.
					Ok(Some(pending)) => Some(Video::Frame(pending, bitrate)),
					Ok(None) => {
						load.dropped.fetch_add(1, Ordering::Relaxed);
						None
					}
					// The canvas and the exporter share a size and format, so this
					// is the GPU failing: the video stops, and the canvas keeps
					// drawing.
					Err(err) => {
						let _ = self.frames.send(Video::Failed(err));
						return None;
					}
				}
			}
			(skip, _) => (self.skipped.replace(skip) != Some(skip)).then_some(Video::Skip(skip)),
		};
		match message {
			Some(message) => self.frames.send(message).ok().map(|()| step),
			None => Some(step),
		}
	}
}

/// How often the program is drawn at `framerate`, from `start`.
fn program_clock(start: Instant, framerate: u32) -> kio::clock::Interval {
	let mut clock = kio::clock::interval_at(start, period(framerate));
	clock.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
	clock
}

fn period(framerate: u32) -> Duration {
	Duration::from_secs(1) / framerate
}

/// What the program clock hands a rendition's encoder.
enum Video {
	/// A copy of the program on its way to the encoder, to encode at this
	/// bitrate.
	Frame(Pending, bandwidth::Rate),
	/// Frames stop until the gate lets the rendition encode again: nobody
	/// watches, or the grant cannot fund it.
	Skip(Step),
	/// The program could not be copied, so the video stops.
	Failed(moq_video::Error),
	/// A shared-output command for the encoder thread, without changing its
	/// media timeline or encoder session.
	Command(EncoderCommand),
}

/// A bounded-by-content, non-blocking handoff from the program to one encoder.
/// Frames stay ordered with gap markers, while adjacent gap markers coalesce.
struct Mailbox {
	queue: VecDeque<Video>,
	sender_closed: bool,
	consumer_gone: bool,
}

struct MailboxSender {
	shared: Arc<(Mutex<Mailbox>, Condvar)>,
}

#[derive(Clone)]
struct MailboxWake {
	shared: Arc<(Mutex<Mailbox>, Condvar)>,
}

struct MailboxReceiver {
	shared: Arc<(Mutex<Mailbox>, Condvar)>,
}

fn mailbox() -> (MailboxSender, MailboxReceiver) {
	let shared = Arc::new((
		Mutex::new(Mailbox {
			queue: VecDeque::new(),
			sender_closed: false,
			consumer_gone: false,
		}),
		Condvar::new(),
	));
	(MailboxSender { shared: shared.clone() }, MailboxReceiver { shared })
}

impl MailboxSender {
	fn wake(&self) -> MailboxWake {
		MailboxWake {
			shared: self.shared.clone(),
		}
	}

	fn consumer_gone(&self) -> bool {
		self.shared.0.lock().unwrap().consumer_gone
	}

	fn send(&self, video: Video) -> Result<(), ()> {
		let (lock, wake) = &*self.shared;
		let mut mailbox = lock.lock().unwrap();
		if mailbox.consumer_gone || mailbox.sender_closed {
			return Err(());
		}
		match (mailbox.queue.back_mut(), video) {
			(Some(Video::Skip(previous)), Video::Skip(step)) => *previous = step,
			(_, video) => mailbox.queue.push_back(video),
		}
		wake.notify_one();
		Ok(())
	}
}

impl MailboxWake {
	fn send(&self, video: Video) -> Result<(), ()> {
		let (lock, wake) = &*self.shared;
		let mut mailbox = lock.lock().unwrap();
		if mailbox.consumer_gone || mailbox.sender_closed {
			return Err(());
		}
		match (mailbox.queue.back_mut(), video) {
			(Some(Video::Skip(previous)), Video::Skip(step)) => *previous = step,
			(_, video) => mailbox.queue.push_back(video),
		}
		wake.notify_one();
		Ok(())
	}
}

impl Drop for MailboxSender {
	fn drop(&mut self) {
		let (lock, wake) = &*self.shared;
		let mut mailbox = lock.lock().unwrap();
		mailbox.sender_closed = true;
		wake.notify_one();
	}
}

impl MailboxReceiver {
	fn recv(&self) -> Option<Video> {
		let (lock, wake) = &*self.shared;
		let mut mailbox = lock.lock().unwrap();
		loop {
			if let Some(video) = mailbox.queue.pop_front() {
				return Some(video);
			}
			if mailbox.sender_closed {
				return None;
			}
			mailbox = wake.wait(mailbox).unwrap();
		}
	}
}

impl Drop for MailboxReceiver {
	fn drop(&mut self) {
		let (lock, _) = &*self.shared;
		let queued = {
			let mut mailbox = lock.lock().unwrap();
			mailbox.consumer_gone = true;
			std::mem::take(&mut mailbox.queue)
		};
		// Outside the lock, so the program clock never waits on the copies'
		// release.
		drop(queued);
	}
}

/// What an encode thread runs.
struct Job {
	sessions: Sessions,
	/// How its canvas's video is doing.
	video: Arc<VideoStats>,
	/// Which of the program's renditions it is.
	role: Role,
	/// The number of the program's renditions to report the encoder under:
	/// `Some` for the canvas size alone.
	rendition: Option<u64>,
	/// Whether frames reach the encoder as GPU surfaces.
	zero_copy: bool,
	producer: moq_video::encode::Publisher,
	/// The producer's track, to see who joins it.
	track: moq_net::track::Producer,
	config: moq_video::encode::Config,
	/// Notifies go-live once the private program encoder has opened.
	ready: Option<(watch::Sender<Option<EncoderControl>>, EncoderControl)>,
	/// Receives a typed error when the private program encoder cannot open.
	startup_error: Option<Arc<Mutex<Option<anyhow::Error>>>>,
	/// Keep the encoder, and its session, while skipping frames.
	hold: bool,
	video_failed: kio::Producer<bool>,
}

/// One rendition's encoder and track, doing what its gate decided.
struct Encoder {
	track: Encoding,
	config: moq_video::encode::Config,
	joins: Joins,
	/// Where to report each encoder opened as its canvas's, under the
	/// number of the canvas's renditions: the canvas size's alone.
	report: Option<(Arc<VideoStats>, u64)>,
	/// Keep the encoder, and its session, while skipping frames.
	hold: bool,
	/// Whether the open encoder can cut a keyframe for a joining viewer.
	cuts: bool,
	/// The open encoder cannot retune, so it stays at its ceiling.
	fixed: bool,
	/// Frames were encoded since the last skip.
	encoding: bool,
	/// The catalog advertises the rendition as encoding.
	enabled: bool,
	/// Notifies go-live once the private program encoder has opened.
	program_ready: Option<(watch::Sender<Option<EncoderControl>>, EncoderControl)>,
	startup_error: Option<Arc<Mutex<Option<anyhow::Error>>>>,
	/// Go-live callers waiting for the private encoder to open.
	ready: Vec<tokio::sync::oneshot::Sender<anyhow::Result<()>>>,
	/// A live output's grant can lower the private encoder while no recording
	/// reads it. Recording clears this override to retain full quality.
	bitrate_override: Option<bandwidth::Rate>,
	video_failed: kio::Producer<bool>,
}

impl Encoder {
	fn fail_video(&self) {
		if let Ok(mut failed) = self.video_failed.write() {
			*failed = true;
		}
	}

	/// Open an encoder.
	fn open(&mut self) -> anyhow::Result<()> {
		let session = self.track.hold()?;
		let mut encoder = moq_video::encode::Encoder::new(&self.config)?;
		// Asked of a fresh encoder, whose first picture is a keyframe anyway, so
		// the cut it queues costs nothing.
		self.cuts = match encoder.cut() {
			Ok(()) => true,
			Err(moq_video::Error::CutUnsupported(name)) => {
				tracing::warn!(
					encoder = name,
					"the encoder cannot cut, so a joining viewer waits for its next keyframe"
				);
				false
			}
			Err(err) => return Err(err.into()),
		};
		self.fixed = false;
		if let Some((stats, rendition)) = &self.report {
			stats.opened_encoder(*rendition, encoder.name());
		}
		self.track.open(session, encoder)?;
		if let Some((ready, control)) = self.program_ready.take() {
			ready.send_replace(Some(control));
		}
		for ready in self.ready.drain(..) {
			let _ = ready.send(Ok(()));
		}
		Ok(())
	}

	/// Encode `frame` at `bitrate`, opening an encoder if none is.
	fn encode(&mut self, frame: &moq_video::Frame, bitrate: bandwidth::Rate) -> anyhow::Result<()> {
		let resumed = !self.encoding;
		if !self.track.is_open()
			&& let Err(err) = self.open()
		{
			if let Some(startup) = &self.startup_error {
				let message = format!("{err:#}");
				*startup.lock().unwrap() = Some(err);
				if let Some((ready, _)) = &self.program_ready {
					ready.send_replace(None);
				}
				return Err(anyhow::anyhow!("video encoder: {message}"));
			}
			return Err(err).context("video encoder");
		}
		if !self.enabled {
			// With the keyframe that resumes it.
			self.track.set_enabled(true)?;
			self.enabled = true;
		}
		self.encoding = true;
		self.retune(self.bitrate_override.unwrap_or(bitrate))?;
		if self.cuts && (resumed || self.joins.due()) {
			self.track.cut()?;
		}
		self.track.encode(frame)?;
		Ok(())
	}

	/// Skip frames as `step` says, marking the gap once, so a viewer arriving
	/// during it is not served the last group before it as if it were live,
	/// and one arriving after it starts from a keyframe.
	fn skip(&mut self, step: Step) -> anyhow::Result<()> {
		if std::mem::take(&mut self.encoding) {
			match self.hold && self.cuts {
				true => self.track.pause()?,
				// Gives the session back.
				false => self.track.discontinuity()?,
			}
		}
		let enabled = step != Step::Disabled;
		if self.enabled != enabled {
			self.track.set_enabled(enabled)?;
			self.enabled = enabled;
		}
		Ok(())
	}

	/// Move the encoder to `bitrate`, unless it cannot retune.
	fn retune(&mut self, bitrate: bandwidth::Rate) -> anyhow::Result<()> {
		if self.fixed {
			return Ok(());
		}
		match self.track.set_bitrate(bitrate) {
			Ok(()) => Ok(()),
			// Not fatal: it keeps encoding at its ceiling, and only stops
			// following the grant.
			Err(moq_scene::Error::Video(moq_video::Error::BitrateUnsupported(name))) => {
				tracing::warn!(encoder = name, "the encoder cannot follow the bandwidth grant");
				self.fixed = true;
				Ok(())
			}
			Err(err) => Err(err.into()),
		}
	}
}

/// Run a rendition's encoder: with `opened`, open it first and report how
/// that went there, then encode program frames until the program clock ends
/// the rendition, and finish its track.
///
/// A failure aborts the track, so viewers see that it failed rather than a
/// track that went away unfinished.
fn encode(job: Job, opened: Option<tokio::sync::oneshot::Sender<anyhow::Result<()>>>, video: MailboxReceiver) {
	let Job {
		sessions,
		video: stats,
		role,
		rendition,
		zero_copy,
		producer,
		track,
		config,
		ready,
		startup_error,
		hold,
		video_failed,
	} = job;
	let size = config.size();
	// Built here, since an encoder stays on the thread that opened it.
	let mut encoder = Encoder {
		track: Encoding::new(producer, sessions),
		joins: Joins::new(track),
		report: rendition.map(|rendition| (stats.clone(), rendition)),
		config,
		hold,
		cuts: false,
		fixed: false,
		encoding: false,
		enabled: true,
		program_ready: ready,
		startup_error,
		ready: Vec::new(),
		bitrate_override: None,
		video_failed,
	};
	// The canvas size failing stops the video; another rendition failing
	// leaves it to the canvas size.
	let load = &stats.renditions[role as usize];
	let fail = |err: &anyhow::Error| match role {
		Role::Canvas => stats.fail(format!("{err:#}")),
		_ => load.fail(format!("{}x{}: {err:#}", size.width, size.height)),
	};
	if let Some(opened) = opened {
		let open = encoder.open();
		match open {
			Ok(()) => {
				let _ = opened.send(Ok(()));
			}
			Err(err) => {
				let err = err.context("video encoder");
				if role == Role::Program {
					encoder.fail_video();
				}
				fail(&err);
				for ready in encoder.ready.drain(..) {
					let _ = ready.send(Err(anyhow::anyhow!("{err:#}")));
				}
				encoder.track.abort();
				let _ = opened.send(Err(err));
				return;
			}
		}
	}

	match encode_frames(load, video, &mut encoder, zero_copy) {
		// Publishes what the encoder still holds before the track ends, so a
		// rendition's last pictures are not lost to a resize or to quitting. A
		// failure aborts it.
		Ok(()) => {
			if let Err(err) = encoder.track.finish() {
				fail(&err.into());
			}
		}
		Err(err) => {
			if role == Role::Program {
				encoder.fail_video();
			}
			fail(&err);
			encoder.track.abort();
		}
	}
}

fn handle_encoder_command(encoder: &mut Encoder, command: EncoderCommand) {
	match command {
		EncoderCommand::Attach {
			id,
			producer,
			demand,
			opened,
		} => match encoder.track.attach(id, *producer, demand) {
			Ok(()) if encoder.track.is_open() => {
				encoder.hold = true;
				if let Some(opened) = opened {
					let _ = opened.send(Ok(()));
				}
			}
			Ok(()) => {
				encoder.hold = true;
				if let Some(opened) = opened {
					encoder.ready.push(opened);
				}
			}
			Err(err) => {
				let detail = format!("{err}");
				if let Some(opened) = opened {
					let _ = opened.send(Err(anyhow::anyhow!(detail.clone())));
				}
				tracing::warn!(output = id, error = %detail, "cannot attach shared video output");
			}
		},
		EncoderCommand::SetOutput { id, enabled, cut } => {
			if let Err(err) = encoder.track.set_output(id, enabled, cut) {
				tracing::warn!(output = id, %err, "cannot update shared video output");
			}
		}
		EncoderCommand::SetBitrate { bitrate } => {
			encoder.bitrate_override = bitrate;
		}
		EncoderCommand::Detach { id, done } => {
			// Flush the shared output without taking the private encoder
			// session. The recording can continue encoding after live ends.
			let flushed = encoder.track.flush();
			if let Err(err) = &flushed {
				tracing::warn!(output = id, %err, "cannot flush shared video output");
			}
			let detached = encoder.track.detach(id);
			if let Err(err) = &detached {
				tracing::warn!(output = id, %err, "cannot detach shared video output");
			}
			if let Some(done) = done {
				let result = flushed.and(detached).map_err(anyhow::Error::from);
				let _ = done.send(result);
			}
			encoder.hold = encoder.track.has_outputs();
			if !encoder.hold
				&& !encoder.encoding
				&& let Err(err) = encoder.track.discontinuity()
			{
				tracing::warn!(output = id, %err, "cannot release the idle encoder session");
			}
			// This override belongs to the live output. The private encoder can
			// outlive it for a recording, so do not carry the old grant into the
			// next off-air recording or stream.
			encoder.bitrate_override = None;
		}
	}
}

fn encode_frames(load: &Load, video: MailboxReceiver, encoder: &mut Encoder, zero_copy: bool) -> anyhow::Result<()> {
	while let Some(video) = video.recv() {
		let (pending, bitrate) = match video {
			Video::Frame(pending, bitrate) => (pending, bitrate),
			Video::Skip(step) => {
				encoder.skip(step).context("video")?;
				continue;
			}
			Video::Failed(err) => {
				return Err(err).context("copying the program");
			}
			Video::Command(command) => {
				handle_encoder_command(encoder, command);
				continue;
			}
		};
		let start = Instant::now();
		let frame = pending.wait().context("copying the program")?;
		load.copy_us
			.store(start.elapsed().as_micros() as u64, Ordering::Relaxed);
		load.copied.fetch_add(1, Ordering::Relaxed);
		if !zero_copy {
			load.read_back.fetch_add(1, Ordering::Relaxed);
		}

		let start = Instant::now();
		encoder.encode(&frame, bitrate).context("video")?;
		load.encode_us
			.store(start.elapsed().as_micros() as u64, Ordering::Relaxed);
		load.encoded.fetch_add(1, Ordering::Relaxed);
	}
	Ok(())
}

/// What browser sources run in: this executable, which `main` hands to
/// `moq_scene::browser::child` when it is started as their helper, on the
/// user's browser profile.
fn browser(gpu: &Gpu) -> anyhow::Result<Option<moq_scene::browser::Helper>> {
	if !cfg!(feature = "cef") {
		return Ok(None);
	}
	let program = std::env::current_exe().context("cannot find the studio's executable")?;
	Ok(Some(moq_scene::browser::Helper::new(
		program,
		browser_profile()?,
		&gpu.adapter,
		&gpu.device,
		&gpu.queue,
	)))
}

/// Where browser sources keep their cookies and logins, whichever scene file
/// is open: `browser` in the studio's own data directory, the user's
/// (`$XDG_DATA_HOME/moq-studio` on Linux, `Application Support` on macOS,
/// `%APPDATA%` on Windows).
fn browser_profile() -> anyhow::Result<PathBuf> {
	let dir = crate::data_dir().context("no home directory to keep the browser profile in")?;
	Ok(dir.join("browser"))
}

/// Where the system picker's grants for the scene file at `scene` are kept:
/// `moq-studio/portal.toml` in the user's state directory, on Linux, the one
/// platform with the picker.
fn grants(scene: &Path) -> anyhow::Result<Option<moq_scene::Grants>> {
	if !cfg!(target_os = "linux") {
		return Ok(None);
	}
	let file = xdg("XDG_STATE_HOME", ".local/state")?.join("moq-studio/portal.toml");
	Ok(Some(moq_scene::Grants::new(file, &grant_key(scene)?)))
}

/// A fresh show must ask the picker even if its path once held another show.
pub(crate) fn replace_scene(scene: &Path, write: impl FnOnce() -> anyhow::Result<()>) -> anyhow::Result<()> {
	match grants(scene)? {
		Some(grants) => grants.replace(write),
		None => write(),
	}
}

/// Keep the system picker's grants of the scene file that had the key `from`,
/// [`grant_key`] taken before a rename, under the scene file now at `to`.
pub(crate) fn move_grants(from: &Path, to: &Path) -> anyhow::Result<()> {
	let to = grant_key(to)?;
	if to == from {
		return Ok(());
	}
	let Some(grants) = grants(from)? else { return Ok(()) };
	grants.rename(&to)?;
	Ok(())
}

/// The one path the scene file at `scene` keeps its grants under, however
/// it was named: with `..` and symlinks resolved, so opening it another way
/// shows no picker again. A scene file not written yet resolves as autosave
/// will write it, through any dangling symlinks and then its directory, so it
/// keeps the key it gets once written.
pub(crate) fn grant_key(scene: &Path) -> std::io::Result<PathBuf> {
	let scene = std::path::absolute(crate::autosave::resolve(scene)?)?;
	if let Ok(scene) = std::fs::canonicalize(&scene) {
		return Ok(scene);
	}
	let resolved = scene
		.parent()
		.zip(scene.file_name())
		.and_then(|(dir, name)| Some(std::fs::canonicalize(dir).ok()?.join(name)));
	Ok(resolved.unwrap_or(scene))
}

/// The XDG base directory `var` names, or `fallback` under the home directory.
fn xdg(var: &str, fallback: &str) -> anyhow::Result<PathBuf> {
	match std::env::var_os(var).map(PathBuf::from) {
		// The spec ignores a relative one.
		Some(dir) if dir.is_absolute() => Ok(dir),
		_ => {
			let home = std::env::var_os("HOME").with_context(|| format!("no HOME to find {var}'s default in"))?;
			Ok(PathBuf::from(home).join(fallback))
		}
	}
}

/// Share the engine runtime except where a capture device needs its own
/// thread. The receiver closes once the driver has finished.
fn spawn(runtime: &tokio::runtime::Handle, driver: Driver) -> tokio::sync::oneshot::Receiver<()> {
	let (running, ended) = tokio::sync::oneshot::channel::<()>();
	let driver = match driver.into_task() {
		Ok(task) => {
			runtime.spawn(async move {
				let _running = running;
				task.await;
			});
			return ended;
		}
		Err(driver) => *driver,
	};
	// Handed over once the thread exists, since a failed spawn drops what it
	// was given and the driver must stay here to report why.
	let (handoff, received) = mpsc::sync_channel::<Driver>(1);
	let name = format!("source-{}", driver.name());
	let started = clocked(name, async move || {
		let _running = running;
		if let Ok(driver) = received.recv() {
			driver.run().await;
		}
	});
	match started {
		Ok(_) => {
			if let Err(mpsc::SendError(driver)) = handoff.send(driver) {
				driver.fail("the source thread stopped");
			}
		}
		Err(err) => driver.fail(format!("{err:#}")),
	}
	ended
}

/// Start a thread called `name` that runs `task` with its own clock and IO,
/// returning why if either cannot start.
pub(crate) fn clocked(
	name: String,
	task: impl AsyncFnOnce() + Send + 'static,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
	// The thread starts before its runtime is built and handed over, since a
	// runtime dropped in the async caller, as a refused spawn would, panics.
	let (handoff, received) = mpsc::sync_channel::<tokio::runtime::Runtime>(1);
	let thread = std::thread::Builder::new()
		.name(name.clone())
		.spawn(move || {
			if let Ok(runtime) = received.recv() {
				runtime.block_on(task());
			}
		})
		.with_context(|| format!("cannot start the {name} thread"))?;
	let runtime = tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()
		.with_context(|| format!("cannot start the {name} runtime"))?;
	if let Err(mpsc::SendError(runtime)) = handoff.send(runtime) {
		runtime.shutdown_background();
		anyhow::bail!("the {name} thread stopped");
	}
	Ok(thread)
}

#[cfg(test)]
pub(crate) mod tests {
	use moq_mux::catalog::Stream;
	use moq_net::origin::RouteKind;

	use super::*;

	#[path = "color_test.rs"]
	mod color_test;
	#[path = "destinations_test.rs"]
	mod destinations_test;

	#[path = "lift_test.rs"]
	mod lift_test;

	#[path = "closing_test.rs"]
	mod closing_test;

	#[path = "audio_clock.rs"]
	mod audio_clock;
	#[path = "sources_test.rs"]
	mod sources_test;

	/// Bounds each step, so a stall fails rather than hangs.
	const TIMEOUT: Duration = Duration::from_secs(30);

	#[derive(Clone, Copy, Debug, PartialEq, Eq)]
	enum MailboxItem {
		Frame(char),
		Skip(Step),
		Command,
	}

	impl MailboxItem {
		fn video(self) -> Video {
			match self {
				// A failed copy is still a non-skip item for the mailbox ordering
				// model. The error label lets the test recover its identity.
				Self::Frame(label) => Video::Failed(moq_video::Error::UnsupportedConfig(label.to_string())),
				Self::Skip(step) => Video::Skip(step),
				Self::Command => Video::Command(EncoderCommand::SetBitrate { bitrate: None }),
			}
		}
	}

	fn mailbox_item(video: Video) -> MailboxItem {
		match video {
			Video::Failed(moq_video::Error::UnsupportedConfig(label)) => {
				MailboxItem::Frame(label.chars().next().unwrap())
			}
			Video::Skip(step) => MailboxItem::Skip(step),
			Video::Command(_) => MailboxItem::Command,
			_ => panic!("the mailbox test has no frame identity for this video"),
		}
	}

	fn mailbox_model(items: &[MailboxItem]) -> Vec<MailboxItem> {
		let mut model = Vec::new();
		for &item in items {
			match (model.last_mut(), item) {
				(Some(MailboxItem::Skip(previous)), MailboxItem::Skip(step)) => *previous = step,
				_ => model.push(item),
			}
		}
		model
	}

	fn mailbox_actual(items: &[MailboxItem]) -> Vec<MailboxItem> {
		let (sender, receiver) = mailbox();
		for &item in items {
			sender.send(item.video()).unwrap();
		}
		drop(sender);
		let mut actual = Vec::new();
		while let Some(video) = receiver.recv() {
			actual.push(mailbox_item(video));
		}
		actual
	}

	/// Exhaustively compares the mailbox with a small FIFO model. It covers
	/// frame/skip ordering, all skip transitions, and sender-close draining.
	#[test]
	fn mailbox_matches_the_fifo_coalescing_model() {
		let values = [
			MailboxItem::Frame('a'),
			MailboxItem::Skip(Step::Idle),
			MailboxItem::Skip(Step::Disabled),
			MailboxItem::Frame('b'),
			MailboxItem::Command,
		];
		for length in 0..=6 {
			for mut code in 0..values.len().pow(length as u32) {
				let mut items = Vec::with_capacity(length);
				for _ in 0..length {
					items.push(values[code % values.len()]);
					code /= values.len();
				}
				assert_eq!(mailbox_actual(&items), mailbox_model(&items), "{items:?}");
			}
		}
	}

	/// A parked consumer cannot make repeated gate transitions grow the queue.
	#[test]
	fn mailbox_coalesces_a_parked_consumer_and_detects_exit() {
		let (sender, receiver) = mailbox();
		for index in 0..(Exporter::DEPTH + 100) {
			let step = if index % 2 == 0 { Step::Idle } else { Step::Disabled };
			sender.send(Video::Skip(step)).unwrap();
		}
		let shared = sender.shared.0.lock().unwrap();
		assert_eq!(shared.queue.len(), 1);
		assert!(matches!(shared.queue.front(), Some(Video::Skip(Step::Idle))));
		drop(shared);
		sender
			.send(Video::Failed(moq_video::Error::UnsupportedConfig("queued".into())))
			.unwrap();
		drop(receiver);
		assert!(sender.shared.0.lock().unwrap().queue.is_empty());
		assert!(sender.send(Video::Skip(Step::Idle)).is_err());
	}

	/// A half size whose encoder stopped is dropped at the next frame, even one
	/// it would hear nothing of: its share of the connection goes back, and the
	/// canvas size left alone no longer disables below it.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn a_stopped_half_size_leaves_the_canvas_alone() {
		let mut broadcast = moq_net::broadcast::Info::new().produce();
		let config = moq_mux::catalog::Config::default().with_catalog(Default::default());
		let stats = Arc::new(Stats::default());
		let renditions = Renditions {
			gpu: Gpu::new(Gpu::BACKENDS).await.expect("a GPU"),
			catalog: moq_scene::publish::Catalog::new(&mut broadcast, config).unwrap(),
			broadcast,
			record: false,
			purpose: Purpose::Published,
			bandwidth: bandwidth::Allocator::unlimited(),
			on_demand: true,
			live: false,
			stats: stats.clone(),
			video: stats.video.clone(),
			preference: 0,
			control: Arc::default(),
			control_ready: watch::Sender::new(None),
			startup_error: Arc::default(),
			forced: Arc::default(),
			recording_watched: Arc::default(),
			retry: Arc::default(),
			video_failed: kio::Producer::default(),
			generation: Arc::default(),
		};
		let canvas = red_canvas().canvas;
		let mut line = Line::open(renditions, canvas).await;
		let feed = |line: &mut Line| line.feed(None, canvas, Some(moq_net::Timestamp::unscaled(0)), 0);
		let roles = |line: &Line| -> Vec<Role> {
			let rungs = &line.ladder.as_ref().expect("the renditions carry on").rungs;
			rungs.iter().map(|rung| rung.role).collect()
		};
		// Told that nobody watches, each encoder has nothing more to hear.
		feed(&mut line);
		assert_eq!(roles(&line), [Role::Canvas, Role::Half]);
		assert_eq!(stats.grants().len(), 2);
		let low = bandwidth::Rate::from_kbps(1);
		let rungs = &mut line.ladder.as_mut().unwrap().rungs;
		assert_eq!(rungs[0].gate.granted(low), moq_mux::rate::Target::Disabled);

		let (frames, stopped) = mailbox();
		drop(stopped);
		rungs[1].frames = frames;
		feed(&mut line);
		assert_eq!(roles(&line), [Role::Canvas]);
		let rungs = &mut line.ladder.as_mut().unwrap().rungs;
		assert_eq!(
			stats.grants().into_keys().collect::<Vec<_>>(),
			[rungs[0].grant.clone().unwrap()]
		);
		assert_ne!(rungs[0].gate.granted(low), moq_mux::rate::Target::Disabled);
		line.end().join();
	}

	/// One scene file keeps one grant key however it is named, written yet
	/// or not.
	#[cfg(unix)]
	#[test]
	fn a_scene_file_has_one_grant_key_however_it_is_named() {
		let dir = tempfile::tempdir().unwrap();
		let dir = std::fs::canonicalize(dir.path()).unwrap();
		std::fs::create_dir(dir.join("sub")).unwrap();
		std::os::unix::fs::symlink(dir.join("sub"), dir.join("link")).unwrap();
		let scene = dir.join("show.toml");
		// A dangling chain of links, which autosave creates the scene file through.
		std::os::unix::fs::symlink("../show.toml", dir.join("sub/middle.toml")).unwrap();
		std::os::unix::fs::symlink("link/middle.toml", dir.join("chain.toml")).unwrap();
		let names = [
			scene.clone(),
			dir.join("sub/../show.toml"),
			dir.join("link/../show.toml"),
			dir.join("chain.toml"),
		];

		let unwritten: Vec<_> = names.iter().map(|name| grant_key(name).unwrap()).collect();
		std::fs::write(&scene, "").unwrap();
		std::os::unix::fs::symlink(&scene, dir.join("alias.toml")).unwrap();
		for name in names.iter().chain([&dir.join("alias.toml")]) {
			assert_eq!(grant_key(name).unwrap(), scene, "{name:?}");
		}
		assert!(unwritten.iter().all(|key| *key == scene), "{unwritten:?}");
	}

	/// Start a studio recording into `recordings`, and go live on `relays`
	/// as `studio` unless there are none.
	async fn start(
		gpu: Gpu,
		relays: Vec<Relay>,
		recordings: &Path,
		autosave: Autosave,
		collection: Collection,
	) -> anyhow::Result<Arc<Engine>> {
		let launch = Launch {
			gpu,
			recordings: recordings.to_path_buf(),
			sessions: Sessions::default(),
			windowed: false,
		};
		let engine = Engine::start(launch, autosave, collection).await?;
		if !relays.is_empty() {
			let destination = Destination {
				relays,
				broadcast: "studio".into(),
				on_demand: false,
				outputs: Vec::new(),
			};
			engine.go_live(destination).await?;
		}
		Ok(engine)
	}

	/// End `engine` as quitting does, and fail unless its last reference drops.
	/// A test that starts an engine finishes here, so it never leaks one.
	pub(crate) async fn shutdown_engine(engine: Arc<Engine>) {
		let stopping = engine.clone();
		// It joins threads, so off the test's runtime.
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
		engine.autosave.close();
		engine.release().await.expect("the engine is released");
	}

	/// A relay of its own, running, with a client that trusts it, what it
	/// routes, and the config that makes another client for it.
	async fn test_relay() -> (Relay, moq_net::origin::Consumer, moq_tokio::connect::Config) {
		moq_tokio::crypto::install_default();
		let fixture = moq_relay::test_relay().await.expect("test relay");
		let ready = fixture.relay.ready();
		let routes = fixture.relay.cluster().origin.consume();
		tokio::spawn(fixture.relay.run());
		ready.wait().await.expect("relay ready");
		let mut client = moq_tokio::connect::Config::default();
		client.tls.fingerprint = vec![fixture.fingerprint.clone()];
		let config = client;
		let client = config.clone().init(Default::default()).expect("client");
		let relay = Relay {
			client,
			url: fixture.url,
		};
		(relay, routes, config)
	}

	/// A small canvas filled red, at two sizes.
	fn red_canvas() -> Collection {
		let mut collection = Collection::new();
		collection.canvas = moq_scene::Canvas {
			width: 640,
			height: 360,
			framerate: 30,
		};
		collection.sources.insert(
			"red".into(),
			moq_scene::Source::Color {
				color: moq_scene::Rgba([255, 0, 0, 255]),
			},
		);
		collection.scenes[0]
			.items
			.push(moq_scene::Item::new("red", moq_scene::Rect::fill(&collection.canvas)));
		collection
	}

	/// Frames the recording's own encoder encoded.
	fn recorded(engine: &Engine) -> u64 {
		engine.stats.recording.renditions[Role::Program as usize]
			.encoded
			.load(Ordering::Relaxed)
	}

	/// Wait until the recording's own encoder encoded `frames` program frames.
	async fn encoded(engine: &Engine, frames: u64) {
		kio::clock::timeout(TIMEOUT, async {
			while recorded(engine) < frames {
				kio::clock::sleep(Duration::from_millis(100)).await;
			}
		})
		.await
		.expect("the recording encodes the program");
	}

	/// Finish the recording, and return the handler of every track holding
	/// samples in each file, by file.
	async fn finished(recorder: &record::Recorder) -> Vec<Vec<String>> {
		recorder.stop();
		done(recorder).await
	}

	/// Wait for the recording to finish, and return the handler of every
	/// track holding samples in each file, by file.
	async fn done(recorder: &record::Recorder) -> Vec<Vec<String>> {
		kio::clock::timeout(TIMEOUT, recorder.done())
			.await
			.expect("the recording finishes");

		let status = recorder.status().expect("a recording");
		status
			.files
			.iter()
			.map(|file| {
				assert_eq!(file.finished, Some(record::Finished::Saved), "{}", file.path.display());
				let data = std::fs::read(&file.path).unwrap();
				let reader = moq_mux::container::mp4::Reader::new(std::io::Cursor::new(data))
					.expect("the recording is readable fMP4");
				let mut handlers: Vec<_> = reader
					.tracks()
					.iter()
					.filter(|track| !track.samples.is_empty())
					.map(|track| match track.config {
						moq_mux::container::mp4::Config::Video(_) => "vide",
						moq_mux::container::mp4::Config::Audio(_) => "soun",
						_ => "unknown",
					})
					.map(String::from)
					.collect();
				handlers.sort();
				handlers
			})
			.collect()
	}

	/// A crash can leave the last fragment cut short. The completed fragments
	/// before it must still be readable by the MP4 reader.
	fn truncated_recording(path: &Path, dir: &Path) {
		use mp4_atom::DecodeMaybe;

		let bytes = std::fs::read(path).expect("recording bytes");
		let mut cursor = std::io::Cursor::new(bytes.as_slice());
		let mut cut = None;
		while let Some(atom) = mp4_atom::Any::decode_maybe(&mut cursor).expect("recording atoms") {
			if matches!(atom, mp4_atom::Any::Mdat(_)) {
				let end = cursor.position() as usize;
				if end < bytes.len() {
					cut = Some(end);
				}
			}
		}
		let cut = cut.expect("the recording has a completed fragment before its final fragment");
		assert!(cut > 0, "the recording has a fragment to truncate");
		let path = dir.join("crashed.mp4");
		std::fs::write(&path, &bytes[..cut]).expect("truncated recording");
		let reader = moq_mux::container::mp4::Reader::new(std::io::Cursor::new(&bytes[..cut]))
			.expect("completed fragments remain playable after a crash");
		assert!(reader.tracks().iter().any(|track| {
			!track.samples.is_empty() && matches!(track.config, moq_mux::container::mp4::Config::Video(_))
		}));
	}

	/// Exit owns an unpolled opening, even if its result arrives after the
	/// wait expired. The real quit path must run outside the task's block_on.
	#[test]
	#[ignore = "needs a GPU device; run by just render-sw"]
	fn quitting_during_opening_releases_the_show() {
		let runtime = tokio::runtime::Runtime::new().unwrap();
		let _entered = runtime.enter();
		let gpu = runtime.block_on(Gpu::new(Gpu::BACKENDS)).expect("a GPU");
		for late in [false, true] {
			let dir = tempfile::tempdir().unwrap();
			let path = dir.path().join("show.toml");
			let (autosave, _) = Autosave::open(path.clone()).unwrap();
			let engine = runtime
				.block_on(start(gpu.clone(), Vec::new(), dir.path(), autosave, red_canvas()))
				.unwrap();
			let mut dropped = engine.dropped.subscribe();
			let stopped = engine.stopped.subscribe();
			let stream = crate::stream::Stream::load(
				&path,
				Default::default(),
				Default::default(),
				Default::default(),
				crate::stream::Credentials::memory(),
			)
			.unwrap();
			let started = crate::Started::default();
			let (send, receive) = tokio::sync::oneshot::channel();
			started.open(runtime.handle(), move || async move {
				receive.await.unwrap();
				(None, Ok((engine, stream)))
			});
			assert!(started.poll().is_none());
			if late {
				assert!(started.finish_opening(Duration::ZERO).is_none());
				send.send(()).unwrap();
			} else {
				send.send(()).unwrap();
				started.opening.lock().unwrap().as_mut().unwrap().wait();
				crate::quit(started.take().expect("the unpolled engine"), runtime.handle()).unwrap();
			}
			assert!(started.take().is_none());
			let closed = runtime
				.block_on(kio::clock::timeout(TIMEOUT, dropped.changed()))
				.unwrap();
			assert!(closed.is_err(), "the engine dropped");
			assert!(*stopped.borrow(), "quit stopped the engine");
			assert!(crate::inuse::take(&path).unwrap().is_some(), "the show is free");
		}
	}

	/// A picture stalled on program is reported once, with the duration
	/// shown on the layer's row.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn a_stalled_picture_is_reported_once() {
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
			.await
			.expect("the studio starts");
		assert!(
			engine.state.lock().unwrap().sources.get("red").is_some(),
			"the source starts"
		);
		let secs = Duration::from_secs;
		engine.state.lock().unwrap().stalled.insert("red".into(), secs(4));
		let now = kio::clock::now();
		let local = engine.local(now);
		assert_eq!(local.stalled.len(), 1, "{local:?}");
		assert_eq!(local.stalled[0].0, "red");
		assert_eq!(local.stalled[0].1, source::Stall::Picture(secs(4)));
		assert!(local.stopped.is_empty(), "{local:?}");
		assert!(engine.state.lock().unwrap().picture_stalled("red", now));
		shutdown_engine(engine).await;
	}

	/// Without a relay, a recording encodes the program on its own and saves it
	/// as a fragmented MP4 holding its video and audio. The color source
	/// publishes a still, which has no file of its own. A canvas change goes on
	/// in a new file.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn the_program_records_without_a_relay() {
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
			.await
			.expect("the studio starts");
		assert_eq!(engine.on_air(), OnAir::Off);
		assert_eq!(recorded(&engine), 0);
		assert_eq!(
			engine.stats.sessions.open(),
			0,
			"nothing encodes without a relay or a recording"
		);

		engine.recorder.start().expect("recording starts");
		// Long enough for the first group to close, so the video has a fragment.
		encoded(&engine, 90).await;
		// Only the recording's own encoder: nobody watches the published sizes.
		assert_eq!(engine.stats.video.renditions[0].encoded.load(Ordering::Relaxed), 0);
		assert_eq!(engine.stats.sessions.open(), 1);
		{
			let mut state = engine.state.lock().unwrap();
			let mut draft = state.collection().draft("Turn the recording canvas");
			let canvas = state.collection().canvas.turned();
			draft.set_canvas(canvas).unwrap();
			state.commit(draft, None).unwrap();
		}
		encoded(&engine, 90 + 90).await;
		// Test the bytes while the writer is still producing fMP4. A clean
		// finish replaces the crash-safe header with a regular MP4 index.
		let status = engine.recorder.status().unwrap();
		truncated_recording(&status.files.last().unwrap().path, dir.path());
		let files = finished(&engine.recorder).await;
		assert_eq!(files, [["soun", "vide"], ["soun", "vide"]]);

		{
			let mut state = engine.state.lock().unwrap();
			let mut scenes = state.collection().audio_scenes.clone();
			scenes.push(moq_scene::AudioScene {
				recorded: true,
				..moq_scene::AudioScene::new("Full")
			});
			let mut draft = state.collection().draft("Record `Full`");
			draft.set_audio_scenes(scenes).unwrap();
			state.commit(draft, None).unwrap();
		}

		// Quitting while recording reads the program until stopping ends its
		// tracks, into the one file. Then the recording's catalog ends.
		engine.recorder.start().expect("recording starts");
		let frames = recorded(&engine);
		encoded(&engine, frames + 90).await;
		let recording = engine.program.recording.broadcast().consume();
		let mut listed = moq_mux::catalog::Consumer::<()>::new(&recording, Default::default())
			.await
			.expect("the recording's catalog");
		engine.recorder.close();
		let stopping = engine.clone();
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
		let files = done(&engine.recorder).await;
		assert_eq!(files, [["soun", "vide"]]);
		let stats = engine.stats.clone();
		shutdown_engine(engine).await;
		kio::clock::timeout(TIMEOUT, async {
			while listed.next().await.expect("the recording's catalog finishes").is_some() {}
		})
		.await
		.expect("both catalogs end");
		assert!(stats.error().is_none());
	}

	/// A pad takes its scene by the show's transition, and takes nothing for
	/// the scene already on program or a missing scene. The panic key then cuts at once to the safe scene,
	/// even part way through the transition.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn a_pad_takes_and_the_panic_key_cuts_to_safety() {
		let dir = tempfile::tempdir().unwrap();
		let mut loaded = red_canvas();
		let collection = &mut loaded;
		collection.transition = moq_scene::Transition::Fade {
			duration: Duration::from_secs(60),
		};
		let logo = moq_scene::Item::new("red", moq_scene::Rect::fill(&collection.canvas));
		collection.top.push(logo);
		let main = collection.scenes[0].id;
		let mut brb = moq_scene::Scene::new("BRB");
		brb.safe = true;
		collection.scenes.extend([moq_scene::Scene::new("Guest"), brb]);
		let [guest, brb] = [1, 2].map(|index| collection.scenes[index].id);
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");
		{
			let mut state = engine.state.lock().unwrap();
			let now = kio::clock::now();
			let takes = state.takes;
			state.take(main, now).expect("already on program");
			assert!(state.take(SceneId::fresh(), now).is_err());
			assert_eq!(state.takes, takes, "none of them took anything");
			assert_eq!(state.compositor.program_scene(), Some(main));

			state.take(guest, now).unwrap();
			assert_eq!(state.compositor.program_scene(), Some(guest));
			assert!(state.compositor.transitioning(), "by the show's fade");
			assert_eq!(state.takes, takes + 1);

			let said = state.panic(&[]).unwrap();
			assert_eq!(
				said,
				"no microphone or guest was on, and hid `red` from the always-on-top layers, and cut to `BRB`"
			);
			assert_eq!(state.compositor.program_scene(), Some(brb));
			assert!(!state.compositor.transitioning(), "a cut, at once");
			assert_eq!(state.takes, takes + 2);
			assert!(!state.collection.top[0].visible, "the always-on-top layer is off");
			let said = state.panic(&[]).unwrap();
			assert_eq!(
				said,
				"no microphone or guest was on, and no always-on-top layer was shown, and `BRB` is on program"
			);
			assert_eq!(state.takes, takes + 2);
			state.undo().unwrap();
			assert!(state.collection.top[0].visible, "one undo brings it back");

			// Mid-fade into the safe scene, the panic key still cuts, so what
			// the fade leaves goes off at once.
			state.take(main, now).unwrap();
			state.take(brb, now).unwrap();
			assert!(state.compositor.transitioning());
			let said = state.panic(&[]).unwrap();
			assert_eq!(
				said,
				"no microphone or guest was on, and hid `red` from the always-on-top layers, and cut to `BRB`"
			);
			assert!(!state.compositor.transitioning(), "a cut, at once");
			assert_eq!(state.takes, takes + 5);
		}
		shutdown_engine(engine).await;
	}

	/// Two scenes that swap names keep their places, one on program in a
	/// transition from the other, then one open off air, as does undoing it;
	/// a name saved before still finds the scene it meant.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn scenes_swapping_names_keep_their_places() {
		let dir = tempfile::tempdir().unwrap();
		let mut loaded = red_canvas();
		loaded.transition = moq_scene::Transition::Fade {
			duration: Duration::from_secs(60),
		};
		loaded.scenes[0].name = "Main".into();
		loaded.scenes.push(moq_scene::Scene::new("Guest"));
		let [main, guest] = [0, 1].map(|index| loaded.scenes[index].id);
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");
		{
			let mut state = engine.state.lock().unwrap();
			let swap = |state: &mut State| {
				let mut draft = state.collection().draft("Swap names");
				draft.rename_scene(0, "swap").unwrap();
				draft.rename_scene(1, "Main").unwrap();
				draft.rename_scene(0, "Guest").unwrap();
				state.commit(draft, None).unwrap();
				assert_eq!(state.collection().scene_id("Guest"), Some(main));
				assert_eq!(state.collection().scene_id("Main"), Some(guest));
				assert_eq!(state.named("Main").unwrap(), main, "as its key was saved");
			};

			state.take(guest, kio::clock::now()).unwrap();
			assert!(state.compositor.transitioning());
			swap(&mut state);
			let staged = |state: &State| (state.compositor.program_scene(), state.off_air());
			assert_eq!(staged(&state), (Some(guest), None));
			assert!(state.seen(main).is_some(), "still leaving in the fade");
			state.undo().unwrap();
			assert_eq!(staged(&state), (Some(guest), None));
			assert!(state.compositor.transitioning());
			assert_eq!(state.named("Main").unwrap(), main, "through both renames");
			state.end_transition();

			state.take_renames();
			state.open_off_air(main).unwrap();
			swap(&mut state);
			assert_eq!(staged(&state), (Some(guest), Some(main)));
			state.undo().unwrap();
			state.redo().unwrap();
			assert_eq!(staged(&state), (Some(guest), Some(main)));
			state.take(main, kio::clock::now()).unwrap();
			assert_eq!(staged(&state), (Some(main), None));
		}
		shutdown_engine(engine).await;
	}

	/// Any scene opens off air and stays
	/// off program until taken. The scene on program is never open off air:
	/// opening it, or taking any scene, goes back to live.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn a_scene_opens_off_air_until_taken() {
		let dir = tempfile::tempdir().unwrap();
		let mut loaded = red_canvas();
		let collection = &mut loaded;
		collection.transition = moq_scene::Transition::Fade {
			duration: Duration::from_secs(60),
		};
		let main = collection.scenes[0].name.clone();
		collection.scenes.push(moq_scene::Scene::new("Guest"));
		let [live, guest] = [0, 1].map(|index| collection.scenes[index].id);
		let host = moq_scene::Source::Broadcast { path: "host".into() };
		collection.sources.insert("host".into(), host);
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");
		{
			let mut state = engine.state.lock().unwrap();
			let now = kio::clock::now();
			let takes = state.takes;
			assert_eq!(state.off_air(), None);

			// Panic without a safe scene leaves an off-air edit staged.
			state.open_off_air(guest).unwrap();
			let said = state.panic(&[]).unwrap();
			assert!(said.ends_with("no scene is marked safe to cut to"));
			assert_eq!(state.off_air(), Some(guest));
			state.back_to_live();

			state.open_off_air(guest).unwrap();
			assert_eq!(state.off_air(), Some(guest));
			assert_eq!(state.compositor.program_scene(), Some(live), "still on air");
			assert_eq!(state.takes, takes);
			state.open_off_air(live).unwrap();
			assert_eq!(state.off_air(), None, "the scene on air is edited live");

			state.open_off_air(guest).unwrap();
			assert!(state.take(SceneId::fresh(), now).is_err());
			assert_eq!(state.off_air(), Some(guest), "a refused take changes nothing");
			assert_eq!(state.compositor.program_scene(), Some(live));
			state.take(live, now).unwrap();
			assert_eq!(state.off_air(), None, "taking the scene on air goes back to live");

			state.open_off_air(guest).unwrap();
			state.take(guest, now).unwrap();
			assert_eq!(state.compositor.program_scene(), Some(guest));
			assert!(state.compositor.transitioning(), "by the show's fade");
			assert_eq!(state.off_air(), None);
			state.take(live, now).unwrap();
			state.end_transition();
			assert_eq!(state.takes, takes + 2);

			state.open_off_air(guest).unwrap();
			state.back_to_live();
			assert_eq!(state.off_air(), None);
			assert_eq!(state.compositor.program_scene(), Some(live));

			// A transition and a nested scene both expose off-air edits.
			assert_eq!(state.seen(guest), None);
			state.take(guest, now).unwrap();
			let leaving = state.seen(live).expect("leaving in the fade");
			assert!(leaving.contains("transition"), "{leaving}");
			state.take(live, now).unwrap();
			state.end_transition();
			assert_eq!(state.seen(guest), None);
			let mut draft = state.collection().draft("Show `Guest` in the program");
			let nested = moq_scene::Source::Scene { scene: "Guest".into() };
			draft.set_source("guest", Some(nested)).unwrap();
			let fill = moq_scene::Rect::fill(&state.collection().canvas);
			let item = moq_scene::Item::new("guest", fill);
			draft.insert_item(&moq_scene::Layer::scene(&main), 0, item).unwrap();
			state.commit(draft, None).unwrap();
			assert_eq!(state.seen(guest), Some(format!("`{main}` shows it")));
		}

		// A scene's key, from the hotkey thread or a button, takes it.
		let stream = crate::stream::Stream::load(
			&dir.path().join("show.toml"),
			Default::default(),
			Default::default(),
			Default::default(),
			crate::stream::Credentials::memory(),
		)
		.unwrap();
		let controls = Arc::new(crate::controls::Controls::new(
			engine.clone(),
			stream,
			tokio::runtime::Handle::current(),
		));
		controls.fire(&crate::controls::Action::Scene("Guest".into())).unwrap();
		{
			let state = engine.state.lock().unwrap();
			assert_eq!(state.compositor.program_scene(), Some(guest));
			assert_eq!(state.off_air(), None);
		}

		// The palette says why an action cannot run now, and what it says is
		// what running it would.
		{
			use crate::controls::Action;
			let state = engine.state.lock().unwrap();
			let refused = |action: Action| controls.refused(&state, &action);
			assert_eq!(
				refused(Action::Scene("Missing".into())).as_deref(),
				Some("no scene is called `Missing`")
			);
			assert_eq!(refused(Action::Scene("Guest".into())), None);
			assert_eq!(refused(Action::EndStream).as_deref(), Some("the program is not on air"));
			assert_eq!(refused(Action::GoLive), None);
			assert_eq!(refused(Action::Mute("host".into())), None);
			assert_eq!(
				refused(Action::Mute("red".into())).as_deref(),
				Some("`red` has no sound")
			);
			assert!(refused(Action::Mute("nobody".into())).is_some());
			assert!(Action::listed(&state).contains(&Action::Scene("Guest".into())));
		}
		let err = controls.fire(&crate::controls::Action::EndStream).unwrap_err();
		assert_eq!(format!("{err:#}"), "the program is not on air");

		// A sound's key or palette row flips its mute, an edit undo takes back.
		let mute = crate::controls::Action::Mute("host".into());
		assert_eq!(controls.fire(&mute).unwrap(), "muted `host`");
		assert!(engine.state.lock().unwrap().collection().audio["host"].muted);
		assert_eq!(controls.fire(&mute).unwrap(), "unmuted `host`");
		assert!(!engine.state.lock().unwrap().collection().audio["host"].muted);
		assert_eq!(
			engine.state.lock().unwrap().undo().unwrap().as_deref(),
			Some("Unmute `host`")
		);
		assert!(engine.state.lock().unwrap().collection().audio["host"].muted);
		assert!(controls.fire(&crate::controls::Action::Mute("nobody".into())).is_err());
		// A source with no sound has no mute.
		let silent = crate::controls::Action::Mute("red".into());
		let err = controls.fire(&silent).unwrap_err();
		assert_eq!(format!("{err:#}"), "`red` has no sound");
		assert!(!engine.state.lock().unwrap().collection().audio.contains_key("red"));
		drop(controls);
		shutdown_engine(engine).await;
	}

	/// The panic key's edit mutes each microphone and each source playing a
	/// guest in the room that is on, keeping the rest of their settings, and
	/// no other source, and hides every visible top-layer item, whatever it
	/// shows, keeping its place. With all of it done, there is nothing left to
	/// edit.
	#[test]
	fn the_panic_key_mutes_every_microphone_and_guest_and_hides_the_top_layer() {
		use crate::guests::{Room, tests};

		let mut collection = Collection::new();
		let mic = |id: Option<&str>| moq_scene::Source::Microphone {
			id: id.map(str::to_string),
		};
		let broadcast = |path: &str| moq_scene::Source::Broadcast { path: path.into() };
		collection.sources.insert("desk".into(), mic(None));
		collection.sources.insert("lav".into(), mic(Some("usb")));
		collection.sources.insert("spare".into(), mic(Some("spare")));
		collection
			.sources
			.insert("music".into(), moq_scene::Source::SystemAudio);
		collection
			.sources
			.insert("alice".into(), broadcast("guests/alice/camera.hang"));
		collection
			.sources
			.insert("alice screen".into(), broadcast("guests/alice/screen.hang"));
		// A remote feed that is not a guest, and one shaped like a guest's
		// outside the room.
		collection.sources.insert("feed".into(), broadcast("news/live"));
		collection
			.sources
			.insert("elsewhere".into(), broadcast("lobby/bob/camera.hang"));
		let quiet = moq_scene::Audio {
			gain: 0.5,
			..Default::default()
		};
		collection.audio.insert("lav".into(), quiet.clone());
		collection.audio.insert("alice".into(), quiet);
		let muted = moq_scene::Audio {
			muted: true,
			..Default::default()
		};
		collection.audio.insert("spare".into(), muted);

		// The top layer: a guest twice, a microphone's meter, and an item
		// already hidden.
		let place = |source: &str| moq_scene::Item::new(source, moq_scene::Rect::fill(&collection.canvas));
		let off = moq_scene::Item {
			visible: false,
			..place("music")
		};
		let top = vec![place("alice"), place("desk"), place("alice"), off];
		collection.top = top.clone();

		// Without a room, nothing is a guest.
		let (_, muted, shown) = silence(&collection, &[]).unwrap();
		assert_eq!(muted, ["desk", "lav"]);
		assert_eq!(shown, ["alice", "desk"], "each source once, not the hidden item");

		let connect = url::Url::parse("https://relay.example/show").unwrap();
		let page = url::Url::parse("https://studio.example/join/").unwrap();
		let key = tests::key("show/guests", &[""], &[""]);
		let room = Room::new(&connect, "guests", key, page, tests::EXPIRY).unwrap();
		let (draft, muted, _) = silence(&collection, &[room.path().clone()]).unwrap();
		assert_eq!(muted, ["alice", "alice screen", "desk", "lav"]);
		let edit = draft.finish().unwrap();
		assert_eq!(
			edit.label,
			"Panic: mute every microphone and guest, hide the always-on-top layers"
		);
		collection.apply(&edit).unwrap();
		assert!(collection.top.iter().all(|item| !item.visible), "all hidden");
		for (now, before) in collection.top.iter().zip(&top) {
			assert_eq!(now.rect, before.rect, "in place");
			assert_eq!(now.source, before.source);
		}
		collection.apply(&edit.inverse()).unwrap();
		assert_eq!(collection.top, top, "one undo brings it back");
		collection.apply(&edit).unwrap();
		for name in ["desk", "lav", "spare", "alice", "alice screen"] {
			assert!(collection.audio[name].muted, "{name}");
		}
		assert_eq!(collection.audio["lav"].gain, 0.5, "kept");
		assert_eq!(collection.audio["alice"].gain, 0.5, "kept");
		for name in ["music", "feed", "elsewhere"] {
			assert!(!collection.audio.get(name).is_some_and(|audio| audio.muted), "{name}");
		}
		let (draft, muted, shown) = silence(&collection, &[room.path().clone()]).unwrap();
		assert!(muted.is_empty() && shown.is_empty());
		assert!(draft.finish().unwrap().changes.is_empty(), "nothing to edit");
	}

	/// A rendition a resize retired while its encoder was still opening must
	/// not report that encoder over the next rendition's.
	#[test]
	fn a_retired_rendition_reports_no_encoder() {
		let stats = VideoStats::default();
		let retired = stats.rendition();
		stats.retire_encoder();
		let next = stats.rendition();
		stats.opened_encoder(retired, "old");
		assert_eq!(stats.encoder(), None, "the retired encoder opened after the resize");
		stats.opened_encoder(next, "new");
		assert_eq!(stats.encoder().as_deref(), Some("new"));
	}

	/// No edit removes a scene on air, even one renamed since, while any other
	/// scene can go.
	#[test]
	fn a_scene_on_air_stays() {
		let mut collection = Collection::new();
		collection.scenes.push(moq_scene::Scene::new("Other"));
		let [live, other] = [0, 1].map(|index| collection.scenes[index].id);
		let changed = |change: fn(&mut Draft) -> Result<(), moq_scene::Error>| {
			let mut draft = collection.draft("Change");
			change(&mut draft).unwrap();
			let mut changed = collection.clone();
			changed.apply(&draft.finish().unwrap()).unwrap();
			changed
		};

		// The other scene takes the name of the one removed.
		let removed = changed(|draft| {
			draft.remove_scene(0)?;
			draft.rename_scene(0, "Scene")
		});
		let err = keep_on_air([live], &collection, &removed).unwrap_err();
		assert!(err.to_string().contains("`Scene` is on air"), "{err}");
		assert!(keep_on_air([other, live], &collection, &removed).is_err(), "leaving");
		keep_on_air([other], &collection, &removed).unwrap();
		keep_on_air([], &collection, &removed).unwrap();

		let renamed = changed(|draft| draft.rename_scene(0, "Renamed"));
		keep_on_air([live], &collection, &renamed).unwrap();
	}

	async fn subscribe(
		broadcast: &moq_net::broadcast::Consumer,
		name: &str,
		config: &hang::catalog::VideoConfig,
	) -> moq_video::decode::Consumer {
		let mut options = moq_video::decode::Options::new();
		options.start = moq_video::decode::Start::Latest;
		moq_video::decode::Consumer::new(broadcast, config, name.to_string(), options)
			.await
			.expect("video decoder")
	}

	/// Wait for `pictures` to show the red canvas at `size`, returning when it
	/// is shown. The canvas is black until the color source delivers its first
	/// picture, so this waits for the composed one rather than take the first.
	async fn red(
		pictures: &mut moq_video::decode::Consumer,
		size: moq_video::Size,
	) -> Result<moq_net::Timestamp, kio::clock::Elapsed> {
		kio::clock::timeout(TIMEOUT, async {
			loop {
				let frame = match pictures.read().await.expect("decode") {
					Some(moq_video::decode::Read::Frame(frame)) => frame,
					Some(_) => continue,
					None => panic!("the video ended"),
				};
				assert_eq!(frame.size(), size);
				if shows(center(&frame), RED) {
					return frame.timestamp;
				}
			}
		})
		.await
	}

	const RED: [u8; 3] = [255, 0, 0];
	const GREEN: [u8; 3] = [0, 255, 0];

	/// The color at the center of `frame`.
	fn center(frame: &moq_video::Frame) -> [u8; 3] {
		let size = frame.size();
		let rgba = frame.surface.to_rgba(&Default::default()).expect("rgba");
		let center = ((size.height / 2 * size.width + size.width / 2) * 4) as usize;
		let [r, g, b, _] = rgba.data()[center..center + 4] else {
			unreachable!()
		};
		[r, g, b]
	}

	/// Whether `color` is `primary`, whose channels are each full or empty,
	/// as H.264 and its 4:2:0 round trip leave it: a little shifted.
	fn shows(color: [u8; 3], primary: [u8; 3]) -> bool {
		color
			.iter()
			.zip(primary)
			.all(|(&channel, full)| channel.abs_diff(full) < 60)
	}

	/// The broadcast at `path` as `relay` routes it, its catalogs, and the
	/// first that lists its video.
	async fn routed(
		relay: &moq_net::origin::Consumer,
		path: &str,
	) -> (
		moq_net::broadcast::Consumer,
		moq_mux::catalog::Consumer<()>,
		hang::Catalog,
	) {
		let mut following = relay.follow(path, None).unwrap();
		let broadcast = kio::clock::timeout(TIMEOUT, following.available())
			.await
			.expect("the relay routes the broadcast")
			.expect("broadcast")
			.expect("an instance");
		let mut catalogs = moq_mux::catalog::Consumer::<()>::new(&broadcast, Default::default())
			.await
			.expect("catalog");
		// Audio is listed from the start, and the video once its encoder opens.
		let catalog = kio::clock::timeout(TIMEOUT, async {
			loop {
				let catalog = catalogs.next().await.expect("catalog").expect("a catalog").value;
				if !catalog.video.renditions.is_empty() {
					return catalog;
				}
			}
		})
		.await
		.expect("the broadcast lists its video");
		(broadcast, catalogs, catalog)
	}

	/// A viewer of `broadcast`'s `video`, and the first group the relay
	/// handed it once it answered the subscription.
	async fn served(
		broadcast: &moq_net::broadcast::Consumer,
		video: &str,
	) -> (moq_net::track::Subscriber, moq_net::group::Consumer) {
		let mut track = broadcast.track(video).unwrap().subscribe(None).await.unwrap();
		let first = kio::clock::timeout(TIMEOUT, track.recv_group())
			.await
			.expect("the relay serves the video")
			.expect("the video")
			.expect("a group");
		(track, first)
	}

	/// Read a broadcast's `video`, from the first group it was served, to a clean end.
	async fn video_ended(mut video: moq_net::track::Subscriber, first: moq_net::group::Consumer) {
		let mut group = Some(first);
		while let Some(mut current) = group {
			while matches!(current.read_frame().await, Ok(Some(_))) {}
			group = video.recv_group().await.expect("the video finishes");
		}
	}

	/// Read a broadcast's `video` and `catalogs` to a clean end.
	async fn ended(
		mut catalogs: moq_mux::catalog::Consumer<()>,
		video: (moq_net::track::Subscriber, moq_net::group::Consumer),
	) {
		kio::clock::timeout(TIMEOUT, async {
			tokio::join!(video_ended(video.0, video.1), async {
				while catalogs.next().await.expect("the catalog finishes").is_some() {}
			});
		})
		.await
		.expect("the canvas's tracks end");
	}

	/// A show going out in portrait too adds its portrait picture's renditions
	/// to the program's broadcast, turned on its side and ranked below the
	/// landscape ones, beside the program's one sound, holding an encode
	/// session of its own; turning portrait off ends them and drops them from
	/// the catalog, giving the session back, while the program goes on.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn the_portrait_picture_is_renditions_of_the_program() {
		moq_tokio::crypto::install_default();
		let fixture = moq_relay::test_relay().await.expect("test relay");
		let ready = fixture.relay.ready();
		let relay = fixture.relay.cluster().origin.consume();
		tokio::spawn(fixture.relay.run());
		ready.wait().await.expect("relay ready");

		let mut client = moq_tokio::connect::Config::default();
		client.tls.fingerprint = vec![fixture.fingerprint.clone()];
		let client = client.init(Default::default()).expect("client");

		let dir = tempfile::tempdir().unwrap();
		let tone = include_bytes!("../../moq-scene/src/test_data/tone.webm");
		std::fs::write(dir.path().join("tone.webm"), tone).unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let relays = vec![Relay {
			client,
			url: fixture.url.clone(),
		}];
		let mut loaded = red_canvas();
		let collection = &mut loaded;
		// The program's audio scene plays a tone over and over.
		let tone = moq_scene::Source::Media {
			path: "tone.webm".into(),
			looping: true,
			restart: false,
		};
		collection.sources.insert("tone".into(), tone);
		collection.audio_scenes[0].sounds.insert("tone".into());
		let engine = start(gpu, relays, dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");

		let (broadcast, mut catalogs, catalog) = routed(&relay, "studio").await;
		assert!(
			catalog
				.video
				.renditions
				.values()
				.all(|config| config.coded_width > config.coded_height),
			"landscape alone: {catalog:?}"
		);
		let wide = catalog
			.video
			.renditions
			.iter()
			.find(|(_, config)| config.coded_width == Some(640))
			.map(|(name, _)| name.clone())
			.expect("the canvas size");
		let (program_track, mut program_first) = served(&broadcast, &wide).await;
		program_first
			.read_frame()
			.await
			.expect("the program video starts")
			.expect("the program video has a frame");
		let program_ended = tokio::spawn(video_ended(program_track, program_first));
		{
			let mut state = engine.state.lock().unwrap();
			let mut draft = state.collection().draft("Both");
			draft.set_portrait(true).unwrap();
			state.commit(draft, None).unwrap();
		}
		let tall = |catalog: &hang::Catalog| {
			let mut tall = catalog
				.video
				.renditions
				.iter()
				.filter(|(_, config)| config.coded_height == Some(640));
			tall.next().map(|(name, config)| (name.clone(), config.clone()))
		};
		let catalog = kio::clock::timeout(TIMEOUT, async {
			loop {
				let catalog = catalogs.next().await.expect("catalog").expect("a catalog").value;
				if tall(&catalog).is_some() {
					return catalog;
				}
			}
		})
		.await
		.expect("the program lists the portrait picture");
		let (video, config) = tall(&catalog).unwrap();
		assert_eq!(config.coded_width, Some(360), "the canvas turned");
		assert_eq!(config.preference, -1, "ranked below landscape");
		let (first, _) = catalog.video.ranked().next().unwrap();
		assert_eq!(first, &wide, "a consumer without a viewport takes landscape");
		assert_eq!(catalog.audio.renditions.len(), 1, "one sound");
		let mut viewer = Viewer::watch(&broadcast, &catalog, moq_video::Size::new(360, 640)).await;
		viewer.sees(RED).await;
		// The tone peaks near 0.1 (-20 dBFS).
		viewer.hears(Duration::ZERO, Duration::ZERO, 0.05).await;
		assert_eq!(
			engine.stats.sessions.open(),
			2,
			"the private encoder is shared by live and recording, plus portrait"
		);
		assert!(engine.stats.portrait().is_some());

		let (mut track, mut first) = served(&broadcast, &video).await;
		first
			.read_frame()
			.await
			.expect("the portrait video starts")
			.expect("the portrait video has a frame");
		{
			let mut state = engine.state.lock().unwrap();
			let mut draft = state.collection().draft("Landscape");
			draft.set_portrait(false).unwrap();
			state.commit(draft, None).unwrap();
		}
		kio::clock::timeout(TIMEOUT, async {
			let mut group = Some(first);
			while let Some(mut current) = group {
				while matches!(current.read_frame().await, Ok(Some(_))) {}
				group = track.recv_group().await.expect("the video finishes");
			}
			while tall(&catalogs.next().await.expect("catalog").expect("a catalog").value).is_some() {}
		})
		.await
		.expect("the portrait renditions end");
		assert_eq!(engine.stats.sessions.open(), 1, "the shared private encoder remains");
		assert!(engine.stats.portrait().is_none());
		shutdown_engine(engine).await;
		program_ended.await.expect("the program video finishes");
		kio::clock::timeout(TIMEOUT, async {
			while catalogs.next().await.expect("the catalog finishes").is_some() {}
		})
		.await
		.expect("the canvas's catalog ends");
	}

	/// What a viewer of one broadcast takes in, frame by frame as it arrives,
	/// each stamped with its timestamp: the color at the center of each
	/// picture, and the loudest channel of each sample.
	struct Viewer {
		pictures: tokio::sync::mpsc::UnboundedReceiver<(Duration, [u8; 3])>,
		sound: tokio::sync::mpsc::UnboundedReceiver<(Duration, Vec<f32>)>,
		/// Samples per second of the sound.
		rate: u32,
		/// When the last picture read was shown, and the color last looked
		/// for, which it showed.
		seen: Option<(Duration, [u8; 3])>,
	}

	impl Viewer {
		/// Play `broadcast`'s video at `size` and its audio, as `catalog` lists
		/// them, from the newest group on. Each decodes on a task of its own,
		/// and neither skips a group it falls behind on, as a player would, so
		/// a loaded host slows the test rather than losing what it measures.
		async fn watch(
			broadcast: &moq_net::broadcast::Consumer,
			catalog: &hang::Catalog,
			size: moq_video::Size,
		) -> Self {
			let (video, config) = catalog
				.video
				.renditions
				.iter()
				.find(|(_, config)| config.coded_width == Some(size.width) && config.coded_height == Some(size.height))
				.expect("the video at its size");
			let mut options = moq_video::decode::Options::new();
			options.start = moq_video::decode::Start::Latest;
			options.delay.max = None;
			let mut pictures = moq_video::decode::Consumer::new(broadcast, config, video.clone(), options)
				.await
				.expect("video decoder");
			let (seen, seeing) = tokio::sync::mpsc::unbounded_channel();
			tokio::spawn(async move {
				while let Some(read) = pictures.read().await.expect("decode") {
					if let moq_video::decode::Read::Frame(frame) = read
						&& seen
							.send((Duration::try_from(frame.timestamp).unwrap(), center(&frame)))
							.is_err()
					{
						return;
					}
				}
			});

			let (audio, config) = catalog.audio.enabled().next().expect("its audio");
			let rate = config.sample_rate;
			let channels = config.channel_count as usize;
			let mut options = moq_audio::decode::Options::new();
			options.start = moq_audio::decode::Start::Latest;
			options.delay.max = None;
			let mut sound = moq_audio::decode::Consumer::new(broadcast, config, audio.clone(), options)
				.await
				.expect("audio decoder");
			let (heard, hearing) = tokio::sync::mpsc::unbounded_channel();
			tokio::spawn(async move {
				while let Some(read) = sound.read().await.expect("decode") {
					let moq_audio::decode::Read::Frame(frame) = read else {
						continue;
					};
					let (samples, _) = frame.data.as_chunks::<4>();
					let samples: Vec<f32> = samples.iter().map(|bytes| f32::from_le_bytes(*bytes).abs()).collect();
					let loudest = samples
						.chunks_exact(channels)
						.map(|sample| sample.iter().copied().fold(0.0, f32::max));
					if heard
						.send((Duration::try_from(frame.timestamp).unwrap(), loudest.collect()))
						.is_err()
					{
						return;
					}
				}
			});

			Self {
				pictures: seeing,
				sound: hearing,
				rate,
				seen: None,
			}
		}

		/// When the viewer next sees `color` at the center, and the picture it
		/// saw before that, if any. Every picture between shows the color it
		/// saw last.
		async fn sees(&mut self, color: [u8; 3]) -> (Option<Duration>, Duration) {
			kio::clock::timeout(TIMEOUT, async {
				loop {
					let (at, center) = self.pictures.recv().await.expect("the video ended");
					if shows(center, color) {
						return (self.seen.replace((at, color)).map(|(before, _)| before), at);
					}
					if let Some((_, held)) = self.seen {
						assert!(shows(center, held), "{center:?} at {at:?} before {color:?}");
						self.seen = Some((at, held));
					}
				}
			})
			.await
			.expect("the viewer sees the color")
		}

		/// The first moment, from `from` on, the viewer hears a sample louder
		/// than `level`, and the loudest it heard from `from` until `until`.
		async fn hears(&mut self, from: Duration, until: Duration, level: f32) -> (Duration, f32) {
			let rate = self.rate;
			let mut before = 0.0f32;
			kio::clock::timeout(TIMEOUT, async {
				loop {
					let (start, samples) = self.sound.recv().await.expect("the audio ended");
					for (index, sample) in samples.into_iter().enumerate() {
						let at = start + Duration::from_secs(index as u64) / rate;
						if at < from {
							continue;
						}
						if sample > level {
							return (at, before);
						}
						if at < until {
							before = before.max(sample);
						}
					}
				}
			})
			.await
			.expect("the viewer hears it")
		}
	}

	/// Where `at` falls on `engine`'s program clock, which stamps every
	/// picture and sample it publishes.
	fn stamp(engine: &Engine, at: Instant) -> Duration {
		let now = kio::clock::now();
		let reading = Duration::try_from(engine.program.clock.capture(now).unwrap()).unwrap();
		reading + at.saturating_duration_since(now) - now.saturating_duration_since(at)
	}

	/// The landscape and portrait program renditions cut on the same frame
	/// and their viewers hear the same tone restart with that cut.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn the_program_and_a_portrait_cut_together() {
		// The tone peaks near 0.1 (-20 dBFS).
		const LOUD: f32 = 0.05;
		const QUIET: f32 = 0.01;

		moq_tokio::crypto::install_default();
		let fixture = moq_relay::test_relay().await.expect("test relay");
		let ready = fixture.relay.ready();
		let relay = fixture.relay.cluster().origin.consume();
		tokio::spawn(fixture.relay.run());
		ready.wait().await.expect("relay ready");

		let mut client = moq_tokio::connect::Config::default();
		client.tls.fingerprint = vec![fixture.fingerprint.clone()];
		let client = client.init(Default::default()).expect("client");

		let dir = tempfile::tempdir().unwrap();
		let tone = include_bytes!("../../moq-scene/src/test_data/tone.webm");
		std::fs::write(dir.path().join("tone.webm"), tone).unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let relays = vec![Relay {
			client,
			url: fixture.url.clone(),
		}];

		// Program starts on the red scene; the cut takes it to green, whose
		// tone plays from its start as it goes on program.
		let mut loaded = red_canvas();
		let collection = &mut loaded;
		let tone = |looping, restart| moq_scene::Source::Media {
			path: "tone.webm".into(),
			looping,
			restart,
		};
		let green = moq_scene::Source::Color {
			color: moq_scene::Rgba([0, 255, 0, 255]),
		};
		collection.sources.insert("green".into(), green);
		collection.sources.insert("tone".into(), tone(false, true));
		collection.portrait = true;
		let fill = moq_scene::Rect::fill(&collection.canvas);
		collection.scenes.push(moq_scene::Scene {
			items: vec![moq_scene::Item::new("green", fill), moq_scene::Item::new("tone", fill)],
			..moq_scene::Scene::new("Cut")
		});
		collection.audio_scenes[0].sounds.insert("tone".into());
		let engine = start(gpu, relays, dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");

		let (broadcast, mut catalogs, mut catalog) = routed(&relay, "studio").await;
		// The portrait encoders open on the first program tick.
		while !catalog
			.video
			.renditions
			.values()
			.any(|config| config.coded_height == Some(640))
		{
			catalog = catalogs
				.next()
				.await
				.expect("catalog")
				.expect("portrait renditions")
				.value;
		}
		assert_eq!(catalog.audio.enabled().count(), 1);
		let mut program = Viewer::watch(&broadcast, &catalog, moq_video::Size::new(640, 360)).await;
		let mut tall = Viewer::watch(&broadcast, &catalog, moq_video::Size::new(360, 640)).await;
		program.sees(RED).await;
		tall.sees(RED).await;

		// The tone plays once as it opens. From the first silence the
		// program's viewer hears after that, what either viewer hears of it is
		// the cut's.
		let ended = kio::clock::timeout(TIMEOUT, async {
			loop {
				let run = engine.state.lock().unwrap().sources.get("tone").unwrap().run();
				if let Some(ended) = run.ended {
					return stamp(&engine, ended);
				}
				program.sound.recv().await.expect("the audio ended");
			}
		})
		.await
		.expect("the tone's first play ends");
		let quiet = kio::clock::timeout(TIMEOUT, async {
			loop {
				let (start, samples) = program.sound.recv().await.expect("the audio ended");
				if start >= ended && samples.iter().all(|sample| *sample < QUIET) {
					return start;
				}
			}
		})
		.await
		.expect("the program falls quiet");

		{
			let mut state = engine.state.lock().unwrap();
			// Switch the nested scene and program in the same frame.
			let mut draft = state.collection().draft("Switch portrait to Cut");
			draft
				.set_source("inset", Some(moq_scene::Source::Scene { scene: "Cut".into() }))
				.unwrap();
			state.commit(draft, None).unwrap();
			let cut = state.named("Cut").unwrap();
			state.cut(Some(cut)).unwrap();
		}
		// Both show the cut from the same frame: neither shows red where the
		// other shows green. An encoder still busy with the frame before
		// drops the cut's own, so the first green each shows may differ.
		let (Some(program_red), program_green) = program.sees(GREEN).await else {
			unreachable!("the program showed red first")
		};
		let (Some(tall_red), tall_green) = tall.sees(GREEN).await else {
			unreachable!("the portrait showed red first")
		};
		assert!(
			program_red < tall_green && tall_red < program_green,
			"the portrait cuts on the program's frame: program red to {program_red:?}, green from \
			{program_green:?}; portrait red to {tall_red:?}, green from {tall_green:?}"
		);

		// The cut played the tone again before drawing its first green
		// frame, which begins once its file decodes, after the last red
		// frame. Decoding takes as long as it takes, so the tone's run is read
		// again at each picture the program's viewer sees until then.
		let run = kio::clock::timeout(TIMEOUT, async {
			loop {
				let run = engine.state.lock().unwrap().sources.get("tone").unwrap().run();
				if run.begun.is_some() {
					return run;
				}
				program.pictures.recv().await.expect("the video ended");
			}
		})
		.await
		.expect("the tone's second play begins");
		assert_eq!(run.play, 1, "the cut played the tone again, once");
		let played = stamp(&engine, run.begun.unwrap());
		assert!(
			played > program_red.max(tall_red),
			"the tone plays with the cut, not before: {played:?}"
		);
		// The viewer hears the tone as it plays: a media source writes each
		// sound the bus's latency ahead. The bus holds a first write that long
		// from the block it last mixed, so the tone may be heard up to a block
		// early, or two while the audio clock's tick runs late.
		let early = 2 * AUDIO_PERIOD;
		let (heard, before) = program.hears(quiet, played - early, LOUD).await;
		assert!(
			before < QUIET,
			"the program's audio scene holds the tone alone: {before}"
		);
		assert!(
			heard + early > played && heard < played + AUDIO_PERIOD,
			"the tone is heard as it plays: played {played:?}, heard {heard:?}"
		);
		let (also, _) = tall.hears(quiet, played, LOUD).await;
		assert!(
			heard.abs_diff(also) < AUDIO_PERIOD,
			"both hear the tone within a block of the bus: {heard:?} and {also:?}"
		);

		let stats = engine.stats.clone();
		shutdown_engine(engine).await;
		let failed = stats.error();
		assert!(failed.is_none(), "{failed:?}");
	}

	/// A guest's return feed lists every size of `engine`'s program that
	/// `published` lists, read from the program as served at `.program`, which
	/// holds the program's tracks and none of the sources'.
	async fn returned(engine: &Engine, published: &hang::Catalog) {
		use crate::guests::{PROGRAM, Room, tests};

		let connect = url::Url::parse("https://relay.example/show").unwrap();
		let page = url::Url::parse("https://studio.example/join/").unwrap();
		let key = tests::key("show/guests", &[""], &[""]);
		let room = Arc::new(Room::new(&connect, "guests", key, page, tests::EXPIRY).unwrap());
		let camera = moq_net::Path::new("alice/camera.hang").unwrap();
		room.observe(&camera, true, &Collection::new(), &History::new());
		let origin = moq_tokio::origin::spawn();
		let program = engine.on_air_program.subscribe();
		let clock = engine.program.clock.clone();
		let mut feeds = crate::feed::Feeds::new(room, origin.clone(), program, clock, Duration::ZERO).unwrap();
		{
			let state = engine.state.lock().unwrap();
			feeds.sync(state.collection(), &state.sources);
		}

		let format = moq_mux::catalog::CatalogFormat::Hang;
		let feed = Room::feed_path("alice", 0).unwrap();
		let broadcast = origin
			.consume()
			.follow(feed, None)
			.unwrap()
			.available()
			.await
			.unwrap()
			.expect("an instance");
		let mut listings = moq_mux::catalog::Consumer::<()>::new(&broadcast, format).await.unwrap();
		let listed = kio::clock::timeout(TIMEOUT, async {
			loop {
				let catalog = listings.next().await.unwrap().expect("a catalog").value;
				if !catalog.video.renditions.is_empty() {
					return catalog;
				}
			}
		})
		.await
		.expect("the feed lists the program's video");
		let names = |video: &hang::catalog::Video| video.renditions.keys().cloned().collect::<Vec<_>>();
		assert_eq!(names(&listed.video), names(&published.video), "both sizes");
		for config in listed.video.renditions.values() {
			assert_eq!(config.broadcast.as_ref().unwrap().as_str(), "../../.program");
		}

		let served = origin.consume().request(PROGRAM, None).await.unwrap();
		let mut served = moq_mux::catalog::Consumer::<()>::new(&served, format).await.unwrap();
		let served = served.next().await.unwrap().expect("a catalog").value;
		assert_eq!(names(&served.video), names(&published.video));
	}

	/// The program a studio publishes reaches a relay as the picture it composed,
	/// at the canvas size and at half of it, with its audio alongside. The half
	/// size holds an encode session only once watched.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn the_program_reaches_a_relay() {
		moq_tokio::crypto::install_default();
		let fixture = moq_relay::test_relay().await.expect("test relay");
		let ready = fixture.relay.ready();
		let relay = fixture.relay.cluster().origin.consume();
		tokio::spawn(fixture.relay.run());
		ready.wait().await.expect("relay ready");

		let mut client = moq_tokio::connect::Config::default();
		client.tls.fingerprint = vec![fixture.fingerprint.clone()];
		let client = client.init(Default::default()).expect("client");

		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let relays = vec![Relay {
			client,
			url: fixture.url.clone(),
		}];
		let engine = start(gpu, relays, dir.path(), autosave, red_canvas())
			.await
			.expect("the studio starts");

		let broadcast = kio::clock::timeout(TIMEOUT, relay.follow("studio", None).unwrap().available())
			.await
			.expect("the relay routes the program")
			.expect("broadcast")
			.expect("an instance");
		let format = moq_mux::catalog::CatalogFormat::default();
		let mut catalogs = moq_mux::catalog::Consumer::<()>::new(&broadcast, format)
			.await
			.expect("catalog");
		let catalog = catalogs.next().await.expect("catalog").expect("a catalog").value;
		let mut sizes: Vec<_> = catalog
			.video
			.renditions
			.iter()
			.map(|(name, config)| (config.coded_width, config.coded_height, name.clone(), config.clone()))
			.collect();
		sizes.sort_unstable_by_key(|size| std::cmp::Reverse(size.0));
		let [
			(Some(640), Some(360), video, config),
			(Some(320), Some(180), half, half_config),
		] = &sizes[..]
		else {
			panic!("the program at both sizes, and only it: {sizes:?}");
		};
		let video = video.clone();
		#[expect(deprecated, reason = "hang 0.22 still supports echo requests")]
		let echo = catalog.echo.as_ref();
		assert!(echo.is_none(), "the program never requests viewer reports");
		assert_eq!(engine.stats.sessions.open(), 1, "the half size is not watched yet");
		returned(&engine, &catalog).await;
		let mut pictures = subscribe(&broadcast, &video, config).await;
		let shown = red(&mut pictures, moq_video::Size::new(640, 360))
			.await
			.expect("the composed picture arrives");
		let mut small = subscribe(&broadcast, half, half_config).await;
		red(&mut small, moq_video::Size::new(320, 180))
			.await
			.expect("the half size arrives once watched");
		assert_eq!(engine.stats.sessions.open(), 2);
		drop(small);

		// The shared full-size program encoder and the live half-size encoder
		// each receive the composed frames as GPU surfaces when their encoder
		// reads one, and read them back frame by frame only when it does not.
		let loads = [
			(
				&engine.stats.recording.renditions[Role::Program as usize],
				&engine.stats.recording,
			),
			(&engine.stats.video.renditions[Role::Half as usize], &engine.stats.video),
		];
		for (load, stats) in loads {
			assert!(load.copied.load(Ordering::Relaxed) > 0);
			let read_back = load.read_back.load(Ordering::Relaxed);
			if stats.zero_copy.load(Ordering::Relaxed) {
				assert_eq!(read_back, 0, "a zero-copy program was read back");
			} else {
				assert!(read_back > 0, "the program was neither exported nor read back");
			}
		}

		let mut published = moq_mux::catalog::Consumer::<()>::new(&broadcast, format)
			.await
			.expect("catalog");
		let _latest = published.next().await.expect("catalog").expect("a catalog").value;

		let (audio, config) = catalog.audio.enabled().next().expect("an audio rendition");
		let mut options = moq_audio::decode::Options::new();
		options.start = moq_audio::decode::Start::Latest;
		let mut decoder = moq_audio::decode::Consumer::new(&broadcast, config, audio.clone(), options)
			.await
			.expect("audio decoder");
		kio::clock::timeout(TIMEOUT, async {
			loop {
				match decoder.read().await.expect("decode") {
					Some(moq_audio::decode::Read::Frame(_)) => return,
					Some(_) => continue,
					None => panic!("the audio ended"),
				}
			}
		})
		.await
		.expect("sound arrives");

		// A resize while live ends the old track and lists a rendition of the
		// new size and frame rate under a new one, on the same timeline.
		{
			let mut state = engine.state.lock().unwrap();
			let mut draft = state.collection().draft("Resize the canvas");
			let canvas = moq_scene::Canvas {
				width: 160,
				height: 90,
				framerate: 15,
			};
			draft.set_canvas(canvas).unwrap();
			state.commit(draft, None).unwrap();
		}
		let old = kio::clock::timeout(TIMEOUT, async {
			let mut last = shown;
			while let Some(read) = pictures.read().await.expect("decode") {
				if let moq_video::decode::Read::Frame(frame) = read {
					last = frame.timestamp;
				}
			}
			last
		})
		.await
		.expect("the old track ends");
		let resized = kio::clock::timeout(TIMEOUT, async {
			loop {
				let catalog = catalogs.next().await.expect("catalog").expect("a catalog").value;
				// The old sizes end one at a time, so a catalog between them can
				// list the half size alone.
				if let [(name, config)] = catalog.video.enabled().collect::<Vec<_>>().as_slice()
					&& **name != video
					&& *name != half
				{
					return ((*name).clone(), (*config).clone());
				}
			}
		})
		.await
		.expect("the catalog lists the new rendition alone");
		let (resized, config) = resized;
		let mut pictures = subscribe(&broadcast, &resized, &config).await;
		let first = red(&mut pictures, moq_video::Size::new(160, 90))
			.await
			.expect("the resized picture arrives");
		// Too small to halve, so the shared live rendition uses the private encoder.
		assert_eq!(engine.stats.sessions.open(), 1);
		assert!(old < first, "the new rendition continues the old one's timeline");
		let next = kio::clock::timeout(TIMEOUT, async {
			loop {
				match pictures.read().await.expect("decode") {
					Some(moq_video::decode::Read::Frame(frame)) => return frame.timestamp,
					Some(_) => continue,
					None => panic!("the video ended"),
				}
			}
		})
		.await
		.expect("a second resized picture arrives");
		// At least 1/15 s apart, as the old 30 fps clock would not be.
		let gap = Duration::try_from(next).unwrap() - Duration::try_from(first).unwrap();
		assert!(
			gap > Duration::from_millis(50),
			"the program clock follows the frame rate: {gap:?}"
		);

		// An edit, and then its undo, reach the scene file through the autosave
		// the studio runs.
		let path = dir.path().join("show.toml");
		let saved = |text: String| {
			let path = &path;
			kio::clock::timeout(TIMEOUT, async move {
				while std::fs::read_to_string(path).ok().as_ref() != Some(&text) {
					kio::clock::sleep(autosave::QUIET / 10).await;
				}
			})
		};
		let edited = {
			let mut state = engine.state.lock().unwrap();
			let mut draft = state.collection().draft("Add scene `Edited`");
			draft.insert_scene(1, moq_scene::Scene::new("Edited")).unwrap();
			state.commit(draft, None).unwrap();
			state.collection().to_toml().unwrap()
		};
		saved(edited).await.expect("the edit is saved");
		let undone = {
			let mut state = engine.state.lock().unwrap();
			state.undo().unwrap().expect("an edit to undo");
			state.collection().to_toml().unwrap()
		};
		saved(undone).await.expect("the undo is saved");

		// Health sees the relay and what each track of the program writes.
		kio::clock::timeout(TIMEOUT, async {
			loop {
				{
					let report = engine.health.lock().unwrap();
					let tracks = &report.program;
					let sending = tracks.len() == 2
						&& tracks
							.iter()
							.all(|track| track.sent.is_some_and(|sent| sent.as_bps() > 0));
					let connected = matches!(&report.relays[..], [relay] if relay.state == health::State::Connected);
					let uplink = &report.uplink;
					if connected
						&& sending && uplink.rtt.is_some()
						&& uplink.loss.is_some()
						&& uplink.media.is_some()
						&& uplink.sent.is_some_and(|sent| sent.as_bps() > 0)
						&& uplink.lost_packets.is_some()
					{
						return;
					}
				}
				kio::clock::sleep(health::INTERVAL).await;
			}
		})
		.await
		.expect("health grades the program's tracks");

		// A recording beside the live program reuses its private encoder.
		let frames = recorded(&engine);
		engine.recorder.start().expect("recording starts");
		encoded(&engine, frames + 60).await;
		assert_eq!(engine.stats.sessions.open(), 1);
		let files = finished(&engine.recorder).await;
		assert_eq!(files, [["soun", "vide"]]);
		assert!(engine.stats.error().is_none());

		// Quitting ends the program's video and audio cleanly once the encoders
		// published what they were handed, then its catalog in each format, and
		// closes the relay session only once the relay has them, rather than
		// leaving viewers dropped tracks.
		let video = served(&broadcast, &resized).await;
		let mut sound = broadcast.track(audio).unwrap().subscribe(None).await.unwrap();
		let msf = moq_mux::catalog::CatalogFormat::Msf;
		let mut listed = moq_mux::catalog::Consumer::<()>::new(&broadcast, msf)
			.await
			.expect("the MSF catalog");
		let stats = engine.stats.clone();
		shutdown_engine(engine).await;
		kio::clock::timeout(TIMEOUT, async {
			while let Some(mut group) = sound.recv_group().await.expect("the audio finishes") {
				while group.read_frame().await.expect("the audio finishes").is_some() {}
			}
			while listed.next().await.expect("the MSF catalog finishes").is_some() {}
		})
		.await
		.expect("the audio and the MSF catalog end");
		ended(catalogs, video).await;
		let failed = stats.error();
		assert!(failed.is_none(), "{failed:?}");
	}

	/// With a failover relay, both relays route the program under its one
	/// instance over the one protocol version, so a viewer moving between them
	/// resumes. A broadcast source only the failover has still reaches the
	/// studio, and one restarted behind the failover replaces the first
	/// relay's once that one ends.
	#[tokio::test(flavor = "multi_thread")]
	async fn every_relay_routes_one_instance() {
		moq_tokio::crypto::install_default();
		let version: moq_net::Version = "moq-lite-07".parse().unwrap();
		let mut relays = Vec::new();
		let mut routes = Vec::new();
		let mut guests = Vec::new();
		for _ in 0..2 {
			let fixture = moq_relay::test_relay().await.expect("test relay");
			let ready = fixture.relay.ready();
			routes.push(fixture.relay.cluster().origin.consume());
			tokio::spawn(fixture.relay.run());
			ready.wait().await.expect("relay ready");
			let mut client = moq_tokio::connect::Config::default();
			client.tls.fingerprint = vec![fixture.fingerprint.clone()];
			client.version = vec![version];
			let client = client.init(Default::default()).expect("client");
			guests.push((client.clone(), fixture.url.clone()));
			relays.push(Relay {
				client,
				url: fixture.url,
			});
		}

		let origin = moq_tokio::origin::spawn();
		let subscribe = moq_tokio::origin::spawn();
		let studio = moq_net::Path::new("studio").unwrap();
		let (_connections, links) = air::publish(relays.clone(), &origin, &studio);
		let _watching = air::subscribe(&relays, &subscribe);
		let publication = origin.route("studio", Default::default()).unwrap();
		let instance = publication.identity();

		// Publish `path` under `instance` through one relay's guest.
		let publish = |path: &str, instance: &moq_net::Identity, (client, url): &(moq_tokio::Client, url::Url)| {
			let origin = moq_tokio::origin::spawn();
			let source = origin
				.route(
					path,
					moq_net::origin::RouteOptions::default().with_identity(instance.clone(), 0),
				)
				.unwrap();
			let connection = client.clone().with_publisher(&origin).connect(url.clone());
			(origin, source, connection)
		};
		let _guest = publish("guest", &moq_net::Identity::random(), &guests[1]);
		let mut sources = subscribe.consume().routes();

		let routed = async {
			for relay in &routes {
				let mut announced = relay.announced();
				loop {
					match announced.next().await.expect("announcements") {
						moq_net::announce::Event::Present(announce) if announce.prefix.as_str() == "studio" => {
							assert_eq!(announce.route.identity(), &instance);
							break;
						}
						_ => continue,
					}
				}
			}
			for link in &links {
				let mut state = link.monitor.state();
				while !matches!(state.phase, moq_tokio::connection::Phase::Connected { version: v, .. } if v == version)
				{
					state = link
						.monitor
						.state_changed(state.revision)
						.await
						.expect("the connection");
				}
			}
			subscribe
				.consume()
				.follow("guest", None)
				.unwrap()
				.available()
				.await
				.expect("the source");

			// A source restarted behind the failover takes over only once the
			// first relay's route to it ends, since that relay ranks first.
			let older = moq_net::Identity::random();
			let newer = moq_net::Identity::random();
			let first = publish("show", &older, &guests[0]);
			routed_at(&mut sources, &older).await;
			let _restarted = publish("show", &newer, &guests[1]);
			routed_at(&mut routes[1].routes(), &newer).await;
			// Announced after the restart on the failover's one announce
			// stream, so once it reaches the studio the restart has too.
			let _marker = publish("marker", &moq_net::Identity::random(), &guests[1]);
			subscribe
				.consume()
				.follow("marker", None)
				.unwrap()
				.available()
				.await
				.expect("the marker");
			while let Some(event) = sources.try_next() {
				if matches!(event.kind, RouteKind::Start | RouteKind::Update | RouteKind::Restart) {
					let announce = event.announce;
					assert!(
						announce.prefix.as_str() != "show" || announce.route.identity() != &newer,
						"the failover's instance won while the first relay has one"
					);
				}
			}
			drop(first);
			routed_at(&mut sources, &newer).await;
		};
		kio::clock::timeout(TIMEOUT, routed)
			.await
			.expect("both relays route the program, the failover the sources");
	}

	/// A stream ended before the program drew a frame of it, as at a low
	/// frame rate, ends with its encoders rather than running on off air.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn ending_before_the_first_frame_ends_the_stream() {
		let (relay, _routes, _config) = test_relay().await;
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let mut canvas = red_canvas();
		canvas.canvas.framerate = 1;
		let engine = start(gpu, vec![relay], dir.path(), autosave, canvas)
			.await
			.expect("the studio goes live");
		kio::clock::timeout(TIMEOUT, engine.end_stream())
			.await
			.expect("the stream ends in time")
			.expect("each relay takes the stream's end");

		let rendered = || engine.stats.rendered.load(Ordering::Relaxed);
		let since = rendered();
		kio::clock::timeout(TIMEOUT, async {
			while rendered() < since + 2 {
				kio::clock::sleep(Duration::from_millis(100)).await;
			}
		})
		.await
		.expect("the program draws on off air");
		assert_eq!(engine.on_air(), OnAir::Off);
		assert_eq!(engine.stats.sessions.open(), 0, "no encoder runs off air");
		shutdown_engine(engine).await;
	}

	/// Ending the stream ends the program's video and then its catalog cleanly
	/// for a viewer at the relay, rather than cutting them, and going live again
	/// announces the program anew.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn ending_the_stream_delivers_its_end_and_goes_live_again() {
		let (relay, routes, _config) = test_relay().await;
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let show = relay.clone();
		let engine = start(gpu, vec![relay], dir.path(), autosave, red_canvas())
			.await
			.expect("the studio goes live");
		let since = engine.on_air().live().expect("on air").since;
		assert_eq!(engine.aired(), None, "nothing has gone off air yet");
		let (broadcast, catalogs, catalog) = routed(&routes, "studio").await;
		let video = catalog.video.renditions.keys().next().expect("its video").clone();
		let viewer = served(&broadcast, &video).await;

		kio::clock::timeout(TIMEOUT, engine.end_stream())
			.await
			.expect("the stream ends in time")
			.expect("each relay takes the stream's end");
		assert_eq!(engine.on_air(), OnAir::Off);
		// Kept by the engine as the stream ends, whether or not a window saw it.
		let aired = engine.aired().expect("the stream is noted as it ends");
		assert_eq!(aired.since, since);
		assert!(aired.lasted <= since.elapsed(), "{aired:?}");
		ended(catalogs, viewer).await;
		assert!(engine.end_stream().await.is_err(), "nothing is on air to end");

		// The show's client outlives the stream: the next one dials from it.
		let destination = Destination {
			relays: vec![show],
			broadcast: "studio".into(),
			on_demand: false,
			outputs: Vec::new(),
		};
		engine.go_live(destination).await.expect("the studio goes live again");
		let (_, _, again) = routed(&routes, "studio").await;
		assert!(!again.video.renditions.is_empty(), "the program is announced anew");
		let stats = engine.stats.clone();
		shutdown_engine(engine).await;
		let failed = stats.error();
		assert!(failed.is_none(), "{failed:?}");
	}

	/// Going live to a relay that never answers fails within the dial's
	/// bound, naming the relay, and leaves the studio off air to try again.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn going_live_to_an_unreachable_relay_fails() {
		moq_tokio::crypto::install_default();
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
			.await
			.expect("the studio starts");
		assert_eq!(engine.on_air(), OnAir::Off);
		// Nothing listens on the discard port.
		let client = moq_tokio::connect::Config::default()
			.init(Default::default())
			.expect("client");
		let destination = Destination {
			relays: vec![Relay {
				client,
				url: "https://127.0.0.1:9/".parse().unwrap(),
			}],
			broadcast: "studio".into(),
			on_demand: false,
			outputs: Vec::new(),
		};
		let refused = kio::clock::timeout(TIMEOUT, engine.go_live(destination))
			.await
			.expect("going live gives up in time")
			.expect_err("nothing answers");
		assert!(format!("{refused:#}").contains("127.0.0.1:9"), "{refused:#}");
		assert_eq!(engine.on_air(), OnAir::Off);
		shutdown_engine(engine).await;
	}

	/// A live failover relay funds the program when the preferred relay cannot
	/// establish its first session, and health reports that serving relay.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn going_live_uses_the_failover_allocator() {
		kio::clock::host_time();
		let (backup, routes, _config) = test_relay().await;
		let backup_endpoint = air::endpoint(&backup.url);
		// Keep the port bound without listening so the first dial is refused.
		let refusing = tokio::net::TcpSocket::new_v4().unwrap();
		refusing.bind("127.0.0.1:0".parse().unwrap()).unwrap();
		let primary = Relay {
			client: backup.client.clone(),
			url: format!("tcp://{}/", refusing.local_addr().unwrap()).parse().unwrap(),
		};
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, vec![primary, backup], dir.path(), autosave, red_canvas())
			.await
			.expect("the failover relay takes the session");

		let (broadcast, catalogs, catalog) = routed(&routes, "studio").await;
		let (video, _) = catalog.video.enabled().next().expect("video");
		let (audio, _) = catalog.audio.enabled().next().expect("audio");
		let _picture = served(&broadcast, video).await;
		let _sound = served(&broadcast, audio).await;
		kio::clock::timeout(TIMEOUT, async {
			for name in [video, audio] {
				let mut grant = engine.stats.grants.lock().unwrap()[name].clone();
				while !grant.peek().is_some_and(|rate| rate > bandwidth::Rate::ZERO) {
					grant.changed().await.expect("the failover grant stays live");
				}
			}
		})
		.await
		.expect("the failover grants settle");

		engine.grade_now(kio::clock::now());
		{
			let report = engine.health.lock().unwrap();
			assert!(matches!(report.relays[0].state, health::State::Failed(_)), "{report:?}");
			assert_eq!(report.relays[1].state, health::State::Connected);
			assert_eq!(report.uplink.relay.as_ref(), Some(&backup_endpoint));
			assert!(
				report.uplink.rtt.is_some() && report.uplink.capacity.is_some(),
				"{report:?}"
			);
			for name in [video, audio] {
				let track = report.program.iter().find(|track| track.id == *name).unwrap();
				assert!(
					track.granted.is_some_and(|rate| rate > bandwidth::Rate::ZERO),
					"{track:?}"
				);
			}
		}

		drop(_picture);
		drop(_sound);
		drop(catalogs);
		shutdown_engine(engine).await;
	}

	/// Wait until what `monitor` watches has stopped for good.
	async fn hung_up(monitor: &moq_tokio::connection::Monitor) {
		use moq_tokio::connection::Phase;
		kio::clock::timeout(TIMEOUT, async {
			let mut seen = monitor.state();
			while !matches!(seen.phase, Phase::Closed { .. }) {
				seen = match monitor.state_changed(seen.revision).await {
					Ok(next) => next,
					Err(_) => monitor.state(),
				};
			}
		})
		.await
		.expect("the session ends");
	}

	/// Quitting while a relay leaves the dial unanswered gives the dial up,
	/// hangs up the watching session, and lets go of the engine.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn quitting_gives_up_a_go_live_still_dialing() {
		let (relay, _routes, _config) = test_relay().await;
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
			.await
			.expect("the studio starts");
		engine.watch(std::slice::from_ref(&relay));
		let watched = engine.watching.lock().unwrap()[0].link.monitor.clone();

		let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
		let destination = Destination {
			relays: vec![Relay {
				client: relay.client.clone(),
				url: format!("https://{}/", silent.local_addr().unwrap()).parse().unwrap(),
			}],
			broadcast: "studio".into(),
			on_demand: false,
			outputs: Vec::new(),
		};
		let lifting = engine.clone();
		// On a thread of its own, as GO LIVE runs it.
		let runtime = tokio::runtime::Handle::current();
		let going = tokio::task::spawn_blocking(move || runtime.block_on(lifting.go_live(destination)));
		// Its first packet, so the dial is under way.
		kio::clock::timeout(TIMEOUT, silent.recv_from(&mut [0; 2048]))
			.await
			.expect("the relay is dialed")
			.unwrap();
		assert_eq!(engine.on_air(), OnAir::Starting);

		engine.stop();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
		assert_eq!(engine.on_air(), OnAir::Off);
		assert!(engine.watched().is_empty(), "nothing is watched");
		hung_up(&watched).await;
		let refused = going.await.unwrap().expect_err("the go-live is given up");
		assert_eq!(refused.to_string(), air::QUITTING);
		shutdown_engine(engine).await;
	}

	/// The engine stopping at any stage of a go-live refuses it, before it
	/// opens encoders or announces if it has yet to, and leaves nothing running.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn stopping_overtakes_a_go_live_at_any_stage() {
		use air::Stage;
		let all = [Stage::Dialed, Stage::Opened, Stage::Announced, Stage::Lifted];
		// The stages each one still comes to: once announced, the stream is
		// lifted whole and then taken down as ending it does.
		let overtaken = [
			(Stage::Dialed, &all[..1]),
			(Stage::Opened, &all[..2]),
			(Stage::Announced, &all[..]),
			(Stage::Lifted, &all[..]),
		];
		let (relay, _routes, _config) = test_relay().await;
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		for (at, stages) in overtaken {
			let dir = tempfile::tempdir().unwrap();
			let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
			let engine = start(gpu.clone(), Vec::new(), dir.path(), autosave, red_canvas())
				.await
				.expect("the studio starts");
			let reached = Arc::new(Mutex::new(Vec::new()));
			let (stopping, stages_reached) = (Arc::downgrade(&engine), reached.clone());
			*engine.lifting.lock().unwrap() = Some(Box::new(move |stage| {
				stages_reached.lock().unwrap().push(stage);
				if stage == at {
					stopping.upgrade().expect("the engine going live").stop();
				}
			}));
			let destination = Destination {
				relays: vec![relay.clone()],
				broadcast: "studio".into(),
				on_demand: false,
				outputs: Vec::new(),
			};
			let refused = kio::clock::timeout(TIMEOUT, engine.go_live(destination))
				.await
				.expect("the go-live ends")
				.expect_err("the engine stopped");
			assert_eq!(refused.to_string(), air::QUITTING, "{at:?}");
			assert_eq!(*reached.lock().unwrap(), stages, "{at:?}");

			assert_eq!(engine.on_air(), OnAir::Off, "{at:?}");
			assert_eq!(engine.aired(), None, "{at:?}");
			assert!(engine.stats.grants.lock().unwrap().is_empty(), "{at:?}");
			assert_eq!(engine.stats.sessions.open(), 0, "{at:?}");
			assert!(engine.on_air_program.borrow().is_none(), "{at:?}");
			// The stream's audio and its encode threads each hold these.
			let stats = Arc::downgrade(&engine.stats);
			shutdown_engine(engine).await;
			assert_eq!(stats.strong_count(), 0, "{at:?} leaves something running");
		}
	}

	/// A source that never ends uses up only its own share of the close: the
	/// watching sessions are still hung up.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn a_stuck_source_does_not_keep_the_watching_sessions() {
		let (relay, _routes, _config) = test_relay().await;
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
			.await
			.expect("the studio starts");
		engine.watch(&[relay]);
		let watched = engine.watching.lock().unwrap()[0].link.monitor.clone();
		let (_stuck, ended) = tokio::sync::oneshot::channel();
		engine.running.lock().unwrap().push(ended);
		engine.stop();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
		assert!(engine.watched().is_empty(), "nothing is watched");
		hung_up(&watched).await;
		shutdown_engine(engine).await;
	}

	/// The engine stopping gives up the wait for an encoder check, and a show
	/// that is closing or stopped follows no relays.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn stopping_gives_up_the_encoder_check_and_the_follow() {
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
			.await
			.expect("the studio starts");
		let stream = crate::stream::Stream::load(
			&dir.path().join("show.toml"),
			Default::default(),
			Default::default(),
			Default::default(),
			crate::stream::Credentials::memory(),
		)
		.unwrap();
		let runtime = tokio::runtime::Handle::current();
		let controls = Arc::new(crate::controls::Controls::new(engine.clone(), stream, runtime));

		controls.reserve_close().expect("a close is admitted off air");
		assert!(controls.follow_relays().is_none(), "no follow while closing");
		controls.release_close();
		let follow = controls.follow_relays().expect("a show left open follows again");
		tokio::task::spawn_blocking(|| follow.join()).await.unwrap().unwrap();

		let _probing = controls.probing().expect("a check is admitted off air");
		{
			let mut waiting = std::pin::pin!(controls.probed());
			tokio::select! {
				biased;
				_ = &mut waiting => panic!("the check still runs"),
				() = std::future::ready(()) => {}
			}
			engine.stop();
			let refused = waiting.await.expect_err("the wait is given up");
			assert_eq!(refused.to_string(), air::QUITTING);
		}
		assert!(controls.follow_relays().is_none(), "no follow once stopped");
		drop(controls);
		shutdown_engine(engine).await;
	}

	/// A go-live, from a hotkey as from GO LIVE, waits out an encoder check
	/// still running, such as a stale check's, whose hardware session the
	/// program's encoders would count against, before it opens anything, and
	/// admits no new one, such as a canvas change's, until it ends.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn going_live_waits_out_an_encoder_check() {
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
			.await
			.expect("the studio starts");
		// No relay, so the go-live is refused at once once it reads where to go.
		let stream = crate::stream::Stream::load(
			&dir.path().join("show.toml"),
			Default::default(),
			Default::default(),
			Default::default(),
			crate::stream::Credentials::memory(),
		)
		.unwrap();
		let controls = Arc::new(crate::controls::Controls::new(
			engine.clone(),
			stream,
			tokio::runtime::Handle::current(),
		));
		let probing = controls.probing().expect("a check is admitted off air");
		controls.go_live().expect("the go-live starts");
		kio::clock::sleep(Duration::from_millis(300)).await;
		assert!(controls.going(), "the go-live waits for the check");
		assert_eq!(*controls.refused.lock().unwrap(), None);
		assert!(controls.probing().is_none(), "no new check while going live");
		// The engine is off air in this gap, yet closing the show would cut
		// the stream that is about to start.
		assert!(controls.reserve_close().is_err(), "no close while going live");
		drop(probing);
		kio::clock::timeout(TIMEOUT, async {
			while controls.going() {
				kio::clock::sleep(Duration::from_millis(10)).await;
			}
		})
		.await
		.expect("the go-live goes on once the check ends");
		assert!(controls.refused.lock().unwrap().is_some(), "and reads where to go");
		assert!(controls.probing().is_some(), "checks are admitted once it ends");
		// Closing claims the show against a go-live, until it is given back.
		controls.reserve_close().expect("a close is admitted off air");
		assert!(controls.go_live().is_err(), "no go-live while closing");
		controls.release_close();
		assert!(!controls.going(), "a close given back leaves the show as it was");
		drop(controls);
		engine.stop();
		// A room joined late, such as by a follow still under way, is refused.
		let connect = url::Url::parse("https://relay.example/show").unwrap();
		let page = url::Url::parse("https://studio.example/join/").unwrap();
		let key = crate::guests::tests::key("show/room", &[""], &[""]);
		let room = crate::guests::Room::new(&connect, "room", key, page, crate::guests::tests::EXPIRY).unwrap();
		let refused = engine.join(Some(crate::guests::Joining::offline(room))).unwrap_err();
		assert!(format!("{refused:#}").contains("closing"), "{refused:#}");
		assert!(engine.room().is_none());
		// So are relays followed late.
		let client = moq_tokio::connect::Config::default().init(Default::default()).unwrap();
		engine.watch(&[Relay {
			client,
			url: connect.clone(),
		}]);
		assert!(engine.watched().is_empty(), "no relay is watched once stopped");
		shutdown_engine(engine).await;
	}

	/// A follow that can set up none of the show's relays, such as a relay
	/// and a failover on one fixed `--connect-bind` port, keeps the sessions
	/// followed before, and with them the broadcast sources and guests.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn a_follow_that_sets_up_no_relay_keeps_the_last() {
		moq_tokio::crypto::install_default();
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
			.await
			.expect("the studio starts");
		let scene = dir.path().join("show.toml");
		let follow = |client: moq_tokio::connect::Config, saved: crate::stream::Saved| {
			let (engine, scene) = (engine.clone(), scene.clone());
			let runtime = tokio::runtime::Handle::current();
			tokio::task::spawn_blocking(move || {
				let _runtime = runtime.enter();
				let mut stream = crate::stream::Stream::load(
					&scene,
					Default::default(),
					client,
					Default::default(),
					crate::stream::Credentials::memory(),
				)
				.unwrap();
				stream.save(saved, &[], &engine.recorder).unwrap();
				crate::show::follow(&engine, &stream)
			})
		};
		let watched = || -> Vec<String> { engine.watched().into_iter().map(|(relay, _)| relay.endpoint).collect() };
		let relay = |port: u16| Some(format!("https://127.0.0.1:{port}/").parse().unwrap());

		let first = crate::stream::Saved {
			relay: relay(9),
			..Default::default()
		};
		assert!(
			follow(Default::default(), first).await.unwrap(),
			"every relay is set up"
		);
		assert_eq!(watched(), ["https://127.0.0.1:9"]);

		let mut fixed = moq_tokio::connect::Config::default();
		fixed.bind = Some("127.0.0.1:4999".parse().unwrap());
		let unset = crate::stream::Saved {
			relay: relay(10),
			failover: relay(11),
			..Default::default()
		};
		assert!(!follow(fixed, unset).await.unwrap(), "the follow says it failed");
		assert_eq!(watched(), ["https://127.0.0.1:9"], "the last relay is kept");

		shutdown_engine(engine).await;
	}

	/// The show's first follow of its relays is ordered with a save's, so
	/// relays saved while it may still be reading its tokens are the ones
	/// followed, never replaced by the opening settings landing late.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn the_first_follow_never_lands_after_a_save() {
		moq_tokio::crypto::install_default();
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
			.await
			.expect("the studio starts");
		let mut stream = crate::stream::Stream::load(
			&dir.path().join("show.toml"),
			Default::default(),
			Default::default(),
			Default::default(),
			crate::stream::Credentials::memory(),
		)
		.unwrap();
		let relay = |port: u16| crate::stream::Saved {
			relay: Some(format!("https://127.0.0.1:{port}/").parse().unwrap()),
			..Default::default()
		};
		let recording = engine.clone();
		let saving = tokio::task::spawn_blocking(move || {
			stream.save(relay(9), &[], &recording.recorder).unwrap();
			stream
		});
		let mut stream = saving.await.unwrap();
		let controls = Arc::new(crate::controls::Controls::new(
			engine.clone(),
			stream.clone(),
			tokio::runtime::Handle::current(),
		));
		let first = controls.follow_relays().expect("the follow starts");
		let saving = controls.clone();
		let recording = engine.clone();
		let saved = tokio::task::spawn_blocking(move || {
			stream.save(relay(10), &[], &recording.recorder).unwrap();
			saving.set_stream(stream, true);
			first.join().expect("the first follow ran");
		});
		saved.await.unwrap();
		// The first follow is done, so only the save's can land after it.
		let followed = kio::clock::timeout(TIMEOUT, async {
			loop {
				let watched: Vec<String> = engine.watched().into_iter().map(|(relay, _)| relay.endpoint).collect();
				// And no follow is left pending once it lands.
				if watched == ["https://127.0.0.1:10"] && !controls.refollowing() {
					return;
				}
				kio::clock::sleep(Duration::from_millis(10)).await;
			}
		})
		.await;
		assert!(followed.is_ok(), "watched {:?}", engine.watched());
		drop(controls);
		shutdown_engine(engine).await;
	}

	/// Closing the sessions as ending the stream does delivers the tail of every finished
	/// track before the relay session goes: a subscriber at the relay reads
	/// each track's last group whole and then its end, and the broadcast is
	/// withdrawn. Each last group is still on its way as the close starts, so
	/// dropping the session instead cuts it.
	#[tokio::test]
	async fn closing_delivers_every_tail() {
		use moq_net::announce::Event;

		/// The last group's frames, each padded to this many bytes.
		const FRAMES: usize = 10;
		const PADDING: usize = 50_000;

		// The relay and publisher use real QUIC sockets, so their close deadline
		// must run on the host clock rather than a paused test clock.
		kio::clock::host_time();

		moq_tokio::crypto::install_default();
		let fixture = moq_relay::test_relay().await.expect("test relay");
		let ready = fixture.relay.ready();
		let relay = fixture.relay.cluster().origin.consume();
		tokio::spawn(fixture.relay.run());
		ready.wait().await.expect("relay ready");
		let mut client = moq_tokio::connect::Config::default();
		client.tls.fingerprint = vec![fixture.fingerprint.clone()];
		let client = client.init(Default::default()).expect("client");

		let origin = moq_tokio::origin::spawn();
		let studio = moq_net::Path::new("studio").unwrap();
		let relays = vec![Relay {
			client: client.clone(),
			url: fixture.url.clone(),
		}];
		let (connections, _links) = air::publish(relays, &origin, &studio);
		let publication = origin.route("studio", Default::default()).unwrap();
		let info = || moq_net::track::Info::default().with_timescale(moq_net::Timescale::MILLI);
		let tracks = ["video", "audio"].map(|name| publication.broadcast().create_track(name, info()).unwrap());

		// Wait for an event `want` picks on `announced`.
		let routed = async |announced: &mut moq_net::announce::Consumer, want: fn(&Event) -> bool| {
			kio::clock::timeout(TIMEOUT, async {
				while !want(&announced.next().await.expect("announcements")) {}
			})
			.await
		};
		let mut announced = relay.announced();
		routed(
			&mut announced,
			|event| matches!(event, Event::Present(announce) if announce.prefix.as_str() == "studio"),
		)
		.await
		.expect("the relay routes the broadcast");
		let broadcast = kio::clock::timeout(TIMEOUT, relay.follow("studio", None).unwrap().available())
			.await
			.expect("the relay routes the broadcast")
			.expect("broadcast")
			.expect("an instance");
		let mut subscriptions = Vec::new();
		for (name, track) in ["video", "audio"].into_iter().zip(&tracks) {
			let mut subscription = broadcast.track(name).unwrap().subscribe(None).await.unwrap();
			// A head group read through the relay, so only the tail is at stake.
			let head = moq_net::frame::Frame::new(moq_net::Timestamp::from_millis(0).unwrap(), vec![0; 1]);
			track.append_group(head).unwrap().finish_at(1).unwrap();
			let mut head = kio::clock::timeout(TIMEOUT, subscription.recv_group())
				.await
				.expect("the head group arrives")
				.unwrap()
				.expect("a group");
			while head.read_frame().await.unwrap().is_some() {}
			subscriptions.push(subscription);
		}

		// Read as a viewer does, while the studio writes and closes.
		let readers: Vec<_> = subscriptions
			.into_iter()
			.map(|mut subscription| {
				tokio::spawn(async move {
					let mut tail = subscription
						.recv_group()
						.await
						.expect("the tail, not a cut")
						.expect("a group");
					let mut frames = 0;
					while let Some(frame) = tail.read_frame().await.expect("the whole tail") {
						assert_eq!(frame.payload.len(), PADDING);
						frames += 1;
					}
					assert_eq!(frames, FRAMES);
					let end = subscription.recv_group().await.expect("a clean end");
					assert!(end.is_none(), "the track ends after its tail");
				})
			})
			.collect();
		for track in &tracks {
			let frame = || moq_net::frame::Frame::new(moq_net::Timestamp::from_millis(1).unwrap(), vec![0; PADDING]);
			let mut group = track.append_group(frame()).unwrap();
			for _ in 1..FRAMES {
				group.write_frame(frame()).unwrap();
			}
			group.finish_at(1).unwrap();
			// The kept producer holds the finished track listed.
			drop(track.clone().finish().unwrap());
		}
		air::close(&connections)
			.await
			.expect("each relay takes the tail before its session closes");
		for reader in readers {
			kio::clock::timeout(TIMEOUT, reader)
				.await
				.expect("the tail arrives")
				.unwrap();
		}
		routed(
			&mut announced,
			|event| matches!(event, Event::Absent(announce) if announce.prefix.as_str() == "studio"),
		)
		.await
		.expect("the broadcast is withdrawn");
	}

	/// Wait until `routes` routes `show` under `instance`.
	async fn routed_at(routes: &mut moq_net::origin::Routes, instance: &moq_net::Identity) {
		loop {
			let event = routes.next().await.expect("routes");
			if !matches!(event.kind, RouteKind::Start | RouteKind::Update | RouteKind::Restart) {
				continue;
			}
			let announce = event.announce;
			if announce.prefix.as_str() == "show" && announce.route.identity() == instance {
				return;
			}
		}
	}

	/// A PipeWire app reads the program camera before and after a resize.
	#[cfg(all(target_os = "linux", feature = "pipewire"))]
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a PipeWire session and a Vulkan device; run by just render-sw"]
	async fn the_virtual_camera_reaches_a_pipewire_app() {
		/// Read the camera as an app would and wait for the composed picture.
		async fn shows(engine: &Engine, size: moq_video::Size, color: [u8; 3]) -> moq_video::capture::Stream {
			let id = engine.state.lock().unwrap().camera().expect("a camera").id;
			let mut config = moq_video::capture::Config::default();
			config.source = moq_video::capture::Source::Camera(Some(id));
			config.width = Some(size.width);
			config.height = Some(size.height);
			let mut stream = kio::clock::timeout(TIMEOUT, moq_video::capture::open(&config))
				.await
				.expect("the camera opens")
				.expect("a camera stream");
			assert_eq!((stream.width(), stream.height()), (size.width, size.height));
			// The canvas is black until the color source delivers its first
			// picture, so wait for the composed one rather than take the first.
			kio::clock::timeout(TIMEOUT, async {
				loop {
					let frame = stream.read().await.expect("capture").expect("the camera ended");
					let rgba = frame.surface.to_rgba(&Default::default()).expect("rgba");
					let center = ((size.height / 2 * size.width + size.width / 2) * 4) as usize;
					let got = &rgba.data()[center..center + 3];
					// The reader converts to I420, which shifts a primary a little.
					if got.iter().zip(color).all(|(got, want)| got.abs_diff(want) < 60) {
						return;
					}
				}
			})
			.await
			.expect("the composed picture arrives");
			let status = kio::clock::timeout(TIMEOUT, async {
				loop {
					let status = engine.state.lock().unwrap().camera().expect("a camera");
					if status.sent > 0 {
						return status;
					}
					kio::clock::sleep(Duration::from_millis(100)).await;
				}
			})
			.await
			.expect("the camera sends a picture");
			assert!(status.reading, "the camera does not know an app reads it");
			assert_eq!(status.error, None);
			stream
		}

		async fn reopened(engine: &Engine, canvas: moq_scene::Canvas) {
			kio::clock::timeout(TIMEOUT, async {
				while engine.state.lock().unwrap().camera().expect("a camera").canvas != canvas {
					kio::clock::sleep(Duration::from_millis(100)).await;
				}
			})
			.await
			.expect("the camera reopens at the new size");
		}

		const RED: [u8; 3] = [255, 0, 0];
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let loaded = red_canvas();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");
		engine.set_camera(true).expect("the camera turns on");
		// The `vcam` thread opens the backend.
		let status = kio::clock::timeout(TIMEOUT, async {
			loop {
				let status = engine.state.lock().unwrap().camera().expect("a camera");
				if !status.backend.is_empty() || status.error.is_some() {
					return status;
				}
				kio::clock::sleep(Duration::from_millis(100)).await;
			}
		})
		.await
		.expect("the camera opens");
		assert_eq!(status.error, None);
		assert_eq!(status.backend, "PipeWire");
		assert_eq!(status.id, "pipewire:moq-studio");
		assert!(!status.reading, "nothing reads the camera yet");
		drop(shows(&engine, moq_video::Size::new(640, 360), RED).await);

		let canvas = moq_scene::Canvas {
			width: 320,
			height: 180,
			framerate: 30,
		};
		{
			let mut state = engine.state.lock().unwrap();
			let mut draft = state.collection().draft("Resize the canvas");
			draft.set_canvas(canvas).unwrap();
			state.commit(draft, None).unwrap();
		}
		reopened(&engine, canvas).await;
		drop(shows(&engine, moq_video::Size::new(320, 180), RED).await);
		engine.set_camera(false).expect("the camera turns off");
		assert!(engine.state.lock().unwrap().camera().is_none());
		engine.set_camera(true).expect("the camera turns back on");
		engine.stop();
		assert!(engine.state.lock().unwrap().camera().is_none());
		assert!(crate::vcam::drain_closing(Duration::ZERO), "both cameras ended");
		shutdown_engine(engine).await;
	}
}
