//! Draw scenes on the GPU: an off-air stage, a program and the transition between
//! scenes on it, each scene an output reads on its own, and a thumbnail of
//! each scene or source the UI shows.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use kio::clock::Instant;
use moq_video::render::Renderer;

use crate::Error;
use crate::collection::{
	Canvas, Collection, Crop, Direction, Filter, Id, Item, LayerId, Rect, SceneId, Source, Transition,
};
use crate::effect::{self, Effects, Frame, Picture, Prepared};
use crate::format::Format;
use crate::source::{self, Sources};

/// The format of every canvas texture: gamma-encoded RGBA, what
/// `moq_video::render` produces and what its exporter hands an encoder.
pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PreparedKey {
	item: Id,
	layout_gen: u64,
	source_gen: u64,
	format: Format,
	width: u32,
	height: u32,
}

/// Draws a [`Collection`]'s scenes: one texture for the scene off air, one
/// for the program, which a [`Transition`] takes from one scene to another,
/// and one for a scene recorded on its own.
///
/// The textures are plain [`wgpu::Texture`]s on the caller's device, so a UI
/// shows them without a copy and an encoder reads them from the same memory.
/// [`render`](Self::render) redraws them from the newest picture each source
/// has, so a source that stalls repeats its last picture rather than holding
/// up the canvas. Each source's picture is uploaded once however many scenes
/// show it.
///
/// Pixels are blended in the gamma-encoded space sources arrive in, as a
/// broadcast switcher and CSS do, so a 50% fade is a 50% mix of the stored
/// values.
///
/// Everything is drawn on the clock [`render`](Self::render) is given, so
/// every output drawn from the program, such as the encoder and a recording,
/// sees the same frame of a transition.
///
/// A scene a [`Source::Scene`] draws is drawn first into a
/// texture of its own that is transparent where it draws nothing, once per
/// render however many items show it, and only while one that is drawn does.
///
/// A [`Thumbnail`] is drawn only while [`set_thumbnails`](Self::set_thumbnails)
/// names it, into a texture of its own as large as its [`Detail`] asks,
/// redrawn as often as it asks on the program clock, each on a render of its
/// own so a strip of them spreads its cost. A scene on program is sampled
/// from [`program`](Self::program), the off-air one from the off-air stage while
/// it is drawn, and one drawn for an output from that output's texture,
/// rather than drawn again. Thumbnails reach nothing else, and open no
/// source: one shows what the collection's sources already deliver.
pub struct Compositor {
	device: wgpu::Device,
	queue: wgpu::Queue,
	effects: Effects,

	/// The landscape picture, or the only one.
	view: View,
	/// The portrait picture, while the show goes out in portrait: the same
	/// scenes on program and off air, through the same transition, each
	/// layer at its portrait place.
	portrait: Option<View>,
	/// The scene open for editing off air, if any.
	off_air: Option<SceneId>,
	/// The scenes drawn on their own for outputs.
	outputs: BTreeMap<SceneId, Output>,

	layers: HashMap<String, Layer>,
	/// The thumbnails shown, by what they show.
	thumbnails: BTreeMap<Thumbnail, Thumb>,
	/// How many renders have run, which picks the thumbnails each draws.
	renders: u64,
	/// How many thumbnails have been named, which spreads a strip named at
	/// once over the renders between redraws.
	named: u64,
	program_scene: Option<SceneId>,
	/// When the program scene went on program.
	program_start: Option<Instant>,
	/// How long the program scene had been on program as of the last render.
	program_shown: Duration,
	switch: Option<Switch>,
	generation: u64,
	layout_gen: u64,
	layout_revision: Option<u64>,
	last_layout_revision: Option<u64>,
	layout_snapshot: Option<Collection>,
	prepared: HashMap<PreparedKey, effect::Cached>,
	/// Full-canvas targets used only while a preview or transition is active.
	transient: Vec<Target>,
	#[cfg(test)]
	layout_clones: u64,
}

/// One picture the show goes out in, as of the last render: its program, its
/// preview, and the scenes they draw.
struct View {
	program: Program,
	/// The scene off air under the top layer.
	preview: Option<Target>,
	/// The textures scenes drawn through scene sources are drawn into, by
	/// scene: as many as the last render drew it at different moments,
	/// reused by the next.
	nested: HashMap<SceneId, Vec<Target>>,
}

impl View {
	fn new(device: &wgpu::Device, effects: &Effects, canvas: Canvas) -> Self {
		Self {
			program: Program::new(device, effects, canvas),
			preview: None,
			nested: HashMap::new(),
		}
	}

	/// Draw at `canvas` from the next render on: a program of a new size
	/// gets new textures of that size, blank until drawn.
	fn fit(&mut self, device: &wgpu::Device, effects: &Effects, canvas: Canvas) {
		if self.program.canvas.size() == canvas.size() {
			self.program.canvas = canvas;
		} else {
			self.program = Program::new(device, effects, canvas);
		}
		if let Some(preview) = &mut self.preview {
			if preview.canvas.size() == canvas.size() {
				preview.canvas = canvas;
			} else {
				self.preview = None;
			}
		}
	}
}

/// The program and the scenes a transition draws whole on its way, as of the
/// last [`render`](Compositor::render).
struct Program {
	canvas: Canvas,
	program: Target,
	/// The scene coming in, drawn whole so it fades, slides, or is uncovered
	/// as one picture rather than item by item.
	incoming: Option<Target>,
	/// The scene going out, drawn whole to slide it off the canvas.
	outgoing: Option<Target>,
}

impl Program {
	fn new(device: &wgpu::Device, effects: &Effects, canvas: Canvas) -> Self {
		Self {
			canvas,
			program: Target::sized(
				device,
				effects,
				canvas,
				(canvas.width, canvas.height),
				"moq-scene program",
				crate::scale::view_formats(device),
			),
			incoming: None,
			outgoing: None,
		}
	}

	fn transition_targets(
		&mut self,
		device: &wgpu::Device,
		effects: &Effects,
		pool: &mut Vec<Target>,
		transition: &Transition,
	) {
		if self.incoming.is_none() {
			self.incoming = Some(take_transient(pool, device, effects, self.canvas, "moq-scene incoming"));
		}
		if matches!(transition, Transition::Slide { .. }) && self.outgoing.is_none() {
			self.outgoing = Some(take_transient(pool, device, effects, self.canvas, "moq-scene outgoing"));
		}
	}

	fn release_transient(&mut self, pool: &mut Vec<Target>) {
		if let Some(target) = self.incoming.take() {
			pool.push(target);
		}
		if let Some(target) = self.outgoing.take() {
			pool.push(target);
		}
	}
}

/// A scene an output reads on its own,
/// as of the last [`render`](Compositor::render).
pub struct Output {
	/// What it was last drawn into, at its size then.
	target: Option<Target>,
	/// When it went on, or `None` until the
	/// next render, which starts it.
	start: Option<Instant>,
	/// Whether the next render draws it.
	draw: bool,
	/// Whether the last render drew it.
	drawn: bool,
}

impl Output {
	/// The scene as the last render drew it, or `None` if it did not. Created
	/// with `COPY_SRC | TEXTURE_BINDING`, what
	/// `moq_video::render::export::Exporter::copy` takes to hand it to an
	/// encoder.
	pub fn texture(&self) -> Option<&wgpu::Texture> {
		self.target
			.as_ref()
			.filter(|_| self.drawn)
			.map(|target| &target.texture)
	}

	/// The revision of the scene texture the last render drew for this output.
	pub fn revision(&self) -> Option<u64> {
		self.target
			.as_ref()
			.filter(|_| self.drawn)
			.map(|target| target.revision)
	}

	/// The canvas the last render drew it at, or `None` if it did not.
	pub fn canvas(&self) -> Option<Canvas> {
		self.target.as_ref().filter(|_| self.drawn).map(|target| target.canvas)
	}
}

/// How large a thumbnail is drawn, and how often.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Detail {
	/// Its longest side, in pixels, at most what it shows.
	pub side: u32,
	/// How many times a second it is redrawn, at most: the program's frame
	/// rate or more redraws it every render.
	pub rate: u32,
}

impl Default for Detail {
	/// A scene pad's picture at twice its size, for a HiDPI screen, redrawn
	/// five times a second.
	fn default() -> Self {
		Self { side: 256, rate: 5 }
	}
}

impl Detail {
	/// The larger of each of `self` and `other`, for a thumbnail shown twice.
	pub fn max(self, other: Self) -> Self {
		Self {
			side: self.side.max(other.side),
			rate: self.rate.max(other.rate),
		}
	}
}

/// A small live picture the UI shows, by what it shows.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Thumbnail {
	/// This scene, at its own shape.
	Scene(SceneId),
	/// The source called this: its newest picture through its own crop and
	/// filters, or what a scene source shows.
	Source(String),
	/// This scene as the portrait picture shows it, while the show goes out
	/// in portrait.
	Portrait(SceneId),
}

/// A thumbnail named by [`Compositor::set_thumbnails`].
struct Thumb {
	detail: Detail,
	/// What it was last drawn into, or `None` until it is, or while it shows
	/// nothing.
	target: Option<Target>,
	/// When it was named, or `None` until
	/// the next render, which starts it.
	start: Option<Instant>,
	/// Drawn on the renders whose count plus this divides by the period.
	phase: u64,
	/// Whether a render has drawn it yet, which the first does.
	drawn: bool,
	/// Whether this render draws it.
	due: bool,
}

/// What a thumbnail shows this render.
enum Shows<'a> {
	/// This scene, drawn on its own.
	Scene(SceneId),
	/// The program, sampled.
	Program,
	/// The off-air stage, showing the scene, sampled.
	OffAir,
	/// The output reading this scene, sampled.
	Output(SceneId),
	/// The source called this.
	Source(&'a str),
	Nothing,
}

/// A transition under way from `from` to the program scene.
struct Switch {
	from: Option<SceneId>,
	/// When `from` went on program.
	from_start: Instant,
	start: Instant,
	transition: Transition,
}

/// A texture drawn into at a canvas's coordinates, and bound to sample:
/// canvas-sized, or smaller for a thumbnail.
#[derive(Clone)]
pub(crate) struct Target {
	/// The canvas drawn, at the program's frame rate.
	pub canvas: Canvas,
	pub texture: wgpu::Texture,
	pub picture: Picture,
	draw_gen: Option<u64>,
	/// The compositor revision that last wrote this target.
	revision: u64,
}

/// One source's newest picture on the GPU.
struct Layer {
	/// What the picture came from. An edited source starts a new layer, so it
	/// never shows the old source's last picture.
	source: Source,
	/// Converts video frames, created on the first one.
	renderer: Option<Renderer>,
	/// The newest picture drawn, if one has arrived since the last clear.
	picture: Option<Picture>,
	bound: Vec<(wgpu::Texture, Picture)>,
	bound_popup: Vec<(wgpu::Texture, Picture)>,
	content_gen: u64,
	/// Why the newest picture failed to draw, logged when it first does.
	error: Option<String>,
}

impl Compositor {
	/// A compositor drawing a program of `canvas` on `device`, and every
	/// scene at the program's size.
	///
	/// Fails if the canvas is invalid or the device cannot hold a texture that
	/// large.
	pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, canvas: Canvas) -> Result<Self, Error> {
		fits(device, canvas)?;

		let effects = Effects::new(device, queue);
		Ok(Self {
			view: View::new(device, &effects, canvas),
			portrait: None,
			off_air: None,
			outputs: BTreeMap::new(),
			device: device.clone(),
			queue: queue.clone(),
			effects,
			layers: HashMap::new(),
			thumbnails: BTreeMap::new(),
			renders: 0,
			named: 0,
			program_scene: None,
			program_start: None,
			program_shown: Duration::ZERO,
			switch: None,
			generation: 0,
			layout_gen: 0,
			layout_revision: None,
			last_layout_revision: None,
			layout_snapshot: None,
			prepared: HashMap::new(),
			transient: Vec::new(),
			#[cfg(test)]
			layout_clones: 0,
		})
	}

	/// The program's canvas.
	pub fn canvas(&self) -> Canvas {
		self.view.program.canvas
	}

	/// Draw `collection` on its canvas from the next
	/// [`render`](Self::render) on. A program of a new size gets new textures
	/// of that size, blank until drawn. A transition under way carries on.
	///
	/// Fails, changing nothing, if a canvas is invalid or the device cannot
	/// hold a texture that large.
	pub fn fit(&mut self, collection: &Collection) -> Result<(), Error> {
		let program = collection.canvas;
		let portrait = collection.portrait_canvas();
		fits(&self.device, program)?;
		if let Some(canvas) = portrait {
			fits(&self.device, canvas)?;
		}
		self.view.fit(&self.device, &self.effects, program);
		self.portrait = match (portrait, self.portrait.take()) {
			(None, _) => None,
			(Some(canvas), Some(mut view)) => {
				view.fit(&self.device, &self.effects, canvas);
				Some(view)
			}
			(Some(canvas), None) => Some(View::new(&self.device, &self.effects, canvas)),
		};
		// A resize strands targets from the old canvas size, so do not keep
		// them in the transient pool.
		self.transient.clear();
		self.generation = self.generation.wrapping_add(1);
		self.prepared.clear();
		Ok(())
	}

	/// Tell the compositor that the collection's visual layout has advanced.
	/// Studio supplies its edit revision so a render does not clone the full
	/// collection just to discover that nothing changed.
	pub fn set_layout_revision(&mut self, revision: u64) {
		self.layout_revision = Some(revision);
	}

	/// The scene off air under the top layer, as of the last [`render`](Self::render).
	pub fn preview(&self) -> Option<&wgpu::Texture> {
		self.view.preview.as_ref().map(|target| &target.texture)
	}

	/// The canvas the preview was last drawn at.
	pub fn preview_canvas(&self) -> Option<Canvas> {
		self.view.preview.as_ref().map(|target| target.canvas)
	}

	/// The scene off air as the portrait picture shows it, as
	/// [`preview`](Self::preview) is, with the canvas it was last drawn at,
	/// while the show goes out in portrait.
	pub fn portrait_preview(&self) -> Option<(&wgpu::Texture, Canvas)> {
		let view = self.portrait.as_ref()?;
		let preview = view.preview.as_ref()?;
		Some((&preview.texture, preview.canvas))
	}

	/// The program, as of the last [`render`](Self::render). Created with
	/// `COPY_SRC | TEXTURE_BINDING`, what
	/// `moq_video::render::export::Exporter::copy` takes to hand it to an
	/// encoder. Also usable directly by [`crate::Scaler`].
	pub fn program(&self) -> &wgpu::Texture {
		&self.view.program.program.texture
	}

	/// The portrait picture as viewers see it, as of the last
	/// [`render`](Self::render), with its canvas, while the show goes out in
	/// portrait, with each layer at its portrait place.
	/// Created as the program is.
	pub fn portrait(&self) -> Option<(&wgpu::Texture, Canvas)> {
		let view = self.portrait.as_ref()?;
		Some((&view.program.program.texture, view.program.canvas))
	}

	/// How long the program scene had been on program as of the last
	/// [`render`](Self::render).
	pub fn program_since(&self) -> Duration {
		self.program_shown
	}

	/// The content revision of the last rendered frame.
	pub fn generation(&self) -> u64 {
		self.generation
	}

	/// The revision of the landscape program texture.
	pub fn program_revision(&self) -> u64 {
		self.view.program.program.revision
	}

	/// The revision of the portrait program texture, if it exists.
	pub fn portrait_revision(&self) -> Option<u64> {
		self.portrait.as_ref().map(|view| view.program.program.revision)
	}

	/// Keep the scenes `outputs` names as outputs from now on, each with
	/// whether the next [`render`](Self::render) draws it, as it does while an
	/// output reads it. An output left out is forgotten.
	pub fn set_outputs(&mut self, outputs: BTreeMap<SceneId, bool>) {
		let changed = outputs.len() != self.outputs.len()
			|| outputs
				.iter()
				.any(|(scene, draw)| self.outputs.get(scene).is_none_or(|output| output.draw != *draw));
		if !changed {
			return;
		}
		let mut kept = BTreeMap::new();
		for (scene, draw) in outputs {
			let output = self.outputs.remove(&scene).unwrap_or(Output {
				target: None,
				start: None,
				draw,
				drawn: false,
			});
			kept.insert(scene, Output { draw, ..output });
		}
		self.outputs = kept;
		self.generation = self.generation.wrapping_add(1);
		self.prepared.clear();
	}

	/// The output reading `scene`, as of the last [`render`](Self::render), or
	/// `None` if it is not one.
	pub fn output(&self, scene: SceneId) -> Option<&Output> {
		self.outputs.get(&scene)
	}

	/// Draw a thumbnail of each of `shown` at its detail from now on, and
	/// forget the rest, so one named again starts over. One named twice takes
	/// the larger of each. Call it with what the UI shows, as
	/// the off-air stage is: a thumbnail no one shows
	/// costs nothing.
	pub fn set_thumbnails(&mut self, shown: impl IntoIterator<Item = (Thumbnail, Detail)>) {
		let mut details: BTreeMap<Thumbnail, Detail> = BTreeMap::new();
		for (thumbnail, detail) in shown {
			let merged = details.entry(thumbnail).or_insert(detail);
			*merged = merged.max(detail);
		}
		let changed = details.len() != self.thumbnails.len()
			|| details.iter().any(|(thumbnail, detail)| {
				self.thumbnails
					.get(thumbnail)
					.is_none_or(|thumb| thumb.detail != *detail)
			});
		if !changed {
			return;
		}
		let mut kept = BTreeMap::new();
		for (thumbnail, detail) in details {
			let thumb = match self.thumbnails.remove(&thumbnail) {
				// A new size is drawn on the next render, not its next turn.
				Some(thumb) => Thumb {
					drawn: thumb.drawn && thumb.detail.side == detail.side,
					detail,
					..thumb
				},
				None => {
					self.named += 1;
					Thumb {
						detail,
						target: None,
						start: None,
						phase: self.named,
						drawn: false,
						due: false,
					}
				}
			};
			kept.insert(thumbnail, thumb);
		}
		self.thumbnails = kept;
		self.generation = self.generation.wrapping_add(1);
		self.prepared.clear();
	}

	/// The texture `thumbnail` was last drawn into: `None` until a render
	/// draws it, and while it shows nothing, such as a source with no picture
	/// yet. Premultiplied, transparent where a source's picture is.
	pub fn thumbnail(&self, thumbnail: &Thumbnail) -> Option<&wgpu::Texture> {
		let target = self.thumbnails.get(thumbnail)?.target.as_ref()?;
		Some(&target.texture)
	}

	/// The scene open off air. A successful [cut](Self::cut) or
	/// [transition](Self::transition) closes it.
	pub fn off_air(&self) -> Option<SceneId> {
		self.off_air
	}

	/// The scene on program, or the one a transition brings in.
	pub fn program_scene(&self) -> Option<SceneId> {
		self.program_scene
	}

	/// Why `source`'s newest picture could not be drawn, until one is.
	pub fn error(&self, source: &str) -> Option<&str> {
		self.layers.get(source)?.error.as_deref()
	}

	/// The width and height in pixels of `source`'s newest picture once one is
	/// drawn.
	pub fn picture_size(&self, source: &str) -> Option<(u32, u32)> {
		let picture = self.layers.get(source)?.picture.as_ref()?;
		Some(picture.size())
	}

	/// Whether a transition is under way.
	pub fn transitioning(&self) -> bool {
		self.switch.is_some()
	}

	/// The scenes program draws: the one on program, and the one a transition
	/// under way leaves.
	pub fn on_air(&self) -> impl Iterator<Item = SceneId> + use<> {
		let leaving = self.switch.as_ref().and_then(|switch| switch.from);
		self.program_scene.into_iter().chain(leaving)
	}

	/// The scenes drawn this render: those the program draws, and each output
	/// drawn, each once.
	pub fn live(&self) -> impl Iterator<Item = SceneId> {
		let outputs = self.outputs.iter().filter(|(_, output)| output.draw);
		let outputs = outputs.map(|(scene, _)| *scene);
		let outputs = outputs.filter(|scene| self.on_air().all(|on| on != *scene));
		self.on_air().chain(outputs)
	}

	/// Open `scene` off air. Passing `None` or the scene on program closes
	/// the stage. A scene absent from `collection` leaves it unchanged.
	pub fn set_off_air(&mut self, collection: &Collection, scene: Option<SceneId>) -> Result<(), Error> {
		Self::can_take(collection, scene)?;
		let off_air = scene.filter(|scene| self.program_scene != Some(*scene));
		if self.off_air != off_air {
			self.off_air = off_air;
			self.generation = self.generation.wrapping_add(1);
			self.prepared.clear();
		}
		Ok(())
	}

	/// Drop each scene `collection` does not have from off air, program, a
	/// transition under way, and the outputs, such as one an edit removed.
	pub fn retain(&mut self, collection: &Collection) {
		let gone = |scene: &mut SceneId| collection.scene_by_id(*scene).is_none();
		let program = self.program_scene;
		self.off_air.take_if(|scene| gone(scene) || Some(*scene) == program);
		self.program_scene.take_if(gone);
		if let Some(switch) = &mut self.switch {
			switch.from.take_if(gone);
		}
		self.outputs.retain(|scene, _| collection.scene_by_id(*scene).is_some());
		self.generation = self.generation.wrapping_add(1);
		self.prepared.clear();
	}

	/// Put `scene` on program at once, ending any transition and closing the off-air stage.
	///
	/// Refused, changing nothing, unless `scene` can go on program
	/// in `collection`, as [`Collection::takes`] says.
	pub fn cut(&mut self, collection: &Collection, scene: Option<SceneId>) -> Result<(), Error> {
		Self::can_take(collection, scene)?;
		self.end_transition();
		self.program_scene = scene;
		self.off_air = None;
		self.program_start = None;
		self.generation = self.generation.wrapping_add(1);
		self.prepared.clear();
		Ok(())
	}

	/// End the transition under way at once, leaving the scene on program as it is.
	pub fn end_transition(&mut self) {
		if self.switch.take().is_some() {
			self.generation = self.generation.wrapping_add(1);
			self.prepared.clear();
		}
	}

	/// Refuse to take a scene to program that cannot go there.
	fn can_take(collection: &Collection, scene: Option<SceneId>) -> Result<(), Error> {
		match scene {
			Some(scene) => collection.takes(scene),
			None => Ok(()),
		}
	}

	/// Take `scene` to program by `transition`, starting at `now` and closing the off-air stage.
	///
	/// A transition already under way lands on its scene first, so this one
	/// starts from what that one was heading to.
	///
	/// Refused, changing nothing, as [`cut`](Self::cut) is.
	pub fn transition(
		&mut self,
		collection: &Collection,
		scene: Option<SceneId>,
		transition: Transition,
		now: Instant,
	) -> Result<(), Error> {
		Self::can_take(collection, scene)?;
		let from = std::mem::replace(&mut self.program_scene, scene);
		self.off_air = None;
		let from_start = self.program_start.replace(now).unwrap_or(now);
		self.switch = (transition.duration() != Duration::ZERO).then_some(Switch {
			from,
			from_start,
			start: now,
			transition,
		});
		self.generation = self.generation.wrapping_add(1);
		self.prepared.clear();
		Ok(())
	}

	/// How far the transition under way has switched the scenes at `now`,
	/// from 0 to 1 and eased, ending one that is over.
	fn progress(&mut self, now: Instant) -> Option<f32> {
		let switch = self.switch.as_mut()?;
		let duration = switch.transition.duration();
		let elapsed = now.saturating_duration_since(switch.start);
		let linear = (elapsed.as_secs_f32() / duration.as_secs_f32()).min(1.0);
		let progress = (linear < 1.0).then(|| switch.transition.progress(linear));
		if progress.is_none() {
			self.switch = None;
		}
		progress
	}

	/// Draw the program, the off-air stage when one is open, and each
	/// output being read as of `now`, from the newest picture each of
	/// `sources` has, and the portrait picture's program and off-air stage too while
	/// the show goes out in portrait.
	///
	/// A source whose picture fails to draw keeps its last one and reports why
	/// through [`error`](Self::error); this fails only when a canvas itself
	/// cannot be drawn.
	pub fn render(&mut self, collection: &Collection, sources: &Sources, now: Instant) -> Result<(), Error> {
		if collection.canvas.size() != self.view.program.canvas.size() {
			return Err(Error::Invalid("the canvas changed since the compositor was fit".into()));
		}
		let turned = collection.portrait_canvas();
		if turned.map(|canvas| canvas.size()) != self.portrait.as_ref().map(|view| view.program.canvas.size()) {
			return Err(Error::Invalid(
				"the portrait picture changed since the compositor was fit".into(),
			));
		}
		let layout_changed = match self.layout_revision {
			Some(revision) => self.last_layout_revision != Some(revision),
			None => self.layout_snapshot.as_ref().is_none_or(|before| before != collection),
		};
		if layout_changed {
			if self.layout_revision.is_none() {
				#[cfg(test)]
				{
					self.layout_clones += 1;
				}
				self.layout_snapshot = Some(collection.clone());
			}
			self.last_layout_revision = self.layout_revision;
			self.layout_gen = self.layout_gen.wrapping_add(1);
			self.generation = self.generation.wrapping_add(1);
			self.prepared.clear();
		}

		let was_transitioning = self.switch.is_some();
		let progress = self.progress(now);
		if progress.is_some() {
			let before = self.generation;
			self.generation = self.generation.wrapping_add(1);
			self.mark_clean_targets(before, self.generation);
		}
		// `transition` closes the off-air stage before the transition starts.
		// Return its previews immediately instead of retaining them alongside
		// the transition's incoming and outgoing targets.
		if self.off_air.is_none() {
			if let Some(preview) = self.view.preview.take() {
				self.transient.push(preview);
			}
			if let Some(view) = &mut self.portrait
				&& let Some(preview) = view.preview.take()
			{
				self.transient.push(preview);
			}
		}
		if progress.is_none() {
			if was_transitioning {
				let before = self.generation;
				self.generation = self.generation.wrapping_add(1);
				self.mark_clean_targets(before, self.generation);
			}
			self.view.program.release_transient(&mut self.transient);
			if self.switch.is_none()
				&& let Some(view) = &mut self.portrait
			{
				view.program.release_transient(&mut self.transient);
			}
		}
		let program_start = *self.program_start.get_or_insert(now);
		for output in self.outputs.values_mut() {
			output.start.get_or_insert(now);
		}
		let framerate = self.view.program.canvas.framerate;
		for thumb in self.thumbnails.values_mut() {
			let period = u64::from((framerate / thumb.detail.rate.max(1)).max(1));
			thumb.due = !thumb.drawn || (self.renders + thumb.phase).is_multiple_of(period);
			thumb.drawn = true;
			thumb.start.get_or_insert(now);
		}
		self.renders += 1;
		let changed = self.update(collection, sources);
		if !changed.is_empty() {
			let advances = self.changed_output(collection, &changed);
			let before = self.generation;
			if advances {
				self.generation = self.generation.wrapping_add(1);
			}
			self.mark_changed(collection, &changed, advances, before);
		}
		let thumbnails = self.thumbnail_targets(collection, sources, now);

		let program_since = now.saturating_duration_since(program_start);
		self.program_shown = program_since;

		let off_air = self.off_air.map(|scene| On(Some(scene), Duration::ZERO));
		let program = On(self.program_scene, program_since);
		let switch = self.switch.as_ref().zip(progress).map(|(switch, progress)| {
			let from = On(switch.from, now.saturating_duration_since(switch.from_start));
			(switch, from, progress)
		});

		let program_canvas = self.view.program.canvas;
		let mut outputs = Vec::new();
		for (scene, output) in &mut self.outputs {
			output.drawn = output.draw;
			if !output.draw {
				continue;
			}
			let canvas = program_canvas;
			match &mut output.target {
				Some(target) => resize(target, &self.device, &self.effects, canvas, "moq-scene output"),
				None => output.target = Some(Target::new(&self.device, &self.effects, canvas, "moq-scene output")),
			}
			let since = now.saturating_duration_since(output.start.unwrap_or(now));
			outputs.push((On(Some(*scene), since), output.target.clone().expect("made above")));
		}

		let (landscape, portrait): (Vec<_>, Vec<_>) = thumbnails
			.into_iter()
			.partition(|(format, ..)| *format == Format::Landscape);
		let mut frame = self.effects.frame();
		let mut pass = Pass {
			device: &self.device,
			effects: &mut self.effects,
			layers: &self.layers,
			frame: &mut frame,
			off_air,
			program,
			switch,
			prepared_cache: &mut self.prepared,
			transient: &mut self.transient,
			format: Format::Landscape,
			generation: self.generation,
			layout_gen: self.layout_gen,
		};
		pass.draw(
			&mut self.view,
			collection,
			Format::Landscape,
			self.generation,
			&outputs,
			&strip(landscape),
		);
		for output in self.outputs.values_mut() {
			if output.draw
				&& let Some(target) = &mut output.target
			{
				if target.draw_gen != Some(self.generation) {
					target.revision = self.generation;
				}
				target.draw_gen = Some(self.generation);
			}
		}
		if let Some(view) = &mut self.portrait {
			pass.draw(
				view,
				collection,
				Format::Portrait,
				self.generation,
				&[],
				&strip(portrait),
			);
		}
		for thumb in self.thumbnails.values_mut() {
			if thumb.due
				&& let Some(target) = &mut thumb.target
			{
				if target.draw_gen != Some(self.generation) {
					target.revision = self.generation;
				}
				target.draw_gen = Some(self.generation);
			}
		}
		self.effects.submit(frame);
		self.retain_prepared(collection);
		if self.switch.is_none() && self.off_air.is_none() {
			self.transient.clear();
		}
		Ok(())
	}

	/// Keep prepared rasters only for visible items in the targets that are
	/// still active. A clean target need not redraw this tick, but its items
	/// remain reachable and can reuse their prepared effects when it becomes
	/// dirty again.
	fn retain_prepared(&mut self, collection: &Collection) {
		let active = self.active_items(collection);
		self.prepared.retain(|key, cached| {
			if !cached.valid() || key.layout_gen != self.layout_gen || !active.contains(&key.item) {
				return false;
			}
			let item = collection
				.top
				.iter()
				.chain(collection.scenes.iter().flat_map(|scene| scene.items.iter()))
				.find(|item| item.id == key.item);
			item.and_then(|item| self.layers.get(&item.source))
				.is_some_and(|layer| layer.content_gen == key.source_gen)
		});
	}

	/// Pull only pictures that a target samples on this tick.
	fn update(&mut self, collection: &Collection, sources: &Sources) -> HashSet<String> {
		let active = self.active_sources(collection);
		let thumbnails = self.thumbnail_sources(collection);
		let mut changed = HashSet::new();
		self.layers.retain(|name, layer| {
			collection
				.sources
				.get(name)
				.is_some_and(|source| source == &layer.source)
		});

		for (name, source) in &collection.sources {
			let Some(feed) = sources.get(name).filter(|feed| feed.source() == source) else {
				continue;
			};
			let live = active.contains(name.as_str());
			let visible = live || thumbnails.contains(name.as_str());
			let ready = feed.page().is_none_or(|page| page.set_visible(visible));
			if !visible {
				continue;
			}
			// A thumbnail samples the last completed refresh while requesting
			// the next. Waiting on its new request every time would starve it.
			// Full-size targets must never replay a pre-hide alert on air.
			if live && !ready {
				if let Some(layer) = self.layers.get_mut(name)
					&& layer.picture.take().is_some()
				{
					layer.content_gen = layer.content_gen.wrapping_add(1);
					changed.insert(name.clone());
				}
				continue;
			}
			let taken = feed.take();
			let mut layer = match self.layers.remove(name) {
				Some(layer) => layer,
				None if taken.is_some() => Layer {
					source: source.clone(),
					renderer: None,
					picture: None,
					bound: Vec::new(),
					bound_popup: Vec::new(),
					content_gen: 0,
					error: None,
				},
				None => continue,
			};
			if let Some(taken) = taken {
				changed.insert(name.clone());
				if taken.cleared {
					layer.picture = None;
					layer.content_gen = layer.content_gen.wrapping_add(1);
				}
				self.take(name, &mut layer, taken.picture);
			}
			self.layers.insert(name.clone(), layer);
		}
		changed
	}

	fn scene_changed(
		collection: &Collection,
		scenes: impl IntoIterator<Item = SceneId>,
		with_top: bool,
		format: Format,
		changed: &HashSet<String>,
	) -> bool {
		let roots = scenes
			.into_iter()
			.map(LayerId::Scene)
			.chain(with_top.then_some(LayerId::Top));
		collection
			.drawn(roots, format)
			.into_iter()
			.any(|item| changed.contains(&item.source))
	}

	fn changed_output(&self, collection: &Collection, changed: &HashSet<String>) -> bool {
		let landscape = Self::scene_changed(collection, self.on_air(), true, Format::Landscape, changed);
		let portrait =
			self.portrait.is_some() && Self::scene_changed(collection, self.on_air(), true, Format::Portrait, changed);
		let output = self
			.outputs
			.keys()
			.any(|scene| Self::scene_changed(collection, [*scene], false, Format::Landscape, changed));
		landscape || portrait || output
	}

	/// Advance clean non-program targets when the global frame revision moves
	/// for a transition. The program is deliberately left stale so the active
	/// transition redraws it, while independent outputs and previews stay clean.
	fn mark_clean_targets(&mut self, before: u64, generation: u64) {
		let promote = |target: &mut Target| {
			if target.draw_gen == Some(before) {
				target.draw_gen = Some(generation);
			}
		};
		if let Some(preview) = &mut self.view.preview {
			promote(preview);
		}
		for target in self.view.nested.values_mut().flatten() {
			promote(target);
		}
		if let Some(view) = &mut self.portrait {
			if let Some(preview) = &mut view.preview {
				promote(preview);
			}
			for target in view.nested.values_mut().flatten() {
				promote(target);
			}
		}
		for output in self.outputs.values_mut() {
			if let Some(target) = &mut output.target {
				promote(target);
			}
		}
	}

	fn mark_changed(&mut self, collection: &Collection, changed: &HashSet<String>, advances: bool, before: u64) {
		let landscape_program = Self::scene_changed(collection, self.on_air(), true, Format::Landscape, changed);
		let portrait_program =
			self.portrait.is_some() && Self::scene_changed(collection, self.on_air(), true, Format::Portrait, changed);
		let landscape_preview =
			self.off_air.is_some() && Self::scene_changed(collection, self.off_air, true, Format::Landscape, changed);
		let portrait_preview = self.off_air.is_some()
			&& self.portrait.is_some()
			&& Self::scene_changed(collection, self.off_air, true, Format::Portrait, changed);
		let mark = |target: &mut Target, dirty: bool, generation: u64| {
			if dirty {
				target.draw_gen = None;
			} else if advances && target.draw_gen == Some(before) {
				target.draw_gen = Some(generation);
			}
		};
		mark(&mut self.view.program.program, landscape_program, self.generation);
		if let Some(view) = &mut self.portrait {
			mark(&mut view.program.program, portrait_program, self.generation);
		}
		if let Some(preview) = &mut self.view.preview {
			mark(preview, landscape_preview, self.generation);
		}
		if let Some(view) = &mut self.portrait
			&& let Some(preview) = &mut view.preview
		{
			mark(preview, portrait_preview, self.generation);
		}
		let output_dirty: Vec<_> = self
			.outputs
			.keys()
			.map(|scene| {
				(
					*scene,
					Self::scene_changed(collection, [*scene], false, Format::Landscape, changed),
				)
			})
			.collect();
		for (scene, output) in &mut self.outputs {
			let dirty = output_dirty
				.iter()
				.find(|(id, _)| id == scene)
				.is_some_and(|(_, dirty)| *dirty);
			if let Some(target) = &mut output.target {
				mark(target, dirty, self.generation);
			}
		}
		let landscape_nested: Vec<_> = self
			.view
			.nested
			.keys()
			.map(|scene| {
				(
					*scene,
					Self::scene_changed(collection, [*scene], false, Format::Landscape, changed),
				)
			})
			.collect();
		for (scene, targets) in &mut self.view.nested {
			let dirty = landscape_nested
				.iter()
				.find(|(id, _)| id == scene)
				.is_some_and(|(_, dirty)| *dirty);
			for target in targets {
				mark(target, dirty, self.generation);
			}
		}
		if let Some(view) = &mut self.portrait {
			let portrait_nested: Vec<_> = view
				.nested
				.keys()
				.map(|scene| {
					(
						*scene,
						Self::scene_changed(collection, [*scene], false, Format::Portrait, changed),
					)
				})
				.collect();
			for (scene, targets) in &mut view.nested {
				let dirty = portrait_nested
					.iter()
					.find(|(id, _)| id == scene)
					.is_some_and(|(_, dirty)| *dirty);
				for target in targets {
					mark(target, dirty, self.generation);
				}
			}
		}
		let thumbnail_dirty: Vec<_> = self
			.thumbnails
			.keys()
			.map(|thumbnail| {
				let (_, shows) = self.shows(collection, thumbnail);
				let format = match thumbnail {
					Thumbnail::Portrait(_) => Format::Portrait,
					_ => Format::Landscape,
				};
				let dirty = match shows {
					Shows::Scene(scene) => Self::scene_changed(collection, [scene], false, format, changed),
					Shows::Program => match format {
						Format::Landscape => landscape_program,
						Format::Portrait => portrait_program,
					},
					Shows::OffAir => match format {
						Format::Landscape => landscape_preview,
						Format::Portrait => portrait_preview,
					},
					Shows::Output(scene) => Self::scene_changed(collection, [scene], false, format, changed),
					Shows::Source(source) => {
						collection
							.nested(source)
							.and_then(|name| collection.scene_id(name))
							.is_some_and(|scene| Self::scene_changed(collection, [scene], false, format, changed))
							|| changed.contains(source)
					}
					Shows::Nothing => false,
				};
				(thumbnail.clone(), dirty)
			})
			.collect();
		for (thumbnail, dirty) in thumbnail_dirty {
			if let Some(target) = self
				.thumbnails
				.get_mut(&thumbnail)
				.and_then(|thumb| thumb.target.as_mut())
			{
				mark(target, dirty, self.generation);
			}
		}
	}

	/// Put `picture` from source `name` on the GPU as `layer`'s newest.
	fn take(&mut self, name: &str, layer: &mut Layer, picture: source::Picture) {
		// Every picture lands premultiplied, so scaling it mixes no
		// transparent texel's color: a page arrives so, moq-video renders
		// a frame opaque, and a still or text is premultiplied here.
		let mut overlay = None;
		let texture = match picture {
			source::Picture::Frame(frame) => {
				let renderer = match layer.renderer.as_mut() {
					Some(renderer) => Ok(renderer),
					None => Renderer::new(&self.device, &self.queue, Default::default())
						.map(|renderer| layer.renderer.insert(renderer)),
				};
				renderer
					.and_then(|renderer| renderer.render(&frame))
					.map_err(Error::from)
			}
			source::Picture::Rgba { size, mut pixels } => {
				premultiply(&mut pixels);
				upload(&self.device, &self.queue, size, &pixels)
			}
			source::Picture::Texture { view, popup } => {
				overlay = popup;
				Ok(view)
			}
		};

		match texture {
			Ok(texture) => {
				layer.error = None;
				let picture = cached_picture(&self.effects, &mut layer.bound, &texture);
				let popup_picture = overlay
					.as_ref()
					.map(|popup| cached_picture(&self.effects, &mut layer.bound_popup, &popup.texture));
				if overlay.is_none() {
					layer.bound_popup.clear();
				}
				layer.picture = Some(self.effects.page_from_with_popup(
					picture,
					&texture,
					overlay.as_ref(),
					popup_picture.as_ref(),
				));
				layer.content_gen = layer.content_gen.wrapping_add(1);
			}
			Err(err) => {
				if layer.error.is_none() {
					tracing::warn!(source = %name, %err, "cannot draw source");
				}
				layer.error = Some(err.to_string());
			}
		}
	}

	/// What `thumbnail` shows this render, and in which picture: a scene on
	/// program, off air while it is drawn, or drawn for an output is
	/// sampled from its texture. A scene in portrait shows nothing unless
	/// `turned`, the portrait picture, is drawn and draws it.
	fn shows<'a>(&self, collection: &'a Collection, thumbnail: &Thumbnail) -> (Format, Shows<'a>) {
		let (format, scene) = match thumbnail {
			Thumbnail::Scene(scene) => (Format::Landscape, *scene),
			Thumbnail::Portrait(scene) => {
				if self.portrait.is_none() {
					return (Format::Portrait, Shows::Nothing);
				}
				(Format::Portrait, *scene)
			}
			Thumbnail::Source(source) => {
				let shows = match collection.sources.get_key_value(source) {
					Some((source, _)) => Shows::Source(source),
					None => Shows::Nothing,
				};
				return (Format::Landscape, shows);
			}
		};
		let shows = if collection.scene_by_id(scene).is_none() {
			Shows::Nothing
		} else if self.program_scene == Some(scene) {
			Shows::Program
		} else if self.off_air == Some(scene) {
			Shows::OffAir
		} else if format == Format::Landscape && self.outputs.get(&scene).is_some_and(|output| output.draw) {
			Shows::Output(scene)
		} else {
			Shows::Scene(scene)
		};
		(format, shows)
	}

	/// What each thumbnail due this render shows, in which picture, from how
	/// long ago it was named, and the texture it draws into, sized to what it
	/// shows. One showing nothing lets its texture go.
	fn thumbnail_targets<'a>(
		&mut self,
		collection: &'a Collection,
		sources: &Sources,
		now: Instant,
	) -> Vec<(Format, Shows<'a>, Duration, Target)> {
		let due: Vec<(Thumbnail, (Format, Shows))> = self
			.thumbnails
			.iter()
			.filter(|(_, thumb)| thumb.due)
			.map(|(thumbnail, _)| (thumbnail.clone(), self.shows(collection, thumbnail)))
			.collect();
		let mut jobs = Vec::with_capacity(due.len());
		for (thumbnail, (format, shows)) in due {
			let thumb = self.thumbnails.get_mut(&thumbnail).expect("listed above");
			let program = match format {
				Format::Portrait => self.portrait.as_ref().map(|view| view.program.canvas),
				Format::Landscape => Some(self.view.program.canvas),
			};
			let Some(program) = program else {
				thumb.target = None;
				continue;
			};
			let since = now.saturating_duration_since(thumb.start.unwrap_or(now));
			let canvas = match shows {
				Shows::Scene(_) | Shows::Output(_) | Shows::OffAir | Shows::Program => Some(program),
				Shows::Source(source) => {
					let size = match collection.nested(source) {
						Some(_) => Some((program.width, program.height)),
						None => {
							let layer = self.layers.get(source);
							let picture = layer.and_then(|layer| layer.picture.as_ref());
							picture
								.map(Picture::size)
								.or_else(|| sources.get(source).and_then(|feed| feed.picture_size()))
						}
					};
					size.map(|size| {
						let crop = collection.video.get(source).map(|video| video.crop);
						cropped(size, crop.unwrap_or_default(), program.framerate)
					})
				}
				Shows::Nothing => None,
			};
			let Some(canvas) = canvas else {
				thumb.target = None;
				continue;
			};
			let size = thumbnail_size(canvas, thumb.detail.side);
			let target = match thumb.target.take() {
				Some(mut target) if (target.texture.width(), target.texture.height()) == size => {
					target.canvas = canvas;
					target
				}
				_ => Target::sized(&self.device, &self.effects, canvas, size, "moq-scene thumbnail", &[]),
			};
			thumb.target = Some(target.clone());
			jobs.push((format, shows, since, target));
		}
		jobs
	}

	/// The sources whose pictures program draws: each visible item's in the
	/// scene on program, the scene a transition leaves, and the top layer, in
	/// each picture the show goes out in, through the scenes they draw.
	pub fn on_air_sources<'a>(&self, collection: &'a Collection) -> HashSet<&'a str> {
		let mut shown = HashSet::new();
		self.add_sources(collection, self.on_air(), true, Format::Landscape, &mut shown);
		if self.portrait.is_some() {
			self.add_sources(collection, self.on_air(), true, Format::Portrait, &mut shown);
		}
		shown
	}

	fn active_sources<'a>(&self, collection: &'a Collection) -> HashSet<&'a str> {
		let mut shown = self.on_air_sources(collection);
		self.add_sources(collection, self.off_air, true, Format::Landscape, &mut shown);
		if self.off_air.is_some() && self.portrait.is_some() {
			self.add_sources(collection, self.off_air, true, Format::Portrait, &mut shown);
		}
		for (scene, output) in &self.outputs {
			if output.draw && self.on_air().all(|on| on != *scene) {
				self.add_sources(collection, [*scene], false, Format::Landscape, &mut shown);
			}
		}
		shown
	}

	fn thumbnail_sources<'a>(&self, collection: &'a Collection) -> HashSet<&'a str> {
		let mut shown = HashSet::new();
		for (thumbnail, thumb) in &self.thumbnails {
			if !thumb.due {
				continue;
			}
			match thumbnail {
				Thumbnail::Scene(scene) => self.add_sources(collection, [*scene], false, Format::Landscape, &mut shown),
				Thumbnail::Portrait(scene) => {
					self.add_sources(collection, [*scene], false, Format::Portrait, &mut shown)
				}
				Thumbnail::Source(name) => {
					if let Some(scene) = collection.nested(name).and_then(|name| collection.scene_id(name)) {
						self.add_sources(collection, [scene], false, Format::Landscape, &mut shown);
					} else if let Some((name, _)) = collection.sources.get_key_value(name) {
						shown.insert(name.as_str());
					}
				}
			}
		}
		shown
	}

	fn active_items(&self, collection: &Collection) -> HashSet<Id> {
		let mut shown = HashSet::new();
		self.add_items(collection, self.on_air(), true, Format::Landscape, &mut shown);
		if self.portrait.is_some() {
			self.add_items(collection, self.on_air(), true, Format::Portrait, &mut shown);
		}
		self.add_items(collection, self.off_air, true, Format::Landscape, &mut shown);
		if self.off_air.is_some() && self.portrait.is_some() {
			self.add_items(collection, self.off_air, true, Format::Portrait, &mut shown);
		}
		for (scene, output) in &self.outputs {
			if output.draw && self.on_air().all(|on| on != *scene) {
				self.add_items(collection, [*scene], false, Format::Landscape, &mut shown);
			}
		}
		for (thumbnail, thumb) in &self.thumbnails {
			if !thumb.due {
				continue;
			}
			match thumbnail {
				Thumbnail::Scene(scene) => self.add_items(collection, [*scene], false, Format::Landscape, &mut shown),
				Thumbnail::Portrait(scene) => self.add_items(collection, [*scene], false, Format::Portrait, &mut shown),
				Thumbnail::Source(name) => {
					if let Some(scene) = collection.nested(name).and_then(|name| collection.scene_id(name)) {
						self.add_items(collection, [scene], false, Format::Landscape, &mut shown);
					}
				}
			}
		}
		shown
	}

	fn add_sources<'a>(
		&self,
		collection: &'a Collection,
		scenes: impl IntoIterator<Item = SceneId>,
		with_top: bool,
		format: Format,
		shown: &mut HashSet<&'a str>,
	) {
		let roots: Vec<_> = scenes
			.into_iter()
			.map(LayerId::Scene)
			.chain(with_top.then_some(LayerId::Top))
			.collect();
		if format == Format::Portrait && !collection.portrait {
			return;
		}
		for item in collection.drawn(roots.iter().copied(), format) {
			if let Some((name, _)) = collection.sources.get_key_value(&item.source) {
				shown.insert(name.as_str());
			}
		}
	}

	fn add_items(
		&self,
		collection: &Collection,
		scenes: impl IntoIterator<Item = SceneId>,
		with_top: bool,
		format: Format,
		shown: &mut HashSet<Id>,
	) {
		let roots = scenes
			.into_iter()
			.map(LayerId::Scene)
			.chain(with_top.then_some(LayerId::Top));
		for item in collection.drawn(roots, format) {
			shown.insert(item.id);
		}
	}
}

/// Reuse the two browser ring textures most recently bound. Browser paints
/// alternate between two GPU slots, so a single cached entry would miss every
/// other frame.
fn cached_picture(effects: &Effects, cache: &mut Vec<(wgpu::Texture, Picture)>, texture: &wgpu::Texture) -> Picture {
	if let Some(index) = cache.iter().position(|(cached, _)| cached == texture) {
		let entry = cache.remove(index);
		let picture = entry.1.clone();
		cache.insert(0, entry);
		return picture;
	}
	let picture = effects.picture(texture);
	cache.insert(0, (texture.clone(), picture.clone()));
	cache.truncate(2);
	picture
}

/// `thumbnails` without the picture each is in.
fn strip<'a>(thumbnails: Vec<(Format, Shows<'a>, Duration, Target)>) -> Vec<(Shows<'a>, Duration, Target)> {
	let thumbnails = thumbnails.into_iter();
	thumbnails
		.map(|(_, shows, since, target)| (shows, since, target))
		.collect()
}

/// What a render draws in each picture: the scenes on program and off air,
/// onto that picture's textures.
struct Pass<'a> {
	device: &'a wgpu::Device,
	effects: &'a mut Effects,
	layers: &'a HashMap<String, Layer>,
	frame: &'a mut Frame,
	off_air: Option<On>,
	program: On,
	switch: Option<(&'a Switch, On, f32)>,
	prepared_cache: &'a mut HashMap<PreparedKey, effect::Cached>,
	transient: &'a mut Vec<Target>,
	format: Format,
	generation: u64,
	layout_gen: u64,
}

impl Pass<'_> {
	/// Draw `view`'s program and its off-air stage when one is open,
	/// `outputs`, and `thumbnails`, from `collection` as that picture places
	/// its scenes, the scenes they draw through scene sources included: in
	/// the portrait picture, a scene source shows that scene's portrait
	/// picture.
	fn draw(
		&mut self,
		view: &mut View,
		collection: &Collection,
		format: Format,
		generation: u64,
		outputs: &[(On, Target)],
		thumbnails: &[(Shows, Duration, Target)],
	) {
		let (off_air, program, switch) = (self.off_air, self.program, self.switch);
		self.format = format;
		self.generation = generation;
		let program_canvas = view.program.canvas;
		let program_dirty = view.program.program.draw_gen != Some(generation) || switch.is_some();
		let preview_dirty = off_air.is_some_and(|_| {
			view.preview
				.as_ref()
				.is_none_or(|preview| preview.draw_gen != Some(generation))
		});
		let output_dirty = outputs.iter().any(|(_, target)| target.draw_gen != Some(generation));
		let thumbnail_dirty = thumbnails
			.iter()
			.any(|(_, _, target)| target.draw_gen != Some(generation));
		if !program_dirty && !preview_dirty && !output_dirty && !thumbnail_dirty {
			return;
		}
		if off_air.is_some() {
			if view.preview.is_none() {
				view.preview = Some(take_transient(
					self.transient,
					self.device,
					self.effects,
					program_canvas,
					"moq-scene preview",
				));
			}
			let preview = view.preview.as_mut().expect("preview allocated above");
			resize(preview, self.device, self.effects, program_canvas, "moq-scene preview");
		}

		// Walk all roots for nesting, but only hold a filtered item across
		// targets that will actually draw its layer at full size.
		let mut roots = Vec::new();
		let mut remaining = HashMap::new();
		let mut root = |On(scene, since): On, dirty: bool| {
			if let Some(scene) = scene {
				let layer = LayerId::Scene(scene);
				roots.push((layer, since));
				if dirty {
					*remaining.entry(layer).or_default() += 1;
				}
			}
		};
		if let Some(off_air) = off_air {
			root(off_air, preview_dirty);
		}
		for on in on_program(program, switch) {
			root(on, program_dirty);
		}
		for (on, target) in outputs {
			root(*on, target.draw_gen != Some(generation));
		}
		roots.push((LayerId::Top, Duration::ZERO));
		remaining.insert(LayerId::Top, usize::from(program_dirty) + usize::from(preview_dirty));
		for (shows, since, _) in thumbnails {
			if let Shows::Scene(scene) = shows {
				roots.push((LayerId::Scene(*scene), *since));
			}
		}
		// A source's thumbnail draws it whole, as an item of its own.
		let wholes: Vec<(Item, Duration)> = thumbnails
			.iter()
			.filter_map(|(shows, since, target)| match shows {
				Shows::Source(source) => Some((Item::new(*source, Rect::fill(&target.canvas)), *since)),
				_ => None,
			})
			.collect();
		let roots = roots
			.iter()
			.map(|(layer, since)| (collection.items_by_id(*layer).unwrap_or_default(), *since));
		let wholes = wholes.iter().map(|(item, since)| (std::slice::from_ref(item), *since));
		let nesting = Nesting::of(collection, format, roots.chain(wholes));
		let targets = nested_targets(&mut view.nested, self.device, self.effects, program_canvas, &nesting);
		if let Some((switch, ..)) = switch {
			view.program
				.transition_targets(self.device, self.effects, self.transient, &switch.transition);
		}

		// A nested texture draws once however many items sample it.
		for (nest, target) in nesting.order.iter().zip(&targets) {
			if target.draw_gen != Some(generation) {
				*remaining.entry(LayerId::Scene(nest.scene)).or_default() += 1;
			}
		}

		let mut draw = Draw {
			collection,
			effects: self.effects,
			layers: self.layers,
			frame: self.frame,
			size: program_canvas,
			remaining,
			prepared: HashMap::new(),
			nesting: &nesting,
			scenes: HashMap::new(),
			nested_pool: &mut view.nested,
			thumbnail: false,
			format,
			generation,
			layout_gen: self.layout_gen,
			prepared_cache: self.prepared_cache,
		};
		// Draw each nested scene before anything that samples it.
		for (index, (nest, target)) in nesting.order.iter().zip(&targets).enumerate() {
			draw.nest(index, nest, target);
		}
		draw.draw_program(&mut view.program, program, switch);
		if let Some(off_air) = off_air
			&& let Some(preview) = &mut view.preview
		{
			draw.draw_off_air(preview, off_air);
		}
		for (on, target) in outputs {
			if target.draw_gen == Some(generation) {
				continue;
			}
			draw.size = target.canvas;
			draw.target(target);
			draw.scene(*on);
		}
		debug_assert!(draw.prepared.is_empty());
		draw.thumbnail = true;
		for (shows, since, target) in thumbnails {
			if target.draw_gen == Some(generation) {
				continue;
			}
			draw.size = target.canvas;
			let fill = Rect::fill(&target.canvas);
			match *shows {
				Shows::Scene(scene) => {
					draw.target(target);
					draw.scene(On(Some(scene), *since));
				}
				Shows::Program => {
					draw.target(target);
					draw.picture(&view.program.program, fill, fill, 1.0);
				}
				Shows::OffAir => {
					draw.target(target);
					if let Some(preview) = &view.preview {
						draw.picture(preview, fill, fill, 1.0);
					}
				}
				Shows::Output(scene) => {
					let output = outputs.iter().find(|(on, _)| on.0 == Some(scene));
					let (_, output) = output.expect("an output drawn this render");
					draw.target(target);
					draw.picture(output, fill, fill, 1.0);
				}
				Shows::Source(source) => {
					draw.frame
						.target(&target.picture, target.canvas, wgpu::Color::TRANSPARENT);
					draw.source(target, source, *since);
				}
				Shows::Nothing => unreachable!("a thumbnail showing nothing is not drawn"),
			}
		}
	}
}

/// Take a full-canvas target from the transient pool, or allocate one.
fn take_transient(
	pool: &mut Vec<Target>,
	device: &wgpu::Device,
	effects: &Effects,
	canvas: Canvas,
	label: &str,
) -> Target {
	let Some(index) = pool.iter().position(|target| target.canvas.size() == canvas.size()) else {
		return Target::new(device, effects, canvas, label);
	};
	let mut target = pool.swap_remove(index);
	target.canvas = canvas;
	target.draw_gen = None;
	target.revision = 0;
	target
}

/// `target` at `canvas`'s size, made anew if it was another, labeled `label`.
fn resize(target: &mut Target, device: &wgpu::Device, effects: &Effects, canvas: Canvas, label: &str) {
	if target.canvas.size() == canvas.size() {
		target.canvas = canvas;
	} else {
		*target = Target::new(device, effects, canvas, label);
	}
}

/// The pixels of a thumbnail of `canvas`: its shape, at most `side` a side,
/// and never larger than the canvas.
fn thumbnail_size(canvas: Canvas, side: u32) -> (u32, u32) {
	let scale = (side as f32 / canvas.width.max(canvas.height) as f32).min(1.0);
	let side = |length: u32| ((length as f32 * scale).round() as u32).max(1);
	(side(canvas.width), side(canvas.height))
}

/// The canvas a picture of `size` shows through `crop`, a pixel of it to a
/// pixel of the canvas, so a filter reaches as far as in a scene showing it
/// whole.
fn cropped(size: (u32, u32), crop: Crop, framerate: u32) -> Canvas {
	let side = |length: u32, shown: f32| ((length as f32 * shown).round() as u32).max(1);
	Canvas {
		width: side(size.0, 1.0 - crop.left - crop.right),
		height: side(size.1, 1.0 - crop.top - crop.bottom),
		framerate,
	}
}

/// A texture the size of `canvas` for each scene `nesting` draws. Reuse
/// textures from the last render and keep only those used this time.
fn nested_targets(
	pool: &mut HashMap<SceneId, Vec<Target>>,
	device: &wgpu::Device,
	effects: &Effects,
	canvas: Canvas,
	nesting: &Nesting,
) -> Vec<Target> {
	let mut free = std::mem::take(pool);
	let mut targets = Vec::with_capacity(nesting.order.len());
	for nest in &nesting.order {
		let reused = free
			.get_mut(&nest.scene)
			.and_then(Vec::pop)
			.filter(|target| target.canvas.size() == canvas.size());
		let target = reused.unwrap_or_else(|| Target::new(device, effects, canvas, "moq-scene nested"));
		pool.entry(nest.scene).or_default().push(target.clone());
		targets.push(target);
	}
	targets
}

/// How far moving `amount` of `canvas`'s width or height in `direction` goes,
/// in whole pixels so a moving scene stays sharp and two meet without a seam.
fn offset(direction: Direction, amount: f32, canvas: &Rect) -> (f32, f32) {
	let (x, y) = match direction {
		Direction::Left => (-canvas.width, 0.0),
		Direction::Right => (canvas.width, 0.0),
		Direction::Up => (0.0, -canvas.height),
		Direction::Down => (0.0, canvas.height),
	};
	((x * amount).round(), (y * amount).round())
}

/// `rect` moved `x` right and `y` down.
fn shifted(rect: Rect, x: f32, y: f32) -> Rect {
	Rect {
		x: rect.x + x,
		y: rect.y + y,
		..rect
	}
}

/// Refuse an invalid canvas, or one larger than `device` can hold as a
/// texture.
fn fits(device: &wgpu::Device, canvas: Canvas) -> Result<(), Error> {
	canvas.validate()?;
	let limit = device.limits().max_texture_dimension_2d;
	if canvas.width > limit || canvas.height > limit {
		return Err(Error::Invalid(format!(
			"canvas {}x{} exceeds this GPU's {limit}px texture limit",
			canvas.width, canvas.height
		)));
	}
	Ok(())
}

/// A scene to draw, or none, and how long it has been on.
#[derive(Clone, Copy)]
struct On(Option<SceneId>, Duration);

/// The scenes program draws: `program`, or those `switch` draws as it goes
/// to it.
fn on_program(program: On, switch: Option<(&Switch, On, f32)>) -> Vec<On> {
	match switch {
		Some((_, from, _)) => vec![from, program],
		None => vec![program],
	}
}

/// The scenes a render draws through scene sources.
struct Nesting {
	/// In an order that draws each after the scenes it shows.
	order: Vec<Nest>,
	/// Which of `order` draws a scene shown in a scene that went on a while
	/// ago, by the scene and that while.
	drawn: HashMap<(SceneId, Duration), usize>,
}

/// A scene drawn through a scene source.
struct Nest {
	scene: SceneId,
	/// How long ago the scene drawing it went on.
	since: Duration,
}

impl Nesting {
	/// Each scene the roots draw, directly or through other scenes.
	fn of<'a>(
		collection: &'a Collection,
		format: Format,
		roots: impl IntoIterator<Item = (&'a [Item], Duration)>,
	) -> Self {
		let mut nesting = Self {
			order: Vec::new(),
			drawn: HashMap::new(),
		};
		let mut walked = HashMap::new();
		for (items, since) in roots {
			nesting.walk(collection, format, items, since, &mut walked);
		}
		nesting
	}

	/// Add the scenes `items` show, from when the scene they are in went on
	/// `walked` holds the scenes already added or being walked.
	fn walk<'a>(
		&mut self,
		collection: &'a Collection,
		format: Format,
		items: &'a [Item],
		since: Duration,
		walked: &mut HashMap<SceneId, Option<usize>>,
	) {
		/// A run of items being walked, with the scene they draw
		/// unless they are the root's.
		struct Walk<'a> {
			nest: Option<SceneId>,
			items: &'a [Item],
			next: usize,
		}

		// A stack of its own rather than the call stack, which a long enough
		// chain of scenes would overflow.
		let mut stack = vec![Walk {
			nest: None,
			items,
			next: 0,
		}];
		while let Some(walk) = stack.last_mut() {
			let items = walk.items;
			let Some(item) = items.get(walk.next) else {
				let Some(Walk { nest: Some(scene), .. }) = stack.pop() else {
					break;
				};
				self.order.push(Nest { scene, since });
				let index = self.order.len() - 1;
				walked.insert(scene, Some(index));
				self.drawn.insert((scene, since), index);
				continue;
			};
			walk.next += 1;
			if !item.visible || !item.shown_in(format) {
				continue;
			}
			let nested = collection.nested(&item.source);
			let Some(found) = nested.and_then(|scene| collection.scene(scene)) else {
				continue;
			};
			let scene = found.id;
			match walked.get(&scene) {
				Some(Some(index)) => {
					self.drawn.insert((scene, since), *index);
				}
				// A scene drawing itself, which validation refuses: it shows
				// nothing there rather than walking forever.
				Some(None) => {}
				None => {
					walked.insert(scene, None);
					stack.push(Walk {
						nest: Some(scene),
						items: &found.items,
						next: 0,
					});
				}
			}
		}
	}
}

/// One render's draws onto its targets.
struct Draw<'a> {
	collection: &'a Collection,
	effects: &'a mut Effects,
	layers: &'a HashMap<String, Layer>,
	frame: &'a mut Frame,
	/// The size of the target drawn now.
	size: Canvas,
	/// Full-size targets left to draw each layer, including the current one.
	remaining: HashMap<LayerId, usize>,
	/// Each item, filtered once though it is drawn onto several targets, by
	/// identity.
	prepared: HashMap<Id, Option<Prepared>>,
	/// The scenes drawn through scene sources this render.
	nesting: &'a Nesting,
	/// The picture of each of `nesting`'s scenes drawn so far, by its place
	/// in the order.
	scenes: HashMap<usize, Picture>,
	nested_pool: &'a mut HashMap<SceneId, Vec<Target>>,
	/// Whether the target drawn now is a thumbnail.
	thumbnail: bool,
	format: Format,
	generation: u64,
	layout_gen: u64,
	prepared_cache: &'a mut HashMap<PreparedKey, effect::Cached>,
}

impl Draw<'_> {
	/// Draw the scene `nest` names, the `index`th of the nesting, into
	/// `target`, transparent where it draws nothing, for items to show.
	fn nest(&mut self, index: usize, nest: &Nest, target: &Target) {
		if target.draw_gen == Some(self.generation) {
			self.scenes.insert(index, target.picture.clone());
			return;
		}
		self.size = target.canvas;
		self.frame.target(&target.picture, self.size, wgpu::Color::TRANSPARENT);
		self.layer(LayerId::Scene(nest.scene), nest.since);
		self.scenes.insert(index, target.picture.clone());
		if let Some(stored) = self
			.nested_pool
			.get_mut(&nest.scene)
			.and_then(|targets| targets.iter_mut().find(|stored| stored.texture == target.texture))
		{
			stored.draw_gen = Some(self.generation);
			stored.revision = self.generation;
		}
	}

	/// Draw the off-air stage showing the scene `on` under the top layer.
	fn draw_off_air(&mut self, preview: &mut Target, on: On) {
		if preview.draw_gen == Some(self.generation) {
			return;
		}
		preview.draw_gen = Some(self.generation);
		self.size = preview.canvas;
		self.target(preview);
		self.scene(on);
		// The top layer goes over both preview and program, and over a
		// transition rather than through it, so it stays on across the switch.
		self.layer(LayerId::Top, Duration::ZERO);
		preview.revision = self.generation;
	}

	/// Draw `output`'s program, showing `program`, or `switch` to it from the
	/// scene it leaves, `progress` of the way there, under the top layer.
	fn draw_program(&mut self, output: &mut Program, program: On, switch: Option<(&Switch, On, f32)>) {
		if switch.is_none() && output.program.draw_gen == Some(self.generation) {
			return;
		}
		output.program.draw_gen = Some(self.generation);
		if switch.is_some() {
			output.program.draw_gen = None;
			if let Some(incoming) = &mut output.incoming {
				incoming.draw_gen = None;
			}
			if let Some(outgoing) = &mut output.outgoing {
				outgoing.draw_gen = None;
			}
		}
		self.size = output.canvas;
		let to = program;
		match switch {
			Some((switch, from, progress)) => {
				let incoming = output.incoming.as_ref().expect("transition targets allocated");
				let outgoing = output.outgoing.as_ref();
				let canvas = Rect::fill(&self.size);
				match &switch.transition {
					Transition::Fade { .. } => {
						self.whole(incoming, to);
						self.target(&output.program);
						self.scene(from);
						self.picture(incoming, canvas, canvas, progress);
					}
					// Uncovered where a slide would have moved it in.
					Transition::Wipe { direction, .. } => {
						self.whole(incoming, to);
						self.target(&output.program);
						self.scene(from);
						let (x, y) = offset(*direction, progress, &canvas);
						let (dx, dy) = offset(*direction, 1.0, &canvas);
						let uncovered = shifted(canvas, x - dx, y - dy);
						self.picture(incoming, canvas, uncovered, 1.0);
					}
					Transition::Slide { direction, .. } => {
						self.whole(incoming, to);
						self.whole(outgoing.expect("slide outgoing target"), from);
						self.target(&output.program);
						let (x, y) = offset(*direction, progress, &canvas);
						let (dx, dy) = offset(*direction, 1.0, &canvas);
						self.picture(
							outgoing.expect("slide outgoing target"),
							shifted(canvas, x, y),
							canvas,
							1.0,
						);
						let entering = shifted(canvas, x - dx, y - dy);
						self.picture(incoming, entering, canvas, 1.0);
					}
				}
			}
			None => {
				self.target(&output.program);
				self.scene(to);
			}
		}
		self.layer(LayerId::Top, Duration::ZERO);
		output.program.draw_gen = Some(self.generation);
		output.program.revision = self.generation;
	}

	/// Start drawing `target`, a canvas, opaque black where nothing is drawn.
	fn target(&mut self, target: &Target) {
		self.frame.target(&target.picture, self.size, wgpu::Color::BLACK);
	}

	/// Draw `on`'s items onto the current target. A missing scene draws nothing.
	fn scene(&mut self, on: On) {
		if let Some(scene) = on.0 {
			self.layer(LayerId::Scene(scene), on.1);
		}
	}

	/// Start drawing `target`, and draw `on` onto it whole.
	fn whole(&mut self, target: &Target, on: On) {
		self.target(target);
		self.scene(on);
	}

	/// Draw `picture`, a canvas-sized target drawn this render, onto the current target
	/// stretched over `at`, showing only within `within`, at `opacity`.
	fn picture(&mut self, picture: &Target, at: Rect, within: Rect, opacity: f32) {
		if let Some(placed) = self.effects.place(self.frame, &picture.picture, at, within, opacity) {
			self.effects.draw(self.frame, &placed);
		}
	}

	/// Draw visible items with a picture back to front through their crop and filters.
	fn layer(&mut self, layer: LayerId, since: Duration) {
		let again = !self.thumbnail
			&& self.remaining.get_mut(&layer).is_some_and(|remaining| {
				*remaining -= 1;
				*remaining > 0
			});
		let items = self.collection.items_by_id(layer).unwrap_or_default();
		let format = self.format;
		for item in items.iter().filter(|item| item.visible && item.shown_in(format)) {
			let prepared = self
				.prepared
				.remove(&item.id)
				.unwrap_or_else(|| self.prepare(item, since));
			if let Some(prepared) = &prepared {
				self.effects.draw(self.frame, prepared);
			}
			if again {
				self.prepared.insert(item.id, prepared);
			}
		}
	}
	/// Draw the latest picture of `name` through its source crop and filters,
	/// or what a scene
	/// source shows, `since` the thumbnail was named. Nothing before its first
	/// picture.
	fn source(&mut self, target: &Target, name: &str, since: Duration) {
		let collection = self.collection;
		let whole = Item::new(name, Rect::fill(&target.canvas));
		let Some(picture) = self.shows(&whole, since) else {
			return;
		};
		let item = effect::Item {
			picture: &picture,
			rect: whole.rect,
			crop: collection.crop_in(&whole, self.format),
			filters: collection.filters(&whole).collect(),
			shape: whole.shape,
		};
		if let Some(prepared) = self.effects.prepare(self.frame, item) {
			self.effects.draw(self.frame, &prepared);
		}
	}

	/// `item` `since` its scene went on, ready to draw: `None`
	/// while it shows nothing yet.
	fn prepare(&mut self, item: &Item, since: Duration) -> Option<Prepared> {
		let collection = self.collection;
		let picture = &self.shows(item, since)?;
		let source_gen = self
			.layers
			.get(&item.source)
			.map(|layer| layer.content_gen)
			.unwrap_or(self.generation);
		let placement = collection.placement(item, self.format);
		let key = PreparedKey {
			item: item.id,
			layout_gen: self.layout_gen,
			source_gen,
			format: self.format,
			width: self.size.width,
			height: self.size.height,
		};
		if !self.thumbnail {
			if let Some(prepared) = self.prepared_cache.get(&key).and_then(effect::Cached::get) {
				return Some(prepared);
			}
			// Make this source's superseded raster scratch space before the
			// new picture asks for any, preserving other layers' cache hits.
			self.prepared_cache.retain(|old, _| {
				old.item != key.item || old.layout_gen != key.layout_gen || old.source_gen == key.source_gen
			});
		}
		let filters: Vec<&Filter> = collection.filters(item).collect();
		let item = effect::Item {
			picture,
			rect: placement.rect,
			crop: collection.crop_in(item, self.format),
			filters,
			shape: item.shape,
		};
		let prepared = self.effects.prepare(self.frame, item);
		if !self.thumbnail
			&& let Some(prepared) = &prepared
		{
			self.prepared_cache.insert(key, effect::Cached::new(prepared.clone()));
		}
		prepared
	}
}

impl Draw<'_> {
	/// Which of the nesting draws the scene called `scene`, as a source names
	/// it, shown in a scene that went on `since` ago.
	fn nested(&self, scene: &str, since: Duration) -> Option<usize> {
		let scene = self.collection.scene_id(scene)?;
		self.nesting.drawn.get(&(scene, since)).copied()
	}

	/// The picture `item` shows, `since` its scene went on: its source's
	/// newest picture or the nested scene drawn this render.
	fn shows(&self, item: &Item, since: Duration) -> Option<Picture> {
		match self.collection.nested(&item.source) {
			Some(scene) => {
				let index = self.nested(scene, since)?;
				self.scenes.get(&index).cloned()
			}
			None => {
				let layer = self.layers.get(&item.source)?;
				layer.picture.clone()
			}
		}
	}
}

/// Premultiply tightly packed RGBA in place.
fn premultiply(pixels: &mut [u8]) {
	for pixel in pixels.as_chunks_mut::<4>().0 {
		let alpha = u16::from(pixel[3]);
		for channel in &mut pixel[..3] {
			*channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
		}
	}
}

/// A texture holding tightly packed RGBA pixels.
fn upload(
	device: &wgpu::Device,
	queue: &wgpu::Queue,
	size: moq_video::Size,
	pixels: &[u8],
) -> Result<wgpu::Texture, Error> {
	let limit = device.limits().max_texture_dimension_2d;
	if size.width == 0 || size.height == 0 || size.width > limit || size.height > limit {
		return Err(Error::Invalid(format!(
			"a {size} picture does not fit this GPU's {limit}px texture limit"
		)));
	}

	let extent = wgpu::Extent3d {
		width: size.width,
		height: size.height,
		depth_or_array_layers: 1,
	};
	let texture = device.create_texture(&wgpu::TextureDescriptor {
		label: Some("moq-scene picture"),
		size: extent,
		mip_level_count: 1,
		sample_count: 1,
		dimension: wgpu::TextureDimension::D2,
		format: FORMAT,
		usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
		view_formats: &[],
	});
	queue.write_texture(
		wgpu::TexelCopyTextureInfo {
			texture: &texture,
			mip_level: 0,
			origin: wgpu::Origin3d::ZERO,
			aspect: wgpu::TextureAspect::All,
		},
		pixels,
		wgpu::TexelCopyBufferLayout {
			offset: 0,
			bytes_per_row: Some(size.width * 4),
			rows_per_image: Some(size.height),
		},
		extent,
	);
	Ok(texture)
}

impl Target {
	/// A target of `canvas`'s size, labeled `label`.
	fn new(device: &wgpu::Device, effects: &Effects, canvas: Canvas, label: &str) -> Self {
		Self::sized(device, effects, canvas, (canvas.width, canvas.height), label, &[])
	}

	/// A target drawing `canvas` into `size` pixels, labeled `label`.
	fn sized(
		device: &wgpu::Device,
		effects: &Effects,
		canvas: Canvas,
		size: (u32, u32),
		label: &str,
		view_formats: &[wgpu::TextureFormat],
	) -> Self {
		let texture = device.create_texture(&wgpu::TextureDescriptor {
			label: Some(label),
			size: wgpu::Extent3d {
				width: size.0,
				height: size.1,
				depth_or_array_layers: 1,
			},
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format: FORMAT,
			usage: wgpu::TextureUsages::RENDER_ATTACHMENT
				| wgpu::TextureUsages::TEXTURE_BINDING
				| wgpu::TextureUsages::COPY_SRC,
			view_formats,
		});
		// A canvas is opaque, which is premultiplied too.
		let picture = effects.picture(&texture);
		Self {
			canvas,
			texture,
			picture,
			draw_gen: None,
			revision: 0,
		}
	}
}

#[cfg(test)]
mod tests {
	mod crop;
	mod effects;

	use std::time::Duration;

	use super::*;
	use crate::collection::{Rgba, Scene, Video};
	use crate::source::test::{context, local, start};

	/// A fade over a second.
	const FADE: Transition = Transition::Fade {
		duration: Duration::from_secs(1),
	};

	const RED: [u8; 4] = [255, 0, 0, 255];
	const BLUE: [u8; 4] = [0, 0, 255, 255];
	const GREEN: [u8; 4] = [0, 255, 0, 255];
	const BLACK: [u8; 4] = [0, 0, 0, 255];

	async fn gpu() -> (wgpu::Device, wgpu::Queue) {
		let instance = wgpu::Instance::default();
		let adapter = instance
			.request_adapter(&wgpu::RequestAdapterOptions::default())
			.await
			.expect("a GPU adapter");
		adapter
			.request_device(&wgpu::DeviceDescriptor::default())
			.await
			.expect("a GPU device")
	}

	/// An 8x8 canvas with a red and a blue source, and scenes "red" (red filling
	/// the canvas, blue over its top-right quarter) and "blue" (blue filling it).
	fn collection() -> Collection {
		let mut collection = Collection::new();
		collection.canvas = Canvas {
			width: 8,
			height: 8,
			framerate: 30,
		};
		collection
			.sources
			.insert("red".into(), Source::Color { color: Rgba(RED) });
		collection
			.sources
			.insert("blue".into(), Source::Color { color: Rgba(BLUE) });
		let item = Item::new;
		let fill = Rect::fill(&collection.canvas);
		let corner = Rect {
			x: 4.0,
			y: 0.0,
			width: 4.0,
			height: 4.0,
		};
		collection.scenes = vec![
			Scene {
				items: vec![item("red", fill), item("blue", corner)],
				..Scene::new("red")
			},
			Scene {
				items: vec![item("blue", fill)],
				..Scene::new("blue")
			},
		];
		collection.validate().unwrap();
		collection
	}

	/// Mix the bus sample-exact on the clock from `start`, as the program's
	/// audio clock does.
	async fn mix(mut mixer: crate::source::Mixer, start: Instant) {
		let rate = u128::from(moq_audio::bus::Config::default().sample_rate);
		let mut clock = kio::clock::interval_at(start, Duration::from_millis(10));
		clock.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
		let mut mixed = 0;
		loop {
			let tick = clock.tick().await;
			let due = tick.saturating_duration_since(start).as_nanos() * rate / 1_000_000_000;
			mixer.advance((due - mixed) as usize);
			mixed = due;
		}
	}

	/// A compositor over running sources, read back to check pixels, whose
	/// sound mixes along with the clock.
	pub(super) struct Studio {
		pub(super) collection: Collection,
		pub(super) sources: Sources,
		pub(super) compositor: Compositor,
		pub(super) device: wgpu::Device,
		queue: wgpu::Queue,
		_origin: moq_net::origin::Producer,
		_dir: tempfile::TempDir,
	}

	impl Studio {
		pub(super) async fn new(collection: Collection) -> Self {
			Self::with_files(collection, tempfile::tempdir().unwrap()).await
		}

		/// Over sources whose files are in `dir`.
		pub(super) async fn with_files(collection: Collection, dir: tempfile::TempDir) -> Self {
			let (device, queue) = gpu().await;
			let (mut context, origin) = context(dir.path());
			context.output = moq_video::render::output(&device);
			let (bus, driver) = moq_audio::bus::Bus::new(Default::default()).unwrap();
			let begin = Instant::now();
			let (mixer, mixed) = crate::source::Mixer::new(driver, begin);
			context.bus = bus;
			context.mixed = mixed;
			tokio::task::spawn_local(mix(mixer, begin));
			let mut sources = Sources::new(context);
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			Self {
				compositor: Compositor::new(&device, &queue, collection.canvas).unwrap(),
				device,
				queue,
				collection,
				sources,
				_origin: origin,
				_dir: dir,
			}
		}

		/// The scene called `name`, which there is.
		pub(super) fn scene(&self, name: &str) -> SceneId {
			self.collection.scene_id(name).expect(name)
		}

		/// Open the scene called `name` off air.
		pub(super) fn off_air_scene(&mut self, name: &str) {
			self.compositor
				.set_off_air(&self.collection, Some(self.scene(name)))
				.unwrap();
		}

		pub(super) fn cut(&mut self) {
			let scene = self.compositor.off_air().or(self.compositor.program_scene());
			self.compositor.cut(&self.collection, scene).unwrap();
		}

		pub(super) fn transition(&mut self, transition: Transition, now: Instant) {
			let scene = self.compositor.off_air();
			self.compositor
				.transition(&self.collection, scene, transition, now)
				.unwrap();
		}

		pub(super) fn render(&mut self, now: Instant) {
			self.compositor.render(&self.collection, &self.sources, now).unwrap();
		}

		/// The canvas texture's exact RGBA rows: no 4:2:0 round trip, so a test
		/// compares the stored values.
		fn read(&mut self, texture: &wgpu::Texture) -> Vec<u8> {
			let (width, height) = (texture.width(), texture.height());
			let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
			let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
				label: None,
				size: u64::from(row * height),
				usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
				mapped_at_creation: false,
			});
			let mut encoder = self.device.create_command_encoder(&Default::default());
			encoder.copy_texture_to_buffer(
				texture.as_image_copy(),
				wgpu::TexelCopyBufferInfo {
					buffer: &buffer,
					layout: wgpu::TexelCopyBufferLayout {
						offset: 0,
						bytes_per_row: Some(row),
						rows_per_image: None,
					},
				},
				texture.size(),
			);
			self.queue.submit([encoder.finish()]);
			buffer.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
			self.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
			let width = width as usize * 4;
			let mapped = buffer.slice(..).get_mapped_range().unwrap();
			mapped
				.chunks_exact(row as usize)
				.flat_map(|row| row[..width].to_vec())
				.collect()
		}

		fn program(&mut self) -> Vec<u8> {
			let texture = self.compositor.program().clone();
			self.read(&texture)
		}
	}

	fn pixel(rgba: &[u8], x: usize, y: usize) -> [u8; 4] {
		let at = (y * 8 + x) * 4;
		rgba[at..at + 4].try_into().unwrap()
	}

	fn near(actual: [u8; 4], expected: [u8; 4]) -> bool {
		actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 1)
	}

	/// Items draw where their rect says, later items over earlier ones, and
	/// a hidden item not at all.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn items_draw_in_place_and_in_order() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			studio.off_air_scene("red");
			studio.cut();
			studio.render(Instant::now());
			let program = studio.program();
			assert_eq!(pixel(&program, 1, 1), RED);
			assert_eq!(pixel(&program, 6, 1), BLUE);
			assert_eq!(pixel(&program, 6, 6), RED);
			assert!(studio.compositor.off_air().is_none(), "taking the scene closes off air");

			studio.collection.scenes[0].items[1].visible = false;
			studio.render(Instant::now());
			assert_eq!(pixel(&studio.program(), 6, 1), RED);
		})
		.await;
	}

	/// A shape cuts its item's corners away, showing what is under them, and
	/// draws its border inside the outline.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_shape_cuts_the_corners() {
		local(async {
			let mut collection = collection();
			let blue = &mut collection.scenes[0].items[1];
			blue.rect = Rect::fill(&collection.canvas);
			blue.shape.corners = [0.5; 4];
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			studio.off_air_scene("red");
			studio.cut();
			studio.render(Instant::now());
			let program = studio.program();
			for (x, y) in [(0, 0), (7, 0), (7, 7), (0, 7)] {
				assert_eq!(pixel(&program, x, y), RED, "the corner at {x},{y} is cut away");
			}
			assert_eq!(pixel(&program, 4, 4), BLUE);
			assert_eq!(pixel(&program, 4, 1), BLUE);

			studio.collection.scenes[0].items[1].shape.border = 2.0;
			studio.render(Instant::now());
			let program = studio.program();
			assert_eq!(pixel(&program, 4, 1), [255; 4], "the border is inside the outline");
			assert_eq!(pixel(&program, 4, 4), BLUE);
			assert_eq!(pixel(&program, 0, 0), RED);
		})
		.await;
	}

	/// Straight alpha blends over what is below, and the canvas stays opaque.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn alpha_blends_over_black() {
		local(async {
			let mut collection = collection();
			collection.sources.insert(
				"red".into(),
				Source::Color {
					color: Rgba([255, 0, 0, 128]),
				},
			);
			collection.scenes[0].items.truncate(1);
			let mut studio = Studio::new(collection).await;
			studio.off_air_scene("red");
			studio.cut();
			studio.render(Instant::now());
			let actual = pixel(&studio.program(), 1, 1);
			assert!(near(actual, [128, 0, 0, 255]), "{actual:?}");
		})
		.await;
	}

	/// A fade mixes the outgoing and incoming scenes by its progress on the
	/// program clock, and lands on the incoming scene.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_fade_mixes_by_progress() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			let start = Instant::now();
			studio.off_air_scene("red");
			studio.cut();
			studio.off_air_scene("blue");
			studio.transition(FADE, start);
			assert_eq!(studio.compositor.program_scene(), Some(studio.scene("blue")));

			studio.render(start.saturating_add(Duration::from_millis(500)));
			assert!(studio.compositor.transitioning());
			let program = studio.program();
			let actual = pixel(&program, 1, 1);
			assert!(near(actual, [128, 0, 127, 255]), "{actual:?}");
			assert_eq!(pixel(&program, 6, 1), BLUE, "blue under blue stays blue");

			studio.render(start.saturating_add(Duration::from_secs(1)));
			assert!(!studio.compositor.transitioning());
			assert_eq!(pixel(&studio.program(), 1, 1), BLUE);
		})
		.await;
	}

	/// The bottom-left quarter of the 8x8 canvas.
	const CORNER: Rect = Rect {
		x: 0.0,
		y: 4.0,
		width: 4.0,
		height: 4.0,
	};

	/// Filtering one placement leaves another using the same picture unchanged.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn two_layers_share_a_picture_but_apply_their_own_filters() {
		local(async {
			let mut collection = collection();
			collection.scenes[0].items.push(Item {
				filters: vec![Filter::Opacity { amount: 0.5 }, Filter::Opacity { amount: 0.5 }],
				..Item::new("blue", CORNER)
			});
			collection.validate().unwrap();

			let mut studio = Studio::new(collection).await;
			studio.off_air_scene("red");
			studio.cut();
			studio.render(Instant::now());
			let program = studio.program();
			let actual = pixel(&program, 1, 6);
			assert!(near(actual, [191, 0, 64, 255]), "a quarter blue over red: {actual:?}");
			assert_eq!(pixel(&program, 6, 1), BLUE, "the source itself is unfiltered");
		})
		.await;
	}

	/// The top layer draws over the off-air stage and program, and over a fade rather
	/// than fading with it.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn the_top_layer_stays_over_a_fade() {
		local(async {
			let mut collection = collection();
			collection.top.push(Item::new("blue", CORNER));
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			studio.off_air_scene("red");
			studio.cut();
			studio.render(start);
			assert_eq!(pixel(&studio.program(), 1, 6), BLUE);

			studio.off_air_scene("blue");
			studio.transition(FADE, start);
			studio.render(start.saturating_add(Duration::from_millis(500)));
			let program = studio.program();
			let actual = pixel(&program, 1, 1);
			assert!(near(actual, [128, 0, 127, 255]), "{actual:?}");
			assert_eq!(pixel(&program, 1, 6), BLUE, "the top layer does not fade");
			studio.collection.scenes[1].items.clear();
			studio.render(start.saturating_add(Duration::from_millis(600)));
		})
		.await;
	}

	/// A scene showing the red scene at the top left with `items` below it.
	fn tall(items: Vec<Item>) -> Collection {
		let mut collection = collection();
		collection
			.sources
			.insert("inset".into(), Source::Scene { scene: "red".into() });
		let top = Rect {
			x: 0.0,
			y: 0.0,
			width: 4.0,
			height: 4.0,
		};
		collection.scenes.push(Scene {
			items: [Item::new("inset", top)].into_iter().chain(items).collect(),
			..Scene::new("tall")
		});
		collection.validate().unwrap();
		collection
	}

	/// The bottom left of the scene.
	const BOTTOM: Rect = Rect {
		x: 0.0,
		y: 4.0,
		width: 4.0,
		height: 4.0,
	};

	/// Two pixels from the bottom left of the output.
	fn tall_pixels(studio: &mut Studio, texture: &wgpu::Texture) -> ([u8; 4], [u8; 4]) {
		let rgba = studio.read(texture);
		let pixel = |x: usize, y: usize| -> [u8; 4] { rgba[(y * 8 + x) * 4..][..4].try_into().unwrap() };
		(pixel(1, 6), pixel(3, 6))
	}

	/// A recording draws its nested scene independently of the program fade.
	/// The off-air stage adds the top layer while the recording draws the scene alone.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn an_output_draws_its_scene_without_the_top_layer() {
		local(async {
			let mut collection = tall(vec![Item::new("red", BOTTOM)]);
			collection.top.push(Item::new("blue", BOTTOM));
			let mut studio = Studio::new(collection).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let start = Instant::now();
			studio.off_air_scene("red");
			studio.cut();
			studio
				.compositor
				.set_outputs(BTreeMap::from([(studio.scene("tall"), true)]));
			studio.render(start);
			let output = studio.compositor.output(studio.scene("tall")).unwrap();
			assert_eq!(output.canvas().unwrap(), studio.collection.canvas);
			let texture = output.texture().unwrap().clone();
			let rgba = studio.read(&texture);
			let pixel = |x: usize, y: usize| -> [u8; 4] { rgba[(y * 8 + x) * 4..][..4].try_into().unwrap() };
			assert_eq!(pixel(0, 0), RED, "the nested scene's red, shrunk");
			assert_eq!(pixel(3, 0), BLUE, "and its corner");
			assert_eq!(tall_pixels(&mut studio, &texture), (RED, RED), "its own item");
			assert_eq!(studio.compositor.layers.len(), 2, "each source is uploaded once");

			studio.off_air_scene("blue");
			studio.transition(FADE, start);
			studio.render(start.saturating_add(Duration::from_millis(500)));
			let texture = studio
				.compositor
				.output(studio.scene("tall"))
				.unwrap()
				.texture()
				.unwrap()
				.clone();
			let rgba = studio.read(&texture);
			assert_eq!(&rgba[..4], &RED, "the nested scene stays red during the fade");

			studio.off_air_scene("tall");
			studio.render(start.saturating_add(Duration::from_secs(1)));
			assert_eq!(studio.compositor.preview_canvas(), Some(studio.collection.canvas));
			let preview = studio.compositor.preview().unwrap().clone();
			assert_eq!(tall_pixels(&mut studio, &preview), (BLUE, BLUE), "the top layer");

			studio
				.compositor
				.set_outputs(BTreeMap::from([(studio.scene("tall"), false)]));
			studio.compositor.set_off_air(&studio.collection, None).unwrap();
			studio.render(start.saturating_add(Duration::from_secs(1)));
			assert!(
				studio
					.compositor
					.output(studio.scene("tall"))
					.unwrap()
					.texture()
					.is_none()
			);
			assert!(studio.compositor.off_air().is_none());
			studio.compositor.set_outputs(BTreeMap::new());
			assert!(studio.compositor.output(studio.scene("tall")).is_none());
		})
		.await;
	}

	/// A cut lands at once, even mid-fade, and an empty program is black.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_cut_ends_a_fade() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			let start = Instant::now();
			studio.render(start);
			assert_eq!(pixel(&studio.program(), 1, 1), BLACK);

			studio.off_air_scene("blue");
			studio.transition(FADE, start);
			studio.render(start.saturating_add(Duration::from_millis(500)));
			studio.off_air_scene("red");
			studio.cut();
			assert!(!studio.compositor.transitioning());
			studio.render(start.saturating_add(Duration::from_millis(600)));
			assert_eq!(pixel(&studio.program(), 1, 1), RED);
		})
		.await;
	}

	/// A refused cut or transition leaves the off-air stage untouched, while
	/// taking the stage scene closes it.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_failed_take_keeps_the_off_air_stage() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			let blue = studio.scene("blue");
			let missing = SceneId::fresh();
			studio.off_air_scene("blue");
			assert!(
				studio
					.compositor
					.set_off_air(&studio.collection, Some(missing))
					.is_err()
			);
			assert_eq!(studio.compositor.off_air(), Some(blue));
			assert!(studio.compositor.cut(&studio.collection, Some(missing)).is_err());
			assert_eq!(studio.compositor.off_air(), Some(blue));
			assert!(
				studio
					.compositor
					.transition(&studio.collection, Some(missing), FADE, Instant::now())
					.is_err()
			);
			assert_eq!(studio.compositor.off_air(), Some(blue));

			studio.compositor.cut(&studio.collection, Some(blue)).unwrap();
			assert_eq!(studio.compositor.off_air(), None);
			studio.off_air_scene("red");
			studio.off_air_scene("blue");
			assert_eq!(studio.compositor.off_air(), None, "opening program closes the stage");

			let red = studio.scene("red");
			studio.compositor.cut(&studio.collection, Some(red)).unwrap();
			studio.off_air_scene("blue");
			studio.render(Instant::now());
			let preview = studio.compositor.preview().unwrap().clone();
			let staged = studio.read(&preview);
			assert_eq!(pixel(&staged, 1, 1), BLUE, "opening off air draws its stage");
			studio.cut();
			studio.collection.scenes[1].items.clear();
			studio.render(Instant::now());
			assert_eq!(studio.read(&preview), staged, "taking the stage stops its redraw");
			assert!(
				studio.compositor.preview().is_none(),
				"idle compositor releases preview"
			);
		})
		.await;
	}

	/// A source that is not visible stays in its mailbox and never becomes a
	/// compositor layer until a visible target needs it.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn off_air_sources_skip_gpu_pulls() {
		local(async {
			let mut collection = collection();
			collection
				.sources
				.insert("unused".into(), Source::Color { color: Rgba(GREEN) });
			let mut studio = Studio::new(collection).await;
			studio.off_air_scene("red");
			studio.cut();
			studio.render(Instant::now());

			assert!(
				!studio.compositor.layers.contains_key("unused"),
				"off-air source was not uploaded"
			);
			assert!(
				studio.sources.get("unused").unwrap().next_picture().is_some(),
				"off-air source remains queued"
			);
		})
		.await;
	}

	/// A static frame with no layout or source changes records no effect or
	/// target passes after its first render.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn unchanged_frames_skip_effect_and_target_passes() {
		local(async {
			let mut collection = collection();
			collection.scenes[0].items[0].filters.push(Filter::Blur { radius: 2.0 });
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			studio.off_air_scene("red");
			studio.cut();
			let thumbnail = Thumbnail::Scene(studio.scene("blue"));
			let detail = Detail {
				rate: studio.collection.canvas.framerate,
				..Detail::default()
			};
			studio.compositor.set_thumbnails([(thumbnail.clone(), detail)]);
			studio.render(Instant::now());
			assert!(studio.compositor.effects.ran.0 > 0, "the first render drew passes");

			studio.compositor.set_outputs(BTreeMap::new());
			studio.compositor.set_thumbnails([(thumbnail, detail)]);
			studio.render(Instant::now());
			assert_eq!(
				studio.compositor.effects.ran,
				(0, 0),
				"the unchanged render was skipped"
			);
		})
		.await;
	}

	/// Portrait placement renders from a revision without cloning the collection.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn portrait_draws_without_collection_clone() {
		local(async {
			let mut studio = Studio::new(dual()).await;
			studio.compositor.fit(&studio.collection).unwrap();
			studio.off_air_scene("a");
			studio.cut();
			studio.compositor.set_layout_revision(1);
			studio.render(Instant::now());
			let layout_gen = studio.compositor.layout_gen;
			assert_eq!(studio.compositor.layout_clones, 0);
			assert!(studio.compositor.layout_snapshot.is_none());
			assert!(studio.compositor.portrait().is_some(), "portrait output rendered");

			studio.render(Instant::now());
			assert_eq!(studio.compositor.layout_gen, layout_gen);
		})
		.await;
	}

	/// Transition and off-air targets are released once the compositor is idle,
	/// in both landscape and portrait views.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn idle_compositor_holds_no_transient_targets() {
		local(async {
			let mut studio = Studio::new(dual()).await;
			studio.compositor.fit(&studio.collection).unwrap();
			studio.off_air_scene("a");
			studio.cut();
			studio.render(Instant::now());
			assert!(studio.compositor.view.preview.is_none());
			assert!(studio.compositor.portrait.as_ref().unwrap().preview.is_none());

			studio.off_air_scene("b");
			studio.render(Instant::now());
			assert!(studio.compositor.view.preview.is_some());
			assert!(studio.compositor.portrait.as_ref().unwrap().preview.is_some());
			studio.cut();
			studio.render(Instant::now());
			assert!(studio.compositor.view.preview.is_none());
			assert!(studio.compositor.portrait.as_ref().unwrap().preview.is_none());

			let start = Instant::now();
			studio.off_air_scene("a");
			studio.transition(FADE, start);
			studio.render(start.saturating_add(Duration::from_millis(500)));
			assert!(studio.compositor.view.program.incoming.is_some());
			assert!(studio.compositor.view.program.outgoing.is_none());
			assert!(studio.compositor.portrait.as_ref().unwrap().program.incoming.is_some());
			assert!(studio.compositor.portrait.as_ref().unwrap().program.outgoing.is_none());

			studio.render(start.saturating_add(Duration::from_secs(1)));
			assert!(studio.compositor.view.program.incoming.is_none());
			assert!(studio.compositor.view.program.outgoing.is_none());
			assert!(studio.compositor.portrait.as_ref().unwrap().program.incoming.is_none());
			assert!(studio.compositor.portrait.as_ref().unwrap().program.outgoing.is_none());
			assert!(studio.compositor.transient.is_empty());
		})
		.await;
	}

	/// An 8x4 show going out in portrait too, at 4x8. Scene "a": red filling
	/// each picture, blue over the landscape one's right half alone, and
	/// green over the portrait one's bottom half alone. Scene "b": blue
	/// filling the landscape picture, fitted in the portrait one.
	fn dual() -> Collection {
		let mut collection = collection();
		collection.canvas = Canvas {
			width: 8,
			height: 4,
			framerate: 30,
		};
		collection.portrait = true;
		collection
			.sources
			.insert("green".into(), Source::Color { color: Rgba(GREEN) });
		let rect = |x, y, width, height| Rect { x, y, width, height };
		let placed = |rect| {
			Some(crate::Placement {
				rect,
				crop: Crop::default(),
			})
		};
		collection.scenes = vec![
			Scene {
				items: vec![
					Item {
						portrait: placed(rect(0.0, 0.0, 4.0, 8.0)),
						..Item::new("red", rect(0.0, 0.0, 8.0, 4.0))
					},
					Item {
						format: Some(Format::Landscape),
						..Item::new("blue", rect(4.0, 0.0, 4.0, 4.0))
					},
					Item {
						format: Some(Format::Portrait),
						portrait: placed(rect(0.0, 4.0, 4.0, 4.0)),
						..Item::new("green", rect(0.0, 0.0, 8.0, 4.0))
					},
				],
				..Scene::new("a")
			},
			Scene {
				items: vec![Item::new("blue", rect(0.0, 0.0, 8.0, 4.0))],
				..Scene::new("b")
			},
		];
		collection.validate().unwrap();
		collection
	}

	/// Each picture draws the scene on program with its layers placed there, a
	/// layer shown in one format only in that one, and a cut and a fade go
	/// through both at once.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn both_pictures_follow_the_program() {
		local(async {
			let mut studio = Studio::new(dual()).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let portrait = |studio: &mut Studio| {
				let (texture, canvas) = studio.compositor.portrait().unwrap();
				assert_eq!((canvas.width, canvas.height), (4, 8));
				let texture = texture.clone();
				studio.read(&texture)
			};
			let start = Instant::now();
			studio.off_air_scene("a");
			studio.cut();
			studio.render(start);
			let landscape = studio.program();
			assert_eq!(pixel(&landscape, 1, 1), RED);
			assert_eq!(pixel(&landscape, 6, 1), BLUE, "shown in landscape");
			let turned = portrait(&mut studio);
			assert_eq!(texel(&turned, 4, 1, 1), RED);
			assert_eq!(texel(&turned, 4, 1, 6), GREEN, "shown in portrait");
			assert!(!turned.as_chunks::<4>().0.contains(&BLUE), "shown in landscape alone");

			// "b" fills the landscape picture and is fitted, 4x2, across the
			// middle of the portrait one.
			studio.off_air_scene("b");
			studio.transition(FADE, start);
			studio.render(start.saturating_add(Duration::from_millis(500)));
			let turned = portrait(&mut studio);
			let fading = texel(&turned, 4, 1, 6);
			assert!((126..=129).contains(&fading[1]) && fading[0] == 0, "{fading:?}");
			studio.cut();
			studio.render(start.saturating_add(Duration::from_millis(600)));
			let turned = portrait(&mut studio);
			assert_eq!(texel(&turned, 4, 1, 3), BLUE);
			assert_eq!(texel(&turned, 4, 1, 1), BLACK);
			assert_eq!(texel(&turned, 4, 1, 6), BLACK);
		})
		.await;
	}

	/// A layer showing a nested scene shows the scene's
	/// portrait arrangement in the portrait picture, 9:16, at a place shaped
	/// for it: one covering the landscape canvas covers the portrait one.
	/// The landscape picture shows its landscape arrangement.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_scene_source_shows_its_portrait_picture_in_portrait() {
		local(async {
			let mut collection = dual();
			collection
				.sources
				.insert("scene a".into(), Source::Scene { scene: "a".into() });
			let item = Item::new("scene a", Rect::fill(&collection.canvas));
			collection.scenes.push(Scene {
				items: vec![item.clone()],
				..Scene::new("c")
			});
			collection.validate().unwrap();
			let placed = collection.placement(&item, Format::Portrait);
			assert_eq!(placed.rect, Rect::fill(&collection.canvas.turned()));
			let mut studio = Studio::new(collection).await;
			studio.compositor.fit(&studio.collection).unwrap();
			studio.off_air_scene("c");
			studio.cut();
			studio.render(Instant::now());
			let landscape = studio.program();
			assert_eq!(pixel(&landscape, 1, 1), RED);
			assert_eq!(pixel(&landscape, 6, 1), BLUE);
			assert!(
				!landscape.as_chunks::<4>().0.contains(&GREEN),
				"a's portrait-only layer"
			);
			let (texture, _) = studio.compositor.portrait().unwrap();
			let texture = texture.clone();
			let turned = studio.read(&texture);
			// "a" in portrait: red, green over its bottom half.
			assert_eq!(texel(&turned, 4, 1, 1), RED);
			assert_eq!(texel(&turned, 4, 1, 6), GREEN);
			assert!(!turned.as_chunks::<4>().0.contains(&BLUE), "a's landscape-only layer");
		})
		.await;
	}

	/// A scene's portrait thumbnail draws it as the portrait picture
	/// does, and the portrait off-air stage the scene open off air.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_portrait_thumbnail_and_off_air_draw_the_portrait_picture() {
		local(async {
			let mut studio = Studio::new(dual()).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let detail = Detail { side: 8, rate: 30 };
			studio.compositor.set_thumbnails([
				(Thumbnail::Portrait(studio.scene("a")), detail),
				(Thumbnail::Scene(studio.scene("a")), detail),
			]);
			studio.off_air_scene("a");
			studio.render(Instant::now());
			let texture = studio
				.compositor
				.thumbnail(&Thumbnail::Portrait(studio.scene("a")))
				.unwrap()
				.clone();
			assert_eq!((texture.width(), texture.height()), (4, 8));
			let thumbnail = studio.read(&texture);
			assert_eq!(texel(&thumbnail, 4, 1, 1), RED);
			assert_eq!(texel(&thumbnail, 4, 1, 6), GREEN);
			let texture = studio
				.compositor
				.thumbnail(&Thumbnail::Scene(studio.scene("a")))
				.unwrap()
				.clone();
			assert_eq!((texture.width(), texture.height()), (8, 4));
			let (texture, _) = studio.compositor.portrait_preview().unwrap();
			let texture = texture.clone();
			let preview = studio.read(&texture);
			assert_eq!(texel(&preview, 4, 1, 6), GREEN);
		})
		.await;
	}

	/// Halfway through a slide to the left, eased to half the canvas, the
	/// outgoing scene's right half shows on the left and the incoming scene's
	/// left half on the right; a wipe leaves the outgoing scene in place and
	/// uncovers the incoming one where the slide brought it in.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_slide_pushes_and_a_wipe_uncovers() {
		local(async {
			let mut collection = collection();
			collection.sources.insert(
				"green".into(),
				Source::Color {
					color: Rgba([0, 255, 0, 255]),
				},
			);
			collection.scenes[1].items = vec![Item::new(
				"green",
				Rect {
					x: 0.0,
					y: 0.0,
					width: 4.0,
					height: 8.0,
				},
			)];
			let mut studio = Studio::new(collection).await;
			let duration = Duration::from_secs(1);
			for (transition, expected) in [
				(
					Transition::Slide {
						duration,
						direction: Direction::Left,
					},
					[BLUE, RED, GREEN, GREEN],
				),
				(
					Transition::Wipe {
						duration,
						direction: Direction::Left,
					},
					[RED, RED, BLACK, BLACK],
				),
				(
					Transition::Wipe {
						duration,
						direction: Direction::Down,
					},
					[GREEN, RED, BLACK, RED],
				),
			] {
				let start = Instant::now();
				studio.off_air_scene("red");
				studio.cut();
				studio.off_air_scene("blue");
				studio.transition(transition.clone(), start);
				studio.render(start.saturating_add(Duration::from_millis(500)));
				let program = studio.program();
				let actual = [(1, 1), (1, 6), (6, 1), (6, 6)].map(|(x, y)| pixel(&program, x, y));
				assert_eq!(actual, expected, "{transition:?}");
			}
		})
		.await;
	}

	/// A source with no new picture repeats its last one; an edited source never
	/// shows the old one's picture, and a removed source disappears.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_stalled_source_repeats_its_last_picture() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			studio.off_air_scene("blue");
			studio.cut();
			studio.render(Instant::now());
			assert!(studio.sources.get("blue").unwrap().take().is_none(), "drawn once");
			studio.render(Instant::now());
			assert_eq!(pixel(&studio.program(), 1, 1), BLUE);

			// An offline broadcast has no picture yet, so it draws nothing.
			studio.collection.sources.insert(
				"blue".into(),
				Source::Broadcast {
					path: "room/offline".into(),
				},
			);
			let drivers = studio.sources.sync(&studio.collection);
			start(&studio.sources, drivers).await;
			studio.render(Instant::now());
			assert_eq!(pixel(&studio.program(), 1, 1), BLACK);

			studio.collection.sources.remove("blue");
			studio.collection.scenes.clear();
			studio.render(Instant::now());
			assert_eq!(pixel(&studio.program(), 1, 1), BLACK);
		})
		.await;
	}

	/// A picture the GPU cannot hold says why, rather than leaving its source
	/// live and missing from the canvas.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_picture_that_cannot_draw_reports_why() {
		local(async {
			let mut collection = collection();
			let mut studio = Studio::new(collection.clone()).await;
			let limit = studio.compositor.device.limits().max_texture_dimension_2d;
			image::RgbaImage::new(limit + 1, 1)
				.save(studio._dir.path().join("wide.png"))
				.unwrap();
			collection.sources.insert(
				"red".into(),
				Source::Image {
					path: studio._dir.path().join("wide.png"),
				},
			);
			let drivers = studio.sources.sync(&collection);
			start(&studio.sources, drivers).await;
			studio.collection = collection;
			studio.off_air_scene("red");
			studio.cut();
			studio.render(Instant::now());
			let err = studio.compositor.error("red").expect("the picture failed");
			assert!(err.contains("texture limit"), "{err}");
			assert!(studio.compositor.error("blue").is_none());
		})
		.await;
	}

	/// The program of `collection` with scene "red" cut to it, its files in `dir`.
	async fn drawn(collection: Collection, dir: tempfile::TempDir) -> Vec<u8> {
		let mut studio = Studio::with_files(collection, dir).await;
		studio.off_air_scene("red");
		studio.cut();
		studio.render(Instant::now());
		studio.program()
	}

	/// Scene "red" as `items` alone, over black.
	fn showing(items: Vec<Item>) -> Collection {
		let mut collection = collection();
		collection.scenes[0].items = items;
		collection.validate().unwrap();
		collection
	}

	fn rgb(rgb: [u8; 3]) -> [u8; 4] {
		[rgb[0], rgb[1], rgb[2], 255]
	}

	/// Each CSS color filter maps a color as the spec's matrix does, clamping
	/// after each filter rather than once at the end.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn color_filters_follow_css() {
		let cases = [
			(vec![Filter::Grayscale { amount: 1.0 }], [118, 118, 118]),
			(vec![Filter::Sepia { amount: 1.0 }], [165, 147, 114]),
			(vec![Filter::Invert { amount: 1.0 }], [55, 155, 205]),
			(vec![Filter::Brightness { amount: 0.5 }], [100, 50, 25]),
			(vec![Filter::Contrast { amount: 0.0 }], [128, 128, 128]),
			(vec![Filter::Saturate { amount: 0.0 }], [118, 118, 118]),
			(vec![Filter::HueRotate { degrees: 180.0 }], [35, 135, 185]),
			(vec![Filter::Opacity { amount: 0.5 }], [100, 50, 25]),
			(
				vec![Filter::Brightness { amount: 2.0 }, Filter::Brightness { amount: 0.5 }],
				[128, 100, 50],
			),
		];
		local(async {
			for (filters, expected) in cases {
				let mut collection = collection();
				collection.sources.insert(
					"tan".into(),
					Source::Color {
						color: Rgba([200, 100, 50, 255]),
					},
				);
				collection.scenes[0].items = vec![Item {
					filters: filters.clone(),
					..Item::new("tan", Rect::fill(&collection.canvas))
				}];
				let program = drawn(collection, tempfile::tempdir().unwrap()).await;
				let actual = pixel(&program, 3, 3);
				assert!(near(actual, rgb(expected)), "{filters:?}: {actual:?}");
			}
		})
		.await;
	}

	/// A crop trims the picture and stretches the rest over the item: an image
	/// red on its left half and blue on its right shows blue where red was.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_crop_fills_the_item() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			image::RgbaImage::from_fn(8, 8, |x, _| image::Rgba(if x < 4 { RED } else { BLUE }))
				.save(dir.path().join("halves.png"))
				.unwrap();
			let mut collection = collection();
			collection.sources.insert(
				"halves".into(),
				Source::Image {
					path: "halves.png".into(),
				},
			);
			let fill = Rect::fill(&collection.canvas);
			collection.scenes[0].items = vec![Item {
				crop: crate::Crop {
					left: 0.5,
					..Default::default()
				},
				..Item::new("halves", fill)
			}];
			let program = drawn(collection, dir).await;
			assert_eq!(pixel(&program, 3, 4), BLUE);
		})
		.await;
	}

	/// A blur is a Gaussian of the picture that fades into transparency past
	/// its edges, as CSS's edge mode none: a blue square bleeds onto the black
	/// around it by the discrete Gaussian's weights.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_blur_spreads_past_the_edges() {
		local(async {
			let square = Rect {
				x: 2.0,
				y: 2.0,
				width: 4.0,
				height: 4.0,
			};
			let program = drawn(
				showing(vec![Item {
					filters: vec![Filter::Blur { radius: 1.0 }],
					..Item::new("blue", square)
				}]),
				tempfile::tempdir().unwrap(),
			)
			.await;
			// The weights of offsets 0 to 3 at a standard deviation of 1.
			let weight = |offset: i32| (-(offset * offset) as f32 / 2.0).exp();
			let total: f32 = (-3..=3).map(weight).sum();
			let covered = |offsets: std::ops::RangeInclusive<i32>| offsets.map(weight).sum::<f32>() / total;
			// One pixel left of the square, on its second row.
			let expected = covered(1..=3) * covered(-1..=2) * 255.0;
			let actual = pixel(&program, 1, 3);
			assert!(
				near(actual, [0, 0, expected.round() as u8, 255]),
				"{actual:?} vs {expected}"
			);
			assert_eq!(pixel(&program, 1, 3), pixel(&program, 6, 4), "symmetric");
		})
		.await;
	}

	/// A blur many pixels wide is drawn on halved rasters, still matching the
	/// Gaussian of a square to within a few levels.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_wide_blur_matches_the_gaussian() {
		local(async {
			let mut collection = collection();
			collection.canvas = Canvas {
				width: 64,
				height: 64,
				framerate: 30,
			};
			collection.scenes[0].items = vec![Item {
				filters: vec![Filter::Blur { radius: 10.0 }],
				..Item::new("blue", Rect::fill(&collection.canvas))
			}];
			let program = drawn(collection, tempfile::tempdir().unwrap()).await;
			let at = |x: usize, y: usize| program[(y * 64 + x) * 4 + 2];
			// The share of a Gaussian of deviation 10, centered half a pixel
			// inside an edge, that falls inside: Φ(0.05).
			let edge = 0.52;
			let cases = [
				((32, 32), 255.0),
				((0, 32), edge * 255.0),
				((0, 0), edge * edge * 255.0),
			];
			for ((x, y), expected) in cases {
				let actual = f32::from(at(x, y));
				assert!((actual - expected).abs() <= 4.0, "({x}, {y}): {actual} vs {expected}");
			}
		})
		.await;
	}

	/// A drop shadow is the picture's shape, offset and filled, under it.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_drop_shadow_falls_under() {
		local(async {
			let square = Rect {
				x: 2.0,
				y: 2.0,
				width: 2.0,
				height: 2.0,
			};
			let program = drawn(
				showing(vec![Item {
					filters: vec![Filter::DropShadow {
						x: 1.0,
						y: 2.0,
						blur: 0.0,
						color: Rgba([255, 0, 0, 128]),
					}],
					..Item::new("blue", square)
				}]),
				tempfile::tempdir().unwrap(),
			)
			.await;
			assert_eq!(pixel(&program, 3, 3), BLUE, "the picture over its shadow");
			let actual = pixel(&program, 4, 5);
			assert!(near(actual, [128, 0, 0, 255]), "the shadow alone: {actual:?}");
			assert_eq!(pixel(&program, 4, 2), BLACK, "beside both");
		})
		.await;
	}

	/// A chroma key hides its color and keeps the rest.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn chroma_key_hides_green_and_keeps_blue() {
		local(async {
			let mut collection = collection();
			let green = Rgba([0, 255, 0, 255]);
			collection
				.sources
				.insert("green".into(), Source::Color { color: green });
			let chroma = Filter::ChromaKey {
				color: green,
				similarity: 0.4,
				smoothness: 0.08,
				spill: 0.1,
			};
			let left = Rect {
				x: 0.0,
				y: 0.0,
				width: 4.0,
				height: 8.0,
			};
			let right = Rect { x: 4.0, ..left };
			let keyed = |source: &str, rect, filter: &Filter| Item {
				filters: vec![filter.clone()],
				..Item::new(source, rect)
			};
			collection.scenes[0].items = vec![
				Item::new("red", Rect::fill(&collection.canvas)),
				keyed("green", left, &chroma),
				keyed("blue", right, &chroma),
			];
			let program = drawn(collection, tempfile::tempdir().unwrap()).await;
			assert_eq!(pixel(&program, 1, 6), RED, "green is keyed out");
			assert_eq!(pixel(&program, 6, 6), BLUE, "blue is kept");
		})
		.await;
	}

	/// A scaled picture mixes its texels premultiplied, so the color of a
	/// transparent texel does not bleed into the fading edge of a still.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn scaling_bleeds_no_transparent_color() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			// Red beside a transparent green, which straight mixing tints the
			// edge with.
			image::RgbaImage::from_fn(2, 1, |x, _| image::Rgba(if x == 0 { RED } else { [0, 255, 0, 0] }))
				.save(dir.path().join("logo.png"))
				.unwrap();
			let mut collection = collection();
			collection.sources.insert(
				"logo".into(),
				Source::Image {
					path: "logo.png".into(),
				},
			);
			let row = |source: &str, y| {
				Item::new(
					source,
					Rect {
						x: 0.0,
						y,
						width: 8.0,
						height: 2.0,
					},
				)
			};
			collection.scenes[0].items = vec![row("logo", 0.0)];
			let program = drawn(collection, dir).await;

			for x in 0..8 {
				let logo = pixel(&program, x, 0);
				assert_eq!(logo[1..3], [0, 0], "logo at {x}: {logo:?}");
			}
			assert_eq!(pixel(&program, 0, 0), RED);
			let edge = pixel(&program, 3, 0)[0];
			assert!(0 < edge && edge < 255, "the logo's edge fades: {edge}");
			assert_eq!(pixel(&program, 7, 0), BLACK);
		})
		.await;
	}

	/// A resize draws the next frame on textures of the new size, with items
	/// where their pixels say, a blur reaching the canvas's
	/// new width, a canvas the GPU cannot hold changes nothing, and a scene
	/// grown since the last fit is not drawn.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_resize_draws_the_new_canvas() {
		local(async {
			let mut collection = collection();
			collection.sources.insert(
				"tint".into(),
				Source::Color {
					color: Rgba([0, 0, 255, 255]),
				},
			);
			let mut studio = Studio::new(collection).await;
			studio.off_air_scene("red");
			studio.cut();
			studio.render(Instant::now());
			let old = studio.compositor.program().clone();

			let wide = Canvas {
				width: 16,
				..studio.collection.canvas
			};
			studio.collection.canvas = wide;
			studio.compositor.fit(&studio.collection).unwrap();
			assert_ne!(studio.compositor.program(), &old, "a new texture");
			let fill = Rect::fill(&wide);
			studio.collection.scenes[0].items = vec![
				Item::new("red", Rect { width: 8.0, ..fill }),
				Item {
					filters: vec![Filter::Blur { radius: 1.0 }],
					..Item::new("tint", fill)
				},
			];
			studio.render(Instant::now());
			let program = studio.program();
			assert_eq!(program.len(), 16 * 8 * 4);
			let pixel = |x: usize, y: usize| -> [u8; 4] {
				let at = (y * 16 + x) * 4;
				program[at..at + 4].try_into().unwrap()
			};
			assert!(near(pixel(4, 4), BLUE), "drawn over red: {:?}", pixel(4, 4));
			assert!(near(pixel(12, 4), BLUE), "drawn past the old width: {:?}", pixel(12, 4));

			let limit = studio.compositor.device.limits().max_texture_dimension_2d;
			let huge = Canvas {
				width: limit + 2,
				..wide
			};
			let refused = |canvas: Canvas| {
				let mut collection = studio.collection.clone();
				collection.canvas = canvas;
				collection
			};
			assert!(matches!(studio.compositor.fit(&refused(huge)), Err(Error::Invalid(_))));
			let empty = Canvas { width: 0, ..wide };
			assert!(matches!(studio.compositor.fit(&refused(empty)), Err(Error::Invalid(_))));
			assert_eq!(studio.compositor.canvas(), wide);

			// A canvas grown without a fit is refused.
			let mut grown = studio.collection.clone();
			grown.canvas.width = 32;
			let render = studio.compositor.render(&grown, &studio.sources, Instant::now());
			assert!(matches!(render, Err(Error::Invalid(_))));
		})
		.await;
	}

	/// Two scenes that swap names mid-fade stay where they are, one leaving
	/// the program for the other, now off air, and undoing the swap moves
	/// neither; a scene the collection lost leaves them all, even while
	/// another has its name.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn scenes_swapping_names_stay_where_they_are() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			let start = Instant::now();
			let (red, blue) = (studio.scene("red"), studio.scene("blue"));
			studio.off_air_scene("red");
			studio.cut();
			studio.compositor.set_outputs(BTreeMap::from([(red, false)]));
			studio.off_air_scene("blue");
			studio.transition(FADE, start);

			let mut draft = studio.collection.draft("Swap names");
			draft.rename_scene(0, "swap").unwrap();
			draft.rename_scene(1, "red").unwrap();
			draft.rename_scene(0, "blue").unwrap();
			let edit = draft.finish().unwrap();
			for (edit, name) in [(edit.inverse(), "red"), (edit, "blue")].into_iter().rev() {
				studio.collection.apply(&edit).unwrap();
				studio.compositor.retain(&studio.collection);
				assert_eq!(studio.scene(name), red);
				assert_eq!(studio.compositor.off_air(), None);
				assert_eq!(studio.compositor.on_air().collect::<Vec<_>>(), [blue, red]);
				assert!(studio.compositor.output(red).is_some());
				studio.render(start.saturating_add(Duration::from_millis(500)));
				let actual = pixel(&studio.program(), 1, 1);
				assert!(near(actual, [128, 0, 127, 255]), "still fading from red: {actual:?}");
			}

			// A scene the collection no longer has, as a reload can leave, is
			// dropped, though another now has its name.
			studio.compositor.set_off_air(&studio.collection, Some(red)).unwrap();
			studio.collection.scenes.remove(0);
			studio.collection.scenes[0].name = "red".into();
			studio.compositor.retain(&studio.collection);
			assert_eq!(studio.compositor.off_air(), None);
			assert_eq!(studio.compositor.on_air().collect::<Vec<_>>(), [blue]);
			assert!(studio.compositor.output(red).is_none());
			studio.collection.scenes[0] = Scene::new("red");
			studio.compositor.retain(&studio.collection);
			assert_eq!(studio.compositor.off_air(), None);
			assert_eq!(studio.compositor.program_scene(), None);
		})
		.await;
	}

	/// Text shows where its layer is, over a box of its own, and an edit
	/// shows on the next frame, with none blank between.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn an_edited_text_shows_on_the_next_frame() {
		local(async {
			// Spaces, so the picture is the box alone.
			let text = |background| {
				Source::Text(crate::Text {
					size: 8,
					background: Some(crate::Rgba(background)),
					..crate::Text::new("   ")
				})
			};
			let mut collection = collection();
			collection.sources.insert("title".into(), text(GREEN));
			let left = Rect {
				width: 4.0,
				..Rect::fill(&collection.canvas)
			};
			let fill = Rect::fill(&collection.canvas);
			collection.scenes[0].items = vec![Item::new("red", fill), Item::new("title", left)];
			let mut studio = Studio::new(collection).await;
			studio.off_air_scene("red");
			studio.cut();
			studio.render(Instant::now());
			assert_eq!(pixel(&studio.program(), 1, 1), GREEN);
			assert_eq!(pixel(&studio.program(), 6, 1), RED);

			studio.collection.sources.insert("title".into(), text(BLUE));
			// Its driver need not run first.
			let _drivers = studio.sources.sync(&studio.collection);
			studio.render(Instant::now());
			assert_eq!(pixel(&studio.program(), 1, 1), BLUE);
		})
		.await;
	}

	/// `collection()` with a scene source drawing each of its scenes, named
	/// after it with ` scene`, and `scene` added showing `items`.
	fn nesting(items: Vec<Item>) -> Collection {
		let mut collection = collection();
		for scene in ["red", "blue"] {
			let source = Source::Scene { scene: scene.into() };
			collection.sources.insert(format!("{scene} scene"), source);
		}
		collection.scenes.push(Scene {
			items,
			..Scene::new("scene")
		});
		collection.validate().unwrap();
		collection
	}

	/// A scene source draws its scene's items, scaled and cropped like any
	/// picture, and transparent where the scene draws nothing. It is drawn once
	/// however many items show it, and not at all once nothing drawn does.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_scene_source_draws_its_scene() {
		local(async {
			let fill = Rect::fill(&collection().canvas);
			let mut collection = nesting(vec![
				Item::new("blue", fill),
				// The red scene, red with blue over its top-right quarter.
				Item::new("red scene", CORNER),
				Item {
					visible: false,
					..Item::new("red scene", fill)
				},
				// Again, over the top-left quarter.
				Item::new("red scene", Rect { y: 0.0, ..CORNER }),
			]);
			// Blue over the top-right quarter alone, transparent elsewhere.
			collection.scenes.push(Scene {
				items: vec![Item {
					id: Id::fresh(),
					..collection.scenes[0].items[1].clone()
				}],
				..Scene::new("corner")
			});
			let corner = Source::Scene { scene: "corner".into() };
			collection.sources.insert("corner scene".into(), corner);
			collection.scenes[1].items = vec![Item::new("red", fill), Item::new("corner scene", fill)];
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;

			studio.off_air_scene("scene");
			studio.cut();
			studio.render(Instant::now());
			let program = studio.program();
			assert_eq!(pixel(&program, 0, 7), RED, "the red scene's red");
			assert_eq!(pixel(&program, 3, 4), BLUE, "the red scene's corner");
			assert_eq!(pixel(&program, 6, 6), BLUE, "under it");
			assert_eq!(pixel(&program, 0, 0), RED, "shown twice");
			assert_eq!(
				studio.compositor.view.nested.get(&studio.scene("red")).map(Vec::len),
				Some(1)
			);

			studio.off_air_scene("blue");
			studio.cut();
			studio.render(Instant::now());
			let program = studio.program();
			assert_eq!(pixel(&program, 1, 1), RED, "through the nested scene");
			assert_eq!(pixel(&program, 6, 1), BLUE);
			let drawn: Vec<&SceneId> = studio.compositor.view.nested.keys().collect();
			assert_eq!(drawn, [&studio.scene("corner")], "only what is drawn");
		})
		.await;
	}

	/// A filter reading around each pixel, such as a blur, reads the nested
	/// scene drawn this render, not the last one.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_blur_reads_the_nested_scene_drawn_now() {
		local(async {
			let fill = Rect::fill(&collection().canvas);
			let blurred = Item {
				filters: vec![Filter::Blur { radius: 0.5 }],
				..Item::new("blue scene", fill)
			};
			let mut studio = Studio::new(nesting(vec![blurred])).await;
			studio.off_air_scene("scene");
			studio.cut();
			studio.render(Instant::now());
			let actual = pixel(&studio.program(), 4, 4);
			assert!(near(actual, BLUE), "{actual:?}");
		})
		.await;
	}

	/// The texel at `x`, `y` of a `width`-wide texture's rows.
	fn texel(rgba: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
		let at = (y * width + x) * 4;
		rgba[at..at + 4].try_into().unwrap()
	}

	/// `collection()` with a 512x256 scene "wide": red, under blue over its
	/// right half.
	fn wide() -> Collection {
		let mut collection = collection();
		collection.canvas.width = 512;
		collection.canvas.height = 256;
		let right = Rect {
			x: 256.0,
			y: 0.0,
			width: 256.0,
			height: 256.0,
		};
		let fill = Rect {
			x: 0.0,
			y: 0.0,
			width: 512.0,
			height: 256.0,
		};
		collection.scenes.push(Scene {
			items: vec![Item::new("red", fill), Item::new("blue", right)],
			..Scene::new("wide")
		});
		collection.validate().unwrap();
		collection
	}

	/// A thumbnail shows its scene at the scene's shape, scaled down, from the
	/// first render after it is named until it is left out; one of a scene
	/// that does not exist shows nothing.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_thumbnail_shows_its_scene_scaled_down_while_shown() {
		local(async {
			let mut studio = Studio::new(wide()).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let wide = Thumbnail::Scene(studio.scene("wide"));
			let missing = Thumbnail::Scene(SceneId::fresh());
			studio
				.compositor
				.set_thumbnails([wide.clone(), missing.clone()].map(|thumbnail| (thumbnail, Detail::default())));
			assert!(studio.compositor.thumbnail(&wide).is_none(), "not drawn yet");

			studio.render(Instant::now());
			let texture = studio.compositor.thumbnail(&wide).expect("drawn").clone();
			assert_eq!(
				(texture.width(), texture.height()),
				(Detail::default().side, Detail::default().side / 2)
			);
			let rgba = studio.read(&texture);
			assert_eq!(texel(&rgba, 256, 64, 64), RED);
			assert_eq!(texel(&rgba, 256, 192, 64), BLUE);
			assert!(studio.compositor.thumbnail(&missing).is_none());

			studio.compositor.set_thumbnails([]);
			assert!(studio.compositor.thumbnail(&wide).is_none(), "forgotten");
		})
		.await;
	}

	/// Each thumbnail is redrawn a few times a second on the program clock,
	/// and two named at once on different renders.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn thumbnails_redraw_a_few_times_a_second_on_renders_of_their_own() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			let period = (studio.collection.canvas.framerate / Detail::default().rate) as usize;
			assert!(period > 2, "a period long enough to tell the renders apart");
			let (first, second) = (
				Thumbnail::Scene(studio.scene("blue")),
				Thumbnail::Scene(studio.scene("red")),
			);
			studio
				.compositor
				.set_thumbnails([first.clone(), second.clone()].map(|thumbnail| (thumbnail, Detail::default())));
			studio.render(Instant::now());
			let corner = |studio: &mut Studio, thumbnail: &Thumbnail| {
				let texture = studio.compositor.thumbnail(thumbnail).unwrap().clone();
				pixel(&studio.read(&texture), 1, 1)
			};
			assert_eq!(corner(&mut studio, &first), BLUE);
			assert_eq!(corner(&mut studio, &second), RED);

			// Both scenes turn green, and each thumbnail shows it on its own
			// render, a period apart from its last.
			studio
				.collection
				.sources
				.insert("green".into(), Source::Color { color: Rgba(GREEN) });
			let fill = Rect::fill(&studio.collection.canvas);
			for scene in &mut studio.collection.scenes {
				scene.items = vec![Item::new("green", fill)];
			}
			let drivers = studio.sources.sync(&studio.collection);
			start(&studio.sources, drivers).await;
			let mut redrawn = Vec::new();
			for render in 1..=period {
				studio.render(Instant::now());
				for (name, thumbnail) in [("first", &first), ("second", &second)] {
					if corner(&mut studio, thumbnail) == GREEN && !redrawn.iter().any(|(at, _)| at == &name) {
						redrawn.push((name, render));
					}
				}
			}
			assert_eq!(redrawn.len(), 2, "each redrawn within a period: {redrawn:?}");
			assert_ne!(redrawn[0].1, redrawn[1].1, "on different renders: {redrawn:?}");
			assert!(
				redrawn.iter().all(|(_, render)| *render > 1),
				"not at once: {redrawn:?}"
			);
		})
		.await;
	}

	/// The scene on program is sampled from the program, top layer and all,
	/// rather than drawn again; a scene off program is drawn alone.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_thumbnail_of_the_scene_on_program_samples_the_program() {
		local(async {
			let mut collection = collection();
			let corner = Rect {
				x: 0.0,
				y: 0.0,
				width: 4.0,
				height: 4.0,
			};
			collection.top.push(Item::new("blue", corner));
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			studio.off_air_scene("red");
			studio.cut();
			let (on, off) = (
				Thumbnail::Scene(studio.scene("red")),
				Thumbnail::Scene(studio.scene("blue")),
			);
			studio
				.compositor
				.set_thumbnails([on.clone(), off.clone()].map(|thumbnail| (thumbnail, Detail::default())));
			studio.render(Instant::now());
			let texture = studio.compositor.thumbnail(&on).unwrap().clone();
			let rgba = studio.read(&texture);
			assert_eq!(pixel(&rgba, 1, 1), BLUE, "the top layer");
			assert_eq!(pixel(&rgba, 1, 6), RED);
			let texture = studio.compositor.thumbnail(&off).unwrap().clone();
			assert!(studio.read(&texture).chunks(4).all(|texel| texel == BLUE));
		})
		.await;
	}

	/// The scene off air is sampled from the off-air stage, top layer and all,
	/// while the stage is drawn, and drawn alone while it is not.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_thumbnail_of_the_scene_off_air_samples_the_off_air_stage() {
		local(async {
			let mut collection = collection();
			let corner = Rect {
				x: 0.0,
				y: 0.0,
				width: 4.0,
				height: 4.0,
			};
			collection.top.push(Item::new("red", corner));
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			studio.off_air_scene("red");
			studio.cut();
			studio.off_air_scene("blue");
			let blue = Thumbnail::Scene(studio.scene("blue"));
			studio.compositor.set_thumbnails([(blue.clone(), Detail::default())]);
			studio.render(Instant::now());
			let texture = studio.compositor.thumbnail(&blue).unwrap().clone();
			let rgba = studio.read(&texture);
			assert_eq!(pixel(&rgba, 1, 1), RED, "the top layer, from the off-air stage");
			assert_eq!(pixel(&rgba, 1, 6), BLUE);

			// Named anew, so this render draws it.
			studio.compositor.set_off_air(&studio.collection, None).unwrap();
			studio.compositor.set_thumbnails([]);
			studio.compositor.set_thumbnails([(blue.clone(), Detail::default())]);
			studio.render(Instant::now());
			let texture = studio.compositor.thumbnail(&blue).unwrap().clone();
			let drawn = studio.read(&texture);
			assert!(drawn.chunks(4).all(|texel| texel == BLUE), "drawn alone");
		})
		.await;
	}

	/// A thumbnail is as large as its detail asks, never larger than its
	/// scene, and one named twice takes the larger.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_thumbnail_is_as_large_as_its_detail_asks() {
		local(async {
			let mut studio = Studio::new(wide()).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let wide = Thumbnail::Scene(studio.scene("wide"));
			let detail = |side| Detail {
				side,
				..Detail::default()
			};
			studio
				.compositor
				.set_thumbnails([(wide.clone(), detail(64)), (wide.clone(), detail(128))]);
			studio.render(Instant::now());
			let texture = studio.compositor.thumbnail(&wide).unwrap().clone();
			assert_eq!((texture.width(), texture.height()), (128, 64), "the larger of the two");
			let rgba = studio.read(&texture);
			assert_eq!(texel(&rgba, 128, 32, 32), RED);
			assert_eq!(texel(&rgba, 128, 96, 32), BLUE);

			studio.compositor.set_thumbnails([(wide.clone(), detail(4096))]);
			studio.render(Instant::now());
			let texture = studio.compositor.thumbnail(&wide).unwrap();
			assert_eq!(
				(texture.width(), texture.height()),
				(512, 256),
				"no larger than the scene"
			);
		})
		.await;
	}

	/// A thumbnail at the program's rate is redrawn every render, while one at
	/// the default rate waits for its turn.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_thumbnail_at_the_program_rate_redraws_every_render() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			let (live, slow) = (
				Thumbnail::Scene(studio.scene("blue")),
				Thumbnail::Scene(studio.scene("red")),
			);
			let rate = studio.collection.canvas.framerate;
			studio.compositor.set_thumbnails([
				(
					live.clone(),
					Detail {
						rate,
						..Detail::default()
					},
				),
				(slow.clone(), Detail::default()),
			]);
			studio.render(Instant::now());
			let corner = |studio: &mut Studio, thumbnail: &Thumbnail| {
				let texture = studio.compositor.thumbnail(thumbnail).unwrap().clone();
				pixel(&studio.read(&texture), 1, 1)
			};
			studio
				.collection
				.sources
				.insert("green".into(), Source::Color { color: Rgba(GREEN) });
			let fill = Rect::fill(&studio.collection.canvas);
			for scene in &mut studio.collection.scenes {
				scene.items = vec![Item::new("green", fill)];
			}
			let drivers = studio.sources.sync(&studio.collection);
			start(&studio.sources, drivers).await;
			studio.render(Instant::now());
			assert_eq!(corner(&mut studio, &live), GREEN, "redrawn on the next render");
			assert_eq!(corner(&mut studio, &slow), RED, "not yet its turn");
		})
		.await;
	}

	/// A source's thumbnail shows its newest picture through its crop and
	/// filters, at the cropped picture's shape, transparent where it is, and a
	/// scene source shows its scene so too; one with no picture yet shows
	/// nothing.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_source_thumbnail_shows_its_picture_through_its_crop_and_filters() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let mut image = image::RgbaImage::from_pixel(4, 2, image::Rgba(RED));
			for y in 0..2 {
				for x in 2..4 {
					image.put_pixel(x, y, image::Rgba(BLUE));
				}
			}
			image.save(dir.path().join("halves.png")).unwrap();
			let mut collection = collection();
			let image = |path: &str| Source::Image { path: path.into() };
			collection.sources.insert("halves".into(), image("halves.png"));
			collection.sources.insert("missing".into(), image("missing.png"));
			// The red scene, without the blue over its top-right quarter.
			let nested = Source::Scene { scene: "red".into() };
			collection.sources.insert("red scene".into(), nested);
			let video = Video {
				crop: Crop {
					right: 0.5,
					..Crop::default()
				},
				filters: vec![Filter::Opacity { amount: 0.5 }],
			};
			collection.video.insert("halves".into(), video.clone());
			collection.video.insert("red scene".into(), video);
			collection.validate().unwrap();

			let mut studio = Studio::with_files(collection, dir).await;
			let thumbnail = |name: &str| Thumbnail::Source(name.into());
			let names = ["halves", "missing", "red scene"];
			studio
				.compositor
				.set_thumbnails(names.map(|name| (thumbnail(name), Detail::default())));
			studio.render(Instant::now());
			let half = [128, 0, 0, 128];
			for (name, size) in [("halves", (2, 2)), ("red scene", (4, 8))] {
				let texture = studio.compositor.thumbnail(&thumbnail(name)).unwrap().clone();
				assert_eq!((texture.width(), texture.height()), size, "{name}");
				for texel in studio.read(&texture).chunks(4) {
					assert!(near(texel.try_into().unwrap(), half), "{name}: {texel:?}");
				}
			}
			assert!(studio.compositor.thumbnail(&thumbnail("missing")).is_none());
		})
		.await;
	}
}

/// What drawing the program costs. Run by hand:
/// `cargo nextest run -p moq-scene --run-ignored only --no-capture -E 'test(/^compositor::bench::/)'`.
#[cfg(test)]
mod bench {
	use std::time::Duration;

	use super::tests::Studio;
	use super::*;
	use crate::collection::{Rgba, Scene};
	use crate::source::test::local;

	/// Frames timed per case, after as many to warm up.
	const FRAMES: u32 = 60;

	/// A 1080p program with each color covering a quarter at half opacity.
	fn collection(sources: usize) -> Collection {
		let mut collection = Collection::new();
		let item = |index: usize, canvas: &Canvas| {
			let quarter = Rect {
				x: (index % 4) as f32 * canvas.width as f32 / 4.0,
				y: (index / 4 % 4) as f32 * canvas.height as f32 / 4.0,
				width: canvas.width as f32 / 2.0,
				height: canvas.height as f32 / 2.0,
			};
			Item {
				filters: vec![Filter::Opacity { amount: 0.5 }],
				..Item::new(format!("color {index}"), quarter)
			}
		};
		for index in 0..sources {
			let color = Rgba([(index * 37) as u8, (index * 91) as u8, (index * 13) as u8, 255]);
			collection
				.sources
				.insert(format!("color {index}"), Source::Color { color });
		}
		let main = collection.canvas;
		collection.scenes[0].items = (0..sources).map(|index| item(index, &main)).collect();
		collection.validate().unwrap();
		collection
	}

	/// The mean time to draw and finish the program
	/// once with the first scene on program and a copy off air, beside
	/// `thumbnails` of the scenes after the first redrawn every frame, and the
	/// render passes and texture copies each frame runs.
	async fn cost(mut collection: Collection, thumbnails: usize) -> (Duration, (usize, usize)) {
		let program = collection.scenes[0].id;
		let detail = Detail {
			rate: collection.canvas.framerate,
			..Detail::default()
		};
		let scenes = collection.scenes[1..].iter().take(thumbnails);
		let shown: Vec<_> = scenes.map(|scene| (Thumbnail::Scene(scene.id), detail)).collect();
		let mut off_air = Scene::new("off-air");
		off_air.items = collection.scenes[0].items.clone();
		for item in &mut off_air.items {
			item.id = Id::fresh();
		}
		let off_air_id = off_air.id;
		collection.scenes.push(off_air);
		collection.validate().unwrap();
		let mut studio = Studio::new(collection).await;
		studio.compositor.fit(&studio.collection).unwrap();
		studio.compositor.cut(&studio.collection, Some(program)).unwrap();
		studio
			.compositor
			.set_off_air(&studio.collection, Some(off_air_id))
			.unwrap();
		studio.compositor.set_thumbnails(shown);
		let mut total = Duration::ZERO;
		for frame in 0..FRAMES * 2 {
			if frame >= FRAMES {
				// The benchmark measures a fresh draw, rather than the clean-frame
				// fast path used by the studio render loop.
				studio.compositor.generation = studio.compositor.generation.wrapping_add(1);
				studio.compositor.prepared.clear();
			}
			let start = Instant::now();
			studio.render(Instant::now());
			studio.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
			if frame >= FRAMES {
				total += Instant::now().saturating_duration_since(start);
			}
		}
		(total / FRAMES, studio.compositor.effects.ran)
	}

	/// What a scene source costs: every source placed in the scene on program
	/// and off-air (direct), the same items in a scene it shows through a
	/// scene source (nested).
	#[tokio::test]
	#[ignore = "a benchmark; run by hand on a GPU"]
	async fn nested_scenes() {
		local(async {
			println!("sources case     frame   passes copies");
			for sources in [4, 16, 64] {
				let direct = collection(sources);

				let mut nested = direct.clone();
				let fill = Rect::fill(&nested.canvas);
				let inner = std::mem::take(&mut nested.scenes[0].items);
				nested.scenes.push(crate::Scene {
					items: inner,
					..crate::Scene::new("inner")
				});
				let inner = Source::Scene { scene: "inner".into() };
				nested.sources.insert("inner".into(), inner);
				nested.scenes[0].items = vec![Item::new("inner", fill)];
				nested.validate().unwrap();

				for (case, collection) in [("direct", direct), ("nested", nested)] {
					let (frame, (passes, copies)) = cost(collection, 0).await;
					println!("{sources:>7} {case:<8} {frame:>7.2?} {passes:>6} {copies:>6}");
				}
			}
		})
		.await;
	}

	/// What blurs and drop shadows cost: each on every source of a scene on
	/// program and a copy off air, and in six thumbnails of it redrawn every
	/// frame beside a program without any.
	#[tokio::test]
	#[ignore = "a benchmark; run by hand on a GPU"]
	async fn effects() {
		local(async {
			let shadow = Filter::DropShadow {
				x: 8.0,
				y: 8.0,
				blur: 12.0,
				color: Rgba([0, 0, 0, 160]),
			};
			let fade = Filter::Opacity { amount: 0.5 };
			let cases = [
				("none", vec![]),
				("fade", vec![fade.clone()]),
				("shadow", vec![shadow.clone()]),
				("shadow, fade", vec![shadow, fade]),
				("blur 3", vec![Filter::Blur { radius: 3.0 }]),
				("blur 12", vec![Filter::Blur { radius: 12.0 }]),
			];
			println!("case          shown      frame   passes");
			for (case, filters) in cases {
				let mut filtered = collection(12);
				for item in &mut filtered.scenes[0].items {
					item.filters = filters.clone();
				}
				let (frame, (passes, _)) = cost(filtered.clone(), 0).await;
				println!("{case:<13} program    {frame:>7.2?} {passes:>6}");

				let mut plain = filtered.clone();
				let items = std::mem::take(&mut plain.scenes[0].items);
				plain.scenes[0].items = collection(1).scenes[0].items.clone();
				for index in 0..6 {
					let copy = |item: &Item| Item {
						id: Id::fresh(),
						..item.clone()
					};
					plain.scenes.push(crate::Scene {
						items: items.iter().map(copy).collect(),
						..crate::Scene::new(format!("scene {index}"))
					});
				}
				plain.validate().unwrap();
				let (frame, (passes, _)) = cost(plain, 6).await;
				println!("{case:<13} thumbnails {frame:>7.2?} {passes:>6}");
			}
		})
		.await;
	}

	/// What going out in portrait too costs, over the program and the same
	/// scene off air, in landscape only and in both formats at once.
	#[tokio::test]
	#[ignore = "a benchmark; run by hand on a GPU"]
	async fn both_formats() {
		local(async {
			println!("sources case        frame   passes copies");
			for sources in [4, 16] {
				let landscape = collection(sources);
				let mut both = landscape.clone();
				both.portrait = true;
				both.validate().unwrap();
				for (case, collection) in [("landscape", landscape), ("both", both)] {
					let (frame, (passes, copies)) = cost(collection, 0).await;
					println!("{sources:>7} {case:<10} {frame:>7.2?} {passes:>6} {copies:>6}");
				}
			}
		})
		.await;
	}

	/// What a strip of scene thumbnails costs: none, six, and thirty, each of
	/// a scene off program placing four of the sixteen sources the program
	/// places. Prints the mean and worst frame, and the render passes and
	/// texture copies of the worst.
	#[tokio::test]
	#[ignore = "a benchmark; run by hand on a GPU"]
	async fn thumbnails() {
		local(async {
			println!("thumbnails    mean   worst passes copies");
			for shown in [0, 6, 30] {
				let mut collection = collection(16);
				let items = collection.scenes[0].items.clone();
				for scene in 0..30 {
					let copy = |at: usize| crate::Item {
						id: Id::fresh(),
						..items[(scene + at * 4) % items.len()].clone()
					};
					collection.scenes.push(crate::Scene {
						items: (0..4).map(copy).collect(),
						..crate::Scene::new(format!("scene {scene}"))
					});
				}
				collection.validate().unwrap();
				let mut studio = Studio::new(collection).await;
				studio
					.compositor
					.set_off_air(&studio.collection, Some(studio.collection.scenes[0].id))
					.unwrap();
				studio.cut();
				let scenes = &studio.collection.scenes[1..=shown];
				let rate = studio.collection.canvas.framerate;
				let thumbnails = scenes.iter().map(|scene| {
					(
						Thumbnail::Scene(scene.id),
						Detail {
							rate,
							..Detail::default()
						},
					)
				});
				studio.compositor.set_thumbnails(thumbnails);

				let (mut total, mut worst, mut ran) = (Duration::ZERO, Duration::ZERO, (0, 0));
				for frame in 0..FRAMES * 2 {
					if frame >= FRAMES {
						// The benchmark measures a fresh draw, rather than the clean-frame
						// fast path used by the studio render loop.
						studio.compositor.generation = studio.compositor.generation.wrapping_add(1);
						studio.compositor.prepared.clear();
					}
					let start = Instant::now();
					studio.render(Instant::now());
					studio.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
					let took = Instant::now().saturating_duration_since(start);
					if frame < FRAMES {
						continue;
					}
					total += took;
					if took > worst {
						worst = took;
						ran = studio.compositor.effects.ran;
					}
				}
				let (passes, copies) = ran;
				let mean = total / FRAMES;
				println!("{shown:>10} {mean:>7.2?} {worst:>7.2?} {passes:>6} {copies:>6}");
			}
		})
		.await;
	}
}
