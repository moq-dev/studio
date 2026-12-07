//! Everything behind the window: the GPU, the sources, the program clock that
//! draws the canvas and mixes the audio, and, while on air ([`air`]), the
//! broadcast it encodes into: the program, at the canvas size and at half of
//! it ([`crate::ladder`]), and each published scene's beneath it, at its own
//! size and half. The relays serve those broadcasts, and recordings read the
//! program or a scene, on air or not. Each local source's own track stays in
//! a broadcast of the studio's own, which recordings read too, as they read
//! each broadcast source from the relays.
//!
//! Threads:
//! - **program** draws preview, program, and each published scene once per
//!   canvas frame and hands each to each rendition's encoder its gate lets
//!   encode, scaled to the rendition and stamped with the program clock.
//! - **audio** advances the audio bus, and with it each audio scene's mix, on
//!   the same clock.
//! - **audio-record** encodes the audio scene recordings hold into the
//!   recording broadcast's own audio while a recording reads it.
//! - While on air, the program audio, each published scene's, and each
//!   guest's return feed, a mix-minus, encode on the tokio runtime.
//! - **encode**: one per program rendition, which waits for each program copy
//!   and encodes it. A new canvas size or frame rate starts new renditions.
//! - Recordings write their files on the tokio runtime.
//! - **vcam**: one per virtual camera on, the program's or a published
//!   scene's, which waits for each copy the camera takes and hands it to the
//!   camera's backend.
//! - **source-***: one per running source, since a capture stream may not
//!   leave the thread that opened it.
//! - **autosave** writes the collection and its history to their files once
//!   edits to them settle, and takes or holds an outside edit to the scene file.
//! - The UI runs on the main thread and edits [`State`] under its lock.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use anyhow::Context;
use bytes::Bytes;
use kio::clock::Instant;
use moq_net::bandwidth;
use moq_scene::publish::{Encoding, Reclaim, Sessions};
use moq_scene::source::{self, Driver, Sources, Status};
use moq_scene::{Canvas, Collection, Compositor, Draft, Edit, History, Scaler};
use moq_video::render::export::{Exporter, Pending, Route};
use tokio::sync::oneshot::error::TryRecvError;

use crate::autosave::{self, Autosave};
use crate::ladder::{self, Gate, Joins, Step};
use crate::{health, mix, record};

pub mod air;
pub(crate) mod placement;
pub(crate) mod sizing;

pub use air::{Aired, Destination, OnAir};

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
	/// The backends the platform's encoder reads frames from: Media Foundation
	/// exports only a Direct3D12 device's, so Windows opens that alone.
	pub const BACKENDS: wgpu::Backends = match cfg!(windows) {
		true => wgpu::Backends::DX12,
		false => wgpu::Backends::all(),
	};

	/// Open the best adapter among `backends`.
	pub async fn new(backends: wgpu::Backends) -> anyhow::Result<Self> {
		let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
			backends,
			..wgpu::InstanceDescriptor::new_without_display_handle()
		});
		let adapter = instance
			.request_adapter(&wgpu::RequestAdapterOptions {
				power_preference: wgpu::PowerPreference::HighPerformance,
				..Default::default()
			})
			.await
			.context("no GPU adapter")?;
		// Lets a hardware-decoded or captured frame reach the compositor, and the
		// program reach the encoder, without a copy where the driver allows.
		let descriptor = wgpu::DeviceDescriptor {
			label: Some("moq-studio"),
			..Default::default()
		};
		let (device, queue) = moq_video::render::request_device(&adapter, &descriptor)
			.await
			.context("cannot open the GPU")?;
		Ok(Self {
			instance,
			adapter,
			device,
			queue,
		})
	}

	/// egui's renderer on this device, so the window's preview and program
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
	pub fn render_state(&self) -> anyhow::Result<eframe::egui_wgpu::RenderState> {
		Ok(pollster::block_on(eframe::egui_wgpu::RenderState::create(
			&self.egui(),
			&self.instance,
			None,
			eframe::egui_wgpu::RendererOptions::PREDICTABLE,
		))?)
	}
}

/// What the UI edits and the program clock draws.
pub struct State {
	/// Changed only through [`commit`](Self::commit) and the history, so every
	/// edit can be undone.
	collection: Collection,
	history: History,
	/// Newly placed layers waiting for their source's first picture.
	sizing: HashMap<moq_scene::Id, sizing::Pending>,
	/// History entries the last load dropped, since they no longer applied to
	/// the scene file.
	pub dropped: usize,
	/// How many times the collection was reloaded from its files, so the UI
	/// can let go of what a reload may have removed.
	pub reloads: u64,
	/// How many times an edit the UI did not make, such as a guest appearing
	/// on their own, inserted or replaced a layer of a scene, and the count
	/// each scene last did so at, so the UI can let go of a layer there whose
	/// index it may have given to another. See [`shifted`](Self::shifted).
	pub shifts: (u64, BTreeMap<String, u64>),
	/// How many times the preview was taken to program, by a cut or a
	/// transition, so the UI can mark each however it was fired.
	pub takes: u64,
	pub sources: Sources,
	pub compositor: Compositor,
	/// Each virtual camera on: the program's under `None`, and each published
	/// scene's under its name.
	cameras: BTreeMap<Option<String>, crate::vcam::Camera>,
	/// Edited since the sources were last synced.
	stale: bool,
	/// For the autosave, which writes the collection once edits settle.
	edits: autosave::Edits,
	/// What became of each scene the edits, undos, and redos since the window
	/// last took them renamed or removed, one map per edit as
	/// [`Collection::renames`] reads it, so what the window follows a scene by
	/// name with, such as a hotkey, follows it too.
	renamed: Vec<BTreeMap<String, Option<String>>>,
	/// Sources a view shows gone dark for so long, as no capture can be in
	/// a view's headless build.
	#[cfg(test)]
	pub dark: BTreeMap<String, Duration>,
	/// Sources a view shows stalled for so long, as no camera or broadcast
	/// can be in a view's headless build.
	#[cfg(test)]
	pub stalled: BTreeMap<String, Duration>,
}

/// Why a layer shows no new picture, once that counts: what its badge says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
	/// A camera, display, or window all dark this long.
	Dark(Duration),
	/// A camera or broadcast without a new picture this long, so its last
	/// one repeats.
	Stalled(Duration),
}

impl Lost {
	/// How long it has gone without a picture.
	pub fn since(&self) -> Duration {
		match self {
			Self::Dark(since) | Self::Stalled(since) => *since,
		}
	}
}

impl State {
	/// What stalled of the source `name`, a copy's what it copies, live at
	/// `now`, once that counts; see [`source::Feed::stalled`].
	pub fn stalled(&self, name: &str, now: Instant) -> Option<source::Stall> {
		let capture = self.collection.capture(name);
		#[cfg(test)]
		if let Some(stalled) = self.stalled.get(capture) {
			return Some(source::Stall::Picture(*stalled));
		}
		self.sources.get(capture)?.stalled(now)
	}

	/// Why `name`, a copy showing what it copies, shows no new picture at
	/// `now`, once that counts: a picture stalled, else gone dark.
	pub fn lost(&self, name: &str, now: Instant) -> Option<Lost> {
		if let Some(source::Stall::Picture(since)) = self.stalled(name, now) {
			return Some(Lost::Stalled(since));
		}
		self.dark(name, now).map(Lost::Dark)
	}

	/// How long the camera, display, or window `name` shows, a copy showing
	/// what it copies, has been all dark while live at `now`, once that is
	/// long enough to count; see [`Compositor::dark`].
	pub fn dark(&self, name: &str, now: Instant) -> Option<Duration> {
		let capture = self.collection.capture(name);
		#[cfg(test)]
		if let Some(dark) = self.dark.get(capture) {
			return Some(*dark);
		}
		self.compositor.dark(capture, now)
	}

	/// How the program's virtual camera, or the published scene `scene`'s,
	/// is doing, or `None` while it is off.
	pub fn camera(&self, scene: Option<&str>) -> Option<crate::vcam::Status> {
		self.cameras
			.get(&scene.map(str::to_string))
			.map(crate::vcam::Camera::status)
	}

	/// How each virtual camera on is doing.
	pub fn cameras(&self) -> impl Iterator<Item = crate::vcam::Status> {
		self.cameras.values().map(crate::vcam::Camera::status)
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
		self.adopt(collection, std::slice::from_ref(&edit))?;
		self.keep_edited_placements(&edit);
		self.history.record(edit, gesture);
		self.edited();
		Ok(())
	}

	/// Note that an edit the UI did not make inserted or replaced a layer of
	/// `scene`.
	pub fn shifted(&mut self, scene: &str) {
		let (count, scenes) = &mut self.shifts;
		*count += 1;
		scenes.insert(scene.to_string(), *count);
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
		history.seek(&mut collection, position)?;
		// What the seek did, in order: the entries it redid, or the inverse of
		// those it undid, newest first.
		let from = self.history.position();
		let entries: Vec<&Edit> = self.history.entries().collect();
		let made: Vec<Edit> = if position < from {
			entries[position..from]
				.iter()
				.rev()
				.map(|edit| edit.inverse())
				.collect()
		} else {
			entries[from..position].iter().map(|&edit| edit.clone()).collect()
		};
		let moved = self.adopt(collection, &made)?;
		match position < from {
			true => self.undone(&moved),
			false => self.hold(&moved),
		}
		self.history = history;
		self.edited();
		Ok(())
	}

	/// Note each layer keeping clear in `moved`, as [`moved`] lists them, as
	/// moved by hand: a redo or a reload put it elsewhere, so it stays where
	/// the scene file has it until the content under it changes.
	fn hold(&mut self, moved: &[Moved]) {
		for moved in moved {
			self.compositor.redone(moved.id, moved.rect);
		}
	}

	/// Note each layer keeping clear in `moved`, as [`moved`] lists them, as
	/// put back by an undo: one back where it was saved before a move by hand
	/// held it, or before keeping clear was switched off, goes back to where
	/// it was then, such as the slot it had glided to, so the undo puts back what the streamer saw; any other
	/// holds, as [`hold`](Self::hold) says.
	fn undone(&mut self, moved: &[Moved]) {
		let now = kio::clock::now();
		for moved in moved {
			self.compositor.undone(moved.id, moved.rect, now);
		}
	}

	/// Make `collection`, which the edits `made` led to from the current one,
	/// the one drawn, once the compositor fits its scenes' sizes. The scenes
	/// in preview and on program follow the renames and removals `made` holds,
	/// each edit read against the collection it was made to, and any
	/// `collection` lacks is dropped. Edits that remove a scene on air, leave
	/// one drawing the program, or make one another size than the program,
	/// are refused, changing nothing. Returns the layers keeping clear it
	/// saved elsewhere, as [`moved`] finds them.
	fn adopt(&mut self, collection: Collection, made: &[Edit]) -> anyhow::Result<Vec<Moved>> {
		let mut before = self.collection.clone();
		let mut renames = Vec::with_capacity(made.len());
		for edit in made {
			renames.push(before.renames(edit));
			before.apply(edit)?;
		}
		keep_on_air(self.compositor.on_air(), &renames, &collection)?;
		let moved = moved(&self.collection, &collection);
		self.compositor.fit(&collection)?;
		for renames in &renames {
			self.compositor.rename(renames);
		}
		self.compositor.retain(&collection);
		self.collection = collection;
		// A removed scene may have been the one cued.
		self.preview_cued();
		self.renamed
			.extend(renames.into_iter().filter(|renames| !renames.is_empty()));
		Ok(moved)
	}

	/// The scene renames and removals since the last call, oldest first.
	pub fn take_renames(&mut self) -> Vec<BTreeMap<String, Option<String>>> {
		std::mem::take(&mut self.renamed)
	}

	/// What the renames not yet taken call `scene` now, or `None` if one
	/// removed it.
	pub fn follow(&self, scene: &str) -> Option<String> {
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

	/// The sources whose pictures program draws, through clones: those the
	/// scenes on air, including one leaving in a transition, and the top layer
	/// [`place`](Self::placed), and the clip a stinger under way plays with
	/// each mask its source's filters read.
	fn on_program(&self) -> BTreeSet<String> {
		let collection = &self.collection;
		let stinger = self.compositor.stinger().into_iter().flat_map(|clip| {
			let filters = collection.video.get(clip).into_iter().flat_map(|video| &video.filters);
			std::iter::once(clip).chain(masks(filters).map(String::as_str))
		});
		let mut shown = self.placed(self.compositor.on_air().map(Some).chain([None]));
		shown.extend(stinger.map(|source| collection.capture(source).to_string()));
		shown
	}

	/// Each published or recorded scene drawn beside program, not on air, and
	/// the sources whose pictures it [places](Self::placed).
	fn beside(&self) -> Vec<(&str, BTreeSet<String>)> {
		let on_air: Vec<&str> = self.compositor.on_air().collect();
		let scenes = self.compositor.live().filter(|scene| !on_air.contains(scene));
		scenes.map(|scene| (scene, self.placed([Some(scene)]))).collect()
	}

	/// The sources whose pictures program or a scene [beside](Self::beside)
	/// it shows.
	fn shown(&self) -> BTreeSet<String> {
		let mut shown = self.on_program();
		shown.extend(self.beside().into_iter().flat_map(|(_, placed)| placed));
		shown
	}

	/// The sources whose pictures `scenes` place, `None` being the top layer,
	/// through clones: each visible item's, of the scenes they draw, and each
	/// mask's it reads.
	fn placed<'a>(&self, scenes: impl IntoIterator<Item = Option<&'a str>>) -> BTreeSet<String> {
		let collection = &self.collection;
		let items = scenes.into_iter().flat_map(|scene| self.drawn(scene));
		items
			.flat_map(|item| std::iter::once(&item.source).chain(masks(collection.filters(item))))
			.map(|source| collection.capture(source).to_string())
			.collect()
	}

	/// The visible items the scene called `scene`, or the top layer for
	/// `None`, draws where viewers see it, through the scenes they draw: in
	/// each picture the show goes out in while it is on air, or for the top
	/// layer, and in the landscape one alone for a scene drawn beside program.
	fn drawn(&self, scene: Option<&str>) -> Vec<&moq_scene::Item> {
		let on_air = scene.is_none_or(|scene| self.compositor.on_air().any(|on| on == scene));
		let layer = moq_scene::Layer {
			scene: scene.map(str::to_string),
		};
		let formats = moq_scene::Format::ALL.into_iter();
		let formats = formats.filter(|format| on_air || *format == moq_scene::Format::Landscape);
		formats
			.flat_map(|format| self.collection.drawn([layer.clone()], format))
			.collect()
	}

	/// Put the preview on program at once; see [`Compositor::cut`].
	pub fn cut(&mut self) -> anyhow::Result<()> {
		self.compositor.cut(&self.collection, &self.sources)?;
		self.takes += 1;
		self.preview_cued();
		Ok(())
	}

	/// Finish a transition under way where it is going, the scene on program
	/// staying as it is, keyframes included.
	pub fn end_transition(&mut self) {
		self.compositor.end_transition(&self.sources);
	}

	/// Take the preview to program by `transition`, starting at `now`; see
	/// [`Compositor::transition`].
	pub fn transition(&mut self, transition: moq_scene::Transition, now: Instant) -> anyhow::Result<()> {
		self.compositor
			.transition(&self.collection, transition, &self.sources, now)?;
		self.takes += 1;
		self.preview_cued();
		Ok(())
	}

	/// Take the scene called `scene` on program by the show's transition, as
	/// its pad or hotkey does, following any rename the window has yet to move
	/// a key through; the name it went on by. The scene on program stays as it
	/// is, leaving nothing [cued](Self::cued). The preview follows, so nothing
	/// is cued after a take either.
	///
	/// Refused, changing nothing, unless the scene can go on program, as
	/// [`Collection::takes`] says.
	pub fn take(&mut self, scene: &str, now: Instant) -> anyhow::Result<String> {
		let scene = self.named(scene)?;
		if self.compositor.program_scene() == Some(scene.as_str()) {
			self.uncue();
			return Ok(scene);
		}
		self.collection.takes(&scene)?;
		let previewed = self.compositor.preview_scene().map(str::to_string);
		self.compositor.set_preview(Some(scene.clone()));
		let transition = self.collection.transition.clone();
		if let Err(err) = self.transition(transition, now) {
			self.compositor.set_preview(previewed);
			return Err(err);
		}
		Ok(scene)
	}

	/// The scene cued for Studio mode's TAKE and AUTO, or open for editing off
	/// air: the one in preview, unless it is the one on program.
	pub fn cued(&self) -> Option<&str> {
		let preview = self.compositor.preview_scene()?;
		(self.compositor.program_scene() != Some(preview)).then_some(preview)
	}

	/// Cue the scene called `scene`, as its pad or hotkey does in Studio mode,
	/// following renames as [`take`](Self::take) does; the name it was cued
	/// by. Its keyframes and overlays start over, as the audience will see
	/// them, unless it was cued already. Cueing the scene on program leaves
	/// nothing cued.
	///
	/// Refused, changing nothing, unless the scene can go on program.
	pub fn cue(&mut self, scene: &str) -> anyhow::Result<String> {
		let scene = self.named(scene)?;
		self.collection.takes(&scene)?;
		self.stage(&scene);
		Ok(scene)
	}

	/// Open the scene called `scene` for editing off air: cue it as
	/// [`cue`](Self::cue) does, even one that cannot go on program.
	pub fn open_off_air(&mut self, scene: &str) -> anyhow::Result<String> {
		let scene = self.named(scene)?;
		self.stage(&scene);
		Ok(scene)
	}

	/// Why viewers see the scene called `scene`, which is not on program, if
	/// they do, so an edit to it off air reaches them: it is leaving program
	/// in a transition, published or recorded on its own, or drawn through a
	/// scene source by a scene they see or by an always-on-top layer.
	pub fn seen(&self, scene: &str) -> Option<String> {
		let collection = &self.collection;
		let program = self.compositor.program_scene();
		if self.compositor.on_air().any(|on| on == scene) && program != Some(scene) {
			return Some("it is leaving program in a transition".into());
		}
		if collection.scene(scene).is_some_and(|found| found.published) {
			return Some("it is published as a broadcast of its own".into());
		}
		if self.compositor.live().any(|drawn| drawn == scene) {
			return Some("it is recorded".into());
		}
		let published = collection.scenes.iter().filter(|found| found.published);
		let roots = self.compositor.live().chain(published.map(|found| found.name.as_str()));
		let roots = roots.map(Some).chain([None]);
		for root in roots {
			let items = self.drawn(root);
			if items
				.iter()
				.any(|item| collection.nested(&item.source) == Some(moq_scene::Nested::Scene(scene)))
			{
				return Some(match root {
					Some(root) => format!("`{root}` shows it"),
					None => "an always-on-top layer shows it".into(),
				});
			}
		}
		None
	}

	/// Leave nothing cued, back to editing the scene on program.
	pub fn uncue(&mut self) {
		if self.cued().is_some() {
			let program = self.compositor.program_scene().map(str::to_string);
			self.compositor.set_preview(program);
		}
		self.preview_cued();
	}

	/// Put the cued scene on program: at once without a `transition`, or by
	/// it, starting at its instant. The name it went on by.
	///
	/// Refused, changing nothing, while nothing is cued or the cued scene
	/// cannot go on program.
	pub fn take_cued(&mut self, transition: Option<(moq_scene::Transition, Instant)>) -> anyhow::Result<String> {
		let scene = self.cued().context("nothing is cued")?.to_string();
		match transition {
			None => self.cut()?,
			Some((transition, now)) => self.transition(transition, now)?,
		}
		Ok(scene)
	}

	/// Put the scene called `scene` in preview, unless it is there already,
	/// where its keyframes play on.
	fn stage(&mut self, scene: &str) {
		if self.compositor.preview_scene() != Some(scene) {
			self.compositor.set_preview(Some(scene.to_string()));
		}
		self.preview_cued();
	}

	/// Draw the preview while a scene is cued, which the window shows, and
	/// not otherwise. Called on every change to what is cued, so a new cue is
	/// drawn from the next render and never shows the one before, and a take
	/// from a hotkey while the window is hidden stops drawing it.
	fn preview_cued(&mut self) {
		self.compositor.set_previewing(self.cued().is_some());
	}

	/// The scene called `scene`, following any rename the window has yet to
	/// move a key through, if the collection has it.
	fn named(&self, scene: &str) -> anyhow::Result<String> {
		self.follow(scene)
			.filter(|scene| self.collection.scene(scene).is_some())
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
		match self.collection.safe().map(str::to_string) {
			None => done.push("no scene is marked safe to cut to".into()),
			// A transition bringing it in still shows what it leaves, so that
			// cuts too.
			Some(safe)
				if self.compositor.program_scene() == Some(safe.as_str()) && !self.compositor.transitioning() =>
			{
				done.push(format!("`{safe}` is on program"));
			}
			Some(safe) => {
				let previewed = self.compositor.preview_scene().map(str::to_string);
				self.compositor.set_preview(Some(safe.clone()));
				if let Err(err) = self.cut() {
					self.compositor.set_preview(previewed);
					anyhow::bail!("{}, but cannot cut to `{safe}`: {err:#}", done.join(", "));
				}
				done.push(format!("cut to `{safe}`"));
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

	/// Restart the display or window called `name`, asking the system picker
	/// afresh rather than reopening what it was granted.
	pub fn pick_again(&mut self, name: &str) -> anyhow::Result<()> {
		self.sources.pick_again(name)?;
		self.stale = true;
		Ok(())
	}

	/// After any change to the collection or its history, which the autosave
	/// writes once they settle.
	fn edited(&mut self) {
		self.stale = true;
		self.edits.record();
		self.retain_sizing();
		self.remember();
	}

	/// Keep the placer of each layer that stopped keeping clear or left its
	/// scene only while an undo or a redo can bring it back.
	fn remember(&mut self) {
		let held = self.collection.layers().flat_map(|(_, items)| items);
		let ids = held.chain(self.history.items()).map(|item| item.id);
		self.compositor.remember(ids);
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

/// The sources the masks among `filters` read: a mask's picture shapes what
/// the program draws too.
fn masks<'a>(filters: impl Iterator<Item = &'a moq_scene::Filter>) -> impl Iterator<Item = &'a String> {
	filters.filter_map(|filter| match filter {
		moq_scene::Filter::Mask { source, .. } => Some(source),
		_ => None,
	})
}

impl autosave::Document for State {
	/// Both under one lock, so the history describes the collection beside it.
	fn text(&self) -> anyhow::Result<autosave::Text> {
		autosave::Text::new(&self.collection, &self.history)
	}

	/// Swap in a collection and history reloaded from their files.
	fn replace(&mut self, loaded: autosave::Loaded) -> anyhow::Result<()> {
		let autosave::Loaded {
			mut collection,
			mut history,
			dropped,
		} = loaded;
		// Each layer that was here before is the same layer, so its placer
		// goes on.
		collection.recognize(&self.collection);
		history.align(&collection);
		history.recognize(&self.history, &collection);
		// A scene in preview or on program that the file no longer has, such as
		// one renamed by hand, leaves it until another is picked.
		let moved = self.adopt(collection, &[])?;
		self.hold(&moved);
		self.sizing.clear();
		self.history = history;
		self.remember();
		self.dropped = dropped;
		self.reloads += 1;
		self.stale = true;
		Ok(())
	}
}

/// A scene item keeping clear that an edit saved elsewhere, as [`moved`]
/// finds it.
#[derive(Clone, Debug, PartialEq)]
struct Moved {
	id: moq_scene::Id,
	/// Where it is saved now.
	rect: moq_scene::Rect,
}

/// Each scene item keeping clear in `after` that `before` saved at another
/// x or y, had not keeping clear, or lacked, as an undo of its removal or
/// of Keep always on top brings it back, each matched by its identity. A
/// change of order alone moves nothing.
fn moved(before: &Collection, after: &Collection) -> Vec<Moved> {
	let was: HashMap<moq_scene::Id, &moq_scene::Item> = before
		.layers()
		.flat_map(|(_, items)| items)
		.map(|item| (item.id, item))
		.collect();
	let stayed = |item: &moq_scene::Item| {
		was.get(&item.id)
			.is_some_and(|old| old.keep_clear.is_some() && (old.rect.x, old.rect.y) == (item.rect.x, item.rect.y))
	};
	let keeping = after.scenes.iter().flat_map(|scene| &scene.items);
	keeping
		.filter(|item| item.keep_clear.is_some() && !stayed(item))
		.map(|item| Moved {
			id: item.id,
			rect: item.rect,
		})
		.collect()
}

/// Refuse edits, each read as its [`Collection::renames`], that remove a
/// scene `on_air` program draws, so a slip cannot put black on air, or that
/// leave one in `collection` unable to go on program, as
/// [`Collection::refuses`] says: drawing the program into itself, another
/// size than the program, or of its own size while the show goes out in
/// portrait too, with no portrait picture. A reload that leaves one out
/// still drops it, having nothing to show instead.
fn keep_on_air<'a>(
	on_air: impl IntoIterator<Item = &'a str>,
	renames: &'a [BTreeMap<String, Option<String>>],
	collection: &Collection,
) -> anyhow::Result<()> {
	for mut scene in on_air {
		for renames in renames {
			match renames.get(scene) {
				Some(Some(to)) => scene = to,
				Some(None) => anyhow::bail!("`{scene}` is on air; cut to another scene before removing it"),
				None => {}
			}
		}
		// A reload that leaves it out drops it, having nothing to show.
		if collection.scene(scene).is_none() {
			continue;
		}
		if let Some(why) = collection.refuses(scene) {
			anyhow::bail!("`{scene}` is on air, so cut to another scene first: {why}");
		}
	}
	Ok(())
}

/// How the output is doing, for the stream panel.
#[derive(Default)]
pub struct Stats {
	/// Program frames drawn.
	pub rendered: AtomicU64,
	/// The program video.
	pub video: Arc<VideoStats>,
	/// The recording's own video, of the program or the scene recordings
	/// hold.
	pub recording: Arc<VideoStats>,
	/// Each published scene's video, by the scene's name, while it is
	/// published, and the portrait picture's, as [`moq_scene::PORTRAIT`],
	/// while the show goes out in both.
	published: Mutex<BTreeMap<String, Arc<VideoStats>>>,
	/// The video encoders open: the program's, each published scene's, the
	/// recording's, and the sources'.
	pub sessions: Sessions,
	/// Each published track's share of the connection's bandwidth, by name: a
	/// published scene's prefixed with its own.
	grants: Mutex<BTreeMap<String, bandwidth::Consumer>>,
	/// Why the audio stopped, if it did.
	audio_error: Mutex<Option<String>>,
	/// Why the recording's audio stopped, if it did, which leaves the published
	/// audio running.
	recording_audio_error: Mutex<Option<String>>,
}

/// How the program's video, a published scene's, or the recording's is
/// doing.
#[derive(Default)]
pub struct VideoStats {
	/// What each of its video encoders costs: a published video's full size
	/// and half size, or, third, the recording's.
	pub renditions: [Load; 3],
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
	/// Why a published scene's own audio stopped, if it did.
	audio_error: Mutex<Option<String>>,
	/// Which video this is, so a scene published again under its name is
	/// told from the one before, whose counters it does not continue.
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

	/// Why a published scene's own audio stopped, if it did.
	pub fn audio_error(&self) -> Option<String> {
		self.audio_error.lock().unwrap().clone()
	}

	fn fail_audio(&self, err: impl std::fmt::Display) {
		*self.audio_error.lock().unwrap() = Some(format!("audio: {err}"));
	}
}

impl Stats {
	/// Each published scene's video, by the scene's name.
	pub fn published(&self) -> BTreeMap<String, Arc<VideoStats>> {
		self.published.lock().unwrap().clone()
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
/// or not: the clock, the local sources' tracks, and the recording's own
/// broadcast.
pub struct Program {
	/// What every catalog's timestamps are on: the recording's, the program's
	/// each time it goes live, and each published scene's.
	clock: moq_mux::Clock,
	/// Where the program clock started on [`clock`](Self::clock).
	epoch: Duration,
	/// Where the local sources keep their own tracks, on the same clock.
	sources: moq_scene::publish::Publish,
	/// [`Renditions::reclaim`].
	reclaim: Option<Sessions>,
	/// The sources published independently, whose tracks the broadcast on air
	/// carries beside the program's.
	published: tokio::sync::watch::Sender<BTreeSet<String>>,
	/// What a recording reads the program from, on the same clock.
	recording: moq_net::origin::Route,
	/// The recording broadcast's catalog, held for as long as the engine runs,
	/// so a recording still reading as the studio stops reads it to its end.
	recorded: moq_scene::publish::Catalog,
	/// The origin the studio's own broadcasts are read through, which no relay
	/// connection carries.
	local: moq_net::origin::Producer,
	/// Whether the sources on program encode for replays, with nothing
	/// reading them.
	replays: std::sync::atomic::AtomicBool,
}

impl Program {
	/// Finish the recording's catalog, once every track it lists has ended, so
	/// a recording reading it reaches its end rather than a cut.
	fn finish(&self) {
		// Fails only once the catalog failed, which ended its tracks already.
		let _ = self.recorded.clone().finish();
	}

	/// What a replay of the local source `name` copies: the video or sound of
	/// its own track, up to now, or `None` while it publishes neither.
	pub fn source(&self, name: &str) -> Option<moq_scene::replay::Target> {
		let mut catalog = self.sources.catalog();
		let listed = catalog.ext.studio.sources.remove(name)?;
		let video = listed.video.renditions.into_iter().next();
		let audio = listed.audio.renditions.into_iter().next();
		if video.is_none() && audio.is_none() {
			return None;
		}
		Some(moq_scene::replay::Target {
			broadcast: self.sources.consume(),
			video,
			audio,
			end: self.clock.now(),
		})
	}

	/// Encode the local sources' tracks on program, whether or not anything
	/// reads them, so a replay of one has its past: the pictures `shown` in a
	/// scene on air or a published or recorded scene drawn, and the sound the
	/// audio scene on program plays. A media file heard and not shown encodes
	/// only its sound.
	fn on_program(&self, state: &State, shown: BTreeSet<String>) {
		let program = state.collection.program_audio().unwrap_or_default();
		let heard = state
			.sources
			.iter()
			.filter(|(name, _)| state.sources.plays(program, name))
			.map(|(name, _)| name.to_string())
			.collect();
		let published = &state.collection.published;
		self.published.send_if_modified(|current| {
			let changed = !current.iter().eq(published.keys());
			if changed {
				*current = published.keys().cloned().collect();
			}
			changed
		});
		// Without replays, only what reads a source encodes it.
		let (mut shown, mut heard): (BTreeSet<String>, BTreeSet<String>) =
			match self.replays.load(std::sync::atomic::Ordering::Relaxed) {
				true => (shown, heard),
				false => Default::default(),
			};
		// Published, a source encodes as though on program.
		shown.extend(published.keys().cloned());
		heard.extend(published.keys().cloned());
		self.sources
			.set_on_program(moq_scene::publish::OnProgram { shown, heard });
	}
}

/// The running studio.
pub struct Engine {
	/// For opening the virtual camera, which reads the program back from it.
	gpu: Gpu,
	pub state: Mutex<State>,
	pub autosave: Autosave,
	pub stats: Arc<Stats>,
	/// How the stream is delivered, graded every [`health::INTERVAL`].
	pub health: Mutex<health::Report>,
	/// What grades it: the stream on air's delivery, or only the studio's
	/// own work while off air.
	sampler: Mutex<health::Sampler>,
	/// The audio scene the program audio carries, as the collection picks it.
	program_audio: mix::Pick,
	/// The audio scene recordings hold, as the collection picks it.
	recorded_audio: mix::Pick,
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
	/// Records the program, and each source too if asked.
	pub recorder: record::Recorder,
	/// Saves replay clips while this show is open.
	pub clips: crate::replay::Saves,
	/// The room guests join, while the show has one, and what follows it.
	room: Mutex<Option<Joined>>,
	/// The path of every room followed this run, so the panic key still mutes
	/// a guest added from a room left since.
	rooms: Mutex<Vec<moq_net::Path>>,
	/// Whether a guest who joins takes the next tile of the scene on program,
	/// as the show's settings say.
	guests_appear: std::sync::atomic::AtomicBool,
	/// Each guest's return feed, once the studio's session in the room dials.
	feeds: Mutex<Option<crate::feed::Feeds>>,
	/// What the program's broadcasts share, on air or not.
	pub program: Program,
	/// Where broadcast sources, guests, and viewers' reports arrive from the
	/// relays the studio [watches](Self::watch), open even while none is.
	subscribe: moq_net::origin::Producer,
	/// A session to each relay set for the show, which only subscribes, so
	/// broadcast sources and guests are seen off air too.
	watching: Mutex<Vec<air::Watch>>,
	/// Set by [`stop`](Self::stop), which ends the program clock and the tasks
	/// that run only for as long as the engine does.
	stopped: tokio::sync::watch::Sender<bool>,
	/// The program clock's and the audio's threads, which [`stop`](Self::stop)
	/// waits on.
	threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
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

/// The longest [`Engine::close`] waits for the sources to stop and the relays
/// to drain, so a source or relay that never answers cannot hold up quitting.
/// Each relay session bounds its own drain at about a second.
const CLOSE: Duration = Duration::from_secs(3);

/// Everything starting the engine takes besides the scene file.
#[derive(Clone)]
pub struct Launch {
	pub gpu: Gpu,
	/// The directory recordings are saved in.
	pub recordings: PathBuf,
	/// Where the video encoders count the encode sessions they hold.
	pub sessions: Sessions,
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
	/// Open the `loaded` collection and history on `launch.gpu`, start the
	/// program clock and the collection's sources, and save both to
	/// `autosave`'s files as they change, starting at once. Recordings go into
	/// `launch.recordings`. Guests join once the engine [joins](Self::join) a
	/// room. Nothing is published until the studio [goes live](Self::go_live).
	///
	/// Call inside the tokio runtime that serves the relay connections.
	pub async fn start(launch: Launch, autosave: Autosave, loaded: autosave::Loaded) -> anyhow::Result<Arc<Self>> {
		let Launch {
			gpu,
			recordings,
			sessions,
		} = launch;
		let (bus, driver) = moq_audio::bus::Bus::new(Default::default())?;
		let subscribe = moq_tokio::origin::spawn();
		let sources = subscribe.consume();
		let autosave::Loaded {
			collection,
			history,
			dropped,
		} = loaded;
		let canvas = collection.canvas;
		let stats = Arc::new(Stats {
			sessions,
			..Default::default()
		});

		// The program clock's start, from which the audio clock advances the
		// bus too, so the sources place their sound on it.
		let start = Instant::now();
		let (program, publish) = publish(&gpu, &stats, canvas, start).await?;
		// Nothing in either local broadcast refers to another.
		let local = |broadcast: moq_net::broadcast::Consumer| moq_mux::Source::new(program.local.consume(), broadcast);
		let inputs = record::Inputs {
			program: local(program.recording.broadcast().consume()),
			sources: local(program.sources.consume()),
			origin: sources.clone(),
		};
		let recorder = record::Recorder::new(inputs, &recordings, autosave.path())?;

		// Absolute, so a copied image names the same file in another collection.
		let dir = autosave.path().parent().filter(|dir| !dir.as_os_str().is_empty());
		let dir = std::path::absolute(dir.unwrap_or(Path::new(".")))?;
		let (mixer, mixed) = source::Mixer::new(driver, start);
		let sources = Sources::new(source::Context {
			bus: bus.clone(),
			mixed,
			origin: sources,
			dir,
			output: moq_video::render::output(&gpu.device),
			publish: Some(publish.sources.clone()),
			browser: browser(&gpu)?,
			grants: grants(autosave.path())?,
		});
		let mut compositor = Compositor::new(&gpu.device, &gpu.queue, collection.canvas)?;
		compositor.fit(&collection)?;
		// The first scene that can go on program starts there, and in preview.
		let first = collection
			.scenes
			.iter()
			.find(|scene| collection.takes(&scene.name).is_ok());
		compositor.set_preview(first.map(|scene| scene.name.clone()));
		compositor.cut(&collection, &sources)?;
		// Nothing is cued, so nothing shows the preview.
		compositor.set_previewing(false);

		let epoch = program.epoch;
		let engine = Arc::new(Self {
			gpu,
			state: Mutex::new(State {
				collection,
				history,
				sizing: HashMap::new(),
				dropped,
				reloads: 0,
				shifts: (0, BTreeMap::new()),
				takes: 0,
				sources,
				compositor,
				cameras: BTreeMap::new(),
				stale: false,
				edits: autosave.edits(),
				renamed: Vec::new(),
				#[cfg(test)]
				dark: BTreeMap::new(),
				#[cfg(test)]
				stalled: BTreeMap::new(),
			}),
			autosave,
			stats,
			health: Mutex::default(),
			sampler: Mutex::new(health::Sampler::new(None)),
			program_audio: mix::Pick::default(),
			recorded_audio: mix::Pick::default(),
			monitor: Mutex::default(),
			air: Mutex::new(air::Slot::Off),
			aired: Mutex::default(),
			on_air: tokio::sync::watch::Sender::new(OnAir::Off),
			handoff: Mutex::default(),
			on_air_program: tokio::sync::watch::Sender::new(None),
			recorder,
			clips: Default::default(),
			room: Mutex::default(),
			rooms: Mutex::default(),
			guests_appear: Default::default(),
			feeds: Mutex::default(),
			program,
			subscribe,
			watching: Mutex::default(),
			stopped: tokio::sync::watch::Sender::new(false),
			threads: Mutex::default(),
			running: Mutex::default(),
			dropped: tokio::sync::watch::Sender::new(()),
		});
		let Publish {
			recording,
			recorded_audio,
			sources: _,
		} = publish;

		// Probed now, so a scene a recording cannot encode says so before
		// anyone records it, and opened before the program clock starts the
		// sources. It opens its session only once recorded.
		let (_, recorded) = recorded(engine.state.lock().unwrap().collection());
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
				() = save.autosave.run(&save.state) => {}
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

	/// Whether a guest who joins takes the next tile of the scene on program
	/// on their own, rather than waiting under Add.
	pub fn guests_appear(&self) -> bool {
		self.guests_appear.load(std::sync::atomic::Ordering::Relaxed)
	}

	/// Set whether guests appear on their own, as the show's settings say.
	pub fn set_guests_appear(&self, appear: bool) {
		self.guests_appear.store(appear, std::sync::atomic::Ordering::Relaxed);
	}

	/// Set whether the sources on program encode their recent past for a
	/// replay, as they do until told not to, or only while something reads
	/// them.
	pub fn set_replays(&self, replays: bool) {
		self.program
			.replays
			.store(replays, std::sync::atomic::Ordering::Relaxed);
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
		let Some(crate::guests::Joining { room, renewal, remotes }) = joining else {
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
		if let Some(remotes) = remotes {
			tasks.push(self.until_stopped(remotes.run()));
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
	/// program's last pictures; a published scene's catalog then finishes too.
	/// The audio ends its tracks too, and then the recording's catalog
	/// finishes, so a recording reading the program reaches its end. Then stop
	/// every source, which finishes its own track on its thread, and the
	/// browser sources' helper, waiting for it to exit, so their profile is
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
		let browser = {
			let mut state = self.state.lock().unwrap();
			state.sources.stop();
			state.sources.context().browser.clone()
		};
		if let Some(browser) = browser {
			browser.stop();
		}
	}

	/// Once [`stop`](Self::stop) has ended the tracks of every picture, end
	/// the stream on air as [`end_stream`](Self::end_stream) does, closing
	/// each relay session once the relay has their tails, so a viewer or a
	/// recording on the relay receives them rather than a cut; one going live
	/// or ending is waited out first. Meanwhile wait for each source's thread
	/// to end, having finished its own track, and then finish the sources'
	/// local catalog. Bounded at [`CLOSE`]. The studio's session in the guests'
	/// room ends too.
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
			// Every source has left the local catalog, so it lists nothing more.
			// Fails only once it failed, which ended its tracks already.
			let _ = self.program.sources.finish();
		};
		let relays = async {
			let mut on_air = self.on_air.subscribe();
			// Fails only once the engine is gone, which holds the sender.
			let _ = on_air
				.wait_for(|on_air| !matches!(on_air, OnAir::Starting | OnAir::Ending))
				.await;
			if let Err(err) = self.end_stream().await {
				tracing::debug!(error = format!("{err:#}"), "nothing on air to end");
			}
			self.unwatch().await;
		};
		// A source's track is in the studio's own local broadcast, which no
		// relay session carries, so neither waits on the other.
		let closing = async { tokio::join!(sources, relays) };
		if kio::clock::timeout(CLOSE, closing).await.is_err() {
			tracing::warn!(timeout = ?CLOSE, "quitting before every source stopped and every relay drained");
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

	/// Write the collection and its history to their files unless they
	/// already hold them, or the scene file changed outside the studio.
	pub fn save(&self) -> anyhow::Result<()> {
		self.autosave.save(&self.state)
	}

	/// Replace the collection and its history with what the files hold now,
	/// dropping any unsaved edit.
	pub fn reload(&self) -> anyhow::Result<()> {
		self.autosave.reload(&self.state)
	}

	/// Write the collection and its history over what the files hold now.
	pub fn keep(&self) -> anyhow::Result<()> {
		self.autosave.keep(&self.state)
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
		self.recorder.set_sources(&state.collection);
		if !drivers.is_empty() {
			let mut running = self.running.lock().unwrap();
			// Forgets the threads that have ended.
			running.retain_mut(|ended| ended.try_recv() == Err(TryRecvError::Empty));
			running.extend(drivers.into_iter().map(spawn));
		}
		self.pick_audio(state);
	}

	/// Point the program audio, the recorded audio, the monitor, and each
	/// guest's return feed at the audio scenes `state` now has.
	fn pick_audio(&self, state: &State) {
		let collection = &state.collection;
		let program = collection.program_audio().unwrap_or_default();
		if let Some(mix) = state.sources.mix(program) {
			self.program_audio.set(mix.clone());
		}
		if let Some(mix) = collection.recorded_audio().and_then(|scene| state.sources.mix(scene)) {
			self.recorded_audio.set(mix.clone());
		}
		// From the audio scene on program, which is what each guest follows.
		if let Some(feeds) = self.feeds.lock().unwrap().as_mut() {
			feeds.sync(collection, &state.sources);
		}
		if let Some(monitor) = self.monitor.lock().unwrap().as_mut() {
			if collection.audio_scene(monitor.name()).is_none() {
				monitor.set_name(program);
			}
			// What viewers hear, published sources included, or the source
			// played alone.
			let mix = match monitor.solo() {
				Some(_) => state.sources.soloed(),
				None => state.sources.listened(monitor.name()),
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
			let local = self.local(now);
			let report = self.sampler.lock().unwrap().sample(now, local);
			*self.health.lock().unwrap() = report;
		}
	}

	/// What only the studio knows about its stream at `now`.
	fn local(&self, now: Instant) -> health::Local {
		let stats = &self.stats;
		// A stalled picture matters where a live scene draws it: a scene on air,
		// including one leaving in a transition, the top layer over them, or a
		// published or recorded scene drawn.
		// Stalled sound matters only if an audio scene viewers hear plays it:
		// the one on program or one a published scene carries, not one only
		// listened to. A source that stopped matters either way.
		let (stalled, dark, stopped, uploaded) = {
			let state = self.state.lock().unwrap();
			let on_program = state.on_program();
			let beside = state.beside();
			let shown = |name: &str| health::Live {
				program: on_program.contains(name),
				scenes: beside
					.iter()
					.filter(|(_, placed)| placed.contains(name))
					.map(|(scene, _)| scene.to_string())
					.collect(),
			};
			let collection = &state.collection;
			let program_audio = collection.program_audio();
			let published: Vec<(&str, Option<&str>)> = collection
				.scenes
				.iter()
				.filter(|scene| scene.published)
				.map(|scene| (scene.name.as_str(), collection.published_audio(&scene.name)))
				.collect();
			let plays = |audio: Option<&str>, name: &str| audio.is_some_and(|audio| state.sources.plays(audio, name));
			let heard = |name: &str| health::Live {
				program: plays(program_audio, name),
				scenes: published
					.iter()
					.filter(|(_, audio)| plays(*audio, name))
					.map(|(scene, _)| scene.to_string())
					.collect(),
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
			let dark = state
				.sources
				.iter()
				.filter_map(|(name, _)| {
					// A stalled picture is reported as stalled, as its row says, never also as dark.
					let Some(Lost::Dark(dark)) = state.lost(name, now) else {
						return None;
					};
					let live = shown(name);
					live.any().then(|| (name.to_string(), dark, live))
				})
				.collect();
			// A stinger's clip rests ended between stingers, unless a live scene
			// places it.
			let stinger = state.collection.transition.stinger();
			let placed = state.placed(state.compositor.live().map(Some).chain([None]));
			let stopped = state
				.sources
				.iter()
				.filter_map(|(name, feed)| {
					let reach = health::Reach {
						shown: shown(name),
						heard: heard(name),
					};
					// A dark or stalled source is reported so, as its layer's row says.
					if !reach.any() || state.lost(name, now).is_some() {
						return None;
					}
					// A picture that fails to draw fails the source as the Sources panel shows it.
					let status = match state.compositor.error(name) {
						Some(err) => Status::Failed(err.to_string()),
						None => feed.status(),
					};
					let stopped = match status {
						Status::Ended => stinger != Some(name) || placed.contains(name),
						Status::Failed(_) => true,
						_ => false,
					};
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
			(stalled, dark, stopped, uploaded)
		};
		let video = |video: &VideoStats, failed: Option<String>| {
			let full = &video.renditions[Role::Canvas as usize];
			health::Video {
				dropped: full.dropped.load(Ordering::Relaxed),
				encoded: full.encoded.load(Ordering::Relaxed),
				encoding: video.encoding.load(Ordering::Relaxed),
				watched: video.watched.load(Ordering::Relaxed),
				encoder: video.encoder(),
				failed,
				generation: video.generation.0,
			}
		};
		// The program's output stops with the audio too.
		let program = (None, video(&stats.video, stats.error()));
		let published = stats.published().into_iter();
		let published = published.map(|(name, stats)| {
			let failed = stats.error().or_else(|| stats.audio_error());
			(Some(name), video(&stats, failed))
		});
		health::Local {
			rendered: stats.rendered.load(Ordering::Relaxed),
			broadcasts: std::iter::once(program).chain(published).collect(),
			grants: stats.grants(),
			stalled,
			dark,
			stopped,
			uploaded,
		}
	}

	/// Turn the program's virtual camera, or the published scene `scene`'s,
	/// on or off. Turning it on fails, saying why, when the scene is not
	/// published; the camera's status says why when this machine has no way
	/// to publish one. A scene's camera turns off once the scene is no longer
	/// published under its name.
	pub fn set_camera(&self, scene: Option<&str>, on: bool) -> anyhow::Result<()> {
		let canvas = {
			let state = self.state.lock().unwrap();
			match scene {
				None => state.compositor.canvas(),
				Some(scene) => published(&state.collection)
					.into_iter()
					.find(|(name, _)| name == scene)
					.map(|(_, canvas)| canvas)
					.with_context(|| format!("scene `{scene}` is not published"))?,
			}
		};
		// Opened and closed outside the lock, so the program clock does not
		// wait on the camera's backend.
		let key = scene.map(str::to_string);
		let previous = match on {
			true => {
				let camera = crate::vcam::Camera::open(&self.gpu.device, &self.gpu.queue, scene, canvas)?;
				self.state.lock().unwrap().cameras.insert(key, camera)
			}
			false => self.state.lock().unwrap().cameras.remove(&key),
		};
		drop(previous);
		Ok(())
	}

	/// Draw the program and each published scene once per tick of the program
	/// clock, and hand each to its renditions' encoders, stamped `epoch` past
	/// `start`, while their gates let them encode. On air, that is the full
	/// size every frame unless on demand, otherwise only while anyone watches
	/// it, and the half size only while anyone watches it; off air, the
	/// program and the published scenes encode nothing. The program, or the
	/// scene recordings hold, goes to `recording`, the recording's own
	/// encoder, which encodes only while recording.
	///
	/// A published or recorded scene is drawn only while one of its encoders
	/// or virtual camera takes the frame, so one nobody reads costs no
	/// drawing. Drawing outlives the encoders: a failed output stops copying
	/// its picture, and the scenes keep moving. Each virtual camera on takes
	/// every frame of what it shows while an app reads it, and one whose
	/// scene is no longer published turns off.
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

		loop {
			let tick = clock.tick().await;
			// The cameras of scenes no longer published, closed once the lock
			// is let go, so the UI does not wait on their backends.
			let mut closed: Vec<crate::vcam::Camera> = Vec::new();
			if *self.stopped.borrow() {
				// A stream handed over since is ended too, and one asked to end
				// finds nothing left to wait for.
				let (start, _end) = self.handoff.lock().unwrap().close();
				// Without a sender, each encoder publishes what it was sent and
				// still holds, then finishes its track.
				retired.push(recording.end(None));
				let mut compositions = Vec::new();
				for lines in air.take().into_iter().chain(start) {
					let ending = lines.end();
					retired.extend(ending.ended);
					compositions.extend(ending.composition);
				}
				for ended in retired {
					ended.join();
				}
				// Once the video it composes has ended.
				for mut composition in compositions {
					composition.finish();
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
				// The scenes unpublished on air too, so each finishes its
				// track before the stream's sessions close.
				ending.ended.append(&mut retired);
				if let Err(ending) = reply.send(ending) {
					retired.extend(ending.ended);
				}
				self.stats.published.lock().unwrap().clear();
			}
			if let Some(starting) = starting {
				air = Some(starting);
			}
			// Where this frame lands on the media clock.
			let at = epoch + tick.saturating_duration_since(start);
			let drawn = {
				let mut guard = self.state.lock().unwrap();
				let state = &mut *guard;
				let synced = std::mem::take(&mut state.stale);
				if synced {
					self.sync(state);
				}

				// On air, each published scene's line starts once it is
				// published, in a broadcast of its own, and ends once it no
				// longer is, as does the portrait picture's while the show
				// goes out in portrait.
				let published = published(&state.collection);
				let portrait = state.collection.portrait_canvas();
				let extras: Vec<(Extra, Canvas)> = published
					.iter()
					.map(|(name, canvas)| (Extra::Scene(name.clone()), *canvas))
					.chain(portrait.map(|canvas| (Extra::Portrait, canvas)))
					.collect();
				if let Some(air) = &mut air {
					// One whose name now carries the other kind, such as a scene
					// named as the portrait picture before it went out in both,
					// ends too, so its viewers see it end.
					let gone: Vec<Extra> = air
						.lines
						.keys()
						.filter(|line| !extras.iter().any(|(extra, _)| extra == *line))
						.cloned()
						.collect();
					for extra in gone {
						if let Some(Some((line, broadcast))) = air.lines.remove(&extra) {
							retired.push(line.end(Some(broadcast)));
						}
						self.stats.published.lock().unwrap().remove(extra.name());
					}
					for (extra, canvas) in &extras {
						let name = extra.name();
						let started = !air.lines.contains_key(extra);
						let extras = &air.extras;
						let line = air.lines.entry(extra.clone()).or_insert_with(|| {
							let video = Arc::new(VideoStats::default());
							self.stats
								.published
								.lock()
								.unwrap()
								.insert(name.to_string(), video.clone());
							extras
								.start(name, *canvas, video.clone())
								.inspect_err(|err| video.fail(format!("{err:#}")))
								.ok()
						});
						// Its audio follows the audio scene it carries from now on:
						// the portrait picture's, the program's, with the sources
						// published independently in it, as it carries no
						// composition.
						let mix = match extra {
							Extra::Portrait => state
								.collection
								.program_audio()
								.and_then(|audio| state.sources.listened(audio)),
							Extra::Scene(name) => state
								.collection
								.published_audio(name)
								.and_then(|audio| state.sources.mix(audio)),
						};
						if (synced || started)
							&& let Some((_, broadcast)) = line
							&& let Some(mix) = mix
						{
							broadcast.audio.set(mix.clone());
						}
					}
				}
				closed.extend(
					state
						.cameras
						.extract_if(.., |scene, _| {
							scene
								.as_ref()
								.is_some_and(|scene| !published.iter().any(|(name, _)| name == scene))
						})
						.map(|(_, camera)| camera),
				);
				let (recorded, recorded_canvas) = recorded(&state.collection);
				let cameras = &state.cameras;
				let lines = air.as_ref().map(|air| &air.lines);
				let wants = |name: &str| {
					let extra = Extra::Scene(name.to_string());
					matches!(lines.and_then(|lines| lines.get(&extra)), Some(Some((line, _))) if line.wants())
						|| cameras
							.get(&Some(name.to_string()))
							.is_some_and(crate::vcam::Camera::wanted)
				};
				let mut outputs: BTreeMap<&str, bool> =
					published.iter().map(|(name, _)| (name.as_str(), wants(name))).collect();
				if let Some(scene) = &recorded {
					*outputs.entry(scene).or_default() |= recording.wants();
				}
				state.compositor.set_outputs(outputs);

				// Before drawing, so a media file that restarts going on program
				// is cleared in this frame rather than showing where it ended. A
				// scene beside program starting to draw restarts none: its
				// sound would start over in the program mix too.
				state.sources.set_on_program(&state.on_program());
				let shown = state.shown();
				if let Err(err) = state.compositor.render(&state.collection, &state.sources, tick) {
					tracing::error!(%err, "cannot draw the canvas");
					continue;
				}
				self.program.on_program(state, shown);
				if let Some(air) = &mut air {
					air.composition.compose(state, at, tick);
				}
				let compositor = &state.compositor;
				for (scene, camera) in &mut state.cameras {
					match scene {
						// An app reading it cannot place the layers itself.
						None => camera.offer(Some(compositor.layered()), compositor.canvas()),
						Some(scene) => {
							let Some((_, canvas)) = published.iter().find(|(name, _)| name == scene) else {
								continue;
							};
							let picture = compositor.output(scene).and_then(moq_scene::Output::texture);
							camera.offer(picture, *canvas);
						}
					}
				}
				let program = (compositor.program().clone(), compositor.canvas());
				let texture = |scene: &str| compositor.output(scene).and_then(moq_scene::Output::texture).cloned();
				let portrait = compositor.portrait().map(|(texture, canvas)| (texture.clone(), canvas));
				let drawn = Drawn {
					published: published
						.into_iter()
						.map(|(name, canvas)| {
							let texture = texture(&name);
							(Extra::Scene(name), texture, canvas)
						})
						.chain(portrait.map(|(texture, canvas)| (Extra::Portrait, Some(texture), canvas)))
						.collect(),
					recorded: match recorded {
						Some(scene) => (texture(&scene), recorded_canvas),
						None => (Some(program.0.clone()), program.1),
					},
					program,
				};
				if let Err(err) = state.size_ready_layers(Compositor::picture_size) {
					tracing::error!(%err, "cannot fit a layer to its first picture");
				}
				drawn
			};
			drop(closed);
			self.stats.rendered.fetch_add(1, Ordering::Relaxed);

			let timestamp = moq_net::Timestamp::try_from(at).ok();
			// Every scene shares the program's frame rate.
			let (program, canvas) = drawn.program;
			if canvas.framerate != framerate {
				framerate = canvas.framerate;
				clock = program_clock(tick.saturating_add(period(framerate)), framerate);
			}
			let (texture, recorded) = drawn.recorded;
			recording.feed(texture.as_ref(), recorded, timestamp);
			if let Some(air) = &mut air {
				air.main.feed(Some(&program), canvas, timestamp);
				for (extra, texture, canvas) in drawn.published {
					if let Some(Some((line, _))) = air.lines.get_mut(&extra) {
						line.feed(texture.as_ref(), canvas, timestamp);
					}
				}
			}
		}
	}
	/// Advance the bus as the program clock advances, from `start`.
	///
	/// Runs without a relay too, so the meters move and sources never back up,
	/// until the studio [stops](Self::stop), which ends every mix, so each
	/// output reads its mix to the end.
	async fn run_audio(&self, start: Instant, config: moq_audio::bus::Config, mut mixer: source::Mixer) {
		let rate = u128::from(config.sample_rate);
		let mut clock = kio::clock::interval_at(start, AUDIO_PERIOD);
		clock.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
		let mut written: u128 = 0;

		loop {
			let tick = clock.tick().await;
			if *self.stopped.borrow() {
				drop(mixer);
				self.program_audio.close();
				self.recorded_audio.close();
				return;
			}
			// Sample-exact against the program clock, so audio and video stay
			// aligned however the ticks jitter.
			let due = tick.saturating_duration_since(start).as_nanos() * rate / 1_000_000_000;
			let frames = (due - written) as usize;
			if frames == 0 {
				continue;
			}
			mixer.advance(frames);
			written = due;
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
					audio.abort(moq_net::StreamError::Internal.into());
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
				// Readers see the audio fail rather than go away unfinished.
				audio.abort(moq_net::StreamError::Internal.into());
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
	/// Where each local source keeps its own track.
	sources: moq_scene::publish::Publish,
}

/// Set up what the program's broadcasts share for as long as the engine runs:
/// the clock, with the program clock's `start` on it, the local sources'
/// tracks, and the recording's own broadcast, which reads the program at
/// `canvas` until a recording asks for another.
async fn publish(gpu: &Gpu, stats: &Arc<Stats>, canvas: Canvas, start: Instant) -> anyhow::Result<(Program, Publish)> {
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
	// Every other catalog shares the recording's clock, so a recording, the
	// program on air, and a source's track agree on when a frame was drawn.
	let clock = recorded.clock();
	// Where the program clock starts on the catalog's, so the wall time the
	// catalog advertises for a frame is when the program drew it.
	let epoch = Duration::try_from(clock.capture(start)?)?;

	// Probed now, so a machine that cannot encode the canvas says so before
	// going live, which tries it again. Sources take the program's tier:
	// hardware when the program found it, so a session the GPU refuses fails
	// that source loudly instead of falling to software. When the program could
	// not use hardware, such as NVENC beside an integrated GPU it cannot read, a
	// source may still reach it from the CPU.
	let kind = match Probe::open(gpu, canvas, false).await {
		Ok(probe) if !probe.hardware() => moq_video::encode::Backend::Auto,
		Ok(_) => moq_video::encode::Backend::Hardware,
		Err(err) => {
			stats.video.fail(format!("{err:#}"));
			moq_video::encode::Backend::Hardware
		}
	};
	let capped = matches!(kind, moq_video::encode::Backend::Hardware) || stats.sessions.is_capped();
	let reclaim = capped.then(|| stats.sessions.clone());
	let sources = moq_scene::publish::Publish::new(clock.clone(), kind, stats.sessions.clone())?;
	let recorded_video = Renditions {
		gpu: gpu.clone(),
		broadcast: recorder.clone(),
		catalog: recorded.clone(),
		record: true,
		reclaim: reclaim.clone(),
		bandwidth: moq_net::bandwidth::Allocator::unlimited(),
		on_demand: true,
		live: false,
		stats: stats.clone(),
		video: stats.recording.clone(),
		grants: String::new(),
	};
	let (input, options) = audio_options();
	let recorded_audio = moq_audio::encode::Producer::new(&mut recorder, recorded.clone(), input, &options)?;
	let (published, _) = tokio::sync::watch::channel(BTreeSet::new());

	Ok((
		Program {
			clock,
			epoch,
			sources: sources.clone(),
			reclaim,
			published,
			recording,
			recorded,
			local,
			replays: std::sync::atomic::AtomicBool::new(true),
		},
		Publish {
			recording: recorded_video,
			recorded_audio,
			sources,
		},
	))
}
/// What the program audio, the recording's, and each published scene's encode:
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
	/// The canvas size again for a recording, in the studio's own recording
	/// broadcast, at full quality whatever the bandwidth grant.
	Record = 2,
}

impl Role {
	/// Whether viewers on a relay see it.
	fn published(self) -> bool {
		self != Self::Record
	}
}

/// Where the program's or a published scene's video is published, a canvas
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
	catalog: moq_mux::catalog::Producer<moq_scene::publish::Ext>,
	/// Whether this is the recording's: its one rendition the full size, at
	/// full quality whatever the grant, rather than the published full and
	/// half sizes.
	record: bool,
	/// Where the program reclaims the sources' replay encoders' sessions when
	/// the GPU refuses it the hardware encoder it found at launch, or `None`
	/// when it found none and the sessions are not
	/// [capped](Sessions::capped), so the sources' encoders hold none either.
	reclaim: Option<Sessions>,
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
	/// What each track's grant is listed under in [`Stats::grants`], before
	/// its name: empty for the program, and a published scene's name and a
	/// slash.
	grants: String,
}

impl Renditions {
	/// Probe for `canvas`'s renditions and [`start`](Self::start) them, waiting
	/// for the full size's encoder to open, so a canvas the GPU cannot encode
	/// fails here, even after reclaiming the sources' replay encoders.
	async fn open(&self, canvas: Canvas) -> anyhow::Result<Ladder> {
		let probe = Probe::new(self, canvas).await?;
		let (ladder, opened) = self.start(probe)?;
		opened.await.context("the encode thread stopped")??;
		Ok(ladder)
	}

	/// List each of `probe`'s renditions in its catalog under a new track, and
	/// start their encode threads. The receiver reports once the canvas size's
	/// encoder opens; the half size opens its own once watched, and the
	/// recording's once recorded.
	fn start(&self, probe: Probe) -> anyhow::Result<(Ladder, tokio::sync::oneshot::Receiver<anyhow::Result<()>>)> {
		// Before the encode threads start, which report their own failures.
		*self.video.error.lock().unwrap() = None;
		for (role, load) in [Role::Half, Role::Record]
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
		let mut reclaim = probe.reclaim;
		let number = self.video.rendition();
		let mut rungs = Vec::with_capacity(probe.rungs.len());
		for probed in probe.rungs {
			let Probed {
				role,
				exporter,
				config,
				video,
			} = probed;
			let (broadcast, catalog) = (&self.broadcast, &self.catalog);
			let reserved = catalog.reserve().with_interval(config.effective_join());
			let suffix = moq_scene::publish::suffix(&video.codec)?;
			let rank = role as usize;
			let priority = match role {
				Role::Record => hang::catalog::PRIORITY.video,
				_ => ladder::priority(rank, ceilings.len()),
			};
			let refresh = moq_net::track::Refresh::default().with_ratio(ladder::REFRESH);
			let info = reserved.track_info(priority).with_refresh(refresh);
			let track = broadcast.unique_track(suffix, info);
			let producer = moq_video::encode::Publisher::new(track.clone(), reserved, video)?;
			let (gate, grant) = match role {
				// Reads nothing from the connection, so it always encodes at its
				// ceiling, and only while recorded.
				Role::Record => {
					let gate = Gate::new(
						&bandwidth::Allocator::unlimited(),
						producer.demand(),
						ladder::ceiling(config.size(), config.framerate),
						None,
						false,
					);
					(gate, None)
				}
				_ => {
					let gate = Gate::new(
						&self.bandwidth,
						producer.demand(),
						ceilings[rank],
						ceilings.get(rank + 1).copied(),
						role == Role::Canvas && !self.on_demand,
					);
					let grant = format!("{}{}", self.grants, track.name());
					self.stats.grants.lock().unwrap().insert(grant.clone(), gate.grant());
					(gate, Some(grant))
				}
			};

			// One more than the exporter's pool, for a skip behind a full pool.
			let (frames, pending) = mpsc::sync_channel(Exporter::DEPTH + 1);
			// Live, the canvas size holds its session from the start, so a
			// source past the GPU's session cap is the one that fails. Without
			// a relay nobody can watch it, so it opens nothing.
			let opened = match role {
				Role::Canvas if self.live => opened.take(),
				_ => None,
			};
			let job = Job {
				sessions: self.stats.sessions.clone(),
				reclaim_from: self.reclaim.clone(),
				// Kept from the probe until the canvas size opens, so no source
				// takes back a session meanwhile.
				reclaim: opened.is_some().then(|| reclaim.take()).flatten(),
				video: self.video.clone(),
				role,
				rendition: (role == Role::Canvas).then_some(number),
				zero_copy: exporter.route() == Route::Gpu,
				producer,
				track,
				config,
				// The canvas size holds its session while it skips frames.
				hold: role == Role::Canvas,
			};
			let thread = std::thread::Builder::new()
				.name("encode".into())
				.spawn(move || encode(job, opened, pending))?;
			let scaler = (role == Role::Half).then(|| Scaler::new(&self.gpu.device, &self.gpu.queue, exporter.size()));
			rungs.push(Rung {
				role,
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
		Ok((Ladder { rungs }, open))
	}
}

/// Encoders proven to take this GPU's export of a canvas for each of its
/// renditions, before they are listed.
struct Probe {
	/// The canvas size first.
	rungs: Vec<Probed>,
	/// Why the encoder refused a rendition the program does without.
	refused: Vec<(Role, String)>,
	/// The sources' replay encoders' sessions, reclaimed for these encoders.
	reclaim: Option<Reclaim>,
}

/// One rendition of a [`Probe`].
struct Probed {
	role: Role,
	exporter: Exporter,
	config: moq_video::encode::Config,
	video: hang::catalog::VideoConfig,
}

impl Probe {
	/// [`open`](Self::open) `renditions` of `canvas`. When the GPU refuses
	/// them the hardware encoder found at launch, as one at its session cap
	/// does, the program comes first: this closes the sources' replay
	/// encoders, which replay a source's recent past, and probes again in
	/// their sessions, holding them until the full size's encoder opens.
	async fn new(renditions: &Renditions, canvas: Canvas) -> anyhow::Result<Self> {
		let probe = Self::open(&renditions.gpu, canvas, renditions.record).await;
		let Some(sessions) = renditions.reclaim.as_ref().filter(|sessions| sessions.spare() > 0) else {
			return probe;
		};
		if probe.as_ref().is_ok_and(Self::hardware) {
			return probe;
		}
		match &probe {
			Ok(_) => tracing::warn!("closing the sources' replay encoders for the program's hardware encoder"),
			Err(err) => tracing::warn!(%err, "closing the sources' replay encoders for the program's encoder"),
		}
		drop(probe);
		let reclaim = sessions.reclaim();
		reclaim.closed().await;
		let mut probe = Self::open(&renditions.gpu, canvas, renditions.record).await?;
		probe.reclaim = Some(reclaim);
		Ok(probe)
	}

	/// Whether the canvas size took a hardware encoder.
	fn hardware(&self) -> bool {
		!matches!(&self.rungs[0].config.backend, moq_video::encode::Backend::Named(name) if name == "openh264")
	}

	/// Open a throwaway encoder of each of `canvas`'s renditions on what `gpu`
	/// exports, the published sizes or, if `record`, the recording's alone,
	/// which also settles whether the encoder reads the program on the GPU.
	/// The first picks the encoder, which the other uses too.
	async fn open(gpu: &Gpu, canvas: Canvas, record: bool) -> anyhow::Result<Self> {
		let framerate = canvas.framerate();
		let size = moq_video::Size::new(canvas.width, canvas.height);
		let roles: Vec<(Role, moq_video::Size)> = match record {
			true => vec![(Role::Record, size)],
			false => [Role::Canvas, Role::Half]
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
			let probed = Exporter::new(&gpu.device, &gpu.queue, &config)
				.await
				.with_context(|| format!("cannot encode a {}x{} canvas", size.width, size.height));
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
		Ok(Self {
			rungs,
			refused,
			reclaim: None,
		})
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
	/// A published scene's broadcast, dropped only after the threads, so its
	/// catalog finishes after the video it lists.
	_broadcast: Option<Broadcast>,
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
		let ladder = ladder.inspect_err(|err| renditions.video.fail(format!("{err:#}")));
		Self::new(renditions, canvas, ladder.ok(), true)
	}

	/// Whether any rendition would take the next frame: one its grant funds
	/// that encodes always, or that anyone reads. A probe done opens the renditions on the next
	/// feed, so their first frame is drawn then rather than one frame late.
	/// Without renditions open or opening, none would.
	fn wants(&self) -> bool {
		let opening = self.probing.as_ref().is_some_and(|(_, probe)| probe.is_finished());
		let rungs = self.ladder.iter().flat_map(|ladder| &ladder.rungs);
		opening || rungs.into_iter().any(|rung| rung.gate.wanted())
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

	/// Hand `program`, drawn at `drawn`, to each rendition its gate lets
	/// encode, stamped `timestamp`; with no `program`, as for a scene not
	/// drawn since none [wanted](Self::wants) it, each skips the frame. A new
	/// canvas size or frame rate ends the renditions and probes for others,
	/// since a track never changes what it carries.
	fn feed(&mut self, program: Option<&wgpu::Texture>, drawn: Canvas, timestamp: Option<moq_net::Timestamp>) {
		let renditions = &self.renditions;
		let video = &renditions.video;
		if drawn != self.canvas {
			self.canvas = drawn;
			self.settled = false;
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
				self.settled = true;
				match probe.and_then(|probe| renditions.start(probe)) {
					Ok((started, _)) => {
						started.adopted(video);
						self.ladder = Some(started);
					}
					Err(err) => video.fail(format!("{err:#}")),
				}
			}
		}
		if self.probing.is_none() && !self.settled {
			let ending = std::mem::take(&mut self.ending);
			match Probe::spawn(renditions.clone(), self.canvas, ending) {
				Ok(probe) => self.probing = Some((self.canvas, probe)),
				Err(err) => {
					self.settled = true;
					video.fail(format!("cannot start an encoder probe: {err}"));
				}
			}
		}

		let Some(current) = &mut self.ladder else {
			video.watched.store(false, Ordering::Relaxed);
			video.encoding.store(false, Ordering::Relaxed);
			return;
		};
		let watched = current
			.rungs
			.iter()
			.any(|rung| rung.role.published() && rung.gate.watched());
		video.watched.store(watched, Ordering::Relaxed);
		let Some(timestamp) = timestamp else { return };
		let mut encoding = false;
		let mut failed = Vec::new();
		for (index, rung) in current.rungs.iter_mut().enumerate() {
			let role = rung.role;
			match rung.feed(&video.renditions[role as usize], program, timestamp) {
				Some(step) => encoding |= role == Role::Canvas && matches!(step, Step::Encode(_)),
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
			for (index, _) in failed.into_iter().rev() {
				self.ending.push(current.remove(index, renditions));
			}
		}
	}

	/// Stop handing the renditions frames, so each encode thread publishes
	/// what it holds and finishes its track, then ends a published scene's
	/// `broadcast`.
	fn end(mut self, broadcast: Option<Broadcast>) -> Ended {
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
			_broadcast: broadcast,
		}
	}
}

/// Each published scene's line and broadcast, and the portrait picture's, or
/// `None` once it failed to start, which is not retried until it starts
/// again.
type Lines = BTreeMap<Extra, Option<(Line, Broadcast)>>;

/// A picture going out as a broadcast of its own, beneath the program's.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Extra {
	/// A published scene, by name.
	Scene(String),
	/// The portrait picture, while the show goes out in both.
	Portrait,
}

impl Extra {
	/// Where it goes out, beneath the program's broadcast.
	fn name(&self) -> &str {
		match self {
			Self::Scene(name) => name,
			Self::Portrait => moq_scene::PORTRAIT,
		}
	}
}

/// What one tick drew, for the encoders.
struct Drawn {
	/// The program, at its canvas.
	program: (wgpu::Texture, Canvas),
	/// Each published scene, unless not drawn, at its canvas, and the
	/// portrait picture, while the show goes out in portrait.
	published: Vec<(Extra, Option<wgpu::Texture>, Canvas)>,
	/// What recordings hold, unless not drawn, at its canvas.
	recorded: (Option<wgpu::Texture>, Canvas),
}

/// Each published scene in `collection`, with its canvas.
fn published(collection: &Collection) -> Vec<(String, Canvas)> {
	let published = collection.scenes.iter().filter(|scene| scene.published);
	published
		.map(|scene| (scene.name.clone(), scene.canvas(collection.canvas)))
		.collect()
}

/// What recordings hold in `collection`: the scene it records, or `None` for
/// the program, with its canvas.
fn recorded(collection: &Collection) -> (Option<String>, Canvas) {
	let scene = collection.recorded();
	let canvas = collection.canvas(scene).unwrap_or(collection.canvas);
	(scene.map(str::to_string), canvas)
}

/// A published scene's broadcast, whose catalog finishes and which closes
/// when dropped.
struct Broadcast {
	publication: moq_net::origin::Route,
	/// Lists the scene's video and audio.
	catalog: moq_scene::publish::Catalog,
	/// The audio scene its audio carries, as the collection picks it.
	audio: mix::Pick,
	/// Dropped to finish its audio track.
	_audio_stop: tokio::sync::oneshot::Sender<()>,
	/// Its audio's claim on the connection's bandwidth, which it does not
	/// follow, as the program's.
	_audio_grant: bandwidth::Reservation,
	/// Its grading, while live, which stops with it.
	_graded: Option<health::Graded>,
}

impl Drop for Broadcast {
	fn drop(&mut self) {
		// Fails only once the catalog failed, which ended its track already.
		let _ = self.catalog.finish();
		self.publication.broadcast().close();
	}
}

/// What starts each published scene's broadcast: beneath the program's path,
/// on its clock, sharing its connection's bandwidth.
struct Extras {
	origin: moq_net::origin::Producer,
	path: moq_net::Path,
	clock: moq_mux::Clock,
	/// Where the program audio's timestamps start on that clock, which each
	/// scene's audio is stamped against too.
	epoch: Duration,
	/// Where each scene's audio encodes: never the program thread that
	/// starts it, so encoding never holds up a frame.
	runtime: tokio::runtime::Handle,
	gpu: Gpu,
	bandwidth: bandwidth::Allocator,
	on_demand: bool,
	live: bool,
	stats: Arc<Stats>,
	/// [`Renditions::reclaim`].
	reclaim: Option<Sessions>,
	/// Where each published scene's broadcast is graded, while live.
	graded: Option<health::Scenes>,
}

impl Extras {
	/// Publish the scene `name`, drawn at `canvas`, and the [`Line`] that
	/// encodes its video, reporting in `video`. Its encoders are probed for on
	/// the line's first feed, off the program clock, for a scene published
	/// while the studio runs.
	fn start(&self, name: &str, canvas: Canvas, video: Arc<VideoStats>) -> anyhow::Result<(Line, Broadcast)> {
		let (renditions, broadcast) = self.publish(name, video)?;
		Ok((Line::new(renditions, canvas, None, false), broadcast))
	}

	/// Publish the scene `name` at its own path beneath the program's
	/// broadcast, with audio of its own, which encodes the audio scene it is
	/// [picked](Broadcast::audio) on the runtime, and where its video goes,
	/// reporting in `video`. Its own, rather than the program's by
	/// reference, so picking another audio scene never changes the track its
	/// viewers play.
	fn publish(&self, name: &str, video: Arc<VideoStats>) -> anyhow::Result<(Renditions, Broadcast)> {
		let path = moq_net::Path::new(name)
			.and_then(|name| self.path.join(&name))
			.with_context(|| format!("cannot publish scene `{name}`"))?;
		if self.live {
			let (_, echo) = health::echo(&self.path)?;
			anyhow::ensure!(
				path != echo,
				"scene `{name}` would publish where viewers report back; rename it to publish it"
			);
		}
		anyhow::ensure!(
			name != moq_scene::composition::PATH,
			"scene `{name}` would publish where the composition is; rename it to publish it"
		);
		let publication = self
			.origin
			.route(&path, moq_net::origin::RouteOptions::hidden())
			.with_context(|| format!("cannot create the broadcast of scene `{name}`"))?;
		let mut broadcast = publication.broadcast().clone();
		let config = moq_mux::catalog::Config::default()
			.with_catalog(Default::default())
			.with_clock(self.clock.clone());
		let mut catalog = moq_scene::publish::Catalog::new(&mut broadcast, config)?;
		let (input, options) = audio_options();
		let rate = input.sample_rate;
		let mut audio = moq_audio::encode::Producer::new(&mut broadcast, catalog.clone(), input, &options)?;
		let audio_grant = self.bandwidth.reserve(&audio.demand(), AUDIO_BITRATE);
		let pick = mix::Pick::default();
		let mut follow = pick.follow();
		let (audio_stop, stopped) = tokio::sync::oneshot::channel::<()>();
		let epoch = self.epoch;
		let failed = video.clone();
		let scene = name.to_string();
		self.runtime.spawn(async move {
			let encoded = tokio::select! {
				encoded = mix::encode(&mut follow, &mut audio, epoch, rate) => encoded,
				// Dropped with the broadcast.
				_ = stopped => Ok(()),
			};
			match encoded {
				Ok(()) => {
					// Fails only once the broadcast closed, which ended the track.
					let _ = audio.finish();
				}
				Err(err) => {
					tracing::error!(%scene, error = format!("{err:#}"), "a published scene's audio stopped");
					failed.fail_audio(format!("{err:#}"));
					// Readers see the audio fail rather than go away unfinished.
					audio.abort(moq_net::StreamError::Internal.into());
				}
			}
		});
		// Its viewers report back beneath it, as the program's do.
		if self.graded.is_some() {
			health::solicit(&mut catalog, &path)?;
		}
		publication
			.announce()
			.with_context(|| format!("cannot announce the broadcast of scene `{name}`"))?;
		let graded = match &self.graded {
			Some(scenes) => {
				let observer = hang::health::Observer::new(path.clone(), Some(publication.identity()));
				Some(scenes.follow(name, observer, catalog.clone())?)
			}
			None => None,
		};

		let renditions = Renditions {
			gpu: self.gpu.clone(),
			broadcast,
			catalog: catalog.clone(),
			record: false,
			reclaim: self.reclaim.clone(),
			bandwidth: self.bandwidth.clone(),
			on_demand: self.on_demand,
			live: self.live,
			stats: self.stats.clone(),
			video,
			grants: format!("{name}/"),
		};
		let broadcast = Broadcast {
			publication,
			catalog,
			audio: pick,
			_audio_stop: audio_stop,
			_audio_grant: audio_grant,
			_graded: graded,
		};
		Ok((renditions, broadcast))
	}
}

/// The program video of one canvas: each of its renditions, the canvas size
/// first.
struct Ladder {
	rungs: Vec<Rung>,
}

impl Ladder {
	/// Report these renditions as the canvas's from now on.
	fn adopted(&self, video: &VideoStats) {
		let zero_copy = self.rungs[0].exporter.route() == Route::Gpu;
		video.zero_copy.store(zero_copy, Ordering::Relaxed);
		self.count(video);
	}

	/// Report how many sizes the canvas publishes.
	fn count(&self, video: &VideoStats) {
		let sizes = self.rungs.iter().filter(|rung| rung.role.published()).count();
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
	gate: Gate,
	/// Its grant's name in [`Stats::grants`]: a published rendition's alone.
	grant: Option<String>,
	/// Draws the program at the rendition's size; `None` at the canvas size.
	scaler: Option<Scaler>,
	exporter: Exporter,
	frames: mpsc::SyncSender<Video>,
	/// What the encoder was last told while skipping, so it is told once.
	skipped: Option<Step>,
	thread: std::thread::JoinHandle<()>,
}

impl Rung {
	/// Hand the encoder `program` at `timestamp`, or tell it why not, counting
	/// in `load`: with no `program`, it hears nothing new. Returns what the gate decided,
	/// or `None` once the encoder stopped, having reported why.
	fn feed(&mut self, load: &Load, program: Option<&wgpu::Texture>, timestamp: moq_net::Timestamp) -> Option<Step> {
		let step = self.gate.step();
		let message = match (step, program) {
			// Wanted only since the picture went undrawn, as when the
			// renditions opened this frame: the next frame is drawn, and
			// nothing is skipped meanwhile.
			(Step::Encode(_), None) => None,
			(Step::Encode(bitrate), Some(program)) => {
				self.skipped = None;
				let texture = match &self.scaler {
					Some(scaler) => scaler.scale(program),
					None => program,
				};
				match self.exporter.copy(texture, timestamp) {
					// The pool bounds the frames in flight, so this waits only
					// behind a skip the encoder has not reached yet.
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
}

/// What an encode thread runs.
struct Job {
	sessions: Sessions,
	/// [`Renditions::reclaim`].
	reclaim_from: Option<Sessions>,
	/// The sources' replay encoders' sessions, held until the encoder opens.
	reclaim: Option<Reclaim>,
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
	/// Keep the encoder, and its session, while skipping frames.
	hold: bool,
}

/// One rendition's encoder and track, doing what its gate decided.
struct Encoder {
	track: Encoding,
	/// [`Renditions::reclaim`].
	reclaim_from: Option<Sessions>,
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
}

impl Encoder {
	/// Open an encoder. When the GPU refuses it one, the program comes first:
	/// this closes the sources' replay encoders and opens it in their
	/// sessions.
	fn open(&mut self) -> anyhow::Result<()> {
		match self.try_open() {
			Err(err) if let Some(sessions) = self.reclaim_from.clone().filter(|sessions| sessions.spare() > 0) => {
				tracing::warn!(err = %format!("{err:#}"), "closing the sources' replay encoders for the program's");
				let reclaim = sessions.reclaim();
				// Each source closes its own at its next picture, or at once
				// when it delivers none.
				pollster::block_on(reclaim.closed());
				self.try_open()
			}
			result => result,
		}
	}

	fn try_open(&mut self) -> anyhow::Result<()> {
		let session = self.track.hold(false)?;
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
		Ok(())
	}

	/// Encode `frame` at `bitrate`, opening an encoder if none is.
	fn encode(&mut self, frame: &moq_video::Frame, bitrate: bandwidth::Rate) -> anyhow::Result<()> {
		if !self.track.is_open() {
			self.open().context("video encoder")?;
		}
		if !self.enabled {
			// With the keyframe that resumes it.
			self.track.set_enabled(true)?;
			self.enabled = true;
		}
		self.encoding = true;
		self.retune(bitrate)?;
		if self.cuts && self.joins.due() {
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
fn encode(job: Job, opened: Option<tokio::sync::oneshot::Sender<anyhow::Result<()>>>, video: mpsc::Receiver<Video>) {
	let Job {
		sessions,
		reclaim_from,
		reclaim,
		video: stats,
		role,
		rendition,
		zero_copy,
		producer,
		track,
		config,
		hold,
	} = job;
	let size = config.size();
	// Built here, since an encoder stays on the thread that opened it.
	let mut encoder = Encoder {
		track: Encoding::new(producer, sessions),
		reclaim_from,
		joins: Joins::new(track),
		report: rendition.map(|rendition| (stats.clone(), rendition)),
		config,
		hold,
		cuts: false,
		fixed: false,
		encoding: false,
		enabled: true,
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
		drop(reclaim);
		match open {
			Ok(()) => {
				let _ = opened.send(Ok(()));
			}
			Err(err) => {
				let err = err.context("video encoder");
				fail(&err);
				encoder.track.abort(moq_net::StreamError::Internal.into());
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
			fail(&err);
			encoder.track.abort(moq_net::StreamError::Internal.into());
		}
	}
}

fn encode_frames(
	load: &Load,
	video: mpsc::Receiver<Video>,
	encoder: &mut Encoder,
	zero_copy: bool,
) -> anyhow::Result<()> {
	while let Ok(video) = video.recv() {
		let (pending, bitrate) = match video {
			Video::Frame(pending, bitrate) => (pending, bitrate),
			Video::Skip(step) => {
				encoder.skip(step).context("video")?;
				continue;
			}
			Video::Failed(err) => return Err(err).context("copying the program"),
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
/// (`$XDG_DATA_HOME/moq-studio` on Linux, `Application Support` on macOS).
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

/// Run a source on its own thread until its feed is dropped, or fail the
/// source when its thread cannot start. Returns what closes as the source
/// ends, having finished its own track.
pub(crate) fn spawn(driver: Driver) -> tokio::sync::oneshot::Receiver<()> {
	// Handed over once the thread exists, since a failed spawn drops what it
	// was given and the driver must stay here to report why.
	let (handoff, received) = mpsc::sync_channel::<Driver>(1);
	let (running, ended) = tokio::sync::oneshot::channel::<()>();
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
mod tests {
	use moq_mux::catalog::Stream;
	use moq_net::origin::RouteKind;

	use super::*;

	/// Bounds each step, so a stall fails rather than hangs.
	const TIMEOUT: Duration = Duration::from_secs(30);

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
		loaded: autosave::Loaded,
	) -> anyhow::Result<Arc<Engine>> {
		let launch = Launch {
			gpu,
			recordings: recordings.to_path_buf(),
			sessions: Sessions::default(),
		};
		let engine = Engine::start(launch, autosave, loaded).await?;
		if !relays.is_empty() {
			let destination = Destination {
				relays,
				broadcast: "studio".into(),
				on_demand: false,
			};
			engine.go_live(destination).await?;
		}
		Ok(engine)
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
	fn red_canvas() -> autosave::Loaded {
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
		autosave::Loaded {
			collection,
			history: History::new(),
			dropped: 0,
		}
	}

	/// A layer keeping clear that an undo, a redo, or a reload saved
	/// elsewhere, switched keeping clear back on, or brought back, as an undo
	/// of its removal or of Keep always on top does, is listed as moved, by
	/// its identity; one only resized, reordered, renamed with its scene, or
	/// that does not keep clear is not.
	#[test]
	fn an_undo_or_a_reload_moves_by_hand() {
		let mut before = red_canvas().collection;
		let rect = moq_scene::Rect {
			x: 400.0,
			y: 200.0,
			width: 100.0,
			height: 100.0,
		};
		let keeping = || moq_scene::Item {
			keep_clear: Some(moq_scene::KeepClear::default()),
			..moq_scene::Item::new("red", rect)
		};
		(before.scenes[0].items).extend([keeping(), keeping(), keeping()]);
		before.scenes[0].items.push(moq_scene::Item::new("red", rect));
		before.scenes[0].items.push(moq_scene::Item::new("red", rect));
		let id = |collection: &Collection, index: usize| collection.scenes[0].items[index].id;
		let moved = |id, rect| Moved { id, rect };
		let elsewhere = moq_scene::Rect { x: 300.0, ..rect };

		let mut after = before.clone();
		let items = &mut after.scenes[0].items;
		items[1].rect.x = 300.0;
		items[2].rect.width = 50.0;
		items[4].rect.x = 300.0;
		items[5].keep_clear = Some(moq_scene::KeepClear::default());
		assert_eq!(
			super::moved(&before, &after),
			[moved(id(&before, 1), elsewhere), moved(id(&before, 5), rect)]
		);

		// Two keeping clear of the same source swapped, as an undo of a
		// change of order does, in a renamed scene: neither moved.
		let mut swapped = before.clone();
		swapped.scenes[0].items.swap(1, 3);
		swapped.scenes[0].name = "Renamed".into();
		assert_eq!(super::moved(&before, &swapped), []);

		// Brought back where it was, by an undo of its removal or of Keep
		// always on top.
		let mut removed = before.clone();
		let gone = removed.scenes[0].items.remove(2);
		assert_eq!(super::moved(&removed, &before), [moved(gone.id, rect)]);
		removed.top.push(moq_scene::Item {
			keep_clear: None,
			..gone
		});
		assert_eq!(super::moved(&removed, &before), [moved(id(&before, 2), rect)]);
	}

	/// An undo of a move by hand puts a layer keeping clear back as it was
	/// before the move, and a redo holds it again. An undo of an edit made
	/// in the collection rather than by a gesture, which held nothing, holds
	/// it where it puts it.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn an_undo_puts_back_a_layer_keeping_clear() {
		let dir = tempfile::tempdir().unwrap();
		let mut loaded = red_canvas();
		let rect = moq_scene::Rect {
			x: 400.0,
			y: 200.0,
			width: 100.0,
			height: 100.0,
		};
		loaded.collection.scenes[0].items.push(moq_scene::Item {
			keep_clear: Some(moq_scene::KeepClear::default()),
			..moq_scene::Item::new("red", rect)
		});
		loaded.collection.sources.insert(
			"blue".into(),
			moq_scene::Source::Color {
				color: moq_scene::Rgba([0, 0, 255, 255]),
			},
		);
		let slot = moq_scene::Rect { y: 0.0, ..rect };
		(loaded.collection.scenes[0].items).push(moq_scene::Item::new("blue", slot));
		let main = loaded.collection.scenes[0].name.clone();
		let red = loaded.collection.scenes[0].items[1].id;
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");
		let placed = |at: moq_scene::Rect, held: bool| {
			let engine = &engine;
			async move {
				loop {
					let placement = engine.state.lock().unwrap().compositor.placement(red).cloned();
					if placement.is_some_and(|placement| placement.rect == at && placement.held == held) {
						return;
					}
					kio::clock::sleep(Duration::from_millis(10)).await;
				}
			}
		};
		kio::clock::timeout(TIMEOUT, placed(rect, false))
			.await
			.expect("placed where it is saved");

		let commit = |to: moq_scene::Rect, by_hand: bool| {
			let mut state = engine.state.lock().unwrap();
			if by_hand {
				state.compositor.hold(red);
			}
			let collection = state.collection();
			let item = collection.scenes[0].items[1].clone();
			let mut draft = collection.draft("Move `red`");
			let layer = moq_scene::Layer::scene(main.as_str());
			draft.set_item(&layer, 1, moq_scene::Item { rect: to, ..item }).unwrap();
			state.commit(draft, None).unwrap();
		};

		let moved = moq_scene::Rect { x: 200.0, ..rect };
		commit(moved, true);
		kio::clock::timeout(TIMEOUT, placed(moved, true))
			.await
			.expect("a move by hand holds it");
		engine.state.lock().unwrap().undo().unwrap();
		kio::clock::timeout(TIMEOUT, placed(rect, false))
			.await
			.expect("the undo puts it back as it was");
		engine.state.lock().unwrap().redo().unwrap();
		kio::clock::timeout(TIMEOUT, placed(moved, true))
			.await
			.expect("the redo holds it");
		engine.state.lock().unwrap().undo().unwrap();
		kio::clock::timeout(TIMEOUT, placed(rect, false))
			.await
			.expect("undone again, it is back");

		commit(moved, false);
		kio::clock::timeout(TIMEOUT, placed(moved, false))
			.await
			.expect("an edit is no move by hand");
		engine.state.lock().unwrap().undo().unwrap();
		kio::clock::timeout(TIMEOUT, placed(rect, true))
			.await
			.expect("the undo holds it");

		// Swapped with another layer, as a drop into its slot does, it stops
		// keeping clear; the undo takes its placer back from where it was
		// parked rather than starting over.
		{
			let mut state = engine.state.lock().unwrap();
			let collection = state.collection();
			let items = &collection.scenes[0].items;
			let (red, blue) = (items[1].clone(), items[2].clone());
			let mut draft = collection.draft("Swap `red` into the slot");
			let layer = moq_scene::Layer::scene(main.as_str());
			draft.set_item(&layer, 1, blue).unwrap();
			let parked = moq_scene::Item {
				keep_clear: None,
				..red
			};
			draft.set_item(&layer, 2, parked).unwrap();
			state.commit(draft, None).unwrap();
		}
		// The render that drops its keeper parks it.
		kio::clock::timeout(TIMEOUT, async {
			while engine.state.lock().unwrap().compositor.placement(red).is_some() {
				kio::clock::sleep(Duration::from_millis(10)).await;
			}
		})
		.await
		.expect("the swap parks it");
		engine.state.lock().unwrap().undo().unwrap();
		kio::clock::timeout(TIMEOUT, placed(rect, true))
			.await
			.expect("the undo of the swap takes back its held placer");
		let stopping = engine.clone();
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
	}

	/// Frames the recording's own encoder encoded.
	fn recorded(engine: &Engine) -> u64 {
		engine.stats.recording.renditions[Role::Record as usize]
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

		use mp4_atom::DecodeMaybe;
		let status = recorder.status().expect("a recording");
		status
			.files
			.iter()
			.map(|file| {
				assert_eq!(file.finished, Some(record::Finished::Saved), "{}", file.path.display());
				let data = std::fs::read(&file.path).unwrap();
				assert_eq!(file.written, data.len() as u64);
				let mut cursor = std::io::Cursor::new(data.as_slice());
				assert!(
					moq_mux::container::mp4::repair(&mut cursor, &[]).unwrap().is_none(),
					"a regular MP4"
				);
				let mut cursor = std::io::Cursor::new(data.as_slice());
				let mut handlers = Vec::new();
				while let Some(atom) = mp4_atom::Any::decode_maybe(&mut cursor).unwrap() {
					if let mp4_atom::Any::Moov(moov) = atom {
						let sampled = moov.trak.iter().filter(|trak| match &trak.mdia.minf.stbl.stsz.samples {
							mp4_atom::StszSamples::Identical { count, .. } => *count > 0,
							mp4_atom::StszSamples::Different { sizes } => !sizes.is_empty(),
						});
						handlers.extend(sampled.map(|trak| trak.mdia.hdlr.handler.to_string()));
					}
				}
				handlers.sort();
				handlers
			})
			.collect()
	}

	/// The studio publishes a composition beside the program while on air, in
	/// the hang catalog of a broadcast of its own on the program's clock, over
	/// the program's renditions: the program, and each source published
	/// independently as a broadcast of its own beneath it at offset zero, from
	/// when its scene went on program, so a cut's composition takes effect on
	/// the frame its scene starts. Once nothing is published, the composition
	/// lists the program alone and the source's broadcast ends, and quitting
	/// ends the composition. Each is read off the relay, as a viewer would.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn the_studio_publishes_a_composition() {
		use moq_mux::catalog::Stream;
		use moq_scene::composition::Ext;

		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let mut loaded = red_canvas();
		loaded.collection.published.insert("red".into(), Default::default());
		let mut two = loaded.collection.scenes[0].clone();
		two.name = "Two".into();
		for item in &mut two.items {
			item.id = moq_scene::Id::fresh();
		}
		loaded.collection.scenes.push(two);
		let (relay, routes, mut config) = test_relay().await;
		// A version that carries the program's stream to the relay, rather
		// than leaving the relay to mint one.
		config.version = vec!["moq-lite-07-wip".parse().unwrap()];
		let relay = Relay {
			client: config.init(Default::default()).expect("client"),
			url: relay.url,
		};
		let engine = start(gpu, vec![relay], dir.path(), autosave, loaded)
			.await
			.expect("the studio goes live");
		let online = async |path: &str| {
			let mut following = routes.follow(path, None).unwrap();
			kio::clock::timeout(TIMEOUT, following.available())
				.await
				.expect("the broadcast")
				.unwrap()
				.expect("online")
		};

		// The stream the relay routes at the program's path.
		let mut routed = routes.routes();
		let program = kio::clock::timeout(TIMEOUT, async {
			loop {
				let event = routed.next().await.expect("routes");
				let announce = event.announce;
				if announce.prefix.as_str() == "studio"
					&& matches!(event.kind, RouteKind::Start | RouteKind::Update | RouteKind::Restart)
				{
					return announce.route.identity().clone();
				}
			}
		})
		.await
		.expect("the relay routes the program");
		let composed = online("studio/composition").await;
		// As a player up to 10 s behind the live edge, so it reads each update.
		let track = composed.track(hang::Catalog::DEFAULT_NAME).unwrap();
		let mut catalogs = hang::catalog::Consumer::<Ext>::new(track, Duration::from_secs(10));
		let next = async |catalogs: &mut hang::catalog::Consumer<Ext>| {
			kio::clock::timeout(TIMEOUT, catalogs.next())
				.await
				.expect("a catalog or its end")
				.unwrap()
		};
		let first = next(&mut catalogs).await.expect("a catalog");
		assert_eq!(
			first.value.sync.clock,
			engine.program.clock.wall(),
			"the program's clock"
		);
		let composition = first.value.ext.composition.as_ref().expect("a composition");
		assert_eq!(composition.program.broadcast.as_str(), ".");
		assert_eq!(
			composition.program.instance,
			Some(program),
			"the stream the relay routes"
		);
		let sources: Vec<&str> = composition.pictures.iter().map(|item| item.source.as_str()).collect();
		assert_eq!(sources, ["red"]);
		let red = &composition.sources["red"];
		assert_eq!(
			(red.broadcast.as_str(), red.offset, &red.instance),
			("source/red", 0, &None)
		);
		// A player that knows no compositions finds the program's renditions.
		let listed = loop {
			let read = next(&mut catalogs).await.expect("a catalog");
			if !read.value.video.renditions.is_empty() {
				break read.value;
			}
		};
		assert!(
			listed
				.video
				.renditions
				.values()
				.all(|config| config.broadcast.as_ref().map(|path| path.as_str()) == Some(".")),
			"each where the program is"
		);
		let start = listed.ext.composition.as_ref().unwrap().start;

		// Its own broadcast, on the program's clock.
		let source = online("studio/source/red").await;
		let mut own = moq_mux::catalog::Consumer::<()>::new(&source, Default::default())
			.await
			.expect("the source's catalog");
		let read = own.next().await.unwrap().expect("a catalog").value;
		assert_eq!(read.sync.clock, engine.program.clock.wall(), "the program's clock");
		assert!(!read.binary.tracks.is_empty(), "the color's still");

		{
			let mut state = engine.state.lock().unwrap();
			state.compositor.set_preview(Some("Two".into()));
			state.cut().unwrap();
		}
		let cut = loop {
			let read = next(&mut catalogs).await.expect("a catalog");
			if read.value.ext.composition.as_ref().unwrap().start != start {
				break read;
			}
		};
		let at = Duration::try_from(cut.at).unwrap();
		let went_on = cut.value.ext.composition.as_ref().unwrap().start;
		// The catalog track is in milliseconds, so the update applies at most
		// a millisecond before the frame the cut drew, never after it.
		assert!(
			went_on >= at && went_on < at + Duration::from_millis(1),
			"{went_on:?} at {at:?}"
		);
		assert!(went_on > start);

		{
			let mut state = engine.state.lock().unwrap();
			let mut draft = state.collection().draft("Stop publishing `red`");
			draft.set_published("red", None).unwrap();
			state.commit(draft, None).unwrap();
		}
		loop {
			let read = next(&mut catalogs).await.expect("a catalog");
			let composition = read.value.ext.composition.expect("a composition");
			if composition.sources.is_empty() {
				assert!(composition.pictures.is_empty(), "the program alone");
				break;
			}
		}
		kio::clock::timeout(TIMEOUT, async { while own.next().await.unwrap().is_some() {} })
			.await
			.expect("the source's broadcast ends");
		let stopping = engine.clone();
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
		kio::clock::timeout(TIMEOUT, async { while next(&mut catalogs).await.is_some() {} })
			.await
			.expect("quitting ends the composition");
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
	}

	/// A source on program whose picture went dark and then stalled is
	/// reported once, as stalled, as its layer's row says; one dark only is
	/// reported as dark.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn a_lost_picture_is_reported_once() {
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
		engine.state.lock().unwrap().dark.insert("red".into(), secs(12));
		let local = engine.local(kio::clock::now());
		assert_eq!(local.dark.len(), 1, "{local:?}");
		assert!(local.stalled.is_empty(), "{local:?}");

		engine.state.lock().unwrap().stalled.insert("red".into(), secs(4));
		let now = kio::clock::now();
		let local = engine.local(now);
		assert!(local.dark.is_empty(), "{local:?}");
		assert_eq!(local.stalled.len(), 1, "{local:?}");
		assert_eq!(
			engine.state.lock().unwrap().lost("red", now),
			Some(Lost::Stalled(secs(4)))
		);
		engine.stop();
	}

	/// Without a relay, a recording encodes the program on its own and saves it
	/// as a regular MP4 holding its video and audio. The color source publishes
	/// a still, which has no file of its own. Recording a scene of another
	/// size goes on in another file, holding its video. A recording holding a
	/// mix other than the one on program records its audio.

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

		engine.recorder.start(true).expect("recording starts");
		// Long enough for the first group to close, so the video has a fragment.
		encoded(&engine, 90).await;
		// Only the recording's own encoder: nobody watches the published sizes.
		assert_eq!(engine.stats.video.renditions[0].encoded.load(Ordering::Relaxed), 0);
		assert_eq!(engine.stats.sessions.open(), 1);
		{
			let mut state = engine.state.lock().unwrap();
			let mut draft = state.collection().draft("Record a portrait scene");
			let fill = moq_scene::Rect {
				x: 0.0,
				y: 0.0,
				width: 90.0,
				height: 160.0,
			};
			let tall = moq_scene::Scene {
				size: Some(moq_scene::Size { width: 90, height: 160 }),
				items: vec![moq_scene::Item::new("red", fill)],
				..moq_scene::Scene::new("Tall")
			};
			draft.insert_scene(1, tall).unwrap();
			draft.set_recorded(Some("Tall")).unwrap();
			state.commit(draft, None).unwrap();
		}
		encoded(&engine, 90 + 45).await;
		let files = finished(&engine.recorder).await;
		assert_eq!(files, [["soun", "vide"], ["soun", "vide"]]);
		let status = engine.recorder.status().unwrap();
		// The second file takes the first's name, numbered.
		let first = status.files[0].path.file_stem().unwrap().to_string_lossy();
		let name = status.files[1].path.file_name().unwrap().to_string_lossy();
		assert_eq!(name, format!("{first} (2).mp4"));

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
		// tracks, into the one file. Then the recording's catalog ends, and
		// the sources' local one once they have stopped.
		engine.recorder.start(false).expect("recording starts");
		let frames = recorded(&engine);
		encoded(&engine, frames + 30).await;
		let recording = engine.program.recording.broadcast().consume();
		let mut listed = moq_mux::catalog::Consumer::<()>::new(&recording, Default::default())
			.await
			.expect("the recording's catalog");
		let local = engine.program.sources.consume();
		let mut sources = moq_mux::catalog::Consumer::<moq_scene::publish::Ext>::new(&local, Default::default())
			.await
			.expect("the sources' catalog");
		engine.recorder.close();
		let stopping = engine.clone();
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
		let files = done(&engine.recorder).await;
		assert_eq!(files, [["soun", "vide"]]);
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
		kio::clock::timeout(TIMEOUT, async {
			while listed.next().await.expect("the recording's catalog finishes").is_some() {}
			while sources.next().await.expect("the sources' catalog finishes").is_some() {}
		})
		.await
		.expect("both catalogs end");
		assert!(engine.stats.error().is_none());
	}

	/// The clip a stinger plays rests ended between stingers without Health
	/// counting it, while another media file that ended and is heard counts,
	/// as does the clip once a scene on air places it. The program shows the
	/// clip, and what its source's mask reads, while a stinger plays it.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn the_program_rests_a_stinger_clip() {
		let dir = tempfile::tempdir().unwrap();
		let clip = include_bytes!("../../moq-scene/src/test_data/clip.mkv");
		let mut loaded = red_canvas();
		for name in ["sting", "bed"] {
			let path = format!("{name}.mkv");
			std::fs::write(dir.path().join(&path), clip).unwrap();
			let media = moq_scene::Source::Media {
				path: path.into(),
				looping: false,
				restart: false,
			};
			loaded.collection.sources.insert(name.into(), media);
			loaded.collection.audio_scenes[0].sounds.insert(name.into());
		}
		loaded.collection.transition = moq_scene::Transition::Stinger {
			source: "sting".into(),
			cut: Duration::from_millis(300),
		};
		let matte = moq_scene::Source::Color {
			color: moq_scene::Rgba([255, 255, 255, 255]),
		};
		loaded.collection.sources.insert("matte".into(), matte);
		let mask = moq_scene::Filter::Mask {
			source: "matte".into(),
			mode: moq_scene::MaskMode::Alpha,
		};
		let video = moq_scene::Video {
			filters: vec![mask],
			..Default::default()
		};
		loaded.collection.video.insert("sting".into(), video);
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");
		let status = |name: &str| engine.state.lock().unwrap().sources.get(name).map(source::Feed::status);
		let ended = || async {
			while status("bed") != Some(Status::Ended) || status("sting") != Some(Status::Ended) {
				kio::clock::sleep(Duration::from_millis(10)).await;
			}
		};
		kio::clock::timeout(TIMEOUT, ended()).await.expect("the bed ends");
		// Both clips are heard on program.
		let rested = |name: &str, shown| {
			let live = |program| health::Live {
				program,
				scenes: Vec::new(),
			};
			let reach = health::Reach {
				shown: live(shown),
				heard: live(true),
			};
			(name.to_string(), Status::Ended, reach)
		};
		let stopped = engine.local(kio::clock::now()).stopped;
		assert_eq!(stopped, [rested("bed", false)]);

		{
			let mut state = engine.state.lock().unwrap();
			let transition = state.collection().transition.clone();
			let state = &mut *state;
			state.transition(transition, kio::clock::now()).unwrap();
			let shown = state.shown();
			assert!(shown.contains("sting") && shown.contains("matte"), "{shown:?}");
		}
		let played = || async {
			while engine.state.lock().unwrap().compositor.transitioning() {
				kio::clock::sleep(Duration::from_millis(10)).await;
			}
		};
		kio::clock::timeout(TIMEOUT, played()).await.expect("the stinger ends");
		let shown = engine.state.lock().unwrap().shown();
		assert!(!shown.contains("sting") && !shown.contains("matte"), "{shown:?}");
		kio::clock::timeout(TIMEOUT, ended()).await.expect("the clip rests");
		let stopped = engine.local(kio::clock::now()).stopped;
		assert_eq!(stopped, [rested("bed", false)]);

		{
			let mut state = engine.state.lock().unwrap();
			let scene = state.compositor.program_scene().unwrap().to_string();
			let fill = moq_scene::Rect::fill(&state.collection().canvas);
			let mut draft = state.collection().draft("Place sting");
			let item = moq_scene::Item::new("sting", fill);
			draft.insert_item(&moq_scene::Layer::scene(scene), 1, item).unwrap();
			state.commit(draft, None).unwrap();
		}
		let stopped = engine.local(kio::clock::now()).stopped;
		let both = [rested("bed", false), rested("sting", true)];
		assert_eq!(stopped, both, "placed, it counts");

		let stopping = engine.clone();
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
	}

	/// A pad takes its scene by the show's transition, and takes nothing for
	/// the scene already on program, one that cannot go there, or one that
	/// is not there at all. The panic key then cuts at once to the safe scene,
	/// even part way through the transition.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn a_pad_takes_and_the_panic_key_cuts_to_safety() {
		let dir = tempfile::tempdir().unwrap();
		let mut loaded = red_canvas();
		let collection = &mut loaded.collection;
		collection.transition = moq_scene::Transition::Fade {
			duration: Duration::from_secs(60),
		};
		let logo = moq_scene::Item::new("red", moq_scene::Rect::fill(&collection.canvas));
		collection.top.push(logo);
		let main = collection.scenes[0].name.clone();
		let mut brb = moq_scene::Scene::new("BRB");
		brb.safe = true;
		let mut portrait = moq_scene::Scene::new("Portrait");
		portrait.size = Some(moq_scene::Size {
			width: 360,
			height: 640,
		});
		collection
			.scenes
			.extend([moq_scene::Scene::new("Guest"), brb, portrait]);
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");
		{
			let mut state = engine.state.lock().unwrap();
			let now = kio::clock::now();
			let takes = state.takes;
			assert_eq!(state.take(&main, now).unwrap(), main, "already on program");
			let refused = state.take("Portrait", now).unwrap_err();
			assert!(format!("{refused:#}").contains("cannot go on program"), "{refused:#}");
			assert!(state.take("Nobody", now).is_err());
			assert_eq!(state.takes, takes, "none of them took anything");
			assert_eq!(state.compositor.program_scene(), Some(main.as_str()));

			assert_eq!(state.take("Guest", now).unwrap(), "Guest");
			assert_eq!(state.compositor.program_scene(), Some("Guest"));
			assert!(state.compositor.transitioning(), "by the show's fade");
			assert_eq!(state.takes, takes + 1);

			let said = state.panic(&[]).unwrap();
			assert_eq!(
				said,
				"no microphone or guest was on, and hid `red` from the always-on-top layers, and cut to `BRB`"
			);
			assert_eq!(state.compositor.program_scene(), Some("BRB"));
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
			assert_eq!(state.take(&main, now).unwrap(), main);
			assert_eq!(state.take("BRB", now).unwrap(), "BRB");
			assert!(state.compositor.transitioning());
			let said = state.panic(&[]).unwrap();
			assert_eq!(
				said,
				"no microphone or guest was on, and hid `red` from the always-on-top layers, and cut to `BRB`"
			);
			assert!(!state.compositor.transitioning(), "a cut, at once");
			assert_eq!(state.takes, takes + 5);
		}
		let stopping = engine.clone();
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
	}

	/// A cue waits in preview until TAKE or AUTO. Only a scene that can go on
	/// air is cued, but any opens off air,
	/// and the scene on program is never cued: cueing it, or taking it,
	/// clears the cue.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn a_cue_waits_for_take() {
		let dir = tempfile::tempdir().unwrap();
		let mut loaded = red_canvas();
		let collection = &mut loaded.collection;
		collection.transition = moq_scene::Transition::Fade {
			duration: Duration::from_secs(60),
		};
		let main = collection.scenes[0].name.clone();
		let mut portrait = moq_scene::Scene::new("Portrait");
		portrait.size = Some(moq_scene::Size {
			width: 360,
			height: 640,
		});
		collection.scenes.extend([moq_scene::Scene::new("Guest"), portrait]);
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
			assert_eq!(state.cued(), None);
			assert!(state.take_cued(None).is_err(), "nothing to take");

			assert_eq!(state.cue("Guest").unwrap(), "Guest");
			assert_eq!(state.cued(), Some("Guest"));
			assert_eq!(state.compositor.program_scene(), Some(main.as_str()), "still on air");
			assert_eq!(state.takes, takes);
			assert!(state.cue("Portrait").is_err(), "it cannot go on air");
			assert_eq!(state.cued(), Some("Guest"), "a refused cue changes nothing");
			assert_eq!(state.cue(&main).unwrap(), main);
			assert_eq!(state.cued(), None, "cueing the scene on air clears the cue");

			assert_eq!(state.open_off_air("Portrait").unwrap(), "Portrait");
			assert_eq!(state.cued(), Some("Portrait"), "any scene opens off air");
			let refused = state.take_cued(None).unwrap_err();
			assert!(format!("{refused:#}").contains("cannot go on program"), "{refused:#}");
			assert_eq!(state.compositor.program_scene(), Some(main.as_str()));
			assert_eq!(state.take(&main, now).unwrap(), main);
			assert_eq!(state.cued(), None, "taking the scene on air goes back to live");

			state.cue("Guest").unwrap();
			let fade = state.collection().transition.clone();
			assert_eq!(state.take_cued(Some((fade, now))).unwrap(), "Guest");
			assert_eq!(state.compositor.program_scene(), Some("Guest"));
			assert!(state.compositor.transitioning(), "AUTO, by the show's fade");
			assert_eq!(state.cued(), None);
			state.cue(&main).unwrap();
			assert_eq!(state.take_cued(None).unwrap(), main);
			assert!(!state.compositor.transitioning(), "TAKE, at once");
			assert_eq!(state.takes, takes + 2);

			state.cue("Guest").unwrap();
			state.uncue();
			assert_eq!(state.cued(), None);
			assert_eq!(state.compositor.program_scene(), Some(main.as_str()));

			// Viewers still see a scene leaving in a transition, a published
			// one, and one a scene they see shows, so an edit off air would
			// reach them.
			assert_eq!(state.seen("Guest"), None);
			state.take("Guest", now).unwrap();
			let leaving = state.seen(&main).expect("leaving in the fade");
			assert!(leaving.contains("transition"), "{leaving}");
			state.cue(&main).unwrap();
			state.take_cued(None).unwrap();
			let collection = state.collection();
			let index = collection
				.scenes
				.iter()
				.position(|scene| scene.name == "Guest")
				.unwrap();
			let guest = moq_scene::Scene {
				published: true,
				..collection.scenes[index].clone()
			};
			let mut draft = collection.draft("Publish `Guest`");
			draft.set_scene(index, guest).unwrap();
			state.commit(draft, None).unwrap();
			let published = state.seen("Guest").expect("published");
			assert!(published.contains("published"), "{published}");
			assert_eq!(state.seen("Portrait"), None);
			let mut draft = state.collection().draft("Show `Portrait` in the program");
			let nested = moq_scene::Source::Scene {
				scene: "Portrait".into(),
			};
			draft.set_source("portrait", Some(nested)).unwrap();
			let fill = moq_scene::Rect::fill(&state.collection().canvas);
			let item = moq_scene::Item::new("portrait", fill);
			draft.insert_item(&moq_scene::Layer::scene(&main), 0, item).unwrap();
			state.commit(draft, None).unwrap();
			assert_eq!(state.seen("Portrait"), Some(format!("`{main}` shows it")));
		}

		// A scene's key, from the hotkey thread or a button, cues in Studio
		// mode and takes otherwise.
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
		use crate::mods::Mod;
		for each in [Mod::Studio, Mod::Review, Mod::Remote] {
			controls.mods.set(each, true);
		}
		controls.set_studio(true);
		controls.scene(&mut engine.state.lock().unwrap(), "Guest").unwrap();
		{
			let state = engine.state.lock().unwrap();
			assert_eq!(state.cued(), Some("Guest"), "Studio mode cues");
			assert_eq!(state.compositor.program_scene(), Some(main.as_str()));
		}
		controls.set_studio(false);
		controls.fire(&crate::controls::Action::Scene("Guest".into())).unwrap();
		{
			let state = engine.state.lock().unwrap();
			assert_eq!(state.compositor.program_scene(), Some("Guest"), "otherwise it takes");
			assert_eq!(state.cued(), None);
		}

		// The palette says why an action cannot run now, and what it says is
		// what running it would.
		{
			use crate::controls::Action;
			let state = engine.state.lock().unwrap();
			let refused = |action: Action| controls.refused(&state, &action);
			assert_eq!(refused(Action::Cut).as_deref(), Some("nothing is cued"));
			assert_eq!(refused(Action::Transition).as_deref(), Some("nothing is cued"));
			assert_eq!(
				refused(Action::Scene("Portrait".into())),
				state.collection().refuses("Portrait")
			);
			assert!(refused(Action::Scene("Portrait".into())).is_some());
			assert_eq!(refused(Action::Scene("Guest".into())), None);
			assert_eq!(refused(Action::EndStream).as_deref(), Some("the program is not on air"));
			assert_eq!(refused(Action::GoLive), None);
			assert_eq!(
				refused(Action::Replay).as_deref(),
				Some("no replay source; add one in Sources")
			);
			assert_eq!(refused(Action::Mute("host".into())), None);
			assert_eq!(
				refused(Action::Mute("red".into())).as_deref(),
				Some("`red` has no sound")
			);
			assert!(refused(Action::Mute("nobody".into())).is_some());
			assert!(Action::listed(&state, &Default::default()).contains(&Action::Scene("Portrait".into())));
		}
		for (action, why) in [
			(crate::controls::Action::Cut, "nothing is cued"),
			(crate::controls::Action::EndStream, "the program is not on air"),
		] {
			let err = controls.fire(&action).unwrap_err();
			assert_eq!(format!("{err:#}"), why);
		}

		// A phone paired as a remote shows the pads and mutes the palette
		// lists, with the tally, and presses as a key does.
		{
			use crate::controls::Action;
			use crate::guests::remote::Board;
			let desk = controls.desk();
			let pads: Vec<&str> = desk.scenes.iter().map(|pad| pad.name.as_str()).collect();
			assert!(pads.contains(&"Guest") && pads.contains(&main.as_str()), "{pads:?}");
			let portrait = desk.scenes.iter().find(|pad| pad.name == "Portrait").unwrap();
			assert!(portrait.refused.is_some(), "a pad says why it cannot go on");
			assert_eq!(desk.program.as_deref(), Some("Guest"));
			assert_eq!(desk.take_refused.as_deref(), Some("nothing is cued"));
			let mutes: Vec<String> = Action::listed(&engine.state.lock().unwrap(), &Default::default())
				.into_iter()
				.filter_map(|action| match action {
					Action::Mute(name) => Some(name),
					_ => None,
				})
				.collect();
			let sounds: Vec<String> = desk.sounds.iter().map(|sound| sound.name.clone()).collect();
			assert_eq!(sounds, mutes, "the palette's mutes, in its order");
			assert!(!desk.studio);
			let take = |scene: &str| controls.clone().press(&Action::Scene(scene.into()));
			assert_eq!(take(&main), Ok(format!("took `{main}`")));
			assert_eq!(controls.desk().program.as_deref(), Some(main.as_str()));
			take("Guest").unwrap();

			// With Studio mode's mod off, a phone cannot TAKE or AUTO what the
			// off-air banner cued, though the banner itself can.
			controls.mods.set(Mod::Studio, false);
			crate::controls::cue(&mut engine.state.lock().unwrap(), &main).unwrap();
			for action in [Action::Cut, Action::Transition] {
				assert_eq!(
					controls.clone().press(&action),
					Err("Studio mode is off in the studio's Settings, Mods".into())
				);
			}
			assert_eq!(controls.desk().program.as_deref(), Some("Guest"));
			assert_eq!(controls.fire(&Action::Cut).unwrap(), format!("took `{main}`"));
			take("Guest").unwrap();
			controls.mods.set(Mod::Studio, true);
		}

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
		// A source with no sound has no mute, from a key or a phone.
		let silent = crate::controls::Action::Mute("red".into());
		let err = controls.fire(&silent).unwrap_err();
		assert_eq!(format!("{err:#}"), "`red` has no sound");
		assert!(!engine.state.lock().unwrap().collection().audio.contains_key("red"));
		{
			use crate::guests::remote::Board;
			assert_eq!(controls.clone().press(&silent), Err("`red` has no sound".into()));
		}
		let stopping = engine.clone();
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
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

	/// No edit removes a scene on air: not a remove, nor an undo of the add
	/// that made it, even after a rename, while any other scene can go.
	#[test]
	fn a_scene_on_air_stays() {
		let mut collection = Collection::new();
		let live = collection.scenes[0].name.clone();
		let mut draft = collection.draft("Add `Other`");
		draft.insert_scene(1, moq_scene::Scene::new("Other")).unwrap();
		let add = draft.finish().unwrap();
		collection.apply(&add).unwrap();
		let mut draft = collection.draft("Rename `Other`");
		draft.rename_scene(1, "Renamed").unwrap();
		let rename = draft.finish().unwrap();
		let added = collection.clone();
		collection.apply(&rename).unwrap();

		let remove = |collection: &Collection, index| {
			let mut draft = collection.draft("Remove");
			draft.remove_scene(index).unwrap();
			collection.renames(&draft.finish().unwrap())
		};
		let removed = [remove(&collection, 0)];
		assert!(keep_on_air([live.as_str()], &removed, &collection).is_err());
		assert!(
			keep_on_air(["Renamed", live.as_str()], &removed, &collection).is_err(),
			"leaving"
		);
		keep_on_air([live.as_str()], &[remove(&collection, 1)], &collection).unwrap();
		keep_on_air([], &removed, &collection).unwrap();

		// Undoing both edits, newest first, removes `Other` once renamed.
		let undo = [collection.renames(&rename.inverse()), added.renames(&add.inverse())];
		let err = keep_on_air(["Renamed"], &undo, &collection).unwrap_err();
		assert!(err.to_string().contains("`Other` is on air"), "{err}");
		keep_on_air([live.as_str()], &undo, &collection).unwrap();

		// Nor does one leave a scene on air drawing the program, which only a
		// scene off air may.
		let mut draft = collection.draft("Show the program");
		draft.set_source("on air", Some(moq_scene::Source::Program)).unwrap();
		let fill = moq_scene::Rect::fill(&collection.canvas);
		let item = moq_scene::Item::new("on air", fill);
		draft
			.insert_item(&moq_scene::Layer::scene(live.clone()), 0, item)
			.unwrap();
		let edit = draft.finish().unwrap();
		let mut drawing = collection.clone();
		drawing.apply(&edit).unwrap();
		let renames = [collection.renames(&edit)];
		let err = keep_on_air([live.as_str()], &renames, &drawing).unwrap_err();
		assert!(err.to_string().contains("draws the program"), "{err}");
		keep_on_air(["Renamed"], &renames, &drawing).unwrap();

		// Nor, while the show goes out in portrait too, one given a size of
		// its own, even the program's, which has no portrait picture.
		let mut both = collection.clone();
		both.portrait = true;
		let canvas = both.canvas;
		let on_air = both.scenes.iter_mut().find(|scene| scene.name == live).unwrap();
		on_air.size = Some(moq_scene::Size {
			width: canvas.width,
			height: canvas.height,
		});
		let err = keep_on_air([live.as_str()], &[], &both).unwrap_err();
		assert!(err.to_string().contains("no portrait picture"), "{err}");
		both.portrait = false;
		keep_on_air([live.as_str()], &[], &both).unwrap();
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
		// Until a published scene's broadcast is announced, the program's
		// route covers its path and cannot serve it; the follow moves on once
		// it is.
		let mut following = relay.follow(path, None).unwrap();
		let (broadcast, mut catalogs) = kio::clock::timeout(TIMEOUT, async {
			loop {
				let broadcast = following.available().await.expect("broadcast").expect("an instance");
				let format = moq_mux::catalog::CatalogFormat::default();
				if let Ok(catalogs) = moq_mux::catalog::Consumer::<()>::new(&broadcast, format).await {
					return (broadcast, catalogs);
				}
			}
		})
		.await
		.expect("the relay routes the broadcast");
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
	/// handed it once it answered the subscription. The relay refuses one
	/// still unanswered when the scene's broadcast goes, since the program's
	/// broadcast still covers its path there.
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

	/// Read a broadcast's `video`, from the first group it was served, and its
	/// `catalogs` to a clean end.
	async fn ended(
		mut catalogs: moq_mux::catalog::Consumer<()>,
		(mut video, first): (moq_net::track::Subscriber, moq_net::group::Consumer),
	) {
		kio::clock::timeout(TIMEOUT, async {
			let mut group = Some(first);
			while let Some(mut current) = group {
				while current.read_frame().await.expect("the video finishes").is_some() {}
				group = video.recv_group().await.expect("the video finishes");
			}
			while catalogs.next().await.expect("the catalog finishes").is_some() {}
		})
		.await
		.expect("the canvas's tracks end");
	}

	/// A published scene reaches the relay in a broadcast of its own beneath
	/// the program's, at its own size, with audio of its own, and holds one
	/// more encode session.
	/// What only it shows is shown but not on program. Health grades its
	/// video beside the program, with its own viewers. Unpublishing
	/// it, or quitting, ends its video and then its catalog cleanly for a
	/// viewer the relay serves, then its broadcast; unpublishing gives its
	/// session back.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn a_published_scene_has_its_own_broadcast() {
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
		let mut loaded = red_canvas();
		let size = moq_scene::Size {
			width: 360,
			height: 640,
		};
		let fill = moq_scene::Rect {
			x: 0.0,
			y: 0.0,
			width: 360.0,
			height: 640.0,
		};
		let corner = moq_scene::Source::Color {
			color: moq_scene::Rgba([0, 0, 255, 255]),
		};
		loaded.collection.sources.insert("corner".into(), corner);
		let corner = moq_scene::Rect {
			width: 8.0,
			height: 8.0,
			..fill
		};
		loaded.collection.scenes.push(moq_scene::Scene {
			size: Some(size),
			published: true,
			items: vec![
				moq_scene::Item::new("red", fill),
				moq_scene::Item::new("corner", corner),
			],
			..moq_scene::Scene::new("tall")
		});
		let engine = start(gpu, relays, dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");

		let (broadcast, catalogs, catalog) = routed(&relay, "studio/tall").await;
		let (audio, config) = catalog.audio.enabled().next().expect("its audio");
		assert!(config.broadcast.is_none(), "its own, not the program's");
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
		.expect("its audio arrives");
		let canvas_size = |catalog: &hang::Catalog| {
			let (video, config) = catalog
				.video
				.renditions
				.iter()
				.find(|(_, config)| config.coded_width == Some(360))
				.expect("the canvas size");
			assert_eq!(config.coded_height, Some(640));
			(video.clone(), config.clone())
		};
		let (video, config) = canvas_size(&catalog);
		let mut pictures = subscribe(&broadcast, &video, &config).await;
		red(&mut pictures, moq_video::Size::new(360, 640))
			.await
			.expect("the scene arrives");
		assert_eq!(engine.stats.sessions.open(), 2, "one full size each");
		assert!(engine.stats.published()["tall"].error().is_none());
		{
			// Shown, so its track encodes, but not on program, where a media
			// file going on would restart.
			let state = engine.state.lock().unwrap();
			assert!(state.shown().contains("corner"));
			assert!(!state.on_program().contains("corner"));
		}
		assert!(catalog.echo.is_some(), "its viewers are asked for feedback");
		// Health grades it beside the program, from what it writes.
		let graded = |engine: &Engine| {
			let report = engine.health.lock().unwrap();
			let tall = report
				.broadcasts
				.iter()
				.find(|broadcast| broadcast.name.as_deref() == Some("tall"));
			tall.map(|tall| {
				tall.tracks
					.iter()
					.any(|track| track.id == video && track.sent.is_some_and(|sent| sent.as_bps() > 0))
			})
		};
		kio::clock::timeout(TIMEOUT, async {
			while graded(&engine) != Some(true) {
				kio::clock::sleep(health::INTERVAL).await;
			}
		})
		.await
		.expect("health grades the published scene");

		let track = served(&broadcast, &video).await;
		{
			let mut state = engine.state.lock().unwrap();
			let scene = state.collection().scenes[1].clone();
			let mut draft = state.collection().draft("Stop publishing the scene");
			let scene = moq_scene::Scene {
				published: false,
				..scene
			};
			draft.set_scene(1, scene).unwrap();
			state.commit(draft, None).unwrap();
		}
		ended(catalogs, track).await;
		kio::clock::timeout(TIMEOUT, broadcast.closed())
			.await
			.expect("the scene's broadcast ends");
		assert!(engine.stats.published().is_empty());
		assert_eq!(engine.stats.sessions.open(), 1, "the scene's session given back");
		kio::clock::timeout(TIMEOUT, async {
			while graded(&engine).is_some() {
				kio::clock::sleep(health::INTERVAL).await;
			}
		})
		.await
		.expect("health forgets the scene no longer published");

		// Back again, quitting ends it as cleanly.
		engine.state.lock().unwrap().undo().unwrap();
		let (broadcast, catalogs, catalog) = routed(&relay, "studio/tall").await;
		let (video, _) = canvas_size(&catalog);
		let track = served(&broadcast, &video).await;
		let stopping = engine.clone();
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
		ended(catalogs, track).await;
		kio::clock::timeout(TIMEOUT, broadcast.closed())
			.await
			.expect("the scene's broadcast ends");
		assert_eq!(engine.stats.sessions.open(), 0);
	}

	/// A show going out in portrait too sends its portrait picture as a
	/// broadcast of its own beneath the program's, turned on its side, with
	/// the program's audio scene, holding an encode session of its own;
	/// turning portrait off ends it, giving the session back. A scene
	/// published where it goes out, until one edit unpublishes it and turns
	/// portrait on, ends its broadcast, so its viewers see it end rather than
	/// the portrait picture take its place.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn the_portrait_picture_has_its_own_broadcast() {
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
		let collection = &mut loaded.collection;
		// The program's audio scene plays a tone over and over.
		let tone = moq_scene::Source::Media {
			path: "tone.webm".into(),
			looping: true,
			restart: false,
		};
		collection.sources.insert("tone".into(), tone);
		collection.audio_scenes[0].sounds.insert("tone".into());
		let mut published = collection.scenes[0].clone();
		published.name = moq_scene::PORTRAIT.into();
		for item in &mut published.items {
			item.id = moq_scene::Id::fresh();
		}
		published.published = true;
		collection.scenes.push(published);
		let engine = start(gpu, relays, dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");

		let path = format!("studio/{}", moq_scene::PORTRAIT);
		let (scene, catalogs, catalog) = routed(&relay, &path).await;
		let renditions = catalog.video.renditions.iter();
		let mut wide = renditions.filter(|(_, config)| config.coded_width == Some(640));
		let (video, _) = wide.next().expect("the scene at the program's size");
		let track = served(&scene, video).await;
		{
			// Red fills the landscape picture, and is fitted across the
			// middle of the portrait one.
			let mut state = engine.state.lock().unwrap();
			let mut draft = state.collection().draft("Both");
			let unpublished = moq_scene::Scene {
				published: false,
				..state.collection().scenes[1].clone()
			};
			draft.set_scene(1, unpublished).unwrap();
			draft.set_portrait(true).unwrap();
			state.commit(draft, None).unwrap();
		}
		ended(catalogs, track).await;
		kio::clock::timeout(TIMEOUT, scene.closed())
			.await
			.expect("the scene's broadcast ends");

		let (broadcast, catalogs, catalog) = routed(&relay, &path).await;
		assert!(catalog.audio.enabled().next().is_some(), "its audio");
		let (video, config) = catalog
			.video
			.renditions
			.iter()
			.find(|(_, config)| config.coded_width == Some(360))
			.expect("the canvas turned");
		assert_eq!(config.coded_height, Some(640));
		let video = video.clone();
		let mut tall = Viewer::watch(&broadcast, &catalog, moq_video::Size::new(360, 640)).await;
		tall.sees(RED).await;
		// The tone peaks near 0.1 (-20 dBFS).
		tall.hears(Duration::ZERO, Duration::ZERO, 0.05).await;
		assert_eq!(engine.stats.sessions.open(), 2, "one full size each");

		let track = served(&broadcast, &video).await;
		{
			let mut state = engine.state.lock().unwrap();
			let mut draft = state.collection().draft("Landscape");
			draft.set_portrait(false).unwrap();
			state.commit(draft, None).unwrap();
		}
		ended(catalogs, track).await;
		kio::clock::timeout(TIMEOUT, broadcast.closed())
			.await
			.expect("the portrait broadcast ends");
		assert_eq!(engine.stats.sessions.open(), 1, "its session given back");
		let stopping = engine.clone();
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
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

	/// One studio goes live with the program at its broadcast and, beneath
	/// it, a portrait scene drawing the program, each carrying the audio
	/// scene it picks. A cut reaches a viewer of each on the same frame, and
	/// the tone that restarts with it at the same moment. The portrait's
	/// audio scene nests the program's and adds a quiet bed, so only its
	/// viewer hears anything before the cut.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn the_program_and_a_portrait_cut_together() {
		// The tone peaks near 0.1 (-20 dBFS): it is heard above half that,
		// and the bed, at a fifth of it, above a tenth.
		const LOUD: f32 = 0.05;
		const QUIET: f32 = 0.01;
		const BED: f32 = 0.2;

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
		let collection = &mut loaded.collection;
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
		collection.sources.insert("bed".into(), tone(true, false));
		collection.sources.insert("program".into(), moq_scene::Source::Program);
		let bed = moq_scene::Audio {
			gain: BED,
			..Default::default()
		};
		collection.audio.insert("bed".into(), bed);
		let fill = moq_scene::Rect::fill(&collection.canvas);
		collection.scenes.push(moq_scene::Scene {
			items: vec![moq_scene::Item::new("green", fill), moq_scene::Item::new("tone", fill)],
			..moq_scene::Scene::new("Cut")
		});
		let portrait = moq_scene::Size {
			width: 360,
			height: 640,
		};
		let tall = moq_scene::Rect {
			x: 0.0,
			y: 0.0,
			width: 360.0,
			height: 640.0,
		};
		collection.scenes.push(moq_scene::Scene {
			size: Some(portrait),
			published: true,
			audio: Some("Portrait".into()),
			items: vec![moq_scene::Item::new("program", tall)],
			..moq_scene::Scene::new("tall")
		});
		collection.audio_scenes[0].sounds.insert("tone".into());
		collection.audio_scenes.push(moq_scene::AudioScene {
			scenes: [moq_scene::AudioScene::DEFAULT.to_string()].into(),
			sounds: ["bed".to_string()].into(),
			..moq_scene::AudioScene::new("Portrait")
		});
		let engine = start(gpu, relays, dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");

		let (broadcast, _, catalog) = routed(&relay, "studio").await;
		let mut program = Viewer::watch(&broadcast, &catalog, moq_video::Size::new(640, 360)).await;
		let (broadcast, _, catalog) = routed(&relay, "studio/tall").await;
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
		// The portrait's viewer hears its bed meanwhile, once it plays.
		let (bed, _) = tall.hears(quiet, quiet, QUIET).await;

		{
			let mut state = engine.state.lock().unwrap();
			state.compositor.set_preview(Some("Cut".into()));
			state.cut().unwrap();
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
		// Until then, the program's viewer heard nothing while the portrait's
		// heard the bed.
		assert!(bed < played, "the bed is heard before the cut");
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

		let stopping = engine.clone();
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
		let failed = engine.stats.error();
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
		let mut served = moq_mux::catalog::Consumer::<moq_scene::publish::Ext>::new(&served, format)
			.await
			.unwrap();
		let served = served.next().await.unwrap().expect("a catalog").value;
		assert_eq!(names(&served.video), names(&published.video));
		assert!(served.ext.studio.sources.is_empty(), "a source reached the guests");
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
		assert!(
			engine.stats.video.encoder().is_some(),
			"the program holds its encoder before any source opens one"
		);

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
		// Viewers are asked for feedback beneath the broadcast from its first catalog.
		let echo = catalog.echo.as_ref().expect("the catalog solicits feedback");
		assert_eq!(echo.path.as_str(), "studio/viewers");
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

		// The program reaches the encoder as a GPU surface when the encoder
		// reads one, and is read back frame by frame only when it does not.
		let stats = &engine.stats.video;
		for load in &stats.renditions[..2] {
			assert!(load.copied.load(Ordering::Relaxed) > 0);
			let read_back = load.read_back.load(Ordering::Relaxed);
			if stats.zero_copy.load(Ordering::Relaxed) {
				assert_eq!(read_back, 0, "a zero-copy program was read back");
			} else {
				assert!(read_back > 0, "the program was neither exported nor read back");
			}
		}

		// The color source keeps its still in the studio's own broadcast, not
		// the published one.
		let output = &engine.program;
		kio::clock::timeout(TIMEOUT, async {
			while !output.sources.catalog().ext.studio.sources.contains_key("red") {
				kio::clock::sleep(Duration::from_millis(10)).await;
			}
		})
		.await
		.expect("the source is listed locally");
		let mut published = moq_mux::catalog::Consumer::<moq_scene::publish::Ext>::new(&broadcast, format)
			.await
			.expect("catalog");
		let latest = published.next().await.expect("catalog").expect("a catalog").value;
		assert!(latest.ext.studio.sources.is_empty(), "no source reaches the relay");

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
		let (resized, config) = kio::clock::timeout(TIMEOUT, async {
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
		let mut pictures = subscribe(&broadcast, &resized, &config).await;
		let first = red(&mut pictures, moq_video::Size::new(160, 90))
			.await
			.expect("the resized picture arrives");
		// Too small to halve, so one rendition, and one session.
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

		// An edit, and then its undo, reach the scene file and the history
		// beside it through the autosave the studio runs.
		let path = dir.path().join("show.toml");
		let history = dir.path().join("show.history.toml");
		let read = || {
			let collection = std::fs::read_to_string(&path).ok()?;
			let history = std::fs::read_to_string(&history).ok()?;
			Some(autosave::Text { collection, history })
		};
		let saved = |text: autosave::Text| {
			let read = &read;
			kio::clock::timeout(TIMEOUT, async move {
				while read().as_ref() != Some(&text) {
					kio::clock::sleep(autosave::QUIET / 10).await;
				}
			})
		};
		let edited = {
			let mut state = engine.state.lock().unwrap();
			let mut draft = state.collection().draft("Add scene `Edited`");
			draft.insert_scene(1, moq_scene::Scene::new("Edited")).unwrap();
			state.commit(draft, None).unwrap();
			autosave::Text::new(state.collection(), state.history()).unwrap()
		};
		saved(edited).await.expect("the edit is saved");
		let undone = {
			let mut state = engine.state.lock().unwrap();
			state.undo().unwrap().expect("an edit to undo");
			autosave::Text::new(state.collection(), state.history()).unwrap()
		};
		saved(undone).await.expect("the undo is saved");

		// Health sees the relay and what each track of the program writes.
		kio::clock::timeout(TIMEOUT, async {
			loop {
				{
					let report = engine.health.lock().unwrap();
					let tracks = report.broadcasts.first().map_or(&[][..], |program| &program.tracks);
					let sending = report.sources.is_empty()
						&& tracks.len() == 2
						&& tracks
							.iter()
							.all(|track| track.sent.is_some_and(|sent| sent.as_bps() > 0));
					let connected = matches!(&report.relays[..], [relay] if relay.state == health::State::Connected);
					if connected && sending {
						return;
					}
				}
				kio::clock::sleep(health::INTERVAL).await;
			}
		})
		.await
		.expect("health grades the program's tracks");

		// A recording beside the live program has its own encoder, a session
		// beside the canvas size's.
		let frames = recorded(&engine);
		engine.recorder.start(true).expect("recording starts");
		encoded(&engine, frames + 60).await;
		assert_eq!(engine.stats.sessions.open(), 2);
		let files = finished(&engine.recorder).await;
		assert_eq!(files, [["soun", "vide"]]);
		assert!(engine.stats.error().is_none());

		// The program's recent past saves as a clip, from the groups it holds.
		let of = crate::replay::Of::Program;
		let take = crate::replay::take(&engine, &of, Duration::ZERO, Duration::from_secs(1), false)
			.expect("the program's past");
		assert!(take.video.is_some(), "the canvas size holds video");
		let (folder, show) = (engine.recorder.dir(), engine.recorder.show());
		let clip = kio::clock::timeout(TIMEOUT, crate::replay::save(take, &folder, show))
			.await
			.expect("the clip saves")
			.expect("a clip");
		assert_eq!(clip, dir.path().join("show-clip-1.mp4"));

		// REVIEW's strip decodes the keyframe each held group opens with, small,
		// and it is the picture composed: the red canvas.
		let view = tokio::task::spawn_blocking({
			let engine = engine.clone();
			move || crate::past::sample(&engine, &of)
		})
		.await
		.unwrap();
		let held = view.held.expect("sampled").expect("the program's past");
		assert!(held.video);
		let pictures = view.pictures.expect("the past's pictures");
		assert!(!pictures.is_empty(), "a keyframe of the past");
		for picture in &pictures {
			assert_eq!(picture.size[0], 480, "decoded small");
			assert!(held.oldest <= picture.at && picture.at <= kio::clock::Instant::now());
			let middle = (picture.size[1] / 2 * picture.size[0] + picture.size[0] / 2) * 4;
			let [r, g, b, _] = picture.rgba[middle..middle + 4] else {
				unreachable!()
			};
			assert!(r > 200 && g < 60 && b < 60, "red, not {r} {g} {b}");
		}
		let times: Vec<_> = pictures.iter().map(|picture| picture.at).collect();
		assert!(times.is_sorted(), "oldest first");
		// And its sound, a packet at a time: the program's mix, silent here.
		let sound = view.sound.expect("the program's sound");
		assert!(sound.len() > 10, "{} packets", sound.len());
		assert!(sound.iter().all(|(_, peak)| (0.0..=1.0).contains(peak)));
		assert!(sound.iter().map(|(at, _)| *at).is_sorted(), "oldest first");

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
		let stopping = engine.clone();
		tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
		kio::clock::timeout(TIMEOUT, async {
			while let Some(mut group) = sound.recv_group().await.expect("the audio finishes") {
				while group.read_frame().await.expect("the audio finishes").is_some() {}
			}
			while listed.next().await.expect("the MSF catalog finishes").is_some() {}
		})
		.await
		.expect("the audio and the MSF catalog end");
		ended(catalogs, video).await;
		let failed = engine.stats.error();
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
		let version: moq_net::Version = "moq-lite-07-wip".parse().unwrap();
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
		canvas.collection.canvas.framerate = 1;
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
		engine.stop();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
	}

	/// Going live on a GPU whose sessions the sources' replay encoders took
	/// all of closes them for the program's encoder, and each replay waits for
	/// a session given back, rather than failing, then starts over. A cap of
	/// one stands in for a GeForce card's.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
	async fn going_live_takes_the_replays_sessions() {
		let (relay, _routes, _config) = test_relay().await;
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let mut loaded = red_canvas();
		std::fs::write(
			dir.path().join("clip.mkv"),
			include_bytes!("../../moq-scene/src/test_data/clip.mkv"),
		)
		.unwrap();
		let media = moq_scene::Source::Media {
			path: "clip.mkv".into(),
			looping: true,
			restart: false,
		};
		loaded.collection.sources.insert("clip".into(), media);
		let corner = moq_scene::Rect {
			width: 64.0,
			height: 36.0,
			..moq_scene::Rect::fill(&loaded.collection.canvas)
		};
		loaded.collection.scenes[0]
			.items
			.push(moq_scene::Item::new("clip", corner));
		let sessions = Sessions::capped(1);
		let launch = Launch {
			gpu,
			recordings: dir.path().to_path_buf(),
			sessions: sessions.clone(),
		};
		let engine = Engine::start(launch, autosave, loaded)
			.await
			.expect("the studio starts");
		let replaying = || async {
			while (sessions.open(), sessions.spare()) != (1, 1) {
				kio::clock::sleep(Duration::from_millis(10)).await;
			}
		};
		kio::clock::timeout(TIMEOUT, replaying())
			.await
			.expect("the clip on program keeps a replay");

		let destination = Destination {
			relays: vec![relay],
			broadcast: "studio".into(),
			on_demand: false,
		};
		kio::clock::timeout(TIMEOUT, engine.go_live(destination))
			.await
			.expect("going live in time")
			.expect("the program takes the replay's session");
		assert!(engine.stats.video.error().is_none());
		assert_eq!((sessions.open(), sessions.spare()), (1, 0), "the program's");
		let track = || {
			engine
				.state
				.lock()
				.unwrap()
				.sources
				.get("clip")
				.and_then(source::Feed::track)
		};
		assert!(!matches!(track(), Some(Status::Failed(_))), "{:?}", track());

		kio::clock::timeout(TIMEOUT, engine.end_stream())
			.await
			.expect("the stream ends in time")
			.expect("each relay takes the stream's end");
		kio::clock::timeout(TIMEOUT, replaying())
			.await
			.expect("the replay starts over off air");
		assert!(!matches!(track(), Some(Status::Failed(_))), "{:?}", track());
		engine.stop();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
	}

	/// Ending the stream ends the program's video and then its catalog cleanly
	/// for a viewer at the relay, rather than cutting them, and the studio
	/// runs on off air, where a replay of the program has nothing to copy and
	/// says so. Going live again announces the program anew.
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
		assert!(engine.program_targets().is_ok(), "the program has a past on air");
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
		let refused = engine
			.program_targets()
			.err()
			.expect("off air, the program has no past");
		assert!(format!("{refused:#}").contains("on air"), "{refused:#}");
		assert!(engine.end_stream().await.is_err(), "nothing is on air to end");

		// The show's client outlives the stream: the next one dials from it.
		let destination = Destination {
			relays: vec![show],
			broadcast: "studio".into(),
			on_demand: false,
		};
		engine.go_live(destination).await.expect("the studio goes live again");
		let (_, _, again) = routed(&routes, "studio").await;
		assert!(!again.video.renditions.is_empty(), "the program is announced anew");
		engine.stop();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
		let failed = engine.stats.error();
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
		};
		let refused = kio::clock::timeout(TIMEOUT, engine.go_live(destination))
			.await
			.expect("going live gives up in time")
			.expect_err("nothing answers");
		assert!(format!("{refused:#}").contains("127.0.0.1:9"), "{refused:#}");
		assert_eq!(engine.on_air(), OnAir::Off);
		engine.stop();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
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
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
	}

	/// A guest whose camera comes online in the room takes the next tile of
	/// the scene on program once the show says guests appear on their own, as
	/// an edit the host can undo, which a reconnect leaves undone; before
	/// that, for their screen, once the host removed them, and while four
	/// guests there fill the tiles, they wait under Add.
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a GPU device; run by just render-sw"]
	async fn a_guest_appears_in_the_next_tile_once_the_show_says_so() {
		use crate::guests::{Joining, Room, tests};

		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let mut loaded = red_canvas();
		let scene = loaded.collection.scenes[0].name.clone();
		let main = &mut loaded.collection.scenes[0].items[0];
		main.slot = Some(moq_scene::Slot::Main);
		main.rect = moq_scene::Rect::default();
		let engine = start(gpu, Vec::new(), dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");
		let connect = url::Url::parse("https://relay.example/show").unwrap();
		let page = url::Url::parse("https://studio.example/join/").unwrap();
		let key = tests::key("show/guests", &[""], &[""]);
		let room = Room::new(&connect, "guests", key, page, tests::EXPIRY).unwrap();
		engine.join(Some(Joining::offline(room))).unwrap();
		let items = |engine: &Engine| -> Vec<(String, Option<moq_scene::Slot>)> {
			let state = engine.state.lock().unwrap();
			let items = &state.collection().scene(&scene).unwrap().items;
			items.iter().map(|item| (item.source.clone(), item.slot)).collect()
		};
		let joined = |name: &'static str| {
			let engine = engine.clone();
			kio::clock::timeout(TIMEOUT, async move {
				while !engine.state.lock().unwrap().collection().sources.contains_key(name) {
					kio::clock::sleep(Duration::from_millis(10)).await;
				}
			})
		};

		let _bob = engine
			.subscribe
			.route("guests/bob/camera.hang", Default::default())
			.unwrap();
		joined("bob").await.expect("bob joins");
		assert_eq!(
			items(&engine),
			[("red".into(), Some(moq_scene::Slot::Main))],
			"bob waits under Add"
		);

		engine.set_guests_appear(true);
		let _screen = engine
			.subscribe
			.route("guests/alice/screen.hang", Default::default())
			.unwrap();
		joined("alice screen").await.expect("alice's screen joins");
		let _camera = engine
			.subscribe
			.route("guests/alice/camera.hang", Default::default())
			.unwrap();
		kio::clock::timeout(TIMEOUT, async {
			while items(&engine).len() < 2 {
				kio::clock::sleep(Duration::from_millis(10)).await;
			}
		})
		.await
		.expect("alice appears");
		let tiled = [
			("red".into(), Some(moq_scene::Slot::Main)),
			("alice".into(), Some(moq_scene::Slot::Tile)),
		];
		assert_eq!(items(&engine), tiled, "alice's camera alone, in a tile");
		let undone = engine.state.lock().unwrap().undo().unwrap();
		assert_eq!(undone, Some(format!("`alice` joins `{scene}`")));
		assert_eq!(items(&engine).len(), 1, "an undo takes her out");
		assert!(
			engine.state.lock().unwrap().collection().sources.contains_key("alice"),
			"and leaves her under Add"
		);

		// Removed from scenes, a guest whose link still works waits under Add.
		engine.room().unwrap().stop_renewing("carol").unwrap();
		let _carol = engine
			.subscribe
			.route("guests/carol/camera.hang", Default::default())
			.unwrap();
		joined("carol").await.expect("carol joins");
		assert_eq!(items(&engine).len(), 1, "a removed guest takes no tile");

		let shown = |name: &'static str| {
			let engine = engine.clone();
			kio::clock::timeout(TIMEOUT, async move {
				while !items(&engine).iter().any(|(source, _)| source == name) {
					kio::clock::sleep(Duration::from_millis(10)).await;
				}
			})
		};
		let offline = |name: &'static str| {
			let engine = engine.clone();
			kio::clock::timeout(TIMEOUT, async move {
				while engine.room().unwrap().participants()[name].camera {
					kio::clock::sleep(Duration::from_millis(10)).await;
				}
			})
		};
		// The host took her off, so rejoining leaves her under Add.
		drop(_camera);
		offline("alice").await.expect("alice leaves");
		let _camera = engine
			.subscribe
			.route("guests/alice/camera.hang", Default::default())
			.unwrap();
		kio::clock::timeout(TIMEOUT, async {
			while !engine.room().unwrap().participants()["alice"].camera {
				kio::clock::sleep(Duration::from_millis(10)).await;
			}
		})
		.await
		.expect("alice is back");
		assert_eq!(items(&engine).len(), 1, "an undone appearance stays undone");

		// Four guests there fill the tiles; one leaving frees a place, which
		// the next takes in his tile, so his coming back makes no fifth.
		let mut cameras = Vec::new();
		for name in ["dave", "erin", "frank", "ivy"] {
			let path = format!("guests/{name}/camera.hang");
			cameras.push(engine.subscribe.route(path, Default::default()).unwrap());
			shown(name).await.expect("a guest appears");
		}
		let _gus = engine
			.subscribe
			.route("guests/gus/camera.hang", Default::default())
			.unwrap();
		joined("gus").await.expect("gus joins");
		assert!(
			!items(&engine).iter().any(|(source, _)| source == "gus"),
			"a fifth waits"
		);
		// A mix of the host's own holding dave keeps him once his tile goes.
		{
			let mut state = engine.state.lock().unwrap();
			assert!(
				state
					.collection()
					.heard(moq_scene::AudioScene::DEFAULT)
					.contains("dave"),
				"dave is heard on program"
			);
			let mut scenes = state.collection().audio_scenes.clone();
			let mut headphones = moq_scene::AudioScene::new("Headphones");
			headphones.sounds.insert("dave".into());
			scenes.push(headphones);
			let mut draft = state.collection().draft("Headphones");
			draft.set_audio_scenes(scenes).unwrap();
			// And the host hid dave's tile, which the next guest takes shown.
			let scene = state.collection().scenes[0].name.clone();
			let at = (state.collection().scenes[0].items.iter())
				.position(|item| item.source == "dave")
				.unwrap();
			let hidden = moq_scene::Item {
				visible: false,
				..state.collection().scenes[0].items[at].clone()
			};
			draft.set_item(&moq_scene::Layer::scene(&scene), at, hidden).unwrap();
			state.commit(draft, None).unwrap();
		}
		drop(cameras.remove(0));
		offline("dave").await.expect("dave leaves");
		let shifts = engine.state.lock().unwrap().shifts.0;
		let _hal = engine
			.subscribe
			.route("guests/hal/camera.hang", Default::default())
			.unwrap();
		shown("hal").await.expect("hal takes the place dave left");
		{
			let state = engine.state.lock().unwrap();
			let shifted = state.shifts.1.get(&scene).is_some_and(|at| *at > shifts);
			assert!(
				shifted,
				"hal's appearance shifted the scene, so the UI lets go of a layer there"
			);
			let hal = state.collection().scenes[0]
				.items
				.iter()
				.find(|item| item.source == "hal");
			assert!(
				hal.is_some_and(|hal| hal.visible && hal.auto),
				"shown, in a tile of his own"
			);
		}
		assert!(
			!items(&engine).iter().any(|(source, _)| source == "dave"),
			"in dave's tile"
		);
		{
			let state = engine.state.lock().unwrap();
			let heard = |audio: &str| state.collection().heard(audio).contains("dave");
			assert!(!heard(moq_scene::AudioScene::DEFAULT), "nor is he heard on program");
			assert!(heard("Headphones"), "but still in the host's own mix");
		}
		let _dave = engine
			.subscribe
			.route("guests/dave/camera.hang", Default::default())
			.unwrap();
		kio::clock::timeout(TIMEOUT, async {
			while !engine.room().unwrap().participants()["dave"].camera {
				kio::clock::sleep(Duration::from_millis(10)).await;
			}
		})
		.await
		.expect("dave is back");
		let guests = items(&engine)
			.iter()
			.filter(|(_, slot)| *slot == Some(moq_scene::Slot::Tile))
			.count();
		assert_eq!(guests, 4, "dave back waits under Add, the tiles full");

		engine.stop();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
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
				stream
					.save(&stream.saved().clone(), saved, &[], &engine.recorder)
					.unwrap();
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

		engine.stop();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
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
			stream
				.save(&stream.saved().clone(), relay(9), &[], &recording.recorder)
				.unwrap();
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
			stream
				.save(&stream.saved().clone(), relay(10), &[], &recording.recorder)
				.unwrap();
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
		engine.stop();
		kio::clock::timeout(TIMEOUT, engine.close())
			.await
			.expect("the studio closes");
	}

	/// Closing the sessions as ending the stream does delivers the tail of every finished
	/// track before the relay session goes: a subscriber at the relay reads
	/// each track's last group whole and then its end, and the broadcast is
	/// withdrawn. Each last group is still on its way as the close starts, so
	/// dropping the session instead cuts it.
	#[tokio::test(start_paused = true)]
	async fn closing_delivers_every_tail() {
		use moq_net::announce::Event;

		/// The last group's frames, each padded to this many bytes.
		const FRAMES: usize = 10;
		const PADDING: usize = 50_000;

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
			track.append_group(head).unwrap().finish().unwrap();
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
			group.finish().unwrap();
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

	/// Each virtual camera reaches an app that opens PipeWire cameras: the
	/// program's as the picture the studio composed, and a published scene's,
	/// beside it, as that scene at its own size, each named after what it
	/// shows. Each follows what it shows to a new size, and a scene's turns
	/// off once the scene is no longer published.
	#[cfg(all(target_os = "linux", feature = "pipewire"))]
	#[tokio::test(flavor = "multi_thread")]
	#[ignore = "needs a PipeWire session and a Vulkan device; run by just render-sw"]
	async fn the_virtual_camera_reaches_a_pipewire_app() {
		/// Open the camera of the program, or of `scene`, the way an app opens
		/// a PipeWire camera, and wait for the `color` picture the studio
		/// composes at `size`.
		async fn shows(
			engine: &Engine,
			scene: Option<&str>,
			size: moq_video::Size,
			color: [u8; 3],
		) -> moq_video::capture::Stream {
			let id = engine.state.lock().unwrap().camera(scene).expect("a camera").id;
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
			let status = engine.state.lock().unwrap().camera(scene).expect("a camera");
			assert!(status.reading, "the camera does not know an app reads it");
			assert!(status.sent > 0);
			assert_eq!(status.error, None);
			stream
		}

		/// Wait until the camera of the program, or of `scene`, shows `canvas`.
		async fn reopened(engine: &Engine, scene: Option<&str>, canvas: moq_scene::Canvas) {
			kio::clock::timeout(TIMEOUT, async {
				while engine.state.lock().unwrap().camera(scene).expect("a camera").canvas != canvas {
					kio::clock::sleep(Duration::from_millis(100)).await;
				}
			})
			.await
			.expect("the camera reopens at the new size");
		}

		/// Make the scene `tall` `size`, published or not.
		fn set_tall(engine: &Engine, size: moq_scene::Size, published: bool) {
			let mut state = engine.state.lock().unwrap();
			let scene = state.collection().scenes[1].clone();
			let mut draft = state.collection().draft("Change the scene");
			let scene = moq_scene::Scene {
				size: Some(size),
				published,
				..scene
			};
			draft.set_scene(1, scene).unwrap();
			state.commit(draft, None).unwrap();
		}

		const RED: [u8; 3] = [255, 0, 0];
		const BLUE: [u8; 3] = [0, 0, 255];
		let dir = tempfile::tempdir().unwrap();
		let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
		let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
		let mut loaded = red_canvas();
		let blue = moq_scene::Source::Color {
			color: moq_scene::Rgba([0, 0, 255, 255]),
		};
		loaded.collection.sources.insert("blue".into(), blue);
		let fill = moq_scene::Rect {
			x: 0.0,
			y: 0.0,
			width: 360.0,
			height: 360.0,
		};
		let tall = moq_scene::Size {
			width: 180,
			height: 320,
		};
		loaded.collection.scenes.push(moq_scene::Scene {
			size: Some(tall),
			published: true,
			items: vec![moq_scene::Item::new("blue", fill)],
			..moq_scene::Scene::new("tall")
		});
		let engine = start(gpu, Vec::new(), dir.path(), autosave, loaded)
			.await
			.expect("the studio starts");
		engine.set_camera(None, true).expect("the camera turns on");
		engine
			.set_camera(Some("tall"), true)
			.expect("the scene's camera turns on");
		for (scene, id) in [
			(None, "pipewire:moq-studio"),
			(Some("tall"), "pipewire:moq-studio-tall"),
		] {
			// The `vcam` thread opens the backend.
			let status = kio::clock::timeout(TIMEOUT, async {
				loop {
					let status = engine.state.lock().unwrap().camera(scene).expect("a camera");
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
			assert_eq!(status.id, id);
			assert!(!status.reading, "nothing reads the camera yet");
		}

		// Both at once, each showing its own picture.
		let program = shows(&engine, None, moq_video::Size::new(640, 360), RED).await;
		let scene = shows(&engine, Some("tall"), moq_video::Size::new(180, 320), BLUE).await;
		drop((program, scene));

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
		reopened(&engine, None, canvas).await;
		drop(shows(&engine, None, moq_video::Size::new(320, 180), RED).await);

		let square = moq_scene::Size {
			width: 320,
			height: 320,
		};
		set_tall(&engine, square, true);
		let canvas = moq_scene::Canvas {
			width: 320,
			height: 320,
			framerate: 30,
		};
		reopened(&engine, Some("tall"), canvas).await;
		drop(shows(&engine, Some("tall"), moq_video::Size::new(320, 320), BLUE).await);

		set_tall(&engine, square, false);
		kio::clock::timeout(TIMEOUT, async {
			while engine.state.lock().unwrap().camera(Some("tall")).is_some() {
				kio::clock::sleep(Duration::from_millis(100)).await;
			}
		})
		.await
		.expect("the scene's camera turns off once it is not published");
		assert!(
			engine.set_camera(Some("tall"), true).is_err(),
			"the scene is not published"
		);
		assert!(
			engine.state.lock().unwrap().camera(None).is_some(),
			"the program's stays on"
		);

		engine.set_camera(None, false).expect("the camera turns off");
		assert_eq!(engine.state.lock().unwrap().cameras().count(), 0);
		engine.stop();
	}
}
