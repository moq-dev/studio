//! Draw scenes on the GPU: a preview, a program and the transition between
//! scenes on it, each scene an output reads on its own, and a thumbnail of
//! each scene or source the UI shows.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use kio::clock::Instant;
use moq_video::render::Renderer;

use crate::Error;
use crate::arrange::cover;
use crate::collection::{
	Background, Canvas, Collection, Crop, Direction, Filter, Id, Item, Layer as Place, Nested, Rect, Settled, Shape,
	Source, Transition,
};
use crate::dark::{Probe, Prober};
use crate::effect::{self, Effects, Frame, Lut, Picture, Prepared};
use crate::format::Format;
use crate::glide::{Glide, REFLOW, mixed, pair, stack};
use crate::matte::Matte;
use crate::overlay::{Overlay, Overlays};
use crate::place::{GRAB, Look, Placement, Placer, Reducer};
use crate::source::{self, Feed, Sources, Status};

/// The format of every canvas texture: gamma-encoded RGBA, what
/// `moq_video::render` produces and what its exporter hands an encoder.
pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Draws a [`Collection`]'s scenes: one texture for the scene in preview, one
/// for the program, which a [`Transition`] takes from one scene to another,
/// and one for each scene an output, such as a published broadcast or a
/// recording, reads on its own.
///
/// The textures are plain [`wgpu::Texture`]s on the caller's device, so a UI
/// shows them without a copy and an encoder reads them from the same memory.
/// [`render`](Self::render) redraws them from the newest picture each source
/// has, so a source that stalls repeats its last picture rather than holding
/// up the canvas. Each source's picture is uploaded once however many scenes
/// show it, and each scene is drawn at its own size.
///
/// Pixels are blended in the gamma-encoded space sources arrive in, as a
/// broadcast switcher and CSS do, so a 50% fade is a 50% mix of the stored
/// values.
///
/// Everything is drawn on the clock [`render`](Self::render) is given, so
/// every output drawn from the program, such as the encoder and a recording,
/// sees the same frame of a transition. An item's keyframes start when its
/// scene goes on program, separately when it goes into preview, for the
/// preview, and when an output starts reading it, for that output.
///
/// A scene a [`Source::Scene`] draws is drawn first, at its own size, into a
/// texture of its own that is transparent where it draws nothing, once per
/// render however many items show it, and only while one that is drawn does.
/// Its keyframes play from when the scene drawing it went on, so where two
/// textures show it at different moments of them, it is drawn once for each.
/// A [`Source::Program`] shows the program texture itself, drawn before
/// anything showing it.
///
/// A source published independently is left out of every texture, and drawn
/// only as its [composition](crate::composition) places it: over the program, in
/// [`layered`](Self::layered), and over the scene in preview, so each shows
/// what viewers see.
///
/// A [`Thumbnail`] is drawn only while [`set_thumbnails`](Self::set_thumbnails)
/// names it, into a texture of its own as large as its [`Detail`] asks,
/// redrawn as often as it asks on the program clock, each on a render of its
/// own so a strip of them spreads its cost. A scene on program is sampled
/// from [`layered`](Self::layered), the one in preview from the preview while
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
	/// scenes on program and in preview, through the same transition, each
	/// arranged as its portrait arrangement says.
	portrait: Option<View>,
	/// Whether the next render draws the preview, which it skips while no
	/// one looks.
	previewing: bool,
	/// Whether the last render drew the preview.
	previewed: bool,
	/// The scenes drawn on their own for outputs, by name.
	outputs: BTreeMap<String, Output>,

	layers: HashMap<String, Layer>,
	/// Lays out and paints overlays, started with the first one.
	overlays: Option<Overlays>,
	/// Reduces captures' pictures to see if they went dark, built with the
	/// first probe's first read.
	prober: Option<Prober>,
	/// The thumbnails shown, by what they show.
	thumbnails: BTreeMap<Thumbnail, Thumb>,
	/// How many renders have run, which picks the thumbnails each draws.
	renders: u64,
	/// How many thumbnails have been named, which spreads a strip named at
	/// once over the renders between redraws.
	named: u64,
	preview_scene: Option<String>,
	program_scene: Option<String>,
	/// When the preview scene went into preview, or `None` until the next
	/// render, which starts it.
	preview_start: Option<Instant>,
	/// When the program scene went on program, as `preview_start` is.
	program_start: Option<Instant>,
	/// How long the preview scene had been in preview as of the last render:
	/// the moment of its keyframes the preview texture shows.
	preview_shown: Duration,
	/// How long the program scene had been on program as of the last render.
	program_shown: Duration,
	switch: Option<Switch>,
	/// Each scene item keeping clear, by its identity. It places only the
	/// landscape picture: its portrait place stays as set.
	keepers: HashMap<Id, Keeper>,
	/// The placer of each item that stopped keeping clear or left its scene,
	/// by its identity, held where it was, so an undo that brings it back
	/// puts it back, until [`remember`](Compositor::remember) leaves it out.
	parked: HashMap<Id, Placer>,
	/// The item keeping clear a gesture has in hand, until when, unless the
	/// gesture says so again.
	grabbed: Option<(Id, Instant)>,
	/// Reduces the pictures under them, made with the first.
	reducer: Option<Reducer>,
}

/// One picture the show goes out in, as of the last render: its program, its
/// preview, and the scenes they draw.
struct View {
	program: Program,
	/// The scene in preview, at its own size.
	preview: Target,
	/// The textures scenes drawn through scene sources are drawn into, by
	/// scene: as many as the last render drew it at different moments,
	/// reused by the next.
	nested: HashMap<String, Vec<Target>>,
	/// Whether the last render drew layers over the program.
	layered: bool,
	/// Each scene with items in slots, by name: where its arrangement put
	/// them as of the last render, and their glide there.
	reflows: HashMap<String, Reflow>,
}

impl View {
	fn new(device: &wgpu::Device, effects: &Effects, canvas: Canvas) -> Self {
		Self {
			program: Program::new(device, effects, canvas),
			preview: Target::new(device, effects, canvas, "moq-scene preview"),
			nested: HashMap::new(),
			layered: false,
			reflows: HashMap::new(),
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
	}

	/// The program as viewers see it: with the layers of each source
	/// published independently over it, while it has any showing.
	fn layered(&self) -> &Target {
		match &self.program.layered {
			Some(layered) if self.layered => layered,
			_ => &self.program.program,
		}
	}

	/// Keep where each scene's slots were through `renames`, so two scenes
	/// swapping names do not glide from each other's.
	fn rename(&mut self, renames: &BTreeMap<String, Option<String>>) {
		let reflows = std::mem::take(&mut self.reflows);
		for (scene, reflow) in reflows {
			match renames.get(&scene) {
				Some(Some(to)) => self.reflows.insert(to.clone(), reflow),
				Some(None) => None,
				None => self.reflows.insert(scene, reflow),
			};
		}
	}
}

/// A scene item keeping clear: where it goes, and its reads of the picture
/// under it.
struct Keeper {
	/// Whether the last render read its picture: its scene drawn and it
	/// shown.
	watched: bool,
	placer: Placer,
	look: Look,
}

/// A scene a render draws, as [`Compositor::watched`] finds it.
#[derive(Clone, Copy)]
struct Watched {
	/// How long it has been on, which its keyframes play from.
	since: Duration,
	/// Whether it is drawn only through a scene source, onto transparency.
	nested: bool,
}

/// A scene's items in slots, arranged.
struct Reflow {
	/// Its items where its arrangement puts them, in order.
	arranged: Vec<Item>,
	/// Its items as drawn, gliding to `arranged` when a slot opens or closes.
	glide: Glide<Vec<(Id, String, bool, Rect)>>,
}

/// The program and the scenes a transition draws whole on its way, as of the
/// last [`render`](Compositor::render).
struct Program {
	canvas: Canvas,
	program: Target,
	/// The scene coming in, drawn whole so it fades, slides, or is uncovered
	/// as one picture rather than item by item.
	incoming: Target,
	/// The scene going out, drawn whole to slide it off the canvas.
	outgoing: Target,
	/// The program with the layers of each source published independently
	/// over it, made once a render first draws one.
	layered: Option<Target>,
}

impl Program {
	fn new(device: &wgpu::Device, effects: &Effects, canvas: Canvas) -> Self {
		let target = |label| Target::new(device, effects, canvas, label);
		Self {
			canvas,
			program: target("moq-scene program"),
			incoming: target("moq-scene incoming"),
			outgoing: target("moq-scene outgoing"),
			layered: None,
		}
	}
}

/// A scene an output, such as a broadcast or a recording, reads on its own,
/// as of the last [`render`](Compositor::render).
pub struct Output {
	/// What it was last drawn into, at its size then.
	target: Option<Target>,
	/// When it went on, which its keyframes play from, or `None` until the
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
	/// The scene called this, at its own shape.
	Scene(String),
	/// The source called this: its newest picture through its own crop and
	/// filters, or what a scene or program source shows.
	Source(String),
	/// The scene called this as the portrait picture shows it, while the
	/// show goes out in portrait and the scene is the program's size.
	Portrait(String),
}

/// A thumbnail named by [`Compositor::set_thumbnails`].
struct Thumb {
	detail: Detail,
	/// What it was last drawn into, or `None` until it is, or while it shows
	/// nothing.
	target: Option<Target>,
	/// When it was named, which a scene's keyframes play from, or `None` until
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
	/// The scene called this, drawn on its own.
	Scene(&'a str),
	/// The program, sampled.
	Program,
	/// The preview, showing the scene called this, sampled.
	Preview(&'a str),
	/// The output reading the scene called this, sampled.
	Output(&'a str),
	/// The source called this.
	Source(&'a str),
	Nothing,
}

/// A transition under way from `from` to the program scene.
struct Switch {
	from: Option<String>,
	/// When `from` went on program.
	from_start: Instant,
	start: Instant,
	transition: Transition,
	/// The play of its clip a stinger asked for, which the first render does.
	played: Option<u64>,
}

impl Switch {
	/// Stop the clip a stinger played, unless another play took it over
	/// since, so its sound ends with a stinger cut short, or with a looping
	/// clip's first pass.
	fn stop(&self, sources: &Sources) {
		let (Transition::Stinger { source, .. }, Some(play)) = (&self.transition, self.played) else {
			return;
		};
		if let Some(feed) = sources.get(source).filter(|feed| feed.run().play == play)
			&& let Err(err) = feed.stop()
		{
			tracing::warn!(%source, %err, "cannot stop the stinger");
		}
	}
}

/// A texture drawn into at a canvas's coordinates, and bound to sample:
/// canvas-sized, or smaller for a thumbnail.
#[derive(Clone)]
pub(crate) struct Target {
	/// The canvas drawn, at the program's frame rate.
	pub canvas: Canvas,
	pub texture: wgpu::Texture,
	pub picture: Picture,
}

/// One source's newest picture or table on the GPU.
struct Layer {
	/// What the picture came from. An edited source starts a new layer, so it
	/// never shows the old source's last picture.
	source: Source,
	/// Converts video frames, created on the first one.
	renderer: Option<Renderer>,
	/// The newest picture as the source delivered it, and whether it is newer
	/// than what `picture` shows or `matte` started on.
	raw: Option<wgpu::Texture>,
	fresh: bool,
	/// Whether the source cleared its picture since `matte` last looked, such
	/// as a media source stopped or played again, so nothing from before may
	/// show.
	cleared: bool,
	/// Cuts the person out of each picture, while the source's background is
	/// removed, or why it cannot. A failure stays until the background is kept
	/// or the source edited, since retrying the model would fail the same way,
	/// and is reported over `error`.
	matte: Option<Result<Matte, String>>,
	/// The newest picture drawn; `None` until the first arrives, and while the
	/// first cut-out is under way.
	picture: Option<Picture>,
	/// A LUT source's table; `None` until it is read.
	lut: Option<Lut>,
	/// An overlay's document, which paints `picture`.
	overlay: Option<Overlay>,
	/// Why the newest picture failed to draw, logged when it first does.
	error: Option<String>,
	/// Watches a camera, display, or window for going dark, unless it is
	/// expected to.
	probe: Option<Probe>,
	/// Whether `picture` is the probe's last good one, held over the dark.
	holding: bool,
}

impl Layer {
	/// Forget every picture from before a clear, so none may show, even if
	/// the picture after it fails to draw: the newest, and the probe's last
	/// good one and the read it has in flight.
	fn clear(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
		self.cleared = true;
		self.raw = None;
		self.picture = None;
		self.fresh = true;
		if let Some(probe) = &mut self.probe {
			*probe = Probe::new(device, queue);
		}
	}

	/// Bring the picture drawn up to date with the newest one delivered,
	/// through its matte while `background` is removed.
	fn develop(
		&mut self,
		name: &str,
		background: Background,
		device: &wgpu::Device,
		queue: &wgpu::Queue,
		effects: &Effects,
	) {
		let cleared = std::mem::take(&mut self.cleared);
		if background == Background::Keep {
			// One switched back shows the picture it held back.
			if self.matte.take().is_none() && !self.fresh {
				return;
			}
			self.fresh = false;
			self.picture = self.raw.as_ref().map(|raw| effects.picture(raw));
			return;
		}

		if self.matte.is_none() {
			// What was drawn shows the background, so nothing is until the
			// first cut-out.
			self.picture = None;
			self.fresh = self.raw.is_some();
			self.matte = Some(Matte::new(device, queue).map_err(|err| err.to_string()));
		} else if let Some(Err(_)) = &self.matte {
			return;
		}
		// The cut-out in hand is from before the clear, such as a media
		// source's last play, so it never shows.
		if cleared && let Some(Ok(matte)) = &mut self.matte {
			matte.discard();
			self.picture = None;
		}
		let failed = match self.matte.as_mut().expect("set above") {
			Err(err) => Some(err.clone()),
			Ok(matte) => match matte.finish() {
				Some(Ok(cut)) => {
					self.picture = Some(effects.picture(cut));
					None
				}
				Some(Err(err)) => Some(err.to_string()),
				None => None,
			},
		};
		if let Some(err) = failed {
			tracing::warn!(source = %name, %err, "cannot remove the background");
			self.picture = None;
			self.matte = Some(Err(err));
			return;
		}
		if let Some(Ok(matte)) = &mut self.matte
			&& self.fresh
			&& !matte.busy()
			&& let Some(raw) = &self.raw
		{
			matte.start(raw);
			self.fresh = false;
		}
	}
}

/// The pictures and tables of the compositor's layers, for filters to read.
struct Library<'a>(&'a HashMap<String, Layer>);

impl effect::Library for Library<'_> {
	fn picture(&self, name: &str) -> Option<Picture> {
		self.0.get(name)?.picture.clone()
	}

	fn lut(&self, name: &str) -> Option<Lut> {
		self.0.get(name)?.lut.clone()
	}
}

impl Compositor {
	/// A compositor drawing a program of `canvas` on `device`, and every
	/// scene at the program's size until [`fit`](Self::fit) says otherwise.
	///
	/// Fails if the canvas is invalid or the device cannot hold a texture that
	/// large.
	pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, canvas: Canvas) -> Result<Self, Error> {
		fits(device, canvas)?;

		let effects = Effects::new(device, queue, canvas.width, canvas.height);
		Ok(Self {
			view: View::new(device, &effects, canvas),
			portrait: None,
			previewing: true,
			previewed: false,
			outputs: BTreeMap::new(),
			device: device.clone(),
			queue: queue.clone(),
			effects,
			layers: HashMap::new(),
			overlays: None,
			prober: None,
			thumbnails: BTreeMap::new(),
			renders: 0,
			named: 0,
			preview_scene: None,
			program_scene: None,
			preview_start: None,
			program_start: None,
			preview_shown: Duration::ZERO,
			program_shown: Duration::ZERO,
			switch: None,
			keepers: HashMap::new(),
			parked: HashMap::new(),
			grabbed: None,
			reducer: None,
		})
	}

	/// The program's canvas.
	pub fn canvas(&self) -> Canvas {
		self.view.program.canvas
	}

	/// Draw `collection`'s program and scenes at their sizes from the next
	/// [`render`](Self::render) on. A program of a new size gets new textures
	/// of that size, blank until drawn. A transition under way carries on.
	///
	/// Fails, changing nothing, if a canvas is invalid or the device cannot
	/// hold a texture that large.
	pub fn fit(&mut self, collection: &Collection) -> Result<(), Error> {
		let program = collection.canvas;
		let scenes = collection.scenes.iter().map(|scene| scene.canvas(program));
		let portrait = collection.portrait_canvas();
		let canvases: Vec<Canvas> = std::iter::once(program).chain(portrait).chain(scenes).collect();
		for canvas in &canvases {
			fits(&self.device, *canvas)?;
		}

		let width = canvases.iter().map(|canvas| canvas.width).max().unwrap_or_default();
		let height = canvases.iter().map(|canvas| canvas.height).max().unwrap_or_default();
		self.effects.fit(width, height);
		self.view.fit(&self.device, &self.effects, program);
		self.portrait = match (portrait, self.portrait.take()) {
			(None, _) => None,
			(Some(canvas), Some(mut view)) => {
				view.fit(&self.device, &self.effects, canvas);
				Some(view)
			}
			(Some(canvas), None) => Some(View::new(&self.device, &self.effects, canvas)),
		};
		Ok(())
	}

	/// The scene in preview, at its own size, as of the last
	/// [`render`](Self::render), under the top layer when it is the program's
	/// size, with the pictures of their [composition](crate::composition) over
	/// both.
	pub fn preview(&self) -> &wgpu::Texture {
		&self.view.preview.texture
	}

	/// The canvas the preview was last drawn at.
	pub fn preview_canvas(&self) -> Canvas {
		self.view.preview.canvas
	}

	/// The scene in preview as the portrait picture shows it, as
	/// [`preview`](Self::preview) is, with the canvas it was last drawn at,
	/// while the show goes out in portrait.
	pub fn portrait_preview(&self) -> Option<(&wgpu::Texture, Canvas)> {
		let view = self.portrait.as_ref()?;
		Some((&view.preview.texture, view.preview.canvas))
	}

	/// Whether the last [`render`](Self::render) drew the preview.
	pub fn previewed(&self) -> bool {
		self.previewed
	}

	/// Whether [`render`](Self::render) draws the preview from now on, which
	/// costs nothing while no one looks at it.
	pub fn set_previewing(&mut self, previewing: bool) {
		self.previewing = previewing;
	}

	/// The program, as of the last [`render`](Self::render). Created with
	/// `COPY_SRC | TEXTURE_BINDING`, what
	/// `moq_video::render::export::Exporter::copy` takes to hand it to an
	/// encoder.
	pub fn program(&self) -> &wgpu::Texture {
		&self.view.program.program.texture
	}

	/// The program as viewers see it, as of the last [`render`](Self::render):
	/// with each picture of its [composition](crate::composition) over it, or the
	/// [`program`](Self::program) itself while it has none showing. Created
	/// as the program is.
	pub fn layered(&self) -> &wgpu::Texture {
		&self.view.layered().texture
	}

	/// The portrait picture as viewers see it, as of the last
	/// [`render`](Self::render), with its canvas, while the show goes out in
	/// portrait: the scene on program, or the transition under way, as its
	/// portrait arrangement places it. It carries no
	/// [composition](crate::composition), so the pictures of sources published
	/// independently are drawn into it, as in [`layered`](Self::layered).
	/// Created as the program is.
	pub fn portrait(&self) -> Option<(&wgpu::Texture, Canvas)> {
		let view = self.portrait.as_ref()?;
		Some((&view.layered().texture, view.program.canvas))
	}

	/// How long the program scene had been on program as of the last
	/// [`render`](Self::render): the moment of its items' keyframes the
	/// program shows, and the composition's pictures play from.
	pub fn program_since(&self) -> Duration {
		self.program_shown
	}

	/// Where the scene item `id`, one that keeps clear, was drawn as of the
	/// last [`render`](Self::render), and why: `None` for any other item, or
	/// before a render placed it.
	pub fn placement(&self, id: Id) -> Option<&Placement> {
		Some(self.keepers.get(&id)?.placer.placement())
	}

	/// Note the item a gesture has in hand as of `now`, such as a drag, or
	/// `None` once let go: an item keeping clear does not choose a place
	/// while in hand. Each frame of the gesture says so again; one that stops
	/// saying so, as when the window is hidden mid-drag, lets go after
	/// [`GRAB`].
	pub fn grab(&mut self, item: Option<Id>, now: Instant) {
		self.grabbed = item.map(|id| (id, now.saturating_add(GRAB)));
	}

	/// Note that the scene item `id`, one that keeps clear, was moved by
	/// hand: it stays where the scene file puts it until the content under
	/// it changes. A resize is no move.
	pub fn hold(&mut self, id: Id) {
		if let Some(keeper) = self.keepers.get_mut(&id) {
			keeper.placer.hold();
		}
	}

	/// Note that a redo or a reload saved the scene item `id`, one that
	/// keeps clear, at `saved`: it holds there, as [`hold`](Self::hold)
	/// says.
	pub fn redone(&mut self, id: Id, saved: Rect) {
		if let Some(keeper) = self.unpark(id) {
			keeper.placer.redone(saved);
		}
	}

	/// Note that an undo saved the scene item `id`, one that keeps clear, at
	/// `saved` as of `now`: back where it was saved before the move by hand
	/// that held it, or before it stopped keeping clear or left its scene,
	/// it goes back to where it was then, such as the slot it had glided to.
	/// Anywhere else, it holds, as [`hold`](Self::hold) says.
	pub fn undone(&mut self, id: Id, saved: Rect, now: Instant) {
		if let Some(keeper) = self.unpark(id) {
			keeper.placer.undone(saved, now);
		}
	}

	/// The keeper of the item `id`, taken back from where it was parked when
	/// an undo or a redo brings it back keeping clear.
	fn unpark(&mut self, id: Id) -> Option<&mut Keeper> {
		if !self.keepers.contains_key(&id)
			&& let Some(placer) = self.parked.remove(&id)
		{
			let keeper = Keeper {
				watched: true,
				placer,
				look: Look::new(&self.device, &self.queue),
			};
			self.keepers.insert(id, keeper);
		}
		self.keepers.get_mut(&id)
	}

	/// Keep the parked placers only of the items among `ids`, those an undo
	/// or a redo can still bring back, such as the ones the history holds,
	/// and forget the rest.
	pub fn remember(&mut self, ids: impl IntoIterator<Item = Id>) {
		if self.parked.is_empty() {
			return;
		}
		let ids: HashSet<Id> = ids.into_iter().collect();
		self.parked.retain(|id, _| ids.contains(id));
	}

	/// Keep the scenes `outputs` names as outputs from now on, each with
	/// whether the next [`render`](Self::render) draws it, as it does while an
	/// output reads it. Each plays its keyframes from the first render after
	/// it was named, drawn or not, and one left out is forgotten, so it starts
	/// over when named again.
	pub fn set_outputs(&mut self, outputs: BTreeMap<&str, bool>) {
		let mut kept = BTreeMap::new();
		for (scene, draw) in outputs {
			let output = self.outputs.remove(scene).unwrap_or(Output {
				target: None,
				start: None,
				draw,
				drawn: false,
			});
			kept.insert(scene.to_string(), Output { draw, ..output });
		}
		self.outputs = kept;
	}

	/// The output reading the scene called `scene`, as of the last
	/// [`render`](Self::render), or `None` if it is not one.
	pub fn output(&self, scene: &str) -> Option<&Output> {
		self.outputs.get(scene)
	}

	/// Draw a thumbnail of each of `shown` at its detail from now on, and
	/// forget the rest, so one named again starts over. One named twice takes
	/// the larger of each. Call it with what the UI shows, as
	/// [`set_previewing`](Self::set_previewing) is: a thumbnail no one shows
	/// costs nothing.
	pub fn set_thumbnails(&mut self, shown: impl IntoIterator<Item = (Thumbnail, Detail)>) {
		let mut details: BTreeMap<Thumbnail, Detail> = BTreeMap::new();
		for (thumbnail, detail) in shown {
			let merged = details.entry(thumbnail).or_insert(detail);
			*merged = merged.max(detail);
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
	}

	/// The texture `thumbnail` was last drawn into: `None` until a render
	/// draws it, and while it shows nothing, such as a source with no picture
	/// yet. Premultiplied, transparent where a source's picture is.
	pub fn thumbnail(&self, thumbnail: &Thumbnail) -> Option<&wgpu::Texture> {
		let target = self.thumbnails.get(thumbnail)?.target.as_ref()?;
		Some(&target.texture)
	}

	/// The scene in preview.
	pub fn preview_scene(&self) -> Option<&str> {
		self.preview_scene.as_deref()
	}

	/// The scene on program, or the one a transition brings in.
	pub fn program_scene(&self) -> Option<&str> {
		self.program_scene.as_deref()
	}

	/// Why `source`'s newest picture could not be drawn, until one is, or why
	/// its background cannot be removed.
	pub fn error(&self, source: &str) -> Option<&str> {
		let layer = self.layers.get(source)?;
		match &layer.matte {
			Some(Err(err)) => Some(err),
			_ => layer.error.as_deref(),
		}
	}

	/// How long the camera, display, or window called `source` has shown a
	/// picture all one dark color while live, once that is at least
	/// [`DARK`](crate::dark::DARK) at `now`. Until then the compositor draws
	/// the last picture it showed that was not dark in its place, if any;
	/// after, the dark picture as it is. Never for a source expected to go
	/// dark, nor any other kind.
	pub fn dark(&self, source: &str, now: Instant) -> Option<Duration> {
		self.layers.get(source)?.probe.as_ref()?.dark(now)
	}

	/// The width and height in pixels of `source`'s newest picture, a capture
	/// named as [`Collection::capture`] names it, once one is drawn.
	pub fn picture_size(&self, source: &str) -> Option<(u32, u32)> {
		let picture = self.layers.get(source)?.picture.as_ref()?;
		Some(picture.size())
	}

	/// The items of the scene called `scene` where its arrangement put them
	/// in `format`'s picture as of the last [`render`](Self::render), in
	/// order, as [`Collection::arranged`] gives them for
	/// [`Collection::formatted`]: `None` for a scene with no item in a slot,
	/// or a picture not drawn. What is drawn glides there when a slot opens or
	/// closes.
	pub fn arranged(&self, format: Format, scene: &str) -> Option<&[Item]> {
		let reflow = self.view_of(format)?.reflows.get(scene)?;
		Some(reflow.arranged.as_slice())
	}

	/// The items of the scene called `scene` where the last
	/// [`render`](Self::render) drew them in `format`'s picture, in order:
	/// those in slots part way along their glide while a reflow is under
	/// way, as [`arranged`](Self::arranged) otherwise.
	pub fn placed(&self, format: Format, scene: &str) -> Option<&[Item]> {
		let reflow = self.view_of(format)?.reflows.get(scene)?;
		Some(reflow.glide.placed())
	}

	/// The picture of `format`: the portrait one, or the landscape one, or
	/// the only one.
	fn view_of(&self, format: Format) -> Option<&View> {
		match format {
			Format::Landscape => Some(&self.view),
			Format::Portrait => self.portrait.as_ref(),
		}
	}

	/// Whether a transition is under way.
	pub fn transitioning(&self) -> bool {
		self.switch.is_some()
	}

	/// The media source a stinger under way plays over the program.
	pub fn stinger(&self) -> Option<&str> {
		self.switch.as_ref()?.transition.stinger()
	}

	/// The scenes program draws: the one on program, and the one a transition
	/// under way leaves.
	pub fn on_air(&self) -> impl Iterator<Item = &str> {
		let leaving = self.switch.as_ref().and_then(|switch| switch.from.as_deref());
		self.program_scene.as_deref().into_iter().chain(leaving)
	}

	/// The scenes drawn this render: those the program draws, and each output
	/// drawn, each once.
	pub fn live(&self) -> impl Iterator<Item = &str> {
		let outputs = self.outputs.iter().filter(|(_, output)| output.draw);
		let outputs = outputs.map(|(scene, _)| scene.as_str());
		let on_air: Vec<&str> = self.on_air().collect();
		let outputs = outputs.filter(move |scene| !on_air.contains(scene));
		self.on_air().chain(outputs)
	}

	/// Put the scene called `scene` in preview, or nothing, playing its
	/// keyframes from the start, even if it was already there.
	pub fn set_preview(&mut self, scene: Option<String>) {
		self.preview_scene = scene;
		self.preview_start = None;
	}

	/// How long the preview scene had been in preview as of the last
	/// [`render`](Self::render): the moment of its items' keyframes the
	/// preview shows, for [`Item::posed`].
	pub fn preview_since(&self) -> Duration {
		self.preview_shown
	}

	/// Follow each renamed scene to its new name, wherever it is: in preview,
	/// on program, leaving in a transition, or read by an output, and drop each
	/// removed one, so a scene that later takes its name does not go on
	/// program without a cut. `renames` maps each old name to its new one, or
	/// `None`, as [`Collection::renames`] reads them, and each scene is looked
	/// up once, so a name one scene gave up and another took is not followed
	/// twice.
	pub fn rename(&mut self, renames: &BTreeMap<String, Option<String>>) {
		for scene in self.scenes() {
			if let Some(to) = scene.as_ref().and_then(|name| renames.get(name)) {
				*scene = to.clone();
			}
		}
		let outputs = std::mem::take(&mut self.outputs);
		for (scene, output) in outputs {
			match renames.get(&scene) {
				Some(Some(to)) => self.outputs.insert(to.clone(), output),
				Some(None) => None,
				None => self.outputs.insert(scene, output),
			};
		}
		self.view.rename(renames);
		if let Some(portrait) = &mut self.portrait {
			portrait.rename(renames);
		}
	}

	/// Drop each scene `collection` does not have from preview, program, a
	/// transition under way, and the outputs, such as one a reloaded file left
	/// out, so a scene that later takes its name does not go on program
	/// without a cut.
	pub fn retain(&mut self, collection: &Collection) {
		for scene in self.scenes() {
			if scene.as_deref().is_some_and(|name| collection.scene(name).is_none()) {
				*scene = None;
			}
		}
		self.outputs.retain(|scene, _| collection.scene(scene).is_some());
	}

	/// The scenes followed by name: in preview, on program, and leaving.
	fn scenes(&mut self) -> impl Iterator<Item = &mut Option<String>> {
		let leaving = self.switch.as_mut().map(|switch| &mut switch.from);
		[&mut self.preview_scene, &mut self.program_scene]
			.into_iter()
			.chain(leaving)
	}

	/// Put the preview on program at once, ending any transition, and
	/// stopping a stinger's clip in `sources`.
	///
	/// Refused, changing nothing, unless the preview scene can go on program
	/// in `collection`, as [`Collection::takes`] says.
	pub fn cut(&mut self, collection: &Collection, sources: &Sources) -> Result<(), Error> {
		self.can_take(collection)?;
		if let Some(switch) = self.switch.take() {
			switch.stop(sources);
		}
		self.program_scene = self.preview_scene.clone();
		self.program_start = None;
		Ok(())
	}

	/// End the transition under way at once, leaving the scene on program as
	/// it is, its timeline included, and stopping a stinger's clip in
	/// `sources`.
	pub fn end_transition(&mut self, sources: &Sources) {
		if let Some(switch) = self.switch.take() {
			switch.stop(sources);
		}
	}

	/// Play the program scene's keyframes as if it went on program at
	/// `start`, such as one a viewer joined after it went on.
	pub fn set_program_start(&mut self, start: Instant) {
		self.program_start = Some(start);
	}

	/// Refuse to take a preview scene to program that cannot go there.
	fn can_take(&self, collection: &Collection) -> Result<(), Error> {
		match self.preview_scene.as_deref() {
			Some(scene) => collection.takes(scene),
			None => Ok(()),
		}
	}

	/// Take the preview to program by `transition`, starting at `now`.
	///
	/// A transition already under way lands on its scene first, so this one
	/// starts from what that one was heading to, and a stinger's clip in
	/// `sources` stops. A stinger plays its clip from the start at the next
	/// [`render`](Self::render), which switches the scenes `cut` into the clip
	/// as it plays, and ends with the clip's play, leaving the clip holding its
	/// last picture, or stopping a looping one; a clip that cannot play, or
	/// fails, cuts at once instead.
	///
	/// Refused, changing nothing, as [`cut`](Self::cut) is.
	pub fn transition(
		&mut self,
		collection: &Collection,
		transition: Transition,
		sources: &Sources,
		now: Instant,
	) -> Result<(), Error> {
		self.can_take(collection)?;
		if let Some(switch) = self.switch.take() {
			switch.stop(sources);
		}
		let from = std::mem::replace(&mut self.program_scene, self.preview_scene.clone());
		let from_start = self.program_start.replace(now).unwrap_or(now);
		self.switch = (transition.duration() != Some(Duration::ZERO)).then_some(Switch {
			from,
			from_start,
			start: now,
			transition,
			played: None,
		});
		Ok(())
	}

	/// How far the transition under way has switched the scenes at `now`,
	/// from 0 to 1 and eased, ending one that is over. A stinger switches
	/// them at once at its cut point, its first call plays its clip, and its
	/// end stops a looping one.
	fn progress(&mut self, sources: &Sources, now: Instant) -> Option<f32> {
		let switch = self.switch.as_mut()?;
		let progress = match &switch.transition {
			Transition::Stinger { source, cut } => {
				let feed = sources.get(source);
				match stinger(feed, *cut, &mut switch.played, now) {
					Ok(Some(past)) => Some(if past { 1.0 } else { 0.0 }),
					// Played to its end, a clip holds its last picture, as any
					// media file does, but a looping one would play on, sound
					// and all.
					Ok(None) => {
						if feed.is_some_and(|feed| matches!(feed.source(), Source::Media { looping: true, .. })) {
							switch.stop(sources);
						}
						None
					}
					Err(err) => {
						tracing::warn!(%source, %err, "cannot play the stinger; cutting instead");
						None
					}
				}
			}
			transition => {
				let duration = transition.duration().expect("only a stinger is untimed");
				let elapsed = now.saturating_duration_since(switch.start);
				let linear = (elapsed.as_secs_f32() / duration.as_secs_f32()).min(1.0);
				(linear < 1.0).then(|| transition.progress(linear))
			}
		};
		if progress.is_none() {
			self.switch = None;
		}
		progress
	}

	/// Draw the program, the preview unless no one looks at it, and each
	/// output being read as of `now`, from the newest picture each of
	/// `sources` has, and the portrait picture's program and preview too while
	/// the show goes out in portrait.
	///
	/// A source whose picture fails to draw keeps its last one and reports why
	/// through [`error`](Self::error); this fails only when a canvas itself
	/// cannot be drawn.
	pub fn render(&mut self, collection: &Collection, sources: &Sources, now: Instant) -> Result<(), Error> {
		// A scene grown since the last `fit` would overrun what it sized.
		let (width, height) = self.effects.fitted();
		let grown = collection.scenes.iter().find(|scene| {
			let canvas = scene.canvas(self.view.program.canvas);
			canvas.width > width || canvas.height > height
		});
		if let Some(scene) = grown {
			return Err(Error::Invalid(format!(
				"scene `{}` is larger than the canvases the compositor was fit to",
				scene.name
			)));
		}
		let turned = collection.portrait_canvas();
		if turned.map(|canvas| canvas.size()) != self.portrait.as_ref().map(|view| view.program.canvas.size()) {
			return Err(Error::Invalid(
				"the portrait picture changed since the compositor was fit".into(),
			));
		}

		// Before the pictures are pulled, so a stinger's clip starting now is
		// cleared in this frame rather than showing where its last play ended.
		let progress = self.progress(sources, now);
		let preview_start = *self.preview_start.get_or_insert(now);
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
		self.update(collection, sources, now);
		// Every draw below reads the items keeping clear where they are placed
		// in the landscape picture, and the scenes as arranged around them,
		// each in its own picture. Keeping clear places only the landscape
		// picture, so the portrait one draws each item where it was set.
		let watched = self.watched(collection, progress, now);
		let placed = self.place(collection, &watched, now);
		let landscape = placed.formatted(Format::Landscape);
		let staged = reflow(&mut self.view.reflows, &self.layers, landscape, sources, now);
		let turned = self.portrait.as_mut().map(|view| {
			let formatted = collection.formatted(Format::Portrait);
			reflow(&mut view.reflows, &self.layers, formatted, sources, now)
		});
		let collection = &*staged;
		let turned = turned.as_deref();
		self.restart(collection, turned, preview_start, program_start);
		self.paint(collection, turned, now);
		let thumbnails = self.thumbnail_targets(collection, turned, now);

		let preview_since = now.saturating_duration_since(preview_start);
		self.preview_shown = preview_since;
		let program_since = now.saturating_duration_since(program_start);
		self.program_shown = program_since;

		let preview = On(self.preview_scene.as_deref(), preview_since);
		let program = On(self.program_scene.as_deref(), program_since);
		let switch = self.switch.as_ref().zip(progress).map(|(switch, progress)| {
			let from = On(switch.from.as_deref(), now.saturating_duration_since(switch.from_start));
			(switch, from, progress)
		});

		let program_canvas = self.view.program.canvas;
		let mut outputs = Vec::new();
		for (scene, output) in &mut self.outputs {
			output.drawn = output.draw;
			if !output.draw {
				continue;
			}
			let canvas = collection.canvas(Some(scene)).unwrap_or(program_canvas);
			match &mut output.target {
				Some(target) => resize(target, &self.device, &self.effects, canvas, "moq-scene output"),
				None => output.target = Some(Target::new(&self.device, &self.effects, canvas, "moq-scene output")),
			}
			let since = now.saturating_duration_since(output.start.unwrap_or(now));
			outputs.push((
				On(Some(scene.as_str()), since),
				output.target.clone().expect("made above"),
			));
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
			previewing: self.previewing,
			preview,
			program,
			switch,
		};
		let keeping = Keeping {
			keepers: &mut self.keepers,
			watched: &watched,
			now,
		};
		let reads = pass.draw(
			&mut self.view,
			collection,
			None,
			&outputs,
			&strip(landscape),
			Some(keeping),
		);
		if let (Some(view), Some(turned)) = (&mut self.portrait, turned) {
			let program = self.view.program.program.picture.clone();
			pass.draw(view, turned, Some((collection, program)), &[], &strip(portrait), None);
		}
		self.previewed = self.previewing;

		self.effects.submit(frame);
		if !reads.is_empty() {
			let reducer = self.reducer.get_or_insert_with(|| Reducer::new(&self.device));
			for id in reads {
				let keeper = self.keepers.get_mut(&id).expect("read above");
				keeper.look.start(reducer, now);
			}
		}
		Ok(())
	}

	/// Each scene the render at `now` draws, by name: on program, `progress`
	/// of the way through a switch, in preview, for an output, or through a
	/// scene source in one of them. Known before the render places what it
	/// draws, so a scene that went on again is seen before a choice is made
	/// from what it showed before.
	fn watched(&self, collection: &Collection, progress: Option<f32>, now: Instant) -> HashMap<String, Watched> {
		let keeping = |scene: &crate::Scene| scene.items.iter().any(|item| item.keep_clear.is_some());
		if !collection.scenes.iter().any(keeping) {
			return HashMap::new();
		}
		let since = |start: Option<Instant>| now.saturating_duration_since(start.unwrap_or(now));
		let switch = self.switch.as_ref().zip(progress).map(|(switch, progress)| {
			let from = On(switch.from.as_deref(), now.saturating_duration_since(switch.from_start));
			(switch, from, progress)
		});
		let program = On(self.program_scene.as_deref(), since(self.program_start));
		let mut roots = on_program(program, switch);
		if self.previewing {
			roots.push(On(self.preview_scene.as_deref(), since(self.preview_start)));
		}
		let outputs = self.outputs.iter().filter(|(_, output)| output.draw);
		roots.extend(outputs.map(|(scene, output)| On(Some(scene.as_str()), since(output.start))));

		let mut watched = HashMap::new();
		for On(scene, since) in &roots {
			if let Some(scene) = scene {
				let shown = Watched {
					since: *since,
					nested: false,
				};
				watched.entry(scene.to_string()).or_insert(shown);
			}
		}
		let items = roots
			.iter()
			.filter_map(|On(scene, since)| Some((collection.items(&Place::scene((*scene)?))?, *since)));
		let top = (collection.items(&Place::top()).unwrap_or_default(), Duration::ZERO);
		let roots = items.chain([top]).map(|(items, since)| (items, since, false));
		for nest in &Nesting::of(Pictures::single(collection), roots).order {
			let shown = Watched {
				since: nest.since,
				nested: true,
			};
			watched.entry(nest.scene.to_string()).or_insert(shown);
		}
		watched
	}

	/// `collection` with each scene item keeping clear where its placer puts
	/// it at `now`, from what the reads of the picture under it that came
	/// back show. The placer of an item that stopped keeping clear or left
	/// its scene is parked, held where it was.
	fn place<'a>(
		&mut self,
		collection: &'a Collection,
		watched: &HashMap<String, Watched>,
		now: Instant,
	) -> Cow<'a, Collection> {
		let mut staged = Cow::Borrowed(collection);
		let mut left = std::mem::take(&mut self.keepers);
		let mut keepers = HashMap::new();
		for (number, scene) in collection.scenes.iter().enumerate() {
			let canvas = scene.canvas(collection.canvas);
			for (index, item) in scene.items.iter().enumerate() {
				if item.keep_clear.is_none() {
					continue;
				}
				let mut keeper = left.remove(&item.id).unwrap_or_else(|| {
					// Switched on by hand, it chooses afresh.
					self.parked.remove(&item.id);
					Keeper {
						watched: false,
						placer: Placer::new(now),
						look: Look::new(&self.device, &self.queue),
					}
				});
				// A scene that went on again shows new content, which the
				// reads of what it showed before say nothing of.
				if let Some(watched) = watched.get(&scene.name)
					&& keeper.placer.shown(watched.since, now)
				{
					keeper.look.restart();
				}
				match keeper.look.finish() {
					Some(Ok((tiles, at))) => keeper.placer.see(&tiles, at),
					Some(Err(err)) => tracing::warn!(
						scene = %scene.name,
						source = %item.source,
						%err,
						"cannot read the picture under an item keeping clear"
					),
					None => {}
				}
				keeper.placer.watch(keeper.watched, now);
				let grabbed = self.grabbed.is_some_and(|(id, until)| id == item.id && now < until);
				keeper.placer.grab(grabbed);
				let rect = keeper.placer.place(item, canvas, now);
				if rect != item.rect {
					staged.to_mut().scenes[number].items[index].rect = rect;
				}
				keepers.insert(item.id, keeper);
			}
		}
		for (id, mut keeper) in left {
			keeper.placer.hold();
			self.parked.insert(id, keeper.placer);
		}
		self.keepers = keepers;
		staged
	}

	/// Pull the newest picture from every source onto the GPU, and forget the
	/// sources the collection no longer has or has since edited. An overlay
	/// that arrives now starts its CSS timeline at `now`.
	fn update(&mut self, collection: &Collection, sources: &Sources, now: Instant) {
		// A layer only moved on its clock keeps its picture until the next.
		self.layers.retain(|name, layer| {
			collection
				.sources
				.get(name)
				.is_some_and(|source| source.plays_alike(&layer.source))
		});

		for (name, source) in &collection.sources {
			let Some(feed) = sources.get(name).filter(|feed| feed.source().plays_alike(source)) else {
				continue;
			};
			let taken = feed.take();
			let mut layer = match self.layers.remove(name) {
				Some(layer) => layer,
				None if taken.is_some() => Layer {
					source: source.clone(),
					renderer: None,
					raw: None,
					fresh: false,
					cleared: false,
					matte: None,
					picture: None,
					lut: None,
					overlay: None,
					error: None,
					probe: None,
					holding: false,
				},
				None => continue,
			};
			// A layer moved on its clock differs here. A reloaded overlay's equal
			// HTML arrives in a new buffer, which it takes so later frames
			// compare pointers rather than the whole document.
			let current = match (&layer.source, source) {
				(Source::Overlay { html, .. }, Source::Overlay { html: other, .. }) => {
					std::sync::Arc::ptr_eq(html, other) && layer.source == *source
				}
				_ => layer.source == *source,
			};
			if !current {
				layer.source = source.clone();
			}
			let probed = source.may_go_dark() && !collection.video.get(name).is_some_and(|video| video.expect_dark);
			match (&layer.probe, probed) {
				(None, true) => layer.probe = Some(Probe::new(&self.device, &self.queue)),
				(Some(_), false) => layer.probe = None,
				_ => {}
			}
			// A feed started again, even between two renders, holds nothing
			// from the one before.
			if let Some(probe) = &mut layer.probe {
				probe.follow(feed.generation());
			}
			if let Some(taken) = taken {
				if taken.cleared {
					layer.clear(&self.device, &self.queue);
				}
				self.take(name, source, &mut layer, taken.picture, now);
			}
			let background = collection
				.video
				.get(name)
				.map(|video| video.background)
				.unwrap_or_default();
			layer.develop(name, background, &self.device, &self.queue, &self.effects);
			let live = feed.status() == Status::Live;
			self.watch(&mut layer, background, live, now);
			self.layers.insert(name.clone(), layer);
		}
	}

	/// Have `layer`'s probe read its newest picture, and draw the probe's last
	/// good picture in its place while it holds one over the dark. A picture
	/// cut out of its background is never held, since the good one is not.
	/// A picture is drawn before it is judged, so black shows until the next
	/// read, up to [`INTERVAL`](crate::readback::INTERVAL) and its readback:
	/// judging each one first would hold every capture's picture back by a
	/// readback, or read every picture, and the maintainer took this bounded
	/// flash over either on moq-dev/studio#192.
	/// Without a probe, such as once its warning is turned off, or a picture,
	/// it holds nothing.
	fn watch(&mut self, layer: &mut Layer, background: Background, live: bool, now: Instant) {
		let (Some(probe), Some(raw)) = (&mut layer.probe, &layer.raw) else {
			if std::mem::take(&mut layer.holding) && background == Background::Keep {
				layer.picture = layer.raw.as_ref().map(|raw| self.effects.picture(raw));
			}
			return;
		};
		let prober = self.prober.get_or_insert_with(|| Prober::new(&self.device));
		probe.step(prober, &self.effects, raw, live, now);
		match probe.held(now).filter(|_| background == Background::Keep) {
			Some(held) => {
				layer.picture = Some(held.clone());
				layer.holding = true;
			}
			None if layer.holding => {
				layer.holding = false;
				if background == Background::Keep {
					layer.picture = layer.raw.as_ref().map(|raw| self.effects.picture(raw));
				}
			}
			None => {}
		}
	}

	/// Put `picture` from source `name` on the GPU as `layer`'s newest. An
	/// overlay that arrives now starts its CSS timeline at `now`.
	fn take(&mut self, name: &str, source: &Source, layer: &mut Layer, picture: source::Picture, now: Instant) {
		// Every picture lands premultiplied, so scaling it mixes no
		// transparent texel's color: a page arrives so, moq-video renders
		// a frame opaque, a still is premultiplied here, and an overlay's
		// paint as it lands.
		let texture = match picture {
			source::Picture::Clear => {
				layer.error = None;
				return;
			}
			source::Picture::Frame(frame) => {
				let renderer = match layer.renderer.as_mut() {
					Some(renderer) => Ok(renderer),
					None => {
						// A probe copies each picture it reads.
						let mut config = moq_video::render::Config::default();
						if source.may_go_dark() {
							config.usage = wgpu::TextureUsages::COPY_SRC;
						}
						Renderer::new(&self.device, &self.queue, config).map(|renderer| layer.renderer.insert(renderer))
					}
				};
				renderer
					.and_then(|renderer| renderer.render(&frame))
					.map_err(Error::from)
			}
			source::Picture::Rgba { size, mut pixels } => {
				premultiply(&mut pixels);
				upload(&self.device, &self.queue, size, &pixels)
			}
			source::Picture::Texture(texture) => Ok(texture),
			source::Picture::Lut(cube) => {
				layer.lut = Some(self.effects.lut(&cube));
				return;
			}
			source::Picture::Overlay(content) => {
				let Source::Overlay { width, height, .. } = source else {
					unreachable!("only an overlay source shows an overlay")
				};
				let overlays = match &mut self.overlays {
					Some(overlays) => Ok(overlays),
					None => Overlays::new(&self.device, &self.queue).map(|overlays| self.overlays.insert(overlays)),
				};
				match overlays {
					Ok(overlays) => {
						let overlay = overlays.open(content, *width, *height, now);
						layer.picture = Some(self.effects.picture(overlay.texture()));
						layer.overlay = Some(overlay);
					}
					Err(err) => layer.error = Some(err.to_string()),
				}
				return;
			}
		};

		match texture {
			Ok(texture) => {
				layer.error = None;
				layer.raw = Some(texture);
				layer.fresh = true;
				if let Some(probe) = &mut layer.probe {
					probe.changed();
				}
			}
			Err(err) => {
				if layer.error.is_none() {
					tracing::warn!(source = %name, %err, "cannot draw source");
				}
				layer.error = Some(err.to_string());
			}
		}
	}

	/// Start each overlay set to restart over when a scene showing it went on
	/// since its timeline started: the program scene, which `program_start`
	/// went on at, or else the output that went on first among those drawn
	/// showing it, or else the preview scene, at `preview_start`, as their keyframes
	/// do. Program, outputs, and preview share one timeline, so a preview
	/// never restarts an overlay program or an output shows, through the scene
	/// a transition leaves, the top layer, or a stinger's masks included, nor
	/// does an output going on restart one program shows. Program and preview
	/// are both pictures', `collection` and `turned`, the portrait one.
	fn restart(
		&mut self,
		collection: &Collection,
		turned: Option<&Collection>,
		preview_start: Instant,
		program_start: Instant,
	) {
		let restarts = |layer: &Layer| matches!(layer.source, Source::Overlay { restart: true, .. });
		if !self
			.layers
			.values()
			.any(|layer| layer.overlay.is_some() && restarts(layer))
		{
			return;
		}
		let (mut program, mut on_air, mut preview) = (HashSet::new(), HashSet::new(), HashSet::new());
		for picture in each_picture(collection, turned) {
			program.extend(self.drawn(picture, self.program_scene.as_deref().map(Some)));
			on_air.extend(self.on_air_in(picture));
			preview.extend(self.drawn(picture, self.preview_scene.as_deref().map(Some)));
		}
		// One not drawn shows nothing, so it leaves the overlay to the preview.
		let outputs: Vec<(HashSet<&str>, Instant)> = self
			.outputs
			.iter()
			.filter(|(_, output)| output.draw)
			.filter_map(|(scene, output)| {
				let shown = self.drawn(Pictures::single(collection), [Some(scene.as_str())]);
				Some((shown, output.start?))
			})
			.collect();
		for (name, layer) in &mut self.layers {
			let name = name.as_str();
			let output = outputs
				.iter()
				.filter(|(shown, _)| shown.contains(name))
				.map(|(_, start)| *start)
				.min();
			let start = if program.contains(name) {
				program_start
			} else if let Some(start) = output.filter(|_| !on_air.contains(name)) {
				start
			} else if preview.contains(name) && !on_air.contains(name) {
				preview_start
			} else {
				continue;
			};
			if !restarts(layer) {
				continue;
			}
			if let Some(overlay) = layer.overlay.as_mut().filter(|overlay| overlay.start() < start) {
				overlay.restart(start);
			}
		}
	}

	/// Paint each overlay preview, program, or an output draws as of `now`,
	/// where it moved since its last paint. One drawn nowhere waits: its CSS
	/// runs on the program clock, so it lands where it should whenever it is
	/// drawn again.
	fn paint(&mut self, collection: &Collection, turned: Option<&Collection>, now: Instant) {
		let Some(overlays) = &self.overlays else { return };
		let shown = self.shown(collection, turned);
		let painting: Vec<_> = self
			.layers
			.iter()
			.filter(|(name, _)| shown.contains(name.as_str()))
			.filter_map(|(_, layer)| layer.overlay.as_ref().map(Overlay::id))
			.collect();
		if painting.is_empty() {
			return;
		}

		let failed = overlays.paint(now, painting.clone());
		for (name, layer) in &mut self.layers {
			let Some(overlay) = &layer.overlay else { continue };
			let error = match &failed {
				// The thread is gone, and with it every overlay it held, drawn or
				// not, until each is edited.
				Err(err) => {
					layer.overlay = None;
					layer.picture = None;
					Some(err.to_string())
				}
				Ok(_) if !painting.contains(&overlay.id()) => continue,
				Ok(failed) => failed.get(&overlay.id()).cloned(),
			};
			if let Some(err) = &error
				&& layer.error.is_none()
			{
				tracing::warn!(source = %name, %err, "cannot paint overlay");
			}
			layer.error = error;
		}
		if failed.is_err() {
			self.overlays = None;
		}
	}

	/// The sources whose pictures the next render draws: each visible item's
	/// of preview, program, and each output drawn, through the scenes they
	/// draw, in each picture, `collection` and `turned`, the portrait one, a
	/// stinger's clip under way, and each mask's, through clones.
	fn shown<'a>(&self, collection: &'a Collection, turned: Option<&'a Collection>) -> HashSet<&'a str> {
		let mut shown = HashSet::new();
		for picture in each_picture(collection, turned) {
			shown.extend(self.on_air_in(picture));
			if self.previewing {
				shown.extend(self.drawn(picture, [self.preview_scene.as_deref(), None]));
			}
		}
		let outputs = self.outputs.iter().filter(|(_, output)| output.draw);
		let landscape = Pictures::single(collection);
		shown.extend(self.drawn(landscape, outputs.map(|(scene, _)| Some(scene.as_str()))));
		let thumbnails = self.thumbnails.iter().filter(|(_, thumb)| thumb.due);
		for (thumbnail, _) in thumbnails {
			let (format, shows) = self.shows(collection, turned, thumbnail);
			let pictures = match (format, turned) {
				(Format::Portrait, Some(turned)) => Pictures {
					collection: turned,
					landscape: Some(collection),
				},
				_ => landscape,
			};
			let collection = pictures.collection;
			match shows {
				Shows::Scene(scene) => shown.extend(self.drawn(pictures, [Some(scene)])),
				Shows::Source(source) => {
					if let Some(Nested::Scene(scene)) = collection.nested(source) {
						shown.extend(self.drawn(pictures, [Some(scene)]));
					}
					shown.insert(collection.capture(source));
					let video = collection.video.get(source);
					masks(
						collection,
						&mut shown,
						video.into_iter().flat_map(|video| &video.filters),
					);
				}
				Shows::Program | Shows::Preview(_) | Shows::Output(_) | Shows::Nothing => {}
			}
		}
		shown
	}

	/// What `thumbnail` shows this render, and in which picture: a scene on
	/// program, in preview while it is drawn, or drawn for an output is
	/// sampled from its texture. A scene in portrait shows nothing unless
	/// `turned`, the portrait picture, is drawn and draws it.
	fn shows<'a>(
		&self,
		collection: &'a Collection,
		turned: Option<&'a Collection>,
		thumbnail: &Thumbnail,
	) -> (Format, Shows<'a>) {
		let (format, collection, scene) = match thumbnail {
			Thumbnail::Scene(scene) => (Format::Landscape, collection, scene),
			Thumbnail::Portrait(scene) => {
				let turned = turned.filter(|turned| turned.dual(&Place::scene(scene.as_str())));
				let Some(turned) = turned else {
					return (Format::Portrait, Shows::Nothing);
				};
				(Format::Portrait, turned, scene)
			}
			Thumbnail::Source(source) => {
				let shows = match collection.sources.get_key_value(source) {
					Some((source, _)) => Shows::Source(source),
					None => Shows::Nothing,
				};
				return (Format::Landscape, shows);
			}
		};
		let Some(scene) = collection.scene(scene).map(|scene| scene.name.as_str()) else {
			return (format, Shows::Nothing);
		};
		let shows = if self.program_scene.as_deref() == Some(scene) {
			Shows::Program
		} else if self.previewing && self.preview_scene.as_deref() == Some(scene) {
			Shows::Preview(scene)
		} else if format == Format::Landscape && self.outputs.get(scene).is_some_and(|output| output.draw) {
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
		turned: Option<&'a Collection>,
		now: Instant,
	) -> Vec<(Format, Shows<'a>, Duration, Target)> {
		let due: Vec<(Thumbnail, (Format, Shows))> = self
			.thumbnails
			.iter()
			.filter(|(_, thumb)| thumb.due)
			.map(|(thumbnail, _)| (thumbnail.clone(), self.shows(collection, turned, thumbnail)))
			.collect();
		let mut jobs = Vec::with_capacity(due.len());
		for (thumbnail, (format, shows)) in due {
			let (collection, program) = match (format, turned, &self.portrait) {
				(Format::Portrait, Some(turned), Some(view)) => (turned, view.program.canvas),
				_ => (collection, self.view.program.canvas),
			};
			let thumb = self.thumbnails.get_mut(&thumbnail).expect("listed above");
			let since = now.saturating_duration_since(thumb.start.unwrap_or(now));
			let canvas = match shows {
				Shows::Scene(scene) | Shows::Output(scene) | Shows::Preview(scene) => collection.canvas(Some(scene)),
				Shows::Program => Some(program),
				Shows::Source(source) => {
					let size = match collection.nested(source) {
						Some(Nested::Scene(scene)) => collection
							.canvas(Some(scene))
							.map(|canvas| (canvas.width, canvas.height)),
						Some(Nested::Program) => Some((program.width, program.height)),
						None => {
							let layer = self.layers.get(collection.capture(source));
							let picture = layer.and_then(|layer| layer.picture.as_ref());
							picture.map(Picture::size)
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
				_ => Target::sized(&self.device, &self.effects, canvas, size, "moq-scene thumbnail"),
			};
			thumb.target = Some(target.clone());
			jobs.push((format, shows, since, target));
		}
		jobs
	}

	/// The sources whose pictures program draws: each visible item's in the
	/// scene on program, the scene a transition leaves, and the top layer, in
	/// each picture the show goes out in, through the scenes they draw, a
	/// stinger's clip under way, and each mask's, through clones.
	pub fn on_air_sources<'a>(&self, collection: &'a Collection) -> HashSet<&'a str> {
		let pictures: Vec<_> = match collection.portrait {
			true => Format::ALL.iter().map(|format| collection.formatted(*format)).collect(),
			false => vec![Cow::Borrowed(collection)],
		};
		let mut shown = HashSet::new();
		let (landscape, turned) = (&pictures[0], pictures.get(1).map(|turned| &**turned));
		for picture in each_picture(landscape, turned) {
			// Named as `collection` names them, rather than as the pictures do.
			let names = self.on_air_in(picture).into_iter();
			let names = names.filter_map(|name| collection.sources.get_key_value(name));
			shown.extend(names.map(|(name, _)| name.as_str()));
		}
		shown
	}

	/// The sources whose pictures program draws in one picture, as it places
	/// its scenes, as [`on_air_sources`](Self::on_air_sources) says.
	fn on_air_in<'a>(&self, pictures: Pictures<'a>) -> HashSet<&'a str> {
		let collection = pictures.collection;
		let mut shown = self.drawn(pictures, self.on_air().map(Some).chain([None]));
		// Drawn through its source's filters alone.
		if let Some((name, _)) = self.stinger().and_then(|name| collection.sources.get_key_value(name)) {
			shown.insert(name);
			let video = collection.video.get(name);
			masks(
				collection,
				&mut shown,
				video.into_iter().flat_map(|video| &video.filters),
			);
		}
		shown
	}

	/// The sources whose pictures `scenes` draw in one picture, `None` being
	/// the top layer: each visible item's, through the scenes they draw, and
	/// each mask's, through clones.
	fn drawn<'a, 'b>(
		&self,
		pictures: Pictures<'a>,
		scenes: impl IntoIterator<Item = Option<&'b str>>,
	) -> HashSet<&'a str> {
		let collection = pictures.collection;
		let places = scenes.into_iter().map(|scene| Place {
			scene: scene.map(str::to_string),
		});
		let mut shown = HashSet::new();
		for item in pictures.drawn(places, false) {
			shown.insert(collection.capture(&item.source));
			masks(collection, &mut shown, collection.filters(item));
		}
		shown
	}
}

/// The landscape picture, `collection`, then the portrait one, `turned`,
/// while the show goes out in it.
fn each_picture<'a>(collection: &'a Collection, turned: Option<&'a Collection>) -> impl Iterator<Item = Pictures<'a>> {
	let turned = turned.map(|turned| Pictures {
		collection: turned,
		landscape: Some(collection),
	});
	std::iter::once(Pictures::single(collection)).chain(turned)
}

/// `thumbnails` without the picture each is in.
fn strip<'a>(thumbnails: Vec<(Format, Shows<'a>, Duration, Target)>) -> Vec<(Shows<'a>, Duration, Target)> {
	let thumbnails = thumbnails.into_iter();
	thumbnails
		.map(|(_, shows, since, target)| (shows, since, target))
		.collect()
}

/// What a render draws in each picture: the same scenes on program and in
/// preview, onto that picture's textures.
struct Pass<'a, 's> {
	device: &'a wgpu::Device,
	effects: &'a mut Effects,
	layers: &'a HashMap<String, Layer>,
	frame: &'a mut Frame,
	previewing: bool,
	preview: On<'s>,
	program: On<'s>,
	switch: Option<(&'a Switch, On<'s>, f32)>,
}

impl Pass<'_, '_> {
	/// Draw `view`'s program, its preview unless no one looks at it,
	/// `outputs`, and `thumbnails`, from `collection` as that picture places
	/// its scenes, the scenes they draw through scene sources included: in
	/// the portrait picture, a scene source shows that scene's portrait
	/// picture. In the portrait one, `landscape` is the landscape picture's
	/// collection and drawn program, which a scene of its own size shows
	/// what it draws from. With `keeping`, it also draws the picture under
	/// each item keeping clear that is due a read, and returns which.
	fn draw(
		&mut self,
		view: &mut View,
		collection: &Collection,
		landscape: Option<(&Collection, Picture)>,
		outputs: &[(On, Target)],
		thumbnails: &[(Shows, Duration, Target)],
		keeping: Option<Keeping>,
	) -> Vec<Id> {
		let (landscape, landscape_program) = landscape.unzip();
		let pictures = Pictures { collection, landscape };
		let (preview, program, switch) = (self.preview, self.program, self.switch);
		// Each texture at its scene's size: a scene that does not exist, or no
		// scene, at the program's.
		let program_canvas = view.program.canvas;
		let canvas_of = |scene: Option<&str>| collection.canvas(scene).unwrap_or(program_canvas);
		let previewing = self.previewing;
		let preview_canvas = canvas_of(preview.0);
		// The top layer goes over a preview of what could go on program.
		let preview_top = preview_canvas.size() == program_canvas.size();
		if previewing {
			resize(
				&mut view.preview,
				self.device,
				self.effects,
				preview_canvas,
				"moq-scene preview",
			);
		}

		// Each texture's scenes and top layer, and the scenes they draw.
		let mut roots = Vec::new();
		if previewing {
			roots.extend(preview.0.map(|scene| (Place::scene(scene), preview.1)));
			if preview_top {
				roots.push((Place::top(), Duration::ZERO));
			}
		}
		for On(scene, since) in on_program(program, switch) {
			roots.extend(scene.map(|scene| (Place::scene(scene), since)));
		}
		roots.push((Place::top(), Duration::ZERO));
		for (On(scene, since), _) in outputs {
			roots.extend(scene.map(|scene| (Place::scene(scene), *since)));
		}
		for (shows, since, _) in thumbnails {
			if let Shows::Scene(scene) = shows {
				roots.push((Place::scene(*scene), *since));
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
		let roots = roots.iter().map(|(place, since)| {
			let landscaped = place
				.scene
				.as_deref()
				.is_some_and(|scene| pictures.landscaped(false, scene));
			let items = pictures.of(landscaped).items(place).unwrap_or_default();
			(items, *since, landscaped)
		});
		let wholes = wholes
			.iter()
			.map(|(item, since)| (std::slice::from_ref(item), *since, false));
		let nesting = Nesting::of(pictures, roots.chain(wholes));
		let targets = nested_targets(&mut view.nested, self.device, self.effects, pictures, &nesting);

		// The pictures viewers draw over the program, which the preview draws
		// over its scene too, so both show what viewers would see.
		let program_layers = crate::composition::pictures(collection, program.0, true);
		let preview_layers = crate::composition::pictures(collection, preview.0, preview_top);
		view.layered = program_layers.iter().any(|item| item.visible);
		if view.layered && view.program.layered.is_none() {
			let target = Target::new(self.device, self.effects, program_canvas, "moq-scene layered");
			view.program.layered = Some(target);
		}

		let mut draw = Draw {
			collection,
			pictures,
			landscaped: false,
			prepared_landscaped: HashMap::new(),
			effects: self.effects,
			library: Library(self.layers),
			frame: self.frame,
			size: program_canvas,
			prepared: HashMap::new(),
			nesting: &nesting,
			scenes: HashMap::new(),
			program: None,
			landscape_program,
		};
		// What the program shows is drawn first, then the program, then what
		// shows it, then everything else.
		let nests = nesting.order.iter().zip(&targets).enumerate();
		let (late, early): (Vec<_>, Vec<_>) = nests.partition(|(_, (nest, _))| nest.program);
		for (index, (nest, target)) in early {
			draw.nest(index, nest, target);
		}
		draw.draw_program(&view.program, program, switch);
		draw.program = Some(view.program.program.picture.clone());
		for (index, (nest, target)) in late {
			draw.nest(index, nest, target);
		}
		if let Some(layered) = view.program.layered.as_ref().filter(|_| view.layered) {
			draw.size = program_canvas;
			draw.target(layered);
			let canvas = Rect::fill(&program_canvas);
			draw.picture(layered, &view.program.program, canvas, canvas, 1.0);
			draw.layers(layered, &program_layers, program.1);
		}
		if previewing {
			draw.draw_preview(&view.preview, preview, preview_top);
			draw.layers(&view.preview, &preview_layers, preview.1);
		}
		for (on, target) in outputs {
			draw.size = target.canvas;
			draw.target(target);
			draw.scene(target, *on);
		}
		for (shows, since, target) in thumbnails {
			draw.size = target.canvas;
			let fill = Rect::fill(&target.canvas);
			match *shows {
				Shows::Scene(scene) => {
					draw.target(target);
					draw.scene(target, On(Some(scene), *since));
				}
				Shows::Program => {
					// What viewers see, as the Program panel shows it: with the
					// published layers over it.
					draw.target(target);
					draw.picture(target, view.layered(), fill, fill, 1.0);
				}
				Shows::Preview(_) => {
					draw.target(target);
					draw.picture(target, &view.preview, fill, fill, 1.0);
				}
				Shows::Output(scene) => {
					let output = outputs.iter().find(|(on, _)| on.0 == Some(scene));
					let (_, output) = output.expect("an output drawn this render");
					draw.target(target);
					draw.picture(target, output, fill, fill, 1.0);
				}
				Shows::Source(source) => {
					draw.frame
						.target(&target.picture, target.canvas, wgpu::Color::TRANSPARENT);
					draw.source(target, source, *since);
				}
				Shows::Nothing => unreachable!("a thumbnail showing nothing is not drawn"),
			}
		}

		// The picture under each item keeping clear, read a few times a
		// second while its scene is drawn: on program, in preview, for an
		// output, or through a scene source.
		let mut reads = Vec::new();
		let Some(Keeping { keepers, watched, now }) = keeping else {
			return reads;
		};
		for keeper in keepers.values_mut() {
			keeper.watched = false;
		}
		for scene in &collection.scenes {
			let Some(&Watched { since, nested }) = watched.get(&scene.name) else {
				continue;
			};
			// While its slots glide, a scene draws only its visible items, in
			// the order they stack, so an item keeping clear is found by its
			// identity.
			for (at, item) in scene.items.iter().enumerate() {
				let Some(keeper) = keepers.get_mut(&item.id).filter(|_| item.visible) else {
					continue;
				};
				keeper.watched = true;
				if !keeper.look.due(now) {
					continue;
				}
				let canvas = canvas_of(Some(&scene.name));
				let target = keeper.look.target(draw.effects, canvas);
				draw.size = canvas;
				// What a scene source draws starts transparent, as its nest does.
				match nested {
					true => draw.frame.target(&target.picture, canvas, wgpu::Color::TRANSPARENT),
					false => draw.target(&target),
				}
				draw.under(&target, Place::scene(scene.name.as_str()), at, since);
				reads.push(item.id);
			}
		}
		reads
	}
}

/// The items keeping clear whose pictures a [`Pass`] reads, and each scene
/// the render draws, as [`Compositor::watched`] finds them, as of `now`.
struct Keeping<'a> {
	keepers: &'a mut HashMap<Id, Keeper>,
	watched: &'a HashMap<String, Watched>,
	now: Instant,
}

/// `staged`, one picture's collection, with each scene's items in slots
/// where its arrangement puts them at `now`, gliding there as a move
/// transition does when a slot opens or closes, following `reflows`, that
/// picture's; an item hidden in the scene is gone at once instead of fading
/// out. A slot closes while its source is offline or failed in
/// `sources`, and the picture in it is cropped to cover it by the size of
/// its newest picture in `layers`, or of the scene it shows in that picture.
fn reflow<'a>(
	reflows: &mut HashMap<String, Reflow>,
	layers: &HashMap<String, Layer>,
	mut staged: Cow<'a, Collection>,
	sources: &Sources,
	now: Instant,
) -> Cow<'a, Collection> {
	let collection: &Collection = &staged;
	let present = |name: &str| {
		let feed = sources.get(collection.capture(name));
		!feed.is_some_and(|feed| matches!(feed.status(), Status::Offline | Status::Failed(_)))
	};
	let size = |name: &str| match collection.nested(name) {
		Some(Nested::Scene(scene)) => collection
			.canvas(Some(scene))
			.map(|canvas| (canvas.width, canvas.height)),
		Some(Nested::Program) => Some((collection.canvas.width, collection.canvas.height)),
		None => {
			let layer = layers.get(collection.capture(name))?;
			layer.picture.as_ref().map(Picture::size)
		}
	};
	let mut kept = HashMap::new();
	let mut placed = Vec::new();
	for (index, scene) in collection.scenes.iter().enumerate() {
		let Some(arranged) = collection.arranged(&scene.name, present, size) else {
			continue;
		};
		let mut reflow = reflows.remove(&scene.name).unwrap_or_else(|| Reflow {
			arranged: Vec::new(),
			// Only the slots glide, so a layer set free that is being
			// dragged follows the pointer.
			glide: Glide::new(REFLOW, |item| item.slot.is_some()),
		});
		// Only the slots start a glide: which item each holds, what it
		// shows, whether it is open, and where, so two showing one source
		// that swap places glide too.
		let slotted = arranged.iter().filter(|item| item.slot.is_some());
		let key = slotted
			.map(|item| (item.id, item.source.clone(), item.visible, item.rect))
			.collect();
		// A layer hidden by hand disappears at once rather than fading out
		// with the glide, and stays gone if deleted before the glide ends; one
		// whose source left keeps its fade.
		let hidden: HashSet<Id> = scene
			.items
			.iter()
			.filter(|item| !item.visible)
			.map(|item| item.id)
			.collect();
		reflow.glide.forget(|item| hidden.contains(&item.id));
		placed.push((index, reflow.glide.show(key, &arranged, now).to_vec()));
		reflow.arranged = arranged;
		kept.insert(scene.name.clone(), reflow);
	}
	for (index, items) in placed {
		staged.to_mut().scenes[index].items = items;
	}
	*reflows = kept;
	staged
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

/// A texture of its scene's size in `collection` for each scene `nesting`
/// draws, reusing those in `pool`, the last render's, and leaving there only
/// those used now.
fn nested_targets(
	pool: &mut HashMap<String, Vec<Target>>,
	device: &wgpu::Device,
	effects: &Effects,
	pictures: Pictures,
	nesting: &Nesting,
) -> Vec<Target> {
	let mut free = std::mem::take(pool);
	let mut targets = Vec::with_capacity(nesting.order.len());
	for nest in &nesting.order {
		let collection = pictures.of(nest.landscaped);
		let canvas = collection.canvas(Some(nest.scene)).unwrap_or(collection.canvas);
		// One of its size: the portrait picture may draw a scene both turned
		// and, through a scene of its own size, as the landscape one does.
		let reused = free.get_mut(nest.scene).and_then(|free| {
			let at = free.iter().position(|target| target.canvas.size() == canvas.size())?;
			Some(free.swap_remove(at))
		});
		let target = reused.unwrap_or_else(|| Target::new(device, effects, canvas, "moq-scene nested"));
		pool.entry(nest.scene.to_string()).or_default().push(target.clone());
		targets.push(target);
	}
	targets
}

/// Add the sources the masks among `filters` read to `shown`, through clones.
fn masks<'a>(collection: &'a Collection, shown: &mut HashSet<&'a str>, filters: impl Iterator<Item = &'a Filter>) {
	for filter in filters {
		if let Filter::Mask { source, .. } = filter {
			shown.insert(collection.capture(source));
		}
	}
}

/// Whether a stinger playing `feed`'s clip is past `cut` into it at `now`, or
/// `None` once the clip's play has ended. The first call plays the clip from
/// its start, noting which play it is in `played`. Fails when the clip cannot
/// play, or another play or a reload of the source cut it off.
fn stinger(feed: Option<&Feed>, cut: Duration, played: &mut Option<u64>, now: Instant) -> Result<Option<bool>, Error> {
	let feed = feed.ok_or_else(|| Error::Stopped("the source is not running".into()))?;
	let play = match *played {
		Some(play) => play,
		None => {
			feed.play()?;
			*played.insert(feed.run().play)
		}
	};
	if let Status::Failed(reason) = feed.status() {
		return Err(Error::Stopped(reason));
	}
	let run = feed.run();
	if run.play != play {
		return Err(Error::Media("the clip was played again or reloaded".into()));
	}
	if run.ended.is_some_and(|ended| ended <= now) {
		return Ok(None);
	}
	// A play begins a moment after it is asked, once its first picture and
	// sound can play together, so even a cut at its start waits for it.
	Ok(Some(run.begun.is_some_and(|begun| {
		now.checked_duration_since(begun).is_some_and(|into| into >= cut)
	})))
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

/// Where an item is drawn and how much of it shows: what a move transition
/// changes as it goes.
#[derive(Clone, Copy, PartialEq)]
struct Pose {
	rect: Rect,
	crop: Crop,
	opacity: f32,
	shape: Shape,
}

impl Pose {
	/// `item` where `collection` places it.
	fn of(collection: &Collection, item: &Item) -> Self {
		Self {
			rect: item.rect,
			crop: collection.crop(item),
			opacity: 1.0,
			shape: item.shape,
		}
	}

	/// `progress` of the way from `self` to `other`.
	fn toward(&self, other: &Self, progress: f32) -> Self {
		let mix = |from: f32, to: f32| crate::collection::mix(from, to, progress);
		Self {
			rect: Rect {
				x: mix(self.rect.x, other.rect.x),
				y: mix(self.rect.y, other.rect.y),
				width: mix(self.rect.width, other.rect.width),
				height: mix(self.rect.height, other.rect.height),
			},
			crop: self.crop.toward(&other.crop, progress),
			opacity: mix(self.opacity, other.opacity),
			shape: self.shape.toward(&other.shape, progress),
		}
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

/// A scene to draw, or none, and how long it has been on: where its items'
/// keyframes are.
#[derive(Clone, Copy)]
struct On<'a>(Option<&'a str>, Duration);

/// The scenes program draws: `program`, or those `switch` draws as it goes
/// to it.
fn on_program<'a>(program: On<'a>, switch: Option<(&Switch, On<'a>, f32)>) -> Vec<On<'a>> {
	match switch {
		// Under its clip, the program switches scenes at once.
		Some((switch, from, progress)) if switch.transition.stinger().is_some() => {
			vec![if progress < 1.0 { from } else { program }]
		}
		Some((_, from, _)) => vec![from, program],
		None => vec![program],
	}
}

/// The scenes one picture draws: `collection`, as that picture places them,
/// and, in the portrait picture, `landscape`, the landscape one. A scene of
/// its own size is drawn in one picture, the same in both, so in the portrait
/// picture it and every scene it draws, the program included, are drawn as
/// the landscape picture draws them.
#[derive(Clone, Copy)]
struct Pictures<'a> {
	collection: &'a Collection,
	landscape: Option<&'a Collection>,
}

impl<'a> Pictures<'a> {
	/// The landscape picture, or a picture of one format alone.
	fn single(collection: &'a Collection) -> Self {
		Self {
			collection,
			landscape: None,
		}
	}

	/// Whether the scene called `scene` is drawn as the landscape picture
	/// draws it, drawn by one that is, as `outer` says: in the portrait
	/// picture, a scene of its own size and all it draws.
	fn landscaped(&self, outer: bool, scene: &str) -> bool {
		self.landscape.is_some() && (outer || !self.collection.dual(&Place::scene(scene)))
	}

	/// The collection a scene drawn as `landscaped` says is read from.
	fn of(&self, landscaped: bool) -> &'a Collection {
		match (landscaped, self.landscape) {
			(true, Some(landscape)) => landscape,
			_ => self.collection,
		}
	}

	/// The visible items `places` draw, drawn by one drawn as the landscape
	/// picture draws it if `outer`, then those of each scene they draw
	/// through a scene source, and so on, each scene once, as
	/// [`Collection::drawn`] has them, read as [`of`](Self::of) says.
	fn drawn(&self, places: impl IntoIterator<Item = Place>, outer: bool) -> Vec<&'a Item> {
		let mut items: Vec<(&'a Item, bool)> = Vec::new();
		for place in places {
			let landscaped = match place.scene.as_deref() {
				Some(scene) => self.landscaped(outer, scene),
				None => outer && self.landscape.is_some(),
			};
			let found = self.of(landscaped).items(&place).unwrap_or_default();
			items.extend(found.iter().filter(|item| item.visible).map(|item| (item, landscaped)));
		}
		let mut nested = HashSet::new();
		let mut next = 0;
		while let Some(&(item, outer)) = items.get(next) {
			if let Some(Nested::Scene(scene)) = self.collection.nested(&item.source) {
				let landscaped = self.landscaped(outer, scene);
				if nested.insert((scene, landscaped))
					&& let Some(found) = self.of(landscaped).scene(scene)
				{
					items.extend(
						found
							.items
							.iter()
							.filter(|item| item.visible)
							.map(|item| (item, landscaped)),
					);
				}
			}
			next += 1;
		}
		items.into_iter().map(|(item, _)| item).collect()
	}
}

/// The scenes a render draws through scene sources, each at the moment of its
/// keyframes it is shown at.
struct Nesting<'a> {
	/// In an order that draws each after the scenes it shows.
	order: Vec<Nest<'a>>,
	/// Which of `order` draws a scene shown in a scene that went on a while
	/// ago, by the scene's name, that while, and whether it is drawn as the
	/// landscape picture draws it.
	drawn: HashMap<(&'a str, Duration, bool), usize>,
}

/// A scene drawn through a scene source.
struct Nest<'a> {
	scene: &'a str,
	/// How long ago the scene drawing it went on, which its keyframes play
	/// from.
	since: Duration,
	/// `since`, or `None` once every item it draws, through the scenes it
	/// draws, holds its last keyframe, which every later moment draws alike.
	moment: Option<Duration>,
	/// Whether it shows the program, itself or through the scenes it draws.
	program: bool,
	/// Whether it is drawn as the landscape picture draws it, as
	/// [`Pictures::landscaped`] says.
	landscaped: bool,
}

impl<'a> Nesting<'a> {
	/// The scenes each of `roots`, a run of `pictures`' items, draws, from
	/// when the scene they are in went on, and those they draw in turn, each
	/// with whether the run is drawn as the landscape picture draws it.
	fn of<'r>(pictures: Pictures<'a>, roots: impl IntoIterator<Item = (&'r [Item], Duration, bool)>) -> Self
	where
		'a: 'r,
	{
		let mut nesting = Self {
			order: Vec::new(),
			drawn: HashMap::new(),
		};
		let mut walked = HashMap::new();
		for (items, since, landscaped) in roots {
			nesting.walk(pictures, items, since, landscaped, &mut walked);
		}
		nesting
	}

	/// Add the scenes `items` show, from when the scene they are in went on
	/// `since` ago, drawn as the landscape picture draws them if
	/// `landscaped`. `walked` holds each scene and moment added, or being
	/// walked.
	fn walk<'r>(
		&mut self,
		pictures: Pictures<'a>,
		items: &'r [Item],
		since: Duration,
		landscaped: bool,
		walked: &mut HashMap<(&'a str, Option<Duration>, bool), Option<usize>>,
	) where
		'a: 'r,
	{
		/// A run of items being walked, with the scene and moment they draw
		/// unless they are the root's.
		struct Walk<'a, 'r> {
			nest: Option<(&'a str, Option<Duration>)>,
			items: &'r [Item],
			next: usize,
			/// Whether any item walked shows the program.
			program: bool,
			/// Whether it is drawn as the landscape picture draws it.
			landscaped: bool,
		}

		// A stack of its own rather than the call stack, which a long enough
		// chain of scenes would overflow.
		let mut stack = vec![Walk {
			nest: None,
			items,
			next: 0,
			program: false,
			landscaped,
		}];
		while let Some(walk) = stack.last_mut() {
			let items = walk.items;
			let Some(item) = items.get(walk.next) else {
				let Some(Walk {
					nest: Some((scene, moment)),
					program,
					landscaped,
					..
				}) = stack.pop()
				else {
					break;
				};
				self.order.push(Nest {
					scene,
					since,
					moment,
					program,
					landscaped,
				});
				let index = self.order.len() - 1;
				walked.insert((scene, moment, landscaped), Some(index));
				self.drawn.insert((scene, since, landscaped), index);
				stack.last_mut().expect("a nest is walked from items").program |= program;
				continue;
			};
			walk.next += 1;
			if !item.visible {
				continue;
			}
			let scene = match pictures.collection.nested(&item.source) {
				Some(Nested::Scene(scene)) => scene,
				Some(Nested::Program) => {
					walk.program = true;
					continue;
				}
				None => continue,
			};
			let landscaped = pictures.landscaped(walk.landscaped, scene);
			if let Some(&index) = self.drawn.get(&(scene, since, landscaped)) {
				walk.program |= self.order[index].program;
				continue;
			}
			let moment = moment(pictures, scene, landscaped, since);
			match walked.get(&(scene, moment, landscaped)) {
				Some(Some(index)) => {
					let index = *index;
					self.drawn.insert((scene, since, landscaped), index);
					walk.program |= self.order[index].program;
				}
				// A scene drawing itself, which validation refuses: it shows
				// nothing there rather than walking forever.
				Some(None) => {}
				None => {
					walked.insert((scene, moment, landscaped), None);
					let found = pictures.of(landscaped).scene(scene);
					let items = found.map_or(&[][..], |scene| scene.items.as_slice());
					stack.push(Walk {
						nest: Some((scene, moment)),
						items,
						next: 0,
						program: false,
						landscaped,
					});
				}
			}
		}
	}
}

/// The moment of its keyframes the scene called `scene` is drawn at, `since`
/// the scene drawing it went on, or `None` once every item it draws, through
/// the scenes it draws, holds its last keyframe.
fn moment(pictures: Pictures, scene: &str, landscaped: bool, since: Duration) -> Option<Duration> {
	let items = pictures.drawn([Place::scene(scene)], landscaped);
	let moving = items.iter().any(|item| item.settled(since) != Settled::After);
	moving.then_some(since)
}

/// One render's draws onto its targets.
struct Draw<'a> {
	/// The collection the items drawn now are read from: one of `pictures`.
	collection: &'a Collection,
	pictures: Pictures<'a>,
	/// Whether the items drawn now are drawn as the landscape picture draws
	/// them, as [`Pictures::landscaped`] says.
	landscaped: bool,
	/// `prepared` for the items drawn while `landscaped` swaps, so an item
	/// placed differently in each picture is not shared.
	prepared_landscaped: HashMap<(Place, usize, Settled), Option<Prepared>>,
	effects: &'a mut Effects,
	library: Library<'a>,
	frame: &'a mut Frame,
	/// The size of the target drawn now.
	size: Canvas,
	/// Each item, filtered once though it is drawn onto several targets, by
	/// where it is and its [`Item::settled`] time, as two textures showing its
	/// scene can be at different points of its keyframes.
	prepared: HashMap<(Place, usize, Settled), Option<Prepared>>,
	/// The scenes drawn through scene sources this render.
	nesting: &'a Nesting<'a>,
	/// The picture of each of `nesting`'s scenes drawn so far, by its place
	/// in the order.
	scenes: HashMap<usize, Picture>,
	/// The program, once drawn.
	program: Option<Picture>,
	/// The landscape picture's program, which the portrait picture shows
	/// through a scene of its own size.
	landscape_program: Option<Picture>,
}

impl Draw<'_> {
	/// Draw the scene `nest` names, the `index`th of the nesting, into
	/// `target`, transparent where it draws nothing, for items to show.
	fn nest(&mut self, index: usize, nest: &Nest, target: &Target) {
		let outer = self.landscape(nest.landscaped);
		self.size = target.canvas;
		self.frame.target(&target.picture, self.size, wgpu::Color::TRANSPARENT);
		self.layer(target, Place::scene(nest.scene), nest.since);
		self.scenes.insert(index, target.picture.clone());
		self.landscape(outer);
	}

	/// Read the items drawn from now on as the landscape picture draws them,
	/// or not, as [`Pictures::landscaped`] says; whether they were.
	fn landscape(&mut self, landscaped: bool) -> bool {
		let was = self.landscaped;
		if landscaped != was {
			self.landscaped = landscaped;
			self.collection = self.pictures.of(landscaped);
			std::mem::swap(&mut self.prepared, &mut self.prepared_landscaped);
		}
		was
	}

	/// Draw `preview` showing the scene `on`, under the top layer if `top`.
	fn draw_preview(&mut self, preview: &Target, on: On, top: bool) {
		self.size = preview.canvas;
		self.target(preview);
		self.scene(preview, on);
		// The top layer goes over both preview and program, and over a
		// transition rather than through it, so it stays on across the switch.
		if top {
			self.layer(preview, Place::top(), Duration::ZERO);
		}
	}

	/// Draw `output`'s program, showing `program`, or `switch` to it from the
	/// scene it leaves, `progress` of the way there, under the top layer.
	fn draw_program(&mut self, output: &Program, program: On, switch: Option<(&Switch, On, f32)>) {
		self.size = output.canvas;
		let top = Place::top();
		let to = program;
		match switch {
			Some((switch, from, progress)) => {
				let canvas = Rect::fill(&self.size);
				match &switch.transition {
					Transition::Fade { .. } => {
						self.whole(&output.incoming, to);
						self.target(&output.program);
						self.scene(&output.program, from);
						self.picture(&output.program, &output.incoming, canvas, canvas, progress);
					}
					// Uncovered where a slide would have moved it in.
					Transition::Wipe { direction, .. } => {
						self.whole(&output.incoming, to);
						self.target(&output.program);
						self.scene(&output.program, from);
						let (x, y) = offset(*direction, progress, &canvas);
						let (dx, dy) = offset(*direction, 1.0, &canvas);
						let uncovered = shifted(canvas, x - dx, y - dy);
						self.picture(&output.program, &output.incoming, canvas, uncovered, 1.0);
					}
					Transition::Slide { direction, .. } => {
						self.whole(&output.incoming, to);
						self.whole(&output.outgoing, from);
						self.target(&output.program);
						let (x, y) = offset(*direction, progress, &canvas);
						let (dx, dy) = offset(*direction, 1.0, &canvas);
						self.picture(&output.program, &output.outgoing, shifted(canvas, x, y), canvas, 1.0);
						let entering = shifted(canvas, x - dx, y - dy);
						self.picture(&output.program, &output.incoming, entering, canvas, 1.0);
					}
					Transition::Move { .. } => {
						self.target(&output.program);
						self.moving(&output.program, from, to, progress);
					}
					Transition::Stinger { source, .. } => {
						self.target(&output.program);
						self.scene(&output.program, if progress < 1.0 { from } else { to });
						self.stinger(&output.program, source);
					}
				}
			}
			None => {
				self.target(&output.program);
				self.scene(&output.program, to);
			}
		}
		self.layer(&output.program, top, Duration::ZERO);
	}

	/// Start drawing `target`, a canvas, opaque black where nothing is drawn.
	fn target(&mut self, target: &Target) {
		self.frame.target(&target.picture, self.size, wgpu::Color::BLACK);
	}

	/// Draw `on`'s items onto `target`. A missing scene draws nothing.
	fn scene(&mut self, target: &Target, on: On) {
		if let Some(scene) = on.0.filter(|name| self.collection.scene(name).is_some()) {
			self.layer(target, Place::scene(scene), on.1);
		}
	}

	/// Start drawing `target`, and draw `on` onto it whole.
	fn whole(&mut self, target: &Target, on: On) {
		self.target(target);
		self.scene(target, on);
	}

	/// Draw `picture`, a canvas-sized target drawn this render, onto `target`
	/// stretched over `at`, showing only within `within`, at `opacity`.
	fn picture(&mut self, target: &Target, picture: &Target, at: Rect, within: Rect, opacity: f32) {
		if let Some(placed) = self.effects.place(self.frame, &picture.picture, at, within, opacity) {
			self.effects.draw(self.frame, &target.texture, &placed);
		}
	}

	/// Draw `place`'s items onto `target`, back to front, each posed `since`
	/// `place` went on, through its crop, filters, and blend mode. A hidden
	/// item, a source with no picture yet, or a filter whose source has nothing
	/// yet draws nothing.
	fn layer(&mut self, target: &Target, place: Place, since: Duration) {
		self.under(target, place, usize::MAX, since);
	}

	/// Draw `place`'s items under its `index`th onto `target`, as
	/// [`layer`](Self::layer) draws them: what that item covers.
	fn under(&mut self, target: &Target, place: Place, index: usize, since: Duration) {
		let landscaped = place
			.scene
			.as_deref()
			.is_some_and(|scene| self.pictures.landscaped(self.landscaped, scene));
		let outer = self.landscape(landscaped);
		let items = self.collection.items(&place).unwrap_or_default();
		let under = items.iter().enumerate().take(index);
		for (index, item) in under.filter(|(_, item)| item.visible) {
			let key = (place.clone(), index, self.settled(item, since));
			self.item(target, key, &item.posed(since), since);
		}
		self.landscape(outer);
	}

	/// Draw `layers`, pictures of the composition, onto `target`, back to
	/// front, each posed `since` its scene went on. Each names the source it
	/// shows and carries its source's crop and filters already, so it draws as
	/// a player reading the composition would.
	fn layers(&mut self, target: &Target, layers: &[Item], since: Duration) {
		for item in layers.iter().filter(|item| item.visible) {
			let item = item.posed(since);
			let Some(picture) = effect::Library::picture(&self.library, &item.source) else {
				continue;
			};
			let item = effect::Item {
				picture: &picture,
				rect: item.rect,
				crop: item.crop,
				filters: item.filters.iter().collect(),
				blend: item.blend,
				shape: item.shape,
			};
			if let Some(prepared) = self.effects.prepare(self.frame, item, &self.library) {
				self.effects.draw(self.frame, &target.texture, &prepared);
			}
		}
	}

	/// Where `since` falls among `item`'s keyframes, as [`Item::settled`], but
	/// at that moment itself while a scene it shows moves, so a draw of it is
	/// shared only with draws showing the scene alike.
	fn settled(&self, item: &Item, since: Duration) -> Settled {
		let moving = match self.collection.nested(&item.source) {
			Some(Nested::Scene(scene)) => self
				.nesting
				.drawn
				.get(&(scene, since, self.pictures.landscaped(self.landscaped, scene)))
				.is_some_and(|&index| self.nesting.order[index].moment.is_some()),
			_ => false,
		};
		if moving {
			Settled::At(since)
		} else {
			item.settled(since)
		}
	}

	/// Draw the picture of `source`, a stinger's clip, over the whole of
	/// `target`, cropped to the shape of the canvas drawn now, through the
	/// source's crop and filters. Nothing before its first picture.
	fn stinger(&mut self, target: &Target, source: &str) {
		let canvas = self.size;
		let Some(picture) = self.library.0.get(source).and_then(|layer| layer.picture.as_ref()) else {
			return;
		};
		let crop = self.collection.video.get(source).map(|video| video.crop);
		let item = Item {
			crop: cover(crop.unwrap_or_default(), picture.size(), &Rect::fill(&canvas)),
			..Item::new(source, Rect::fill(&canvas))
		};
		let pose = Pose::of(self.collection, &item);
		self.posed(target, &item, pose, Duration::ZERO);
	}

	/// Draw the picture of the source called `name` over the whole of
	/// `target`, through the source's crop and filters: its newest, even one
	/// published, which scenes leave to viewers, or what a scene or program
	/// source shows, `since` the thumbnail was named. Nothing before its first
	/// picture.
	fn source(&mut self, target: &Target, name: &str, since: Duration) {
		let collection = self.collection;
		let whole = Item::new(name, Rect::fill(&target.canvas));
		let picture = match collection.nested(name) {
			Some(_) => self.shows(&whole, since),
			None => {
				let layer = self.library.0.get(collection.capture(name));
				layer.and_then(|layer| layer.picture.clone())
			}
		};
		let Some(picture) = picture else { return };
		let item = effect::Item {
			picture: &picture,
			rect: whole.rect,
			crop: collection.crop(&whole),
			filters: collection.filters(&whole).collect(),
			blend: whole.blend,
			shape: whole.shape,
		};
		if let Some(prepared) = self.effects.prepare(self.frame, item, &self.library) {
			self.effects.draw(self.frame, &target.texture, &prepared);
		}
	}

	/// Draw `item`, posed `since` its scene went on, where it is placed onto
	/// `target`, shared with every other draw of it under `key`.
	fn item(&mut self, target: &Target, key: (Place, usize, Settled), item: &Item, since: Duration) {
		let prepared = match self.prepared.get(&key) {
			Some(prepared) => prepared.clone(),
			None => {
				let prepared = self.prepare(item, Pose::of(self.collection, item), since);
				self.prepared.insert(key, prepared.clone());
				prepared
			}
		};
		if let Some(prepared) = prepared {
			self.effects.draw(self.frame, &target.texture, &prepared);
		}
	}

	/// Draw `item` onto `target` in `pose` rather than where it is placed,
	/// `since` its scene went on.
	fn posed(&mut self, target: &Target, item: &Item, pose: Pose, since: Duration) {
		if pose.opacity <= 0.0 {
			return;
		}
		if let Some(prepared) = self.prepare(item, pose, since) {
			self.effects.draw(self.frame, &target.texture, &prepared);
		}
	}

	/// Draw `progress` of a move from scene `from` to scene `to` onto
	/// `target`, each item posed by its keyframes as its scene is.
	///
	/// Each visible item of `to` is paired with the first visible item of
	/// `from` showing the same source that no earlier one took, and glides
	/// from its pose to its own, its filters' settings mixing from its look in
	/// `from` to its look in `to`. The rest of `from`
	/// fades out and the rest of `to` fades in, where each was placed. Items
	/// stack as `from` stacks them until halfway, then as `to` does, each
	/// unpaired item just over the paired item it was over, so the move
	/// starts from `from` and lands on `to` as each is drawn. A paired item
	/// whose blend mode or kinds of filter differ changes look halfway too.
	fn moving(&mut self, target: &Target, from: On, to: On, progress: f32) {
		let collection = self.collection;
		let items = |scene: Option<&str>| match scene {
			Some(scene) => collection.items(&Place::scene(scene)).unwrap_or_default(),
			None => &[],
		};
		let posed = |on: On| -> Vec<Cow<'_, Item>> { items(on.0).iter().map(|item| item.posed(on.1)).collect() };
		let resting = items(to.0);
		let (leaving, entering) = (posed(from), posed(to));

		// Which item of the other scene each visible item pairs with: one
		// showing the same source, through a role.
		let same = |old: &Item, new: &Item| collection.resolve(&old.source) == collection.resolve(&new.source);
		let (left, entered) = pair(&leaving, &entering, same);

		// Each slot is an index into `leaving`, `entering`, or both.
		let slots: Vec<(Option<usize>, Option<usize>)> = if progress < 0.5 {
			stack(&leaving, &left, &entering, &entered)
		} else {
			let slots = stack(&entering, &entered, &leaving, &left);
			slots.into_iter().map(|(to, from)| (from, to)).collect()
		};

		let place = Place::scene(to.0.unwrap_or_default());
		for slot in slots {
			match slot {
				(Some(at), None) => {
					let pose = Pose::of(collection, &leaving[at]);
					let opacity = 1.0 - progress;
					self.posed(target, &leaving[at], Pose { opacity, ..pose }, from.1);
				}
				(None, Some(index)) => {
					let pose = Pose::of(collection, &entering[index]);
					self.posed(
						target,
						&entering[index],
						Pose {
							opacity: progress,
							..pose
						},
						to.1,
					);
				}
				(Some(at), Some(index)) => {
					let (old, new) = (&*leaving[at], &*entering[index]);
					let own = Pose::of(collection, new);
					let pose = Pose::of(collection, old).toward(&own, progress);
					// A nested scene's picture cannot be mixed between the
					// moments the two scenes are at, so it changes as the
					// stacking does.
					let since = match collection.nested(&new.source) {
						Some(Nested::Scene(_)) if progress < 0.5 => from.1,
						_ => to.1,
					};
					if old.filters == new.filters && old.blend == new.blend {
						// The preview never draws the incoming scene's item
						// with the outgoing scene's picture.
						if pose == own && since == to.1 {
							// Shared with the preview when it draws the same.
							let key = (place.clone(), index, self.settled(&resting[index], since));
							self.item(target, key, new, since);
						} else {
							self.posed(target, new, pose, since);
						}
					} else if let Some(filters) = mixed(old, new, progress) {
						let item = Item { filters, ..new.clone() };
						self.posed(target, &item, pose, since);
					} else {
						// A look that cannot be mixed changes as the stacking does.
						let item = if progress < 0.5 { old } else { new };
						self.posed(target, item, pose, since);
					}
				}
				(None, None) => unreachable!("a slot holds an item"),
			}
		}
	}

	/// `item` in `pose`, `since` its scene went on, ready to draw: `None`
	/// while it shows nothing yet.
	fn prepare(&mut self, item: &Item, pose: Pose, since: Duration) -> Option<Prepared> {
		let collection = self.collection;
		let picture = &self.shows(item, since)?;
		let fade = Filter::Opacity { amount: pose.opacity };
		let mut filters: Vec<&Filter> = collection.filters(item).collect();
		if pose.opacity < 1.0 {
			filters.push(&fade);
		}
		let item = effect::Item {
			picture,
			rect: pose.rect,
			crop: pose.crop,
			filters,
			blend: item.blend,
			shape: pose.shape,
		};
		self.effects.prepare(self.frame, item, &self.library)
	}
}

impl Draw<'_> {
	/// The picture `item` shows, `since` its scene went on: its source's
	/// newest, the scene it draws as drawn this render, or the program once
	/// drawn.
	fn shows(&self, item: &Item, since: Duration) -> Option<Picture> {
		match self.collection.nested(&item.source) {
			Some(Nested::Scene(scene)) => {
				let landscaped = self.pictures.landscaped(self.landscaped, scene);
				let index = self.nesting.drawn.get(&(scene, since, landscaped))?;
				self.scenes.get(index).cloned()
			}
			Some(Nested::Program) if self.landscaped => self.landscape_program.clone(),
			Some(Nested::Program) => self.program.clone(),
			// Its own track carries a published source to viewers instead,
			// as it does a clone's, which shows the same capture, and only
			// `layers` draws it, over the rest.
			None if self
				.collection
				.published
				.contains_key(self.collection.capture(&item.source)) =>
			{
				None
			}
			None => {
				let layer = self.library.0.get(self.collection.capture(&item.source))?;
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
		Self::sized(device, effects, canvas, (canvas.width, canvas.height), label)
	}

	/// A target drawing `canvas` into `size` pixels, labeled `label`.
	pub fn sized(device: &wgpu::Device, effects: &Effects, canvas: Canvas, size: (u32, u32), label: &str) -> Self {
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
			// A blend mode copies what is under it out of the target.
			usage: wgpu::TextureUsages::RENDER_ATTACHMENT
				| wgpu::TextureUsages::TEXTURE_BINDING
				| wgpu::TextureUsages::COPY_SRC,
			view_formats: &[],
		});
		// A canvas is opaque, which is premultiplied too.
		let picture = effects.picture(&texture);
		Self {
			canvas,
			texture,
			picture,
		}
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::*;
	use crate::collection::{Arrangement, Blend, MaskMode, Rgba, Scene, Size, Video};
	use crate::source::test::{Still, context, local, start, until, until_time};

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
		origin: moq_net::origin::Producer,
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
				origin,
				_dir: dir,
			}
		}

		/// The loudest `mix` gets from now until `until`.
		async fn hear(mix: &moq_audio::bus::Mix, until: Instant) -> f32 {
			mix.level();
			let mut loudest = 0.0f32;
			while Instant::now() < until {
				kio::clock::sleep(Duration::from_millis(10)).await;
				loudest = loudest.max(mix.level().peak());
			}
			loudest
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

		fn preview(&mut self) -> Vec<u8> {
			let texture = self.compositor.preview().clone();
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

	/// A 320x180 scene "busy" with a camera keeping clear over the bottom
	/// right, where a block moves: a checkerboard in the top right and lines
	/// of "text" in the bottom left, on black.
	fn busy() -> Collection {
		let mut collection = Collection::new();
		collection.canvas = Canvas {
			width: 320,
			height: 180,
			framerate: 30,
		};
		for (name, color) in [("black", BLACK), ("white", [255; 4]), ("camera", BLUE)] {
			let color = Rgba(color);
			collection.sources.insert(name.into(), Source::Color { color });
		}
		let rect = |x, y, width, height| Rect { x, y, width, height };
		let mut items = vec![Item::new("black", Rect::fill(&collection.canvas))];
		for row in 0..9 {
			for column in (row % 2..10).step_by(2) {
				let at = rect(232.0 + 8.0 * column as f32, 4.0 + 8.0 * row as f32, 8.0, 8.0);
				items.push(Item::new("white", at));
			}
		}
		for line in 0..13 {
			items.push(Item::new("white", rect(8.0, 130.0 + 3.0 * line as f32, 100.0, 1.0)));
		}
		items.push(Item::new("white", rect(250.0, 120.0, 40.0, 40.0)));
		items.push(Item {
			keep_clear: Some(crate::KeepClear::default()),
			..Item::new("camera", rect(247.0, 107.0, 64.0, 64.0))
		});
		collection.scenes = vec![Scene {
			items,
			..Scene::new("busy")
		}];
		collection.validate().unwrap();
		collection
	}

	/// The compositor reads the picture under a camera keeping clear on the
	/// GPU, sees the block moving under it, and glides it to the corner that
	/// covers nothing, on program and in preview alike. It stays there as a
	/// layer is added under it, and as an undo switches keeping clear back
	/// on.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_camera_keeping_clear_glides_off_what_moves() {
		local(async {
			let mut studio = Studio::new(busy()).await;
			studio.compositor.set_preview(Some("busy".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			let camera = studio.collection.scenes[0].items.len() - 1;
			let id = studio.collection.scenes[0].items[camera].id;
			let block = camera - 1;
			let saved = studio.collection.scenes[0].items[camera].rect;
			let start = Instant::now();
			let mut now = start;
			let mut moved = None;
			for frame in 0..40u32 {
				studio.collection.scenes[0].items[block].rect.x = 240.0 + 6.0 * (frame % 7) as f32;
				studio.render(now);
				studio.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
				let placement = studio.compositor.placement(id).unwrap();
				if placement.slot.is_some() {
					moved = Some(now);
					break;
				}
				assert_eq!(placement.rect, saved, "it stays put while it looks");
				now = now.saturating_add(Duration::from_millis(100));
			}
			let moved = moved.expect("it chose a slot");
			assert!(
				moved.saturating_duration_since(start) >= crate::place::SETTLE,
				"it looks before it moves"
			);
			let placement = studio.compositor.placement(id).unwrap().clone();
			assert_eq!(placement.slot, Some(crate::place::Slot::TopLeft));
			let left = placement.left.unwrap();
			assert_eq!(left.rect, saved);
			assert_eq!(left.over, Some(crate::place::Signal::Motion));
			let heat = &placement.heat;
			let (column, row) = (heat.columns - 2, 1);
			let (matters, signal) = heat.tiles[row * heat.columns + column];
			assert!(matters > 0.5, "the checkerboard matters: {matters}");
			assert_eq!(signal, crate::place::Signal::Text, "still edges in a still picture");
			assert_eq!(heat.tiles[heat.columns * 4 + 4].0, 0.0, "black does not");

			let glide = crate::KeepClear::default().glide;
			studio.render(moved.saturating_add(glide / 2));
			let half = studio.compositor.placement(id).unwrap().rect;
			assert!(half.x < saved.x && half.x > 9.0, "on its way: {half:?}");
			studio.render(moved.saturating_add(glide));
			let to = crate::place::Slot::TopLeft
				.rect(64.0, 64.0, studio.collection.canvas)
				.unwrap();
			assert_eq!(studio.compositor.placement(id).unwrap().rect, to);
			let program = studio.program();
			assert_eq!(texel(&program, 320, 41, 41), BLUE, "the camera where it went");
			assert_eq!(texel(&program, 320, 279, 139), [255; 4], "the block uncovered");
			assert_eq!(program, studio.preview(), "the preview shows it alike");

			// A layer added under it shifts it, but it stays where it went.
			let added = Item {
				visible: false,
				..studio.collection.scenes[0].items[0].clone()
			};
			studio.collection.scenes[0].items.insert(0, added);
			let camera = camera + 1;
			let after = moved.saturating_add(glide * 2);
			studio.render(after);
			let placement = studio.compositor.placement(id).unwrap();
			assert_eq!(placement.rect, to, "it goes on from where it was placed");
			assert_eq!(placement.slot, Some(crate::place::Slot::TopLeft));

			// Switched off, as the inspector does, holding it, and the switch
			// undone before the next render: it is still in its slot.
			studio.compositor.hold(id);
			let item = &mut studio.collection.scenes[0].items[camera];
			let keep = item.keep_clear.take();
			item.rect = to;
			let item = &mut studio.collection.scenes[0].items[camera];
			item.keep_clear = keep;
			item.rect = saved;
			studio.compositor.undone(id, saved, after);
			let after = after.saturating_add(Duration::from_millis(100));
			studio.render(after);
			let placement = studio.compositor.placement(id).unwrap();
			assert_eq!((placement.rect, placement.held), (to, false), "undone before it drew");

			// Switched off and drawn so, it stays where it is drawn; an undo of
			// that puts it back in its slot, keeping clear.
			studio.compositor.hold(id);
			let item = &mut studio.collection.scenes[0].items[camera];
			let keep = item.keep_clear.take();
			item.rect = to;
			let after = after.saturating_add(Duration::from_millis(100));
			studio.render(after);
			assert!(studio.compositor.placement(id).is_none());
			let item = &mut studio.collection.scenes[0].items[camera];
			item.keep_clear = keep;
			item.rect = saved;
			studio.compositor.undone(id, saved, after);
			let after = after.saturating_add(Duration::from_millis(100));
			studio.render(after);
			let placement = studio.compositor.placement(id).unwrap();
			assert_eq!(placement.rect, to, "back where it was drawn");
			assert_eq!(placement.slot, Some(crate::place::Slot::TopLeft));
			assert!(!placement.held);

			// Moved by hand, it stays where the scene file puts it.
			studio.compositor.hold(id);
			let dragged = Rect { x: 200.0, ..saved };
			studio.collection.scenes[0].items[camera].rect = dragged;
			studio.render(after.saturating_add(Duration::from_millis(100)));
			let placement = studio.compositor.placement(id).unwrap();
			assert!(placement.held);
			assert_eq!(placement.rect, dragged);

			// Switched off where it is held, which leaves its rect as it is, and
			// that undone: it is still held.
			let after = after.saturating_add(Duration::from_millis(200));
			studio.compositor.hold(id);
			studio.collection.scenes[0].items[camera].keep_clear = None;
			studio.render(after);
			studio.collection.scenes[0].items[camera].keep_clear = keep;
			studio.compositor.undone(id, dragged, after);
			let after = after.saturating_add(Duration::from_millis(100));
			studio.render(after);
			let placement = studio.compositor.placement(id).unwrap();
			assert_eq!((placement.rect, placement.held), (dragged, true), "still held");

			// Switched off and drawn so, then back on by a redo: it holds.
			studio.collection.scenes[0].items[camera].keep_clear = None;
			let after = after.saturating_add(Duration::from_millis(100));
			studio.render(after);
			assert!(studio.compositor.placement(id).is_none());
			studio.collection.scenes[0].items[camera].keep_clear = keep;
			studio.compositor.redone(id, dragged);
			studio.render(after.saturating_add(Duration::from_millis(100)));
			let placement = studio.compositor.placement(id).unwrap();
			assert_eq!((placement.rect, placement.held), (dragged, true), "a redo holds it");
		})
		.await;
	}

	/// While the show goes out in both, a camera keeping clear places only the
	/// landscape picture: in the portrait one it stays where the place saved
	/// in the scene file puts it, fitted, rather than following its move.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn keeping_clear_places_only_the_landscape_picture() {
		local(async {
			let mut collection = busy();
			collection.portrait = true;
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			studio.compositor.fit(&studio.collection).unwrap();
			studio.compositor.set_preview(Some("busy".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			let camera = studio.collection.scenes[0].items.len() - 1;
			let id = studio.collection.scenes[0].items[camera].id;
			let block = camera - 1;
			let mut now = Instant::now();
			let mut moved = None;
			for frame in 0..40u32 {
				studio.collection.scenes[0].items[block].rect.x = 240.0 + 6.0 * (frame % 7) as f32;
				studio.render(now);
				studio.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
				if studio.compositor.placement(id).unwrap().slot.is_some() {
					moved = Some(now);
					break;
				}
				now = now.saturating_add(Duration::from_millis(100));
			}
			let moved = moved.expect("it chose a slot");
			studio.render(moved.saturating_add(crate::KeepClear::default().glide));
			let program = studio.program();
			assert_eq!(texel(&program, 320, 41, 41), BLUE, "moved in landscape");

			// Fitted from where the scene file saves it: 36x36, its center
			// at about (157, 247) of the 180x320 portrait canvas.
			let (texture, _) = studio.compositor.portrait().unwrap();
			let texture = texture.clone();
			let turned = studio.read(&texture);
			assert_eq!(texel(&turned, 180, 157, 247), BLUE, "where it was saved");
			assert_ne!(texel(&turned, 180, 23, 73), BLUE, "not where it moved");
		})
		.await;
	}

	/// Two cameras keeping clear of one source at one rect, as Duplicate
	/// makes them, keep their own placers by identity: one in its slot and
	/// one held by hand stay so as a layer is added under both and as they
	/// swap places. The one in its slot, removed or kept always on top and
	/// then put back by an undo, goes back to its slot, and the other is
	/// still held.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn duplicates_keep_their_own_placers() {
		local(async {
			let mut collection = busy();
			let items = &mut collection.scenes[0].items;
			let copy = Item {
				id: Id::fresh(),
				..items.last().unwrap().clone()
			};
			items.push(copy);
			let mut studio = Studio::new(collection).await;
			studio.compositor.set_preview(Some("busy".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			let items = &studio.collection.scenes[0].items;
			// The one under the other sees the block move and leaves it.
			let (slotted, held) = (items[items.len() - 2].id, items[items.len() - 1].id);
			let block = items.len() - 3;
			let saved = items[block + 1].rect;
			let mut now = Instant::now();
			for frame in 0..40u32 {
				studio.collection.scenes[0].items[block].rect.x = 240.0 + 6.0 * (frame % 7) as f32;
				studio.render(now);
				studio.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
				now = now.saturating_add(Duration::from_millis(100));
				if studio.compositor.placement(slotted).unwrap().slot.is_some() {
					break;
				}
			}
			now = now.saturating_add(crate::KeepClear::default().glide);
			studio.render(now);
			let slot = crate::place::Slot::TopLeft;
			let corner = slot.rect(64.0, 64.0, studio.collection.canvas).unwrap();
			studio.compositor.hold(held);
			let tick = Duration::from_millis(100);
			let step = |studio: &mut Studio, now: Instant, why: &str| {
				studio.render(now);
				let placement = studio.compositor.placement(held).unwrap();
				assert_eq!(
					(placement.rect, placement.held),
					(saved, true),
					"{why}: one held by hand"
				);
				let placement = studio.compositor.placement(slotted).unwrap();
				assert_eq!(
					(placement.rect, placement.slot, placement.held),
					(corner, Some(slot), false),
					"{why}: the other in its slot"
				);
			};
			now = now.saturating_add(tick);
			step(&mut studio, now, "held");

			let added = Item {
				visible: false,
				..Item::new("black", Rect::fill(&studio.collection.canvas))
			};
			studio.collection.scenes[0].items.insert(0, added);
			now = now.saturating_add(tick);
			step(&mut studio, now, "a layer added under both");

			let items = &mut studio.collection.scenes[0].items;
			let last = items.len() - 1;
			items.swap(last - 1, last);
			now = now.saturating_add(tick);
			step(&mut studio, now, "swapped");

			// Removed and drawn so, its placer is parked; the undo brings it
			// back to its slot.
			let removed = studio.collection.scenes[0].items.remove(last);
			now = now.saturating_add(tick);
			studio.render(now);
			assert!(studio.compositor.placement(slotted).is_none());
			studio.collection.scenes[0].items.insert(last, removed);
			studio.compositor.undone(slotted, saved, now);
			now = now.saturating_add(tick);
			step(&mut studio, now, "removed and put back");

			// Kept always on top the same way.
			let moved = studio.collection.scenes[0].items.remove(last);
			studio.collection.top.push(Item {
				keep_clear: None,
				..moved.clone()
			});
			now = now.saturating_add(tick);
			studio.render(now);
			assert!(studio.compositor.placement(slotted).is_none());
			studio.collection.top.clear();
			studio.collection.scenes[0].items.insert(last, moved);
			studio.compositor.undone(slotted, saved, now);
			now = now.saturating_add(tick);
			step(&mut studio, now, "kept on top and put back");

			// Once no undo can bring it back, a parked placer is forgotten.
			let moved = studio.collection.scenes[0].items.remove(last);
			now = now.saturating_add(tick);
			studio.render(now);
			studio.compositor.remember([held]);
			studio.collection.scenes[0].items.insert(last, moved);
			studio.compositor.undone(slotted, saved, now);
			studio.render(now.saturating_add(tick));
			let placement = studio.compositor.placement(slotted).unwrap();
			assert_eq!((placement.rect, placement.slot), (saved, None), "it starts over");
		})
		.await;
	}

	/// A source published independently is left out of the program and drawn
	/// over it as its layer, as it is over the scene in preview, wherever its
	/// scene stacks it; without one showing, the layered program is the
	/// program itself.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_published_source_draws_over_the_program() {
		local(async {
			let mut collection = collection();
			collection.scenes[0].items.reverse();
			collection.published.insert("blue".into(), Default::default());
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(Instant::now());
			assert_eq!(pixel(&studio.program(), 6, 1), RED, "left out of the program");
			let layered = studio.compositor.layered().clone();
			let layered = studio.read(&layered);
			assert_eq!(pixel(&layered, 6, 1), BLUE, "over the red it is under");
			assert_eq!(pixel(&layered, 1, 1), RED);
			assert_eq!(studio.preview(), layered, "preview shows what viewers see");
			let thumbnail = Thumbnail::Scene(studio.collection.scenes[0].name.clone());
			studio
				.compositor
				.set_thumbnails([(thumbnail.clone(), Detail::default())]);
			studio.render(Instant::now());
			let texture = studio.compositor.thumbnail(&thumbnail).unwrap().clone();
			assert_eq!(studio.read(&texture), layered, "its thumbnail shows what viewers see");

			studio.collection.scenes[0].items[0].visible = false;
			studio.render(Instant::now());
			assert_eq!(studio.compositor.layered(), studio.compositor.program());
			assert_eq!(pixel(&studio.preview(), 6, 1), RED);
		})
		.await;
	}

	/// Items draw where their rect says, later items over earlier ones, and
	/// a hidden item not at all.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn items_draw_in_place_and_in_order() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(Instant::now());
			let program = studio.program();
			assert_eq!(pixel(&program, 1, 1), RED);
			assert_eq!(pixel(&program, 6, 1), BLUE);
			assert_eq!(pixel(&program, 6, 6), RED);
			assert_eq!(studio.preview(), program, "preview shows the same scene");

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
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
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
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(Instant::now());
			let actual = pixel(&studio.program(), 1, 1);
			assert!(near(actual, [128, 0, 0, 255]), "{actual:?}");
		})
		.await;
	}

	/// A fade mixes the outgoing and incoming scenes by its progress on the
	/// program clock, and lands on the incoming scene; preview never fades.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_fade_mixes_by_progress() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			let start = Instant::now();
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("blue".into()));
			studio
				.compositor
				.transition(&studio.collection, FADE, &studio.sources, start)
				.unwrap();
			assert_eq!(studio.compositor.program_scene(), Some("blue"));

			studio.render(start.saturating_add(Duration::from_millis(500)));
			assert!(studio.compositor.transitioning());
			let program = studio.program();
			let actual = pixel(&program, 1, 1);
			assert!(near(actual, [128, 0, 127, 255]), "{actual:?}");
			assert_eq!(pixel(&program, 6, 1), BLUE, "blue under blue stays blue");
			assert_eq!(pixel(&studio.preview(), 1, 1), BLUE);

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

	/// A clone draws its source's picture through its own filters, then the
	/// item's, and leaves the source it clones as it was.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_clone_draws_through_its_own_filters() {
		local(async {
			let mut collection = collection();
			collection
				.sources
				.insert("blue faded".into(), Source::Clone { source: "blue".into() });
			collection.video.insert(
				"blue faded".into(),
				crate::Video {
					filters: vec![Filter::Opacity { amount: 0.5 }],
					..Default::default()
				},
			);
			collection.scenes[0].items.push(Item {
				filters: vec![Filter::Opacity { amount: 0.5 }],
				..Item::new("blue faded", CORNER)
			});
			collection.validate().unwrap();

			let mut studio = Studio::new(collection).await;
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(Instant::now());
			let program = studio.program();
			let actual = pixel(&program, 1, 6);
			assert!(near(actual, [191, 0, 64, 255]), "a quarter blue over red: {actual:?}");
			assert_eq!(pixel(&program, 6, 1), BLUE, "the source itself is unfiltered");
		})
		.await;
	}

	/// The top layer draws over preview and program, and over a fade rather
	/// than fading with it.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn the_top_layer_stays_over_a_fade() {
		local(async {
			let mut collection = collection();
			collection.top.push(Item::new("blue", CORNER));
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(start);
			assert_eq!(pixel(&studio.program(), 1, 6), BLUE);

			studio.compositor.set_preview(Some("blue".into()));
			studio
				.compositor
				.transition(&studio.collection, FADE, &studio.sources, start)
				.unwrap();
			studio.render(start.saturating_add(Duration::from_millis(500)));
			let program = studio.program();
			let actual = pixel(&program, 1, 1);
			assert!(near(actual, [128, 0, 127, 255]), "{actual:?}");
			assert_eq!(pixel(&program, 1, 6), BLUE, "the top layer does not fade");
			studio.collection.scenes[1].items.clear();
			studio.render(start.saturating_add(Duration::from_millis(600)));
			assert_eq!(pixel(&studio.preview(), 1, 6), BLUE);
			assert_eq!(pixel(&studio.preview(), 6, 1), BLACK);
		})
		.await;
	}

	/// `collection()` with `tall`, a 4x8 scene showing the program over its
	/// top half and `items` under it, through the program source `on air`.
	fn tall(items: Vec<Item>) -> Collection {
		let mut collection = collection();
		collection.sources.insert("on air".into(), Source::Program);
		let top = Rect {
			x: 0.0,
			y: 0.0,
			width: 4.0,
			height: 4.0,
		};
		collection.scenes.push(Scene {
			size: Some(Size { width: 4, height: 8 }),
			items: [Item::new("on air", top)].into_iter().chain(items).collect(),
			..Scene::new("tall")
		});
		collection.validate().unwrap();
		collection
	}

	/// The bottom half of the 4x8 scene `tall`.
	const BOTTOM: Rect = Rect {
		x: 0.0,
		y: 4.0,
		width: 4.0,
		height: 4.0,
	};

	/// Two pixels of `texture`, a 4x8 one: on the left and on the right, a row
	/// from the bottom.
	fn tall_pixels(studio: &mut Studio, texture: &wgpu::Texture) -> ([u8; 4], [u8; 4]) {
		let rgba = studio.read(texture);
		let pixel = |x: usize, y: usize| -> [u8; 4] { rgba[(y * 4 + x) * 4..][..4].try_into().unwrap() };
		(pixel(1, 6), pixel(3, 6))
	}

	/// An output draws its scene at its own size, from the same upload of
	/// each source as the program, following the program's fade through a
	/// program source. The preview shows a scene of another size at that
	/// size, without the top layer, and it cannot go on program. An output
	/// not drawn has no picture, one left out is forgotten, and a preview no
	/// one looks at is not drawn.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn an_output_draws_its_scene_at_its_own_size() {
		local(async {
			let mut collection = tall(vec![Item::new("red", BOTTOM)]);
			collection.top.push(Item::new("blue", BOTTOM));
			let mut studio = Studio::new(collection).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let start = Instant::now();
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_outputs(BTreeMap::from([("tall", true)]));
			studio.render(start);
			let output = studio.compositor.output("tall").unwrap();
			assert_eq!(output.canvas().unwrap().size(), moq_video::Size::new(4, 8));
			let texture = output.texture().unwrap().clone();
			let rgba = studio.read(&texture);
			let pixel = |x: usize, y: usize| -> [u8; 4] { rgba[(y * 4 + x) * 4..][..4].try_into().unwrap() };
			assert_eq!(pixel(0, 0), RED, "the program's red, shrunk");
			assert_eq!(pixel(3, 0), BLUE, "and its corner");
			assert_eq!(tall_pixels(&mut studio, &texture), (RED, RED), "its own item");
			assert_eq!(studio.compositor.layers.len(), 2, "each source is uploaded once");

			studio.compositor.set_preview(Some("blue".into()));
			studio
				.compositor
				.transition(&studio.collection, FADE, &studio.sources, start)
				.unwrap();
			studio.render(start.saturating_add(Duration::from_millis(500)));
			let texture = studio.compositor.output("tall").unwrap().texture().unwrap().clone();
			let rgba = studio.read(&texture);
			let faded = rgba[..4].try_into().unwrap();
			assert!(near(faded, [128, 0, 127, 255]), "the program as it fades: {faded:?}");

			studio.compositor.set_preview(Some("tall".into()));
			studio.render(start.saturating_add(Duration::from_secs(1)));
			assert_eq!(studio.compositor.preview_canvas().size(), moq_video::Size::new(4, 8));
			let preview = studio.compositor.preview().clone();
			assert_eq!(
				tall_pixels(&mut studio, &preview),
				(RED, RED),
				"its own items, not the top layer"
			);
			let err = studio.compositor.cut(&studio.collection, &studio.sources).unwrap_err();
			assert!(err.to_string().contains("not the program's"), "{err}");

			studio.compositor.set_outputs(BTreeMap::from([("tall", false)]));
			studio.compositor.set_previewing(false);
			studio.render(start.saturating_add(Duration::from_secs(1)));
			assert!(studio.compositor.output("tall").unwrap().texture().is_none());
			assert!(!studio.compositor.previewed());
			studio.compositor.set_outputs(BTreeMap::new());
			assert!(studio.compositor.output("tall").is_none());
		})
		.await;
	}

	/// An output's items play their keyframes from when it was first named,
	/// drawn or not, and from the start again once named anew.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn an_output_plays_keyframes_from_when_it_went_on() {
		local(async {
			let mut slide = slide_in();
			slide[0].x = -4.0;
			let collection = tall(vec![Item {
				keyframes: slide,
				..Item::new("blue", BOTTOM)
			}]);
			let mut studio = Studio::new(collection).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let start = Instant::now();
			let at = |millis| start.saturating_add(Duration::from_millis(millis));
			let drawn = |studio: &mut Studio| {
				let texture = studio.compositor.output("tall").unwrap().texture().unwrap().clone();
				tall_pixels(studio, &texture)
			};

			studio.compositor.set_outputs(BTreeMap::from([("tall", false)]));
			studio.render(at(0));
			studio.compositor.set_outputs(BTreeMap::from([("tall", true)]));
			studio.render(at(500));
			assert_eq!(drawn(&mut studio), (BLUE, BLACK), "halfway in");

			studio.compositor.set_outputs(BTreeMap::new());
			studio.compositor.set_outputs(BTreeMap::from([("tall", true)]));
			studio.render(at(500));
			assert_eq!(drawn(&mut studio), (BLACK, BLACK), "from the start again");
			studio.render(at(1500));
			assert_eq!(drawn(&mut studio), (BLUE, BLUE), "landed");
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

			studio.compositor.set_preview(Some("blue".into()));
			studio
				.compositor
				.transition(&studio.collection, FADE, &studio.sources, start)
				.unwrap();
			studio.render(start.saturating_add(Duration::from_millis(500)));
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			assert!(!studio.compositor.transitioning());
			studio.render(start.saturating_add(Duration::from_millis(600)));
			assert_eq!(pixel(&studio.program(), 1, 1), RED);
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

	/// Each picture draws the scene on program as it is arranged there, a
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
			studio.compositor.set_preview(Some("a".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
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
			studio.compositor.set_preview(Some("b".into()));
			studio
				.compositor
				.transition(&studio.collection, FADE, &studio.sources, start)
				.unwrap();
			studio.render(start.saturating_add(Duration::from_millis(500)));
			let turned = portrait(&mut studio);
			let fading = texel(&turned, 4, 1, 6);
			assert!((126..=129).contains(&fading[1]) && fading[0] == 0, "{fading:?}");
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(start.saturating_add(Duration::from_millis(600)));
			let turned = portrait(&mut studio);
			assert_eq!(texel(&turned, 4, 1, 3), BLUE);
			assert_eq!(texel(&turned, 4, 1, 1), BLACK);
			assert_eq!(texel(&turned, 4, 1, 6), BLACK);
		})
		.await;
	}

	/// A layer showing a scene of the program's size shows the scene's
	/// portrait arrangement in the portrait picture, 9:16, at a place shaped
	/// for it: one covering the landscape canvas covers the portrait one.
	/// The landscape picture shows its landscape arrangement.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_scene_source_shows_the_portrait_arrangement_in_portrait() {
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
			studio.compositor.set_preview(Some("c".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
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

	/// A scene of its own size is drawn in one picture, the same in both: in
	/// the portrait picture, a scene it shows is drawn as the landscape
	/// picture draws it, rather than turned and squeezed into its place.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_scene_of_its_own_size_shows_the_landscape_picture_in_portrait() {
		local(async {
			let mut collection = dual();
			for (name, scene) in [("scene a", "a"), ("scene w", "w")] {
				let scene = scene.into();
				collection.sources.insert(name.into(), Source::Scene { scene });
			}
			let size = crate::Size { width: 16, height: 8 };
			let wide = Canvas {
				width: 16,
				height: 8,
				framerate: 30,
			};
			collection.scenes.push(Scene {
				size: Some(size),
				items: vec![Item::new("scene a", Rect::fill(&wide))],
				..Scene::new("w")
			});
			// "a" shown directly too, behind "w", so the portrait picture draws
			// it both turned and as the landscape picture does.
			let behind = Rect {
				x: 3.0,
				y: 1.5,
				width: 2.0,
				height: 0.5,
			};
			collection.scenes.push(Scene {
				items: vec![
					Item::new("scene a", behind),
					Item::new("scene w", Rect::fill(&collection.canvas)),
				],
				..Scene::new("c")
			});
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			studio.compositor.fit(&studio.collection).unwrap();
			studio.compositor.set_preview(Some("c".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(Instant::now());
			let (texture, _) = studio.compositor.portrait().unwrap();
			let texture = texture.clone();
			let turned = studio.read(&texture);
			// "w" fitted, 4x2, across the middle: "a" in landscape, red with
			// blue over its right half.
			assert_eq!(texel(&turned, 4, 0, 3), RED);
			assert_eq!(texel(&turned, 4, 3, 4), BLUE);
			assert_eq!(texel(&turned, 4, 1, 1), BLACK);
			assert!(!turned.as_chunks::<4>().0.contains(&GREEN), "a's portrait-only layer");

			// Each of "a"'s two pictures keeps its texture from one render to
			// the next.
			let nested = |studio: &Studio| {
				let view = studio.compositor.portrait.as_ref().unwrap();
				let mut targets: Vec<wgpu::Texture> =
					view.nested["a"].iter().map(|target| target.texture.clone()).collect();
				targets.sort_by_key(|texture| texture.width());
				targets
			};
			let drawn = nested(&studio);
			assert_eq!(drawn.len(), 2, "turned and as in landscape");
			for _ in 0..2 {
				studio.render(Instant::now());
				assert_eq!(nested(&studio), drawn);
			}
		})
		.await;
	}

	/// In the portrait picture, a scene of its own size moves as the
	/// landscape picture draws what it shows: a layer moving in landscape
	/// alone keeps it moving, so its draws at two moments are not shared.
	#[test]
	fn a_scene_of_its_own_size_moves_as_the_landscape_picture_does() {
		let mut collection = dual();
		for (name, scene) in [("scene a", "a"), ("scene w", "w")] {
			let scene = scene.into();
			collection.sources.insert(name.into(), Source::Scene { scene });
		}
		collection.scenes.push(Scene {
			size: Some(crate::Size { width: 16, height: 8 }),
			items: vec![Item::new(
				"scene a",
				Rect {
					x: 0.0,
					y: 0.0,
					width: 16.0,
					height: 8.0,
				},
			)],
			..Scene::new("w")
		});
		// "d", drawn in both, shows "w".
		collection.scenes.push(Scene {
			items: vec![Item::new("scene w", Rect::fill(&collection.canvas))],
			..Scene::new("d")
		});
		// Blue, shown in landscape alone, slides in.
		collection.scenes[0].items[1].keyframes = slide_in();
		collection.validate().unwrap();
		let landscape = collection.formatted(Format::Landscape);
		let portrait = collection.formatted(Format::Portrait);
		let pictures = Pictures {
			collection: &portrait,
			landscape: Some(&landscape),
		};
		let since = Duration::from_millis(500);
		assert!(pictures.landscaped(false, "w"));
		assert_eq!(moment(pictures, "w", true, since), Some(since));
		assert_eq!(moment(pictures, "d", false, since), Some(since), "through `w`");
		assert_eq!(moment(pictures, "a", false, since), None, "still in portrait");
		assert_eq!(moment(Pictures::single(&landscape), "a", false, since), Some(since));
	}

	/// A slot showing a scene in the portrait picture is cropped for the
	/// scene's portrait picture, which the scene source shows there.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_slot_showing_a_scene_crops_its_portrait_picture_in_portrait() {
		local(async {
			let mut collection = dual();
			collection
				.sources
				.insert("scene b".into(), Source::Scene { scene: "b".into() });
			collection.scenes.push(Scene {
				items: vec![Item {
					slot: Some(crate::Slot::Main),
					..Item::new("scene b", Rect::default())
				}],
				..Scene::new("s")
			});
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			studio.compositor.fit(&studio.collection).unwrap();
			studio.render(Instant::now());
			let turned = studio.collection.formatted(Format::Portrait);
			let landscape = turned.arranged("s", |_| true, |_| Some((8, 4))).unwrap();
			let portrait = turned.arranged("s", |_| true, |_| Some((4, 8))).unwrap();
			assert_ne!(landscape, portrait);
			let arranged = studio.compositor.arranged(Format::Portrait, "s").unwrap();
			assert_eq!(arranged, portrait.as_slice());
		})
		.await;
	}

	/// A scene's portrait thumbnail draws it as the portrait picture
	/// arranges it, and the portrait preview the scene in preview.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_portrait_thumbnail_and_preview_draw_the_portrait_arrangement() {
		local(async {
			let mut studio = Studio::new(dual()).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let detail = Detail { side: 8, rate: 30 };
			studio.compositor.set_thumbnails([
				(Thumbnail::Portrait("a".into()), detail),
				(Thumbnail::Scene("a".into()), detail),
			]);
			studio.compositor.set_preview(Some("a".into()));
			studio.render(Instant::now());
			let texture = studio
				.compositor
				.thumbnail(&Thumbnail::Portrait("a".into()))
				.unwrap()
				.clone();
			assert_eq!((texture.width(), texture.height()), (4, 8));
			let thumbnail = studio.read(&texture);
			assert_eq!(texel(&thumbnail, 4, 1, 1), RED);
			assert_eq!(texel(&thumbnail, 4, 1, 6), GREEN);
			let texture = studio
				.compositor
				.thumbnail(&Thumbnail::Scene("a".into()))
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
				studio.compositor.set_preview(Some("red".into()));
				studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
				studio.compositor.set_preview(Some("blue".into()));
				studio
					.compositor
					.transition(&studio.collection, transition.clone(), &studio.sources, start)
					.unwrap();
				studio.render(start.saturating_add(Duration::from_millis(500)));
				let program = studio.program();
				let actual = [(1, 1), (1, 6), (6, 1), (6, 6)].map(|(x, y)| pixel(&program, x, y));
				assert_eq!(actual, expected, "{transition:?}");
				assert_eq!(pixel(&studio.preview(), 1, 1), GREEN, "preview stays put");
			}
		})
		.await;
	}

	/// A move glides an item both scenes place from one place to the other,
	/// fades out what only the outgoing scene places, still over what it was
	/// over, and fades in what only the incoming one does, landing on the
	/// incoming scene as drawn.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_move_glides_what_both_scenes_place() {
		local(async {
			let mut collection = collection();
			collection.sources.insert(
				"green".into(),
				Source::Color {
					color: Rgba([0, 255, 0, 255]),
				},
			);
			let tile = Rect {
				x: 6.0,
				y: 0.0,
				width: 2.0,
				height: 2.0,
			};
			collection
				.sources
				.insert("white".into(), Source::Color { color: Rgba([255; 4]) });
			let badge = Rect {
				x: 4.0,
				y: 2.0,
				width: 2.0,
				height: 2.0,
			};
			collection.scenes[0].items.push(Item::new("white", badge));
			collection.scenes[1].items = vec![Item::new("blue", CORNER), Item::new("green", tile)];
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("blue".into()));
			let duration = Duration::from_secs(1);
			studio
				.compositor
				.transition(
					&studio.collection,
					Transition::Move { duration },
					&studio.sources,
					start,
				)
				.unwrap();

			// Eased halfway, blue is at (2, 2) and both fades are at half.
			studio.render(start.saturating_add(Duration::from_millis(500)));
			let program = studio.program();
			assert_eq!(pixel(&program, 3, 3), BLUE, "blue in between");
			assert_eq!(pixel(&program, 5, 4), BLUE);
			let actual = pixel(&program, 5, 3);
			assert!(near(actual, [128, 128, 255, 255]), "white half over blue: {actual:?}");
			let actual = pixel(&program, 1, 6);
			assert!(near(actual, [128, 0, 0, 255]), "red half gone: {actual:?}");
			let actual = pixel(&program, 7, 0);
			assert!(near(actual, [64, 128, 0, 255]), "green half over half red: {actual:?}");

			studio.render(start.saturating_add(duration));
			assert!(!studio.compositor.transitioning());
			let program = studio.program();
			assert_eq!(pixel(&program, 1, 6), BLUE);
			assert_eq!(pixel(&program, 6, 6), BLACK);
			assert_eq!(pixel(&program, 7, 0), GREEN);
		})
		.await;
	}

	/// A 192x108 scene "slots" arranged in a column: red in the main slot,
	/// then blue and green tiles.
	fn slotted() -> Collection {
		let mut collection = Collection::new();
		collection.canvas = Canvas {
			width: 192,
			height: 108,
			framerate: 30,
		};
		for (name, color) in [("red", RED), ("blue", BLUE), ("green", GREEN)] {
			let color = Rgba(color);
			collection.sources.insert(name.into(), Source::Color { color });
		}
		let slot = |source: &str, slot| Item {
			slot: Some(slot),
			..Item::new(source, Rect::default())
		};
		collection.scenes = vec![Scene {
			items: vec![
				slot("red", crate::Slot::Main),
				slot("blue", crate::Slot::Tile),
				slot("green", crate::Slot::Tile),
			],
			..Scene::new("slots")
		}];
		collection.validate().unwrap();
		collection
	}

	/// The center of `rect`, in whole pixels.
	fn center(rect: &Rect) -> (usize, usize) {
		(
			(rect.x + rect.width / 2.0) as usize,
			(rect.y + rect.height / 2.0) as usize,
		)
	}

	/// A slot closing reflows the others with a glide on the program clock:
	/// the program, which the encoder reads, shows the rest part way to their
	/// new places halfway through, and the new arrangement once it is over.
	/// The closed slot's item, hidden, is gone at once rather than fading.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_slot_closing_reflows_the_rest_with_a_glide() {
		local(async {
			let mut studio = Studio::new(slotted()).await;
			studio.compositor.set_preview(Some("slots".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			let start = Instant::now();
			studio.render(start);
			let before = studio.compositor.arranged(Format::Landscape, "slots").unwrap().to_vec();
			let width = 192;
			let program = studio.program();
			for (item, color) in before.iter().zip([RED, BLUE, GREEN]) {
				let (x, y) = center(&item.rect);
				assert_eq!(
					texel(&program, width, x, y),
					color,
					"{} where it is arranged",
					item.source
				);
			}

			studio.collection.scenes[0].items[1].visible = false;
			studio.render(start);
			let after = studio.compositor.arranged(Format::Landscape, "slots").unwrap().to_vec();
			assert!(!after[1].visible, "a hidden item takes no slot");
			assert_ne!(after[2].rect, before[2].rect, "green moves up");

			studio.render(start.saturating_add(REFLOW / 2));
			let program = studio.program();
			let (x, y) = center(&before[1].rect);
			let actual = texel(&program, width, x, y);
			assert_eq!(actual, BLACK, "blue gone at once, not fading");
			let halfway = |from: f32, to: f32| (from + to) / 2.0;
			let green = Rect {
				x: halfway(before[2].rect.x, after[2].rect.x),
				y: halfway(before[2].rect.y, after[2].rect.y),
				width: halfway(before[2].rect.width, after[2].rect.width),
				height: halfway(before[2].rect.height, after[2].rect.height),
			};
			let (x, y) = center(&green);
			assert_eq!(texel(&program, width, x, y), GREEN, "green on its way");

			studio.render(start.saturating_add(REFLOW));
			let program = studio.program();
			let (x, y) = center(&after[2].rect);
			assert_eq!(texel(&program, width, x, y), GREEN, "green where it lands");
			let (x, y) = center(&after[0].rect);
			assert_eq!(texel(&program, width, x, y), RED);
			let (x, y) = center(&before[1].rect);
			assert_ne!(texel(&program, width, x, y), BLUE, "blue gone");
			assert_eq!(studio.program(), studio.preview(), "the preview glides alike");

			// Shown again, then hidden and deleted before the glide ends, blue
			// stays gone rather than coming back to fade out.
			studio.collection.scenes[0].items[1].visible = true;
			studio.render(start.saturating_add(REFLOW));
			let again = start.saturating_add(REFLOW * 3);
			studio.render(again);
			studio.collection.scenes[0].items[1].visible = false;
			studio.render(again);
			studio.render(again.saturating_add(REFLOW / 8));
			studio.collection.scenes[0].items.remove(1);
			studio.render(again.saturating_add(REFLOW / 8));
			let (x, y) = center(&before[1].rect);
			let actual = texel(&studio.program(), width, x, y);
			assert_eq!(actual, BLACK, "blue stays gone once deleted");
		})
		.await;
	}

	/// Two tiles showing one source that swap places each glide from where
	/// it was, though the slots show the same source where they did.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn duplicate_tiles_swapping_places_glide() {
		local(async {
			let mut collection = slotted();
			collection.scenes[0].items[2].source = "blue".into();
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			studio.render(start);
			let before = studio.compositor.arranged(Format::Landscape, "slots").unwrap().to_vec();
			assert_ne!(before[1].rect, before[2].rect, "the tiles are apart");

			studio.collection.scenes[0].items.swap(1, 2);
			studio.render(start);
			studio.render(start.saturating_add(REFLOW / 2));
			let placed = studio.compositor.placed(Format::Landscape, "slots").unwrap().to_vec();
			let halfway = |from: f32, to: f32| (from + to) / 2.0;
			for (was, now) in [(&before[1], &before[2]), (&before[2], &before[1])] {
				let item = placed
					.iter()
					.find(|item| item.id == was.id)
					.expect("each tile is drawn");
				let (x, y) = (halfway(was.rect.x, now.rect.x), halfway(was.rect.y, now.rect.y));
				assert!(
					(item.rect.x - x).abs() < 0.01 && (item.rect.y - y).abs() < 0.01,
					"each tile is halfway from where it was: {:?}, not ({x}, {y})",
					item.rect
				);
			}
		})
		.await;
	}

	/// Two slotted scenes swapping names each keep where their slots were,
	/// so neither glides from the other's arrangement.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn scenes_swapping_names_keep_their_own_slots() {
		local(async {
			let mut collection = slotted();
			let mut row = Scene {
				name: "row".into(),
				arrangement: crate::Arrangement::Row,
				..collection.scenes[0].clone()
			};
			for item in &mut row.items {
				item.id = Id::fresh();
			}
			collection.scenes.push(row);
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			studio.render(start);

			let mut draft = studio.collection.draft("Swap");
			draft.rename_scene(0, "swapping").unwrap();
			draft.rename_scene(1, "slots").unwrap();
			draft.rename_scene(0, "row").unwrap();
			let edit = draft.finish().unwrap();
			studio.compositor.rename(&studio.collection.renames(&edit));
			studio.collection.apply(&edit).unwrap();
			studio.render(start.saturating_add(REFLOW / 2));
			for scene in ["slots", "row"] {
				let arranged = studio.compositor.arranged(Format::Landscape, scene).unwrap().to_vec();
				let placed = studio.compositor.placed(Format::Landscape, scene).unwrap().to_vec();
				assert_eq!(placed, arranged, "`{scene}` is where it was, with no glide");
			}
		})
		.await;
	}

	/// A slot whose source is offline is closed, so a guest who leaves
	/// takes no room, and an unfilled role draws nothing and takes none.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn an_offline_source_and_an_unfilled_role_take_no_slot() {
		local(async {
			let mut collection = slotted();
			let guest = Source::Broadcast { path: "guest".into() };
			collection.sources.insert("guest".into(), guest);
			collection.sources.insert("main".into(), Source::Role { source: None });
			collection.scenes[0].items[0].source = "main".into();
			collection.scenes[0].items[1].source = "guest".into();
			let mut studio = Studio::new(collection).await;
			studio.compositor.set_preview(Some("slots".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(Instant::now());
			let arranged = studio.compositor.arranged(Format::Landscape, "slots").unwrap().to_vec();
			assert!(!arranged[0].visible, "an unfilled role takes no slot");
			assert!(!arranged[1].visible, "an offline guest takes no slot");
			let (_, alone) = Arrangement::Column.places(studio.collection.canvas, false, 1);
			assert_eq!(arranged[2].rect, alone[0]);
			let (x, y) = center(&arranged[2].rect);
			assert_eq!(texel(&studio.program(), 192, x, y), GREEN, "green has the canvas");

			let role = Source::Role {
				source: Some("red".into()),
			};
			studio.collection.sources.insert("main".into(), role);
			let filled = Instant::now();
			studio.render(filled);
			studio.render(filled.saturating_add(REFLOW));
			let arranged = studio.compositor.arranged(Format::Landscape, "slots").unwrap().to_vec();
			assert!(arranged[0].visible, "a filled role takes the main slot");
			let (x, y) = center(&arranged[0].rect);
			assert_eq!(
				texel(&studio.program(), 192, x, y),
				RED,
				"it shows the source filling it"
			);
		})
		.await;
	}

	/// Keyframes sliding an item in from off the canvas's left over a second.
	fn slide_in() -> Vec<crate::Keyframe> {
		vec![
			crate::Keyframe {
				x: -8.0,
				..crate::Keyframe::new(Duration::ZERO)
			},
			crate::Keyframe {
				ease: crate::Ease::Linear,
				..crate::Keyframe::new(Duration::from_secs(1))
			},
		]
	}

	/// An item's keyframes play from when its scene went into preview, for the
	/// preview, and from when it went on program, for the program, so one scene
	/// can be at two points of them at once.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn keyframes_play_from_when_the_scene_goes_on() {
		local(async {
			let mut collection = collection();
			collection.scenes[1].items[0].keyframes = slide_in();
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			let at = |millis| start.saturating_add(Duration::from_millis(millis));
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("blue".into()));

			studio.render(at(0));
			assert_eq!(pixel(&studio.preview(), 1, 6), BLACK, "off the canvas");
			studio.render(at(500));
			assert_eq!(
				studio.compositor.preview_since(),
				Duration::from_millis(500),
				"the frame shown"
			);
			let preview = studio.preview();
			assert_eq!(pixel(&preview, 1, 6), BLUE, "halfway in");
			assert_eq!(pixel(&preview, 6, 6), BLACK);

			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(at(500));
			assert_eq!(pixel(&studio.program(), 1, 6), BLACK, "on program from the start");
			assert_eq!(pixel(&studio.preview(), 1, 6), BLUE, "the preview carries on");

			studio.render(at(1000));
			let program = studio.program();
			assert_eq!(pixel(&program, 1, 6), BLUE);
			assert_eq!(pixel(&program, 6, 6), BLACK);
			assert_eq!(pixel(&studio.preview(), 6, 6), BLUE, "landed where it rests");
			studio.render(at(9000));
			assert_eq!(pixel(&studio.program(), 6, 6), BLUE, "holding the last keyframe");

			// Picking the scene again plays it again.
			studio.compositor.set_preview(Some("blue".into()));
			studio.render(at(9000));
			assert_eq!(pixel(&studio.preview(), 1, 6), BLACK);
		})
		.await;
	}

	/// Two outputs at either side of a jump, keyframes at the same moment, each
	/// draw their own side of it rather than share one.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_jump_draws_each_side_on_its_own_output() {
		local(async {
			let mut collection = collection();
			let jump = Duration::from_secs(1);
			collection.scenes[1].items[0].keyframes = vec![
				crate::Keyframe {
					x: -8.0,
					..crate::Keyframe::new(jump)
				},
				crate::Keyframe::new(jump),
			];
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(start);
			// Program has reached the jump; preview starts over before it.
			studio.compositor.set_preview(Some("blue".into()));
			studio.render(start.saturating_add(jump));
			assert_eq!(pixel(&studio.preview(), 1, 6), BLACK, "before the jump");
			assert_eq!(pixel(&studio.program(), 1, 6), BLUE, "after the jump");
		})
		.await;
	}

	/// A transition starts the incoming scene's keyframes, however long it was
	/// in preview, while the outgoing scene's carry on.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_transition_starts_the_incoming_keyframes() {
		local(async {
			let mut collection = collection();
			collection.scenes[0].items[0].keyframes = slide_in();
			collection.scenes[1].items[0].keyframes = slide_in();
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			let at = |millis| start.saturating_add(Duration::from_millis(millis));
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("red".into()));
			studio.render(at(0));

			studio
				.compositor
				.transition(&studio.collection, FADE, &studio.sources, at(9000))
				.unwrap();
			studio.render(at(9500));
			let program = studio.program();
			// Red has slid halfway in over the left half, blue is in place, and
			// the fade is halfway.
			let actual = pixel(&program, 1, 6);
			assert!(near(actual, [128, 0, 128, 255]), "red half over blue: {actual:?}");
			let actual = pixel(&program, 6, 6);
			assert!(near(actual, [0, 0, 128, 255]), "nothing half over blue: {actual:?}");
		})
		.await;
	}

	/// A move starts from the outgoing scene's stacking and switches to the
	/// incoming scene's halfway, and an item's filter settings mix from one
	/// scene's to the other's as it goes.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_move_restacks_halfway_and_mixes_filters() {
		local(async {
			let mut collection = collection();
			let fill = Rect::fill(&collection.canvas);
			let invert = |amount| Item {
				filters: vec![Filter::Invert { amount }],
				..Item::new("blue", fill)
			};
			collection.scenes[0].items = vec![Item::new("red", CORNER), invert(0.0)];
			collection.scenes[1].items = vec![invert(1.0), Item::new("red", CORNER)];
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("blue".into()));
			let duration = Duration::from_secs(1);
			studio
				.compositor
				.transition(
					&studio.collection,
					Transition::Move { duration },
					&studio.sources,
					start,
				)
				.unwrap();

			studio.render(start);
			let program = studio.program();
			assert_eq!(pixel(&program, 1, 6), BLUE, "blue over red, as the outgoing scene");
			assert_eq!(pixel(&program, 6, 1), BLUE);

			studio.render(start.saturating_add(Duration::from_millis(500)));
			let program = studio.program();
			assert_eq!(pixel(&program, 1, 6), RED, "red over blue from halfway");
			let actual = pixel(&program, 6, 1);
			assert!(near(actual, [128, 128, 128, 255]), "half inverted: {actual:?}");

			studio.render(start.saturating_add(duration));
			assert_eq!(pixel(&studio.program(), 6, 1), [255, 255, 0, 255]);
		})
		.await;
	}

	/// A move mixes an item's shape from one scene's to the other's, starting
	/// at the outgoing scene's.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_move_mixes_shapes() {
		local(async {
			let mut collection = collection();
			let fill = Rect::fill(&collection.canvas);
			let round = Item {
				shape: Shape {
					corners: [0.5; 4],
					..Shape::default()
				},
				..Item::new("blue", fill)
			};
			collection.scenes[0].items = vec![Item::new("red", fill), Item::new("blue", fill)];
			collection.scenes[1].items = vec![Item::new("red", fill), round];
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("blue".into()));
			let duration = Duration::from_secs(1);
			studio
				.compositor
				.transition(
					&studio.collection,
					Transition::Move { duration },
					&studio.sources,
					start,
				)
				.unwrap();

			studio.render(start);
			assert_eq!(pixel(&studio.program(), 0, 0), BLUE, "square, as the outgoing scene");
			studio.render(start.saturating_add(duration));
			assert_eq!(pixel(&studio.program(), 0, 0), RED, "round, as the incoming scene");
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
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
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

	/// A layer whose offset alone changes keeps showing its picture, rather
	/// than going blank until its broadcast sends another.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_layer_moved_on_its_clock_keeps_its_picture() {
		local(async {
			let mut collection = collection();
			collection.sources.insert(
				"guest".into(),
				Source::Broadcast {
					path: "room/offline".into(),
				},
			);
			let layer = |offset| Source::Layer {
				clock: "guest".into(),
				path: "room/logo".into(),
				instance: None,
				offset,
				priority: 0,
			};
			collection.sources.insert("logo".into(), layer(0));
			collection.scenes[1].items = vec![Item::new("logo", Rect::fill(&collection.canvas))];
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			let _still = Still::new(&studio.origin, "room/logo", GREEN);
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			until(|| {
				studio.render(Instant::now());
				(pixel(&studio.program(), 1, 1) == GREEN).then_some(())
			})
			.await;

			studio.collection.sources.insert("logo".into(), layer(250_000));
			assert!(studio.sources.sync(&studio.collection).is_empty(), "it plays on");
			studio.render(Instant::now());
			assert_eq!(pixel(&studio.program(), 1, 1), GREEN);
			assert_eq!(
				studio.compositor.layers["logo"].source,
				layer(250_000),
				"it follows the move"
			);
		})
		.await;
	}

	/// Scenes "red" on program and "blue" in preview, with a stinger playing
	/// `file` as the media source "sting", cutting 300 ms into it.
	async fn stinging(file: &[u8]) -> Studio {
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("sting.mkv"), file).unwrap();
		let mut collection = collection();
		let media = Source::Media {
			path: "sting.mkv".into(),
			looping: false,
			restart: false,
		};
		collection.sources.insert("sting".into(), media);
		collection.audio_scenes[0].sounds.insert("sting".into());
		collection.transition = Transition::Stinger {
			source: "sting".into(),
			cut: Duration::from_millis(300),
		};
		collection.validate().unwrap();
		let mut studio = Studio::with_files(collection, dir).await;
		studio.compositor.set_preview(Some("red".into()));
		studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
		studio.compositor.set_preview(Some("blue".into()));
		studio
	}

	/// Darken or hide the stinger's clip, through its source's filters.
	fn sting(studio: &mut Studio, filter: Filter) {
		let video = crate::collection::Video {
			filters: vec![filter],
			..Default::default()
		};
		studio.collection.video.insert("sting".into(), video);
	}

	/// A stinger plays its clip from its start over the program as it starts,
	/// switches the scenes under it at its cut point into the clip, and ends
	/// with the clip, which holds its last picture.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_stinger_cuts_under_its_clip() {
		local(async {
			let mut studio = stinging(crate::media::tests::CLIP).await;
			let feed = studio.sources.get("sting").unwrap();
			assert_eq!(feed.status(), Status::Ended, "waiting for the stinger");
			assert_eq!(feed.run(), source::Run::default());

			let transition = studio.collection.transition.clone();
			studio
				.compositor
				.transition(&studio.collection, transition, &studio.sources, Instant::now())
				.unwrap();
			assert_eq!(studio.compositor.program_scene(), Some("blue"));

			// What the clip's filters read is drawn too, such as an overlay to paint.
			let mask = Filter::Mask {
				source: "red".into(),
				mode: MaskMode::Alpha,
			};
			let mut collection = studio.collection.clone();
			collection.scenes.retain(|scene| scene.name == "blue");
			collection.video.insert(
				"sting".into(),
				crate::collection::Video {
					filters: vec![mask],
					..Default::default()
				},
			);
			let shown = studio.compositor.shown(&collection, None);
			assert!(shown.contains("sting") && shown.contains("red"), "{shown:?}");

			sting(&mut studio, Filter::Brightness { amount: 0.0 });
			// Black over the whole canvas once its first picture arrives.
			loop {
				studio.render(Instant::now());
				assert!(studio.compositor.transitioning());
				assert_eq!(studio.compositor.stinger(), Some("sting"));
				if studio.program().chunks(4).all(|pixel| pixel == BLACK) {
					break;
				}
				kio::clock::sleep(Duration::from_millis(5)).await;
			}
			let begun = studio.sources.get("sting").unwrap().run().begun.unwrap();

			// Seen through, the outgoing scene shows until the cut point.
			sting(&mut studio, Filter::Opacity { amount: 0.0 });
			studio.render(begun.saturating_add(Duration::from_millis(299)));
			assert_eq!(pixel(&studio.program(), 1, 1), RED);
			studio.render(begun.saturating_add(Duration::from_millis(300)));
			assert_eq!(pixel(&studio.program(), 1, 1), BLUE);
			assert!(studio.compositor.transitioning(), "until the clip ends");

			let ended = loop {
				if let Some(ended) = studio.sources.get("sting").unwrap().run().ended {
					break ended;
				}
				kio::clock::sleep(Duration::from_millis(5)).await;
			};
			assert!(
				ended >= begun.saturating_add(Duration::from_secs(1)),
				"{:?}",
				ended - begun
			);
			studio.render(ended);
			assert!(!studio.compositor.transitioning());
			assert_eq!(studio.compositor.stinger(), None);
			assert_eq!(pixel(&studio.program(), 1, 1), BLUE);

			// Played to its end, the clip rests ended on its last picture, not
			// blank, as any media file that played once does.
			while studio.sources.get("sting").unwrap().status() != Status::Ended {
				kio::clock::sleep(Duration::from_millis(5)).await;
			}
			studio.render(Instant::now());
			let held = studio.compositor.layers["sting"].picture.as_ref().unwrap().size();
			assert_eq!(held, (64, 64), "holds its last picture");

			// The next stinger starts blank, never on the last one's end.
			sting(&mut studio, Filter::Brightness { amount: 0.0 });
			studio.compositor.set_preview(Some("red".into()));
			let transition = studio.collection.transition.clone();
			studio
				.compositor
				.transition(&studio.collection, transition, &studio.sources, Instant::now())
				.unwrap();
			studio.render(Instant::now());
			assert!(studio.compositor.transitioning());
			assert_eq!(pixel(&studio.program(), 1, 1), BLUE);
		})
		.await;
	}

	/// A stinger whose clip cannot play cuts at once, as does one whose clip
	/// is played again from elsewhere, such as the Sources panel.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_stinger_that_cannot_play_cuts() {
		local(async {
			let mut studio = stinging(b"not a video").await;
			let transition = studio.collection.transition.clone();
			studio
				.compositor
				.transition(&studio.collection, transition, &studio.sources, Instant::now())
				.unwrap();
			studio.render(Instant::now());
			assert!(!studio.compositor.transitioning());
			assert_eq!(pixel(&studio.program(), 1, 1), BLUE);

			let mut studio = stinging(crate::media::tests::CLIP).await;
			let transition = studio.collection.transition.clone();
			studio
				.compositor
				.transition(&studio.collection, transition, &studio.sources, Instant::now())
				.unwrap();
			studio.render(Instant::now());
			assert!(studio.compositor.transitioning());
			studio.sources.get("sting").unwrap().play().unwrap();
			studio.render(Instant::now());
			assert!(!studio.compositor.transitioning());
			assert_eq!(pixel(&studio.program(), 1, 1), BLUE);
		})
		.await;
	}

	/// A **Cut** mid-stinger stops its clip, sound it queued included, so
	/// nothing of it plays on the program mix. Stopped from elsewhere, the
	/// clip ends its stinger at once, and a looping clip stops with its
	/// stinger after one pass.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_stinger_stops_its_clip() {
		local(async {
			let mut studio = stinging(crate::media::tests::CLIP).await;
			let program = studio.sources.mix(crate::AudioScene::DEFAULT).unwrap().clone();
			let transition = studio.collection.transition.clone();
			studio
				.compositor
				.transition(&studio.collection, transition, &studio.sources, Instant::now())
				.unwrap();
			loop {
				studio.render(Instant::now());
				if Studio::hear(&program, Instant::now().saturating_add(Duration::from_millis(10))).await > 0.0 {
					break;
				}
			}
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			assert!(!studio.compositor.transitioning());
			let feed = studio.sources.get("sting").unwrap();
			while feed.status() != Status::Ended {
				kio::clock::sleep(Duration::from_millis(5)).await;
			}
			let heard = Studio::hear(&program, Instant::now().saturating_add(Duration::from_millis(500))).await;
			assert_eq!(heard, 0.0, "the clip's sound stops with the cut");

			// Stopped from the Sources panel, the stinger ends with it.
			studio.compositor.set_preview(Some("red".into()));
			let transition = studio.collection.transition.clone();
			studio
				.compositor
				.transition(&studio.collection, transition, &studio.sources, Instant::now())
				.unwrap();
			studio.render(Instant::now());
			assert!(studio.compositor.transitioning());
			studio.sources.get("sting").unwrap().stop().unwrap();
			studio.render(Instant::now());
			assert!(!studio.compositor.transitioning());
			assert_eq!(pixel(&studio.program(), 1, 1), RED);

			// A looping clip plays one pass, then stops with the stinger.
			let looping = Source::Media {
				path: "sting.mkv".into(),
				looping: true,
				restart: false,
			};
			studio.collection.sources.insert("sting".into(), looping);
			let drivers = studio.sources.sync(&studio.collection);
			start(&studio.sources, drivers).await;
			studio.compositor.set_preview(Some("blue".into()));
			let transition = studio.collection.transition.clone();
			studio
				.compositor
				.transition(&studio.collection, transition, &studio.sources, Instant::now())
				.unwrap();
			while studio.compositor.transitioning() {
				studio.render(Instant::now());
				Studio::hear(&program, Instant::now().saturating_add(Duration::from_millis(10))).await;
			}
			let feed = studio.sources.get("sting").unwrap();
			assert!(feed.run().ended.is_some(), "after its first pass");
			while feed.status() != Status::Ended {
				kio::clock::sleep(Duration::from_millis(5)).await;
			}
			let heard = Studio::hear(&program, Instant::now().saturating_add(Duration::from_millis(500))).await;
			assert_eq!(heard, 0.0, "the loop stops with the stinger");
		})
		.await;
	}

	/// A stinger cut at its clip's very start switches the scenes no sooner
	/// than the clip's first picture shows, which is a moment after it plays.
	#[tokio::test(start_paused = true)]
	async fn a_stinger_cuts_no_sooner_than_its_clip_begins() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			std::fs::write(dir.path().join("sting.mkv"), crate::media::tests::CLIP).unwrap();
			let (context, _origin) = context(dir.path());
			let mut sources = crate::source::Sources::new(context);
			let mut collection = Collection::new();
			let media = Source::Media {
				path: "sting.mkv".into(),
				looping: false,
				restart: false,
			};
			collection.sources.insert("sting".into(), media);
			collection.transition = Transition::Stinger {
				source: "sting".into(),
				cut: Duration::ZERO,
			};
			let drivers = sources.sync(&collection);
			start(&sources, drivers).await;
			let feed = sources.get("sting");

			let mut played = None;
			let cut = |played: &mut Option<u64>| stinger(feed, Duration::ZERO, played, kio::clock::now()).unwrap();
			assert_eq!(cut(&mut played), Some(false), "it plays the clip");
			let begun = until(|| feed.unwrap().run().begun).await;
			assert!(begun > kio::clock::now(), "the clip begins ahead");
			assert_eq!(cut(&mut played), Some(false), "not before the clip begins");
			until_time(begun).await;
			assert_eq!(cut(&mut played), Some(true), "as the clip begins");
		})
		.await;
	}

	/// A stinger's clip covers a canvas of another shape unstretched, trimmed
	/// evenly from the sides that overflow, after its source's own crop.
	#[test]
	fn a_stinger_covers_the_canvas() {
		let portrait = Canvas {
			width: 1080,
			height: 1920,
			framerate: 30,
		};
		let crop = cover(Crop::default(), (1920, 1080), &Rect::fill(&portrait));
		let kept = 1.0 - crop.left - crop.right;
		assert!((kept - (1080.0 / 1920.0) / (1920.0 / 1080.0)).abs() < 1e-6, "{crop:?}");
		assert_eq!((crop.left, crop.top, crop.bottom), (crop.right, 0.0, 0.0));

		let landscape = Canvas::default();
		let crop = cover(Crop::default(), (1080, 1920), &Rect::fill(&landscape));
		assert_eq!((crop.left, crop.right), (0.0, 0.0));
		assert!(crop.top > 0.0 && crop.top == crop.bottom, "{crop:?}");
		assert_eq!(
			cover(Crop::default(), (1920, 1080), &Rect::fill(&landscape)),
			Crop::default()
		);

		// A source cropped to a square is trimmed from what it leaves.
		let square = Crop {
			left: 0.21875,
			right: 0.21875,
			..Crop::default()
		};
		let crop = cover(square, (1920, 1080), &Rect::fill(&landscape));
		assert!((crop.top - 0.21875).abs() < 1e-6, "{crop:?}");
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
			studio.render(Instant::now());
			let err = studio.compositor.error("red").expect("the picture failed");
			assert!(err.contains("texture limit"), "{err}");
			assert!(studio.compositor.error("blue").is_none());
		})
		.await;
	}

	/// A source with its background removed draws only the person, each
	/// picture once the model has it, and its whole picture again once kept,
	/// in its scene or a scene that scene shows.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn removes_the_background() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			std::fs::write(dir.path().join("person.jpg"), include_bytes!("test_data/person.jpg")).unwrap();
			let mut collection = Collection::new();
			collection.canvas.width = 256;
			collection.canvas.height = 144;
			collection.sources.insert(
				"person".into(),
				Source::Image {
					path: "person.jpg".into(),
				},
			);
			let removed = Video {
				background: Background::Remove,
				..Video::default()
			};
			collection.video.insert("person".into(), removed.clone());
			collection.scenes[0].items = vec![Item::new("person", Rect::fill(&collection.canvas))];
			collection.validate().unwrap();
			let scene = collection.scenes[0].name.clone();

			let mut studio = Studio::with_files(collection, dir).await;
			studio.compositor.set_preview(Some(scene));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			let at = |rgba: &[u8], x: usize, y: usize| -> [u8; 4] {
				let at = (y * 256 + x) * 4;
				rgba[at..at + 4].try_into().unwrap()
			};
			let face = (128, 50);
			let flag = (30, 100);
			let cut = |studio: &mut Studio| {
				studio.render(Instant::now());
				let program = studio.program();
				// Nothing shows until the cut-out is ready, not even the background.
				assert_eq!(at(&program, face.0, face.1), BLACK);
				let layer = studio.compositor.layers.get_mut("person").unwrap();
				let Some(Ok(matte)) = &mut layer.matte else {
					panic!("not removing the background")
				};
				matte.wait();
				studio.render(Instant::now());
				let program = studio.program();
				assert_ne!(at(&program, face.0, face.1), BLACK);
				assert_eq!(at(&program, flag.0, flag.1), BLACK);
			};
			cut(&mut studio);
			assert!(studio.compositor.error("person").is_none());

			studio.collection.video.remove("person");
			studio.render(Instant::now());
			let program = studio.program();
			assert_ne!(at(&program, flag.0, flag.1), BLACK);

			studio.collection.video.insert("person".into(), removed);
			cut(&mut studio);

			// Shown through a nested scene, the cut-out in hand draws at once.
			let items = studio.collection.scenes[0].items.clone();
			studio.collection.scenes.push(Scene {
				items,
				..Scene::new("person")
			});
			let nested = Source::Scene { scene: "person".into() };
			studio.collection.sources.insert("person scene".into(), nested);
			studio.collection.scenes[0].items = vec![Item::new("person scene", Rect::fill(&studio.collection.canvas))];
			studio.collection.validate().unwrap();
			studio.render(Instant::now());
			let program = studio.program();
			assert_ne!(at(&program, face.0, face.1), BLACK, "through the nested scene");
			assert_eq!(at(&program, flag.0, flag.1), BLACK);
		})
		.await;
	}

	/// A camera that goes dark for a moment draws its last good picture in
	/// place of the dark, unless its background is removed; dark for
	/// [`DARK`](crate::dark::DARK), it draws its own again and counts as
	/// gone dark.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_moment_of_dark_draws_the_last_good_picture() {
		let (device, queue) = gpu().await;
		let mut compositor = Compositor::new(&device, &queue, collection().canvas).unwrap();
		let size = wgpu::Extent3d {
			width: 64,
			height: 36,
			depth_or_array_layers: 1,
		};
		let raw = device.create_texture(&wgpu::TextureDescriptor {
			label: None,
			size,
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format: FORMAT,
			usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
			view_formats: &[],
		});
		let show = |rgba: [u8; 4]| {
			queue.write_texture(
				raw.as_image_copy(),
				&rgba.repeat(64 * 36),
				wgpu::TexelCopyBufferLayout {
					offset: 0,
					bytes_per_row: Some(64 * 4),
					rows_per_image: None,
				},
				size,
			);
		};
		let mut layer = Layer {
			source: Source::Camera { id: None },
			renderer: None,
			raw: Some(raw.clone()),
			fresh: true,
			cleared: false,
			matte: None,
			picture: None,
			lut: None,
			overlay: None,
			error: None,
			probe: Some(Probe::new(&device, &queue)),
			holding: false,
		};
		let start = Instant::now();
		let at = |offset: Duration| start.saturating_add(offset);
		// Each picture is read, then judged on the next watch once the GPU is done.
		let read = |compositor: &mut Compositor, layer: &mut Layer, rgba, when, background| {
			show(rgba);
			layer.probe.as_mut().unwrap().changed();
			compositor.watch(layer, background, true, when);
			device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
			compositor.watch(layer, background, true, when);
		};

		read(&mut compositor, &mut layer, RED, at(Duration::ZERO), Background::Keep);
		assert!(!layer.holding);
		let dark = crate::readback::INTERVAL;
		read(&mut compositor, &mut layer, BLACK, at(dark), Background::Keep);
		assert!(layer.holding, "the last good picture is drawn");
		assert_eq!(layer.probe.as_ref().unwrap().dark(at(dark)), None);

		// A cut-out never shows the held picture, which has its background.
		compositor.watch(&mut layer, Background::Remove, true, at(dark));
		assert!(!layer.holding);
		compositor.watch(&mut layer, Background::Keep, true, at(dark));
		assert!(layer.holding);

		// Turning its warning off draws its own picture again at once, with
		// no new picture to replace the held one.
		let probe = layer.probe.take();
		compositor.watch(&mut layer, Background::Keep, true, at(dark));
		assert!(!layer.holding, "no probe holds a picture");
		assert!(layer.picture.is_some());
		layer.probe = probe;
		compositor.watch(&mut layer, Background::Keep, true, at(dark));
		assert!(layer.holding);

		// A clear forgets the last good picture: black after it is drawn
		// as it is, never the red from before it.
		let mut cleared = Layer {
			source: Source::Camera { id: None },
			renderer: None,
			raw: Some(raw.clone()),
			fresh: true,
			cleared: false,
			matte: None,
			picture: None,
			lut: None,
			overlay: None,
			error: None,
			probe: Some(Probe::new(&device, &queue)),
			holding: false,
		};
		read(&mut compositor, &mut cleared, RED, at(Duration::ZERO), Background::Keep);
		read(&mut compositor, &mut cleared, BLACK, at(dark), Background::Keep);
		assert!(cleared.holding, "the red is held over the black");
		cleared.clear(&device, &queue);
		compositor.watch(&mut cleared, Background::Keep, true, at(dark));
		assert!(!cleared.holding, "nothing from before the clear is held");
		assert!(cleared.picture.is_none(), "nothing from before the clear is drawn");
		cleared.raw = Some(raw.clone());
		read(&mut compositor, &mut cleared, BLACK, at(dark * 2), Background::Keep);
		assert!(!cleared.holding, "the red from before the clear is never held again");

		let gone = dark + crate::dark::DARK;
		compositor.watch(&mut layer, Background::Keep, true, at(gone));
		assert!(!layer.holding, "the dark is drawn as it is");
		assert!(layer.picture.is_some());
		assert_eq!(layer.probe.as_ref().unwrap().dark(at(gone)), Some(crate::dark::DARK));
	}

	/// A source that clears its picture, such as a media source played
	/// again, never shows the cut-out of a picture from before, even when its
	/// next picture overtakes the clear.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_clear_drops_the_cut_out_in_hand() {
		let (device, queue) = gpu().await;
		let effects = Effects::new(&device, &queue, 256, 144);
		let person = image::load_from_memory(include_bytes!("test_data/person.jpg")).unwrap();
		let picture = |width: u32, height: u32| {
			let rgba = person.resize_exact(width, height, image::imageops::FilterType::Triangle);
			upload(
				&device,
				&queue,
				moq_video::Size::new(width, height),
				rgba.to_rgba8().as_raw(),
			)
			.unwrap()
		};
		let mut layer = Layer {
			source: Source::Replay,
			renderer: None,
			raw: Some(picture(256, 144)),
			fresh: true,
			cleared: false,
			matte: None,
			picture: None,
			lut: None,
			overlay: None,
			error: None,
			probe: None,
			holding: false,
		};
		let develop = |layer: &mut Layer| layer.develop("replay", Background::Remove, &device, &queue, &effects);
		let wait = |layer: &mut Layer| {
			let Some(Ok(matte)) = &mut layer.matte else {
				panic!("not removing the background")
			};
			matte.wait();
		};
		develop(&mut layer);
		assert!(layer.picture.is_none(), "until the cut-out");
		wait(&mut layer);

		// The next play's first picture, smaller, replaced the clear unseen.
		layer.raw = Some(picture(128, 72));
		layer.fresh = true;
		layer.cleared = true;
		develop(&mut layer);
		assert!(layer.picture.is_none(), "the old play's cut-out is dropped");
		wait(&mut layer);
		develop(&mut layer);
		assert_eq!(layer.picture.as_ref().map(Picture::size), Some((128, 72)));
		assert!(layer.error.is_none());
	}

	/// The program of `collection` with scene "red" cut to it, its files in `dir`.
	async fn drawn(collection: Collection, dir: tempfile::TempDir) -> Vec<u8> {
		let mut studio = Studio::with_files(collection, dir).await;
		studio.compositor.set_preview(Some("red".into()));
		studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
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

	/// A chroma key hides its color and keeps the rest; a luma key hides what
	/// is out of its range.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn keys_hide_what_they_key() {
		local(async {
			let mut collection = collection();
			let green = Rgba([0, 255, 0, 255]);
			for (name, color) in [("green", green), ("white", Rgba([255; 4]))] {
				collection.sources.insert(name.into(), Source::Color { color });
			}
			let chroma = Filter::ChromaKey {
				color: green,
				similarity: 0.4,
				smoothness: 0.08,
				spill: 0.1,
			};
			let luma = Filter::LumaKey {
				min: 0.0,
				max: 0.5,
				smoothness: 0.0,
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
				keyed("white", Rect { height: 4.0, ..left }, &luma),
			];
			let program = drawn(collection, tempfile::tempdir().unwrap()).await;
			assert_eq!(pixel(&program, 1, 6), RED, "green is keyed out");
			assert_eq!(pixel(&program, 6, 6), BLUE, "blue is kept");
			assert_eq!(pixel(&program, 1, 1), RED, "white is too bright");
		})
		.await;
	}

	/// A LUT maps each color through its table, interpolating between points.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_lut_grades() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let mut cube = String::from("LUT_3D_SIZE 2\n");
			for b in 0..2 {
				for g in 0..2 {
					for r in 0..2 {
						cube += &format!("{} {} {}\n", 1 - r, 1 - g, 1 - b);
					}
				}
			}
			std::fs::write(dir.path().join("invert.cube"), cube).unwrap();
			let mut collection = collection();
			collection.sources.insert(
				"invert".into(),
				Source::Lut {
					path: "invert.cube".into(),
				},
			);
			collection.sources.insert(
				"tan".into(),
				Source::Color {
					color: Rgba([200, 100, 50, 255]),
				},
			);
			let lut = |amount| Filter::Lut {
				source: "invert".into(),
				amount,
			};
			let half = Rect {
				x: 0.0,
				y: 0.0,
				width: 8.0,
				height: 4.0,
			};
			collection.scenes[0].items = vec![
				Item {
					filters: vec![lut(1.0)],
					..Item::new("tan", half)
				},
				Item {
					filters: vec![lut(0.5)],
					..Item::new("blue", Rect { y: 4.0, ..half })
				},
			];
			let program = drawn(collection, dir).await;
			let actual = pixel(&program, 3, 1);
			assert!(near(actual, rgb([55, 155, 205])), "{actual:?}");
			let actual = pixel(&program, 3, 6);
			assert!(near(actual, rgb([128, 128, 128])), "half graded: {actual:?}");
		})
		.await;
	}

	/// A mask keeps the picture where its source is opaque, or bright in
	/// luminance mode, and an item whose mask has no picture yet draws nothing.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_mask_keeps_what_it_covers() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			image::RgbaImage::from_fn(8, 8, |x, _| {
				image::Rgba(if x < 4 { [255; 4] } else { [255, 255, 255, 0] })
			})
			.save(dir.path().join("alpha.png"))
			.unwrap();
			image::RgbaImage::from_fn(8, 8, |x, _| image::Rgba(if x < 4 { [255; 4] } else { BLACK }))
				.save(dir.path().join("luma.png"))
				.unwrap();
			let mut collection = collection();
			for (name, path) in [("alpha", "alpha.png"), ("luma", "luma.png")] {
				collection
					.sources
					.insert(name.into(), Source::Image { path: path.into() });
			}
			collection.sources.insert(
				"offline".into(),
				Source::Broadcast {
					path: "room/offline".into(),
				},
			);
			let masked = |mask: &str, mode, y| Item {
				filters: vec![Filter::Mask {
					source: mask.into(),
					mode,
				}],
				..Item::new(
					"blue",
					Rect {
						x: 0.0,
						y,
						width: 8.0,
						height: 2.0,
					},
				)
			};
			collection.scenes[0].items = vec![
				Item::new("red", Rect::fill(&collection.canvas)),
				masked("alpha", MaskMode::Alpha, 0.0),
				masked("luma", MaskMode::Luminance, 2.0),
				masked("offline", MaskMode::Alpha, 4.0),
			];
			let program = drawn(collection, dir).await;
			for y in [0, 2] {
				assert_eq!(pixel(&program, 1, y), BLUE, "row {y}");
				assert_eq!(pixel(&program, 6, y), RED, "row {y}");
			}
			assert_eq!(pixel(&program, 1, 4), RED, "an offline mask hides the item");
		})
		.await;
	}

	/// A scaled picture mixes its texels premultiplied, so the color of a
	/// transparent texel bleeds into no edge, of a still, an overlay's
	/// straight paint, or a luminance mask, while the edge still fades.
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
			// White, black, then a transparent white, which straight mixing
			// lets show through where the mask is black.
			image::RgbaImage::from_fn(3, 1, |x, _| {
				image::Rgba([[255; 4], BLACK, [255, 255, 255, 0]][x as usize])
			})
			.save(dir.path().join("mask.png"))
			.unwrap();
			let mut collection = collection();
			for name in ["logo", "mask"] {
				collection.sources.insert(
					name.into(),
					Source::Image {
						path: format!("{name}.png").into(),
					},
				);
			}
			// White beside transparent, painted straight.
			collection.sources.insert(
				"overlay".into(),
				Source::Overlay {
					html: "<style>
						body { margin: 0 }
						div { width: 1px; height: 1px; background: white }
					</style><div></div>"
						.into(),
					width: 2,
					height: 1,
					restart: true,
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
			collection.scenes[0].items = vec![
				row("logo", 0.0),
				row("overlay", 2.0),
				Item {
					filters: vec![Filter::Mask {
						source: "mask".into(),
						mode: MaskMode::Luminance,
					}],
					..row("blue", 4.0)
				},
			];
			let program = drawn(collection, dir).await;

			for x in 0..8 {
				let logo = pixel(&program, x, 0);
				assert_eq!(logo[1..3], [0, 0], "logo at {x}: {logo:?}");
				// The overlay's edge fades as the logo's does.
				let overlay = pixel(&program, x, 2);
				assert!(
					near(overlay, rgb([logo[0]; 3])),
					"overlay at {x}: {overlay:?}, logo {logo:?}"
				);
			}
			assert_eq!(pixel(&program, 0, 0), RED);
			let edge = pixel(&program, 3, 0)[0];
			assert!(0 < edge && edge < 255, "the logo's edge fades: {edge}");
			assert_eq!(pixel(&program, 7, 0), BLACK);

			assert_eq!(pixel(&program, 0, 4), BLUE);
			for x in 4..8 {
				assert_eq!(pixel(&program, x, 4), BLACK, "mask at {x}");
			}
		})
		.await;
	}

	/// A resize draws the next frame on textures of the new size, with items
	/// where their pixels say, a blend mode and a blur reaching the canvas's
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
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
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
					blend: Blend::Screen,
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
			assert!(
				near(pixel(4, 4), [255, 0, 255, 255]),
				"screened over red: {:?}",
				pixel(4, 4)
			);
			assert!(
				near(pixel(12, 4), BLUE),
				"screened past the old width: {:?}",
				pixel(12, 4)
			);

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

			// A scene grown without a fit is refused rather than overrunning it.
			let mut grown = studio.collection.clone();
			grown.scenes[0].size = Some(Size { width: 32, height: 8 });
			let render = studio.compositor.render(&grown, &studio.sources, Instant::now());
			assert!(matches!(render, Err(Error::Invalid(_))));
		})
		.await;
	}

	/// A renamed scene stays in preview, on program, and in the fade under way,
	/// even when another scene takes its old name in the same edit, and a scene
	/// the collection lost leaves them.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_renamed_scene_stays_where_it_is() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			let start = Instant::now();
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("blue".into()));
			studio
				.compositor
				.transition(&studio.collection, FADE, &studio.sources, start)
				.unwrap();

			// `blue` takes the name `red` gives up, which is followed once.
			let mut draft = studio.collection.draft("Rename");
			draft.rename_scene(0, "crimson").unwrap();
			draft.rename_scene(1, "red").unwrap();
			let edit = draft.finish().unwrap();
			studio.compositor.rename(&studio.collection.renames(&edit));
			studio.collection.apply(&edit).unwrap();
			assert_eq!(studio.compositor.preview_scene(), Some("red"));
			assert_eq!(studio.compositor.program_scene(), Some("red"));
			studio.render(start.saturating_add(Duration::from_millis(500)));
			let actual = pixel(&studio.program(), 1, 1);
			assert!(near(actual, [128, 0, 127, 255]), "still fading from red: {actual:?}");

			// A scene the collection no longer has, as a reload can leave, is
			// dropped, so one that later takes its name is not drawn unasked.
			studio.collection.scenes.retain(|scene| scene.name != "red");
			studio.compositor.retain(&studio.collection);
			assert_eq!(studio.compositor.preview_scene(), None);
			assert_eq!(studio.compositor.program_scene(), None);
		})
		.await;
	}

	/// A blend mode mixes an item with what is under it by the CSS formula,
	/// weighted by the item's opacity.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn blend_modes_mix_with_what_is_under() {
		let cases = [
			(Blend::Multiply, 255, [0, 0, 0]),
			(Blend::Screen, 255, [255, 0, 255]),
			(Blend::Difference, 255, [255, 0, 255]),
			(Blend::Luminosity, 255, [94, 0, 0]),
			(Blend::Multiply, 128, [127, 0, 0]),
		];
		local(async {
			for (blend, alpha, expected) in cases {
				let mut collection = collection();
				collection.sources.insert(
					"tint".into(),
					Source::Color {
						color: Rgba([0, 0, 255, alpha]),
					},
				);
				let fill = Rect::fill(&collection.canvas);
				collection.scenes[0].items = vec![
					Item::new("red", fill),
					Item {
						blend,
						..Item::new("tint", fill)
					},
				];
				let program = drawn(collection, tempfile::tempdir().unwrap()).await;
				let actual = pixel(&program, 3, 3);
				assert!(near(actual, rgb(expected)), "{blend:?} at {alpha}: {actual:?}");
			}
		})
		.await;
	}

	/// An overlay's image, a file beside the scene file, is on the first
	/// frame that shows the overlay.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn an_overlay_draws_its_image_on_its_first_frame() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			image::RgbaImage::from_pixel(1, 1, image::Rgba(BLUE))
				.save(dir.path().join("logo.png"))
				.unwrap();
			let mut collection = collection();
			collection.sources.insert(
				"overlay".into(),
				Source::Overlay {
					html: "<style>
						body { margin: 0 }
						div { width: 4px; height: 4px; background: url(logo.png) 0 0 / 100% 100% }
					</style><div></div>"
						.into(),
					width: 4,
					height: 4,
					restart: true,
				},
			);
			let fill = Rect::fill(&collection.canvas);
			collection.scenes[0].items = vec![Item::new("red", fill), Item::new("overlay", fill)];
			let program = drawn(collection, dir).await;
			assert_eq!(pixel(&program, 3, 3), BLUE);
		})
		.await;
	}

	/// An overlay's CSS animation runs on the program clock from when the
	/// overlay opens: a frame shows it where the program time says, however late
	/// that frame is drawn, even the first one to show it. This one does not
	/// restart, so going on program does not start it over.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn an_overlay_animates_on_the_program_clock() {
		local(async {
			let mut collection = collection();
			collection.sources.insert(
				"overlay".into(),
				Source::Overlay {
					html: "<style>
						body { margin: 0 }
						div { width: 8px; height: 4px; animation: fade 1s linear both }
						@keyframes fade { from { background: red } to { background: blue } }
					</style><div></div>"
						.into(),
					width: 8,
					height: 8,
					restart: false,
				},
			);
			collection.scenes[1].items = vec![Item::new("overlay", Rect::fill(&collection.canvas))];
			let mut studio = Studio::new(collection).await;
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			// Opened here, but drawn nowhere until the cut.
			let start = Instant::now();
			studio.render(start);
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();

			for (at, expected) in [(500, [128, 0, 128, 255]), (750, [64, 0, 191, 255]), (2000, BLUE)] {
				studio.render(start.saturating_add(Duration::from_millis(at)));
				let program = studio.program();
				let actual = pixel(&program, 3, 1);
				assert!(
					actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 2),
					"{at} ms: {actual:?}"
				);
				assert_eq!(pixel(&program, 3, 6), BLACK, "{at} ms: the rest is transparent");
			}
		})
		.await;
	}

	/// An overlay set to restart starts its CSS timeline over when its scene
	/// goes into preview while program does not show it, and when it goes on
	/// program, but a preview never restarts it under program, the top layer
	/// included. One that does
	/// not restart runs on from when it opened.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn an_overlay_restarts_going_on() {
		local(async {
			let mut collection = collection();
			// A bar fading from red to blue over a second, in the top half or
			// the bottom half.
			let overlay = |top: u32, restart| Source::Overlay {
				html: format!(
					"<style>
						body {{ margin: 0 }}
						div {{ margin-top: {top}px; width: 8px; height: 4px; animation: fade 1s linear both }}
						@keyframes fade {{ from {{ background: red }} to {{ background: blue }} }}
					</style><div></div>"
				)
				.into(),
				width: 8,
				height: 8,
				restart,
			};
			collection.sources.insert("third".into(), overlay(0, true));
			collection.sources.insert("clock".into(), overlay(4, false));
			let fill = Rect::fill(&collection.canvas);
			collection.scenes[1].items = vec![Item::new("third", fill), Item::new("clock", fill)];
			let mut studio = Studio::new(collection).await;
			let half = [128, 0, 128, 255];
			let near =
				|actual: [u8; 4], expected: [u8; 4]| actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 2);

			// Both open here, drawn nowhere, an output not drawn included: its
			// clock running from here leaves the preview to restart them.
			let start = Instant::now();
			studio.compositor.set_outputs(BTreeMap::from([("blue", false)]));
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(start);

			let previewed = start.saturating_add(Duration::from_secs(2));
			studio.compositor.set_preview(Some("blue".into()));
			studio.render(previewed);
			studio.render(previewed.saturating_add(Duration::from_millis(500)));
			let preview = studio.preview();
			assert!(
				near(pixel(&preview, 3, 1), half),
				"in preview: {:?}",
				pixel(&preview, 3, 1)
			);
			assert_eq!(pixel(&preview, 3, 6), BLUE, "the clock ran on");

			let cut = previewed.saturating_add(Duration::from_secs(3));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(cut);
			assert_eq!(pixel(&studio.program(), 3, 1), RED, "on program, from the start");
			studio.render(cut.saturating_add(Duration::from_millis(500)));
			let program = studio.program();
			assert!(
				near(pixel(&program, 3, 1), half),
				"on program: {:?}",
				pixel(&program, 3, 1)
			);
			assert_eq!(pixel(&program, 3, 6), BLUE, "the clock ran on");

			// Into preview again, but program shows it, so it runs on in both.
			studio.compositor.set_preview(Some("blue".into()));
			studio.render(cut.saturating_add(Duration::from_millis(750)));
			let quarter = [64, 0, 191, 255];
			for (output, picture) in [("program", studio.program()), ("preview", studio.preview())] {
				let actual = pixel(&picture, 3, 1);
				assert!(near(actual, quarter), "{output}: {actual:?}");
			}

			// Nor does it restart one the top layer shows on program.
			studio.collection.top = vec![Item::new("third", fill)];
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(cut.saturating_add(Duration::from_secs(1)));
			studio.compositor.set_preview(Some("blue".into()));
			studio.render(cut.saturating_add(Duration::from_millis(1100)));
			assert_eq!(pixel(&studio.program(), 3, 1), BLUE, "the top layer's ran on");
		})
		.await;
	}

	/// An overlay set to restart in a nested scene restarts when the scene
	/// showing it goes on program, and a preview showing it directly never
	/// restarts it while program shows it through that scene.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn an_overlay_in_a_nested_scene_restarts_going_on() {
		local(async {
			let mut collection = collection();
			let overlay = Source::Overlay {
				html: "<style>
					body { margin: 0 }
					div { width: 8px; height: 4px; animation: fade 1s linear both }
					@keyframes fade { from { background: red } to { background: blue } }
				</style><div></div>"
					.into(),
				width: 8,
				height: 8,
				restart: true,
			};
			collection.sources.insert("third".into(), overlay);
			let fill = Rect::fill(&collection.canvas);
			collection.scenes.push(Scene {
				items: vec![Item::new("third", fill)],
				..Scene::new("lower")
			});
			let lower = Source::Scene { scene: "lower".into() };
			collection.sources.insert("lower scene".into(), lower);
			collection.scenes[1].items = vec![Item::new("lower scene", fill)];
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			let near =
				|actual: [u8; 4], expected: [u8; 4]| actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 2);

			// Opened here, drawn nowhere.
			let start = Instant::now();
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(start);

			let cut = start.saturating_add(Duration::from_secs(2));
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(cut);
			assert_eq!(pixel(&studio.program(), 3, 1), RED, "on program, from the start");
			studio.render(cut.saturating_add(Duration::from_millis(500)));
			let program = studio.program();
			assert!(
				near(pixel(&program, 3, 1), [128, 0, 128, 255]),
				"{:?}",
				pixel(&program, 3, 1)
			);

			studio.compositor.set_preview(Some("lower".into()));
			studio.render(cut.saturating_add(Duration::from_millis(750)));
			for (output, picture) in [("program", studio.program()), ("preview", studio.preview())] {
				let actual = pixel(&picture, 3, 1);
				assert!(near(actual, [64, 0, 191, 255]), "{output} ran on: {actual:?}");
			}
		})
		.await;
	}

	/// A preview never restarts an overlay a stinger under way masks its clip
	/// with on program, though no scene on air shows it.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_stinger_mask_runs_on_under_a_preview() {
		local(async {
			let mut studio = stinging(crate::media::tests::CLIP).await;
			let overlay = Source::Overlay {
				html: "<body style=\"margin: 0; background: lime\"></body>".into(),
				width: 8,
				height: 8,
				restart: true,
			};
			studio.collection.sources.insert("third".into(), overlay);
			let fill = Rect::fill(&studio.collection.canvas);
			studio.collection.scenes.push(Scene {
				items: vec![Item::new("third", fill)],
				..Scene::new("third")
			});
			let mask = Filter::Mask {
				source: "third".into(),
				mode: MaskMode::Alpha,
			};
			sting(&mut studio, mask);
			let drivers = studio.sources.sync(&studio.collection);
			start(&studio.sources, drivers).await;

			let now = Instant::now();
			let transition = studio.collection.transition.clone();
			studio
				.compositor
				.transition(&studio.collection, transition, &studio.sources, now)
				.unwrap();
			studio.render(now);
			let opened = studio.compositor.layers["third"].overlay.as_ref().unwrap().start();

			studio.compositor.set_preview(Some("third".into()));
			studio.render(now.saturating_add(Duration::from_millis(100)));
			assert_eq!(studio.compositor.stinger(), Some("sting"));
			let overlay = studio.compositor.layers["third"].overlay.as_ref().unwrap();
			assert_eq!(overlay.start(), opened, "the stinger's mask ran on");
		})
		.await;
	}

	/// An overlay reloaded with the same HTML keeps its layer and takes the
	/// new buffer, so later frames compare pointers, not whole documents.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_reloaded_overlay_shares_its_html() {
		local(async {
			let mut collection = collection();
			let overlay = || Source::Overlay {
				html: "<body style=\"margin: 0; background: lime\"></body>".into(),
				width: 8,
				height: 8,
				restart: true,
			};
			collection.sources.insert("overlay".into(), overlay());
			collection.scenes[1].items = vec![Item::new("overlay", Rect::fill(&collection.canvas))];
			let mut studio = Studio::new(collection).await;
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			until(|| {
				studio.render(Instant::now());
				(pixel(&studio.program(), 1, 1) == GREEN).then_some(())
			})
			.await;
			let opened = studio.compositor.layers["overlay"].overlay.as_ref().unwrap().start();

			studio.collection.sources.insert("overlay".into(), overlay());
			assert!(studio.sources.sync(&studio.collection).is_empty(), "it plays on");
			studio.render(Instant::now());
			let layer = &studio.compositor.layers["overlay"];
			assert_eq!(layer.overlay.as_ref().unwrap().start(), opened, "the same overlay");
			let (Source::Overlay { html, .. }, Source::Overlay { html: reloaded, .. }) =
				(&layer.source, &studio.collection.sources["overlay"])
			else {
				unreachable!()
			};
			assert!(std::sync::Arc::ptr_eq(html, reloaded));
		})
		.await;
	}

	/// An overlay a move glides is painted on the program clock while both
	/// scenes are on air, and drawn where the move has it.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_move_glides_an_overlay() {
		local(async {
			let mut collection = collection();
			collection.sources.insert(
				"overlay".into(),
				Source::Overlay {
					html: "<body style=\"margin: 0; background: lime\"></body>".into(),
					width: 4,
					height: 4,
					restart: true,
				},
			);
			let tile = |x, y| Rect {
				x,
				y,
				width: 2.0,
				height: 2.0,
			};
			collection.scenes[0].items = vec![Item::new("overlay", tile(0.0, 0.0))];
			collection.scenes[1].items = vec![Item::new("overlay", tile(4.0, 4.0))];
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("blue".into()));
			let duration = Duration::from_secs(1);
			studio
				.compositor
				.transition(
					&studio.collection,
					Transition::Move { duration },
					&studio.sources,
					start,
				)
				.unwrap();

			studio.render(start.saturating_add(Duration::from_millis(500)));
			let program = studio.program();
			assert_eq!(pixel(&program, 2, 2), GREEN, "halfway, at (2, 2)");
			assert_eq!(pixel(&program, 0, 0), BLACK);
			assert_eq!(pixel(&program, 5, 5), BLACK);

			studio.render(start.saturating_add(duration));
			assert_eq!(pixel(&studio.program(), 5, 5), GREEN);
		})
		.await;
	}

	/// When the overlay thread stops, every overlay it held fails, including
	/// one off air, rather than showing its last paint when cut to.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_stopped_overlay_thread_fails_every_overlay() {
		local(async {
			let mut collection = collection();
			let overlay = |color: &str| Source::Overlay {
				html: format!("<body style=\"margin: 0; background: {color}\"></body>").into(),
				width: 8,
				height: 8,
				restart: true,
			};
			collection.sources.insert("shown".into(), overlay("lime"));
			collection.sources.insert("aside".into(), overlay("yellow"));
			let fill = Rect::fill(&collection.canvas);
			collection.scenes[0].items = vec![Item::new("red", fill), Item::new("aside", fill)];
			collection.scenes[1].items = vec![Item::new("blue", fill), Item::new("shown", fill)];
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();

			// Paint the aside overlay, then leave it off air.
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(start);
			assert_eq!(pixel(&studio.program(), 3, 3), [255, 255, 0, 255]);
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(start);

			studio.compositor.overlays.as_ref().unwrap().panic();
			studio.render(start);
			for name in ["shown", "aside"] {
				let err = studio.compositor.error(name).unwrap_or_else(|| panic!("{name} fails"));
				assert!(err.contains("overlay thread stopped"), "{name}: {err}");
			}

			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(start);
			assert_eq!(pixel(&studio.program(), 3, 3), RED, "no frozen overlay");
		})
		.await;
	}

	/// `collection()` with a scene source drawing each of its scenes, named
	/// after it with ` scene`, and a program source, `on air`, and `scene`
	/// added showing `items`.
	fn nesting(items: Vec<Item>) -> Collection {
		let mut collection = collection();
		for scene in ["red", "blue"] {
			let source = Source::Scene { scene: scene.into() };
			collection.sources.insert(format!("{scene} scene"), source);
		}
		collection.sources.insert("on air".into(), Source::Program);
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

			studio.compositor.set_preview(Some("scene".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(Instant::now());
			let program = studio.program();
			assert_eq!(pixel(&program, 0, 7), RED, "the red scene's red");
			assert_eq!(pixel(&program, 3, 4), BLUE, "the red scene's corner");
			assert_eq!(pixel(&program, 6, 6), BLUE, "under it");
			assert_eq!(pixel(&program, 0, 0), RED, "shown twice");
			assert_eq!(studio.compositor.view.nested.get("red").map(Vec::len), Some(1));

			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(Instant::now());
			let program = studio.program();
			assert_eq!(pixel(&program, 1, 1), RED, "through the nested scene");
			assert_eq!(pixel(&program, 6, 1), BLUE);
			let drawn: Vec<&String> = studio.compositor.view.nested.keys().collect();
			assert_eq!(drawn, ["corner"], "only what is drawn");
		})
		.await;
	}

	/// A program source shows what the program draws on the same frame,
	/// a transition under way included, and a scene showing it cannot go on
	/// program.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_program_source_shows_the_program_on_the_same_frame() {
		local(async {
			let mut studio = Studio::new(nesting(vec![Item::new("on air", CORNER)])).await;
			let start = Instant::now();
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("blue".into()));
			studio
				.compositor
				.transition(&studio.collection, FADE, &studio.sources, start)
				.unwrap();
			studio.compositor.set_preview(Some("scene".into()));

			studio.render(start.saturating_add(Duration::from_millis(500)));
			let faded = pixel(&studio.program(), 1, 1);
			assert!(near(faded, [128, 0, 127, 255]), "{faded:?}");
			let preview = studio.preview();
			assert_eq!(pixel(&preview, 1, 5), faded, "the program as it fades");
			assert_eq!(pixel(&preview, 3, 4), BLUE, "blue under blue");
			assert_eq!(pixel(&preview, 6, 1), BLACK);

			let err = studio.compositor.cut(&studio.collection, &studio.sources).unwrap_err();
			assert!(err.to_string().contains("draws the program"), "{err}");
			let err = studio
				.compositor
				.transition(&studio.collection, FADE, &studio.sources, start)
				.unwrap_err();
			assert!(err.to_string().contains("draws the program"), "{err}");
			assert_eq!(studio.compositor.program_scene(), Some("blue"));
			assert!(studio.compositor.transitioning(), "the fade carries on");
		})
		.await;
	}

	/// A scene source showing a scene that shows the program, even through
	/// another, is drawn after the program, on the same frame.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_scene_showing_the_program_is_drawn_after_it() {
		local(async {
			let fill = Rect::fill(&collection().canvas);
			let mut collection = nesting(Vec::new());
			collection.scenes[2].items = vec![Item::new("outer scene", fill)];
			for (name, shows) in [("inner", "on air"), ("outer", "inner scene")] {
				collection.scenes.push(Scene {
					items: vec![Item::new(shows, fill)],
					..Scene::new(name)
				});
				let source = Source::Scene { scene: name.into() };
				collection.sources.insert(format!("{name} scene"), source);
			}
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("scene".into()));
			studio.render(Instant::now());
			assert_eq!(pixel(&studio.preview(), 1, 1), BLUE);
		})
		.await;
	}

	/// An item showing a scene source in both scenes of a move shows the
	/// nested scene at the moment the scene it leaves is at until halfway,
	/// then at the moment the scene it lands on is at, as the stacking
	/// changes.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_move_shows_a_nested_scene_as_the_scene_it_leaves_until_halfway() {
		local(async {
			let fill = Rect::fill(&collection().canvas);
			let mut collection = nesting(vec![Item::new("blue scene", fill)]);
			collection.scenes[1].items[0].keyframes = slide_in();
			collection.scenes.push(Scene {
				items: vec![Item::new("blue scene", fill)],
				..Scene::new("again")
			});
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			let at = |millis| start.saturating_add(Duration::from_millis(millis));

			studio.compositor.set_preview(Some("scene".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(at(0));
			studio.render(at(2000));
			assert_eq!(pixel(&studio.program(), 7, 1), BLUE, "all the way in");

			studio.compositor.set_preview(Some("again".into()));
			let duration = Duration::from_secs(1);
			studio
				.compositor
				.transition(
					&studio.collection,
					Transition::Move { duration },
					&studio.sources,
					at(2000),
				)
				.unwrap();
			studio.render(at(2250));
			assert_eq!(pixel(&studio.program(), 7, 1), BLUE, "as it was");
			studio.render(at(2750));
			let program = studio.program();
			assert_eq!(
				(pixel(&program, 5, 1), pixel(&program, 6, 1)),
				(BLUE, BLACK),
				"sliding in again"
			);
		})
		.await;
	}

	/// A non-normal blend over a backdrop that is partly transparent, in a
	/// nested scene, mixes with the backdrop as much as the backdrop covers,
	/// as CSS does.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_blend_mode_over_a_partly_transparent_backdrop_mixes_partly() {
		local(async {
			let fill = Rect::fill(&collection().canvas);
			let mut collection = nesting(vec![Item::new("blue scene", fill)]);
			let half = Item {
				filters: vec![Filter::Opacity { amount: 0.5 }],
				..Item::new("red", fill)
			};
			collection.scenes[1].items[0].blend = Blend::Multiply;
			collection.scenes[1].items.insert(0, half);
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			studio.compositor.set_preview(Some("scene".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(Instant::now());
			// Half blue, half blue multiplied by red, which is black.
			let actual = pixel(&studio.program(), 1, 1);
			assert!(near(actual, [0, 0, 128, 255]), "{actual:?}");
		})
		.await;
	}

	/// A nested scene's keyframes play from when the scene showing it went
	/// on, so preview and program can show it at two moments, each drawn once,
	/// and once both settle, drawn once for both.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_nested_scene_plays_its_keyframes_from_when_its_scene_goes_on() {
		local(async {
			let fill = Rect::fill(&collection().canvas);
			let mut collection = nesting(vec![Item::new("blue scene", fill)]);
			collection.scenes[1].items[0].keyframes = slide_in();
			let mut studio = Studio::new(collection).await;
			let start = Instant::now();
			let at = |millis| start.saturating_add(Duration::from_millis(millis));

			studio.compositor.set_preview(Some("scene".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(at(0));
			assert_eq!(pixel(&studio.program(), 1, 1), BLACK, "still off the canvas");
			studio.render(at(500));
			let program = studio.program();
			assert_eq!(
				(pixel(&program, 3, 1), pixel(&program, 4, 1)),
				(BLUE, BLACK),
				"halfway in"
			);

			// Into preview again, so its keyframes start over there.
			studio.compositor.set_preview(Some("scene".into()));
			studio.render(at(500));
			studio.render(at(750));
			let program = studio.program();
			assert_eq!((pixel(&program, 5, 1), pixel(&program, 6, 1)), (BLUE, BLACK));
			let preview = studio.preview();
			assert_eq!((pixel(&preview, 1, 1), pixel(&preview, 2, 1)), (BLUE, BLACK));
			assert_eq!(studio.compositor.view.nested["blue"].len(), 2, "one per moment");

			studio.render(at(2000));
			assert_eq!(pixel(&studio.program(), 7, 1), BLUE);
			assert_eq!(pixel(&studio.preview(), 7, 1), BLUE);
			assert_eq!(studio.compositor.view.nested["blue"].len(), 1, "settled alike");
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
			studio.compositor.set_preview(Some("scene".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(Instant::now());
			let actual = pixel(&studio.program(), 4, 4);
			assert!(near(actual, BLUE), "{actual:?}");
		})
		.await;
	}

	/// A blend mode in a nested scene mixes with what the scene draws under it,
	/// and where it draws nothing, leaves the picture as it is, as CSS does.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_blend_mode_over_nothing_in_a_nested_scene_draws_the_picture() {
		local(async {
			let fill = Rect::fill(&collection().canvas);
			let mut collection = nesting(vec![Item::new("red", fill), Item::new("blue scene", fill)]);
			collection.scenes[1].items[0].blend = Blend::Multiply;
			collection.validate().unwrap();
			let mut studio = Studio::new(collection).await;
			studio.compositor.set_preview(Some("scene".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.render(Instant::now());
			assert_eq!(pixel(&studio.program(), 1, 1), BLUE);
		})
		.await;
	}

	/// The texel at `x`, `y` of a `width`-wide texture's rows.
	fn texel(rgba: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
		let at = (y * width + x) * 4;
		rgba[at..at + 4].try_into().unwrap()
	}

	/// `collection()` with a 512x256 scene "wide": red, under blue over its
	/// right half, which mixes in by `blend`.
	fn wide(blend: Blend) -> Collection {
		let mut collection = collection();
		let size = Size {
			width: 512,
			height: 256,
		};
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
			size: Some(size),
			items: vec![
				Item::new("red", fill),
				Item {
					blend,
					..Item::new("blue", right)
				},
			],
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
			let mut studio = Studio::new(wide(Blend::Normal)).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let wide = Thumbnail::Scene("wide".into());
			let missing = Thumbnail::Scene("missing".into());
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
			let (first, second) = (Thumbnail::Scene("blue".into()), Thumbnail::Scene("red".into()));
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
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			let (on, off) = (Thumbnail::Scene("red".into()), Thumbnail::Scene("blue".into()));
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

	/// The scene in preview is sampled from the preview, top layer and all,
	/// while the preview is drawn, and drawn alone while it is not.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_thumbnail_of_the_scene_in_preview_samples_the_preview() {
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
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("blue".into()));
			let cued = Thumbnail::Scene("blue".into());
			studio.compositor.set_thumbnails([(cued.clone(), Detail::default())]);
			studio.render(Instant::now());
			let texture = studio.compositor.thumbnail(&cued).unwrap().clone();
			let rgba = studio.read(&texture);
			assert_eq!(pixel(&rgba, 1, 1), RED, "the top layer, from the preview");
			assert_eq!(pixel(&rgba, 1, 6), BLUE);

			// Named anew, so this render draws it.
			studio.compositor.set_previewing(false);
			studio.compositor.set_thumbnails([]);
			studio.compositor.set_thumbnails([(cued.clone(), Detail::default())]);
			studio.render(Instant::now());
			let texture = studio.compositor.thumbnail(&cued).unwrap().clone();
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
			let mut studio = Studio::new(wide(Blend::Normal)).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let wide = Thumbnail::Scene("wide".into());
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
			let (live, slow) = (Thumbnail::Scene("blue".into()), Thumbnail::Scene("red".into()));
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
				..Video::default()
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

	/// A blend mode in a thumbnail smaller than its scene mixes with what is
	/// under it there.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_blend_mode_draws_in_a_thumbnail_smaller_than_its_scene() {
		local(async {
			let mut studio = Studio::new(wide(Blend::Multiply)).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let wide = Thumbnail::Scene("wide".into());
			studio.compositor.set_thumbnails([(wide.clone(), Detail::default())]);
			studio.render(Instant::now());
			let texture = studio.compositor.thumbnail(&wide).unwrap().clone();
			let rgba = studio.read(&texture);
			assert_eq!(texel(&rgba, 256, 64, 64), RED);
			assert_eq!(texel(&rgba, 256, 192, 64), BLACK, "blue multiplied over red");
		})
		.await;
	}
}

/// What drawing more published scenes costs, against how many sources the
/// collection has and how many each published scene places. Run by hand:
/// `cargo nextest run -p moq-scene --run-ignored only --no-capture -E 'test(/^compositor::bench::/)'`.
#[cfg(test)]
mod bench {
	use std::time::Duration;

	use super::tests::Studio;
	use super::*;
	use crate::collection::{Rgba, Size};
	use crate::source::test::local;

	/// Frames timed per case, after as many to warm up.
	const FRAMES: u32 = 60;

	/// A collection of `sources` color sources on a 1080p program and
	/// `published` portrait scenes. The program's scene places every source,
	/// and each portrait scene the first `placed`, each item a quarter of the
	/// scene at half opacity, so every one draws.
	fn collection(sources: usize, published: usize, placed: usize) -> Collection {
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
		for scene in 0..published {
			let portrait = Canvas {
				width: 1080,
				height: 1920,
				..main
			};
			collection.scenes.push(crate::Scene {
				size: Some(Size {
					width: portrait.width,
					height: portrait.height,
				}),
				published: true,
				items: (0..placed.min(sources)).map(|index| item(index, &portrait)).collect(),
				..crate::Scene::new(format!("portrait {scene}"))
			});
		}
		collection.validate().unwrap();
		collection
	}

	/// The mean time to draw and finish the program and every published scene
	/// once.
	async fn frame(collection: Collection) -> Duration {
		let scene = collection.scenes[0].name.clone();
		cost(collection, &scene).await.0
	}

	/// The mean time to draw and finish the program and every published scene
	/// once with the first scene on program and `preview` in preview, and the
	/// render passes and texture copies each frame runs.
	async fn cost(collection: Collection, preview: &str) -> (Duration, (usize, usize)) {
		let mut studio = Studio::new(collection).await;
		studio.compositor.fit(&studio.collection).unwrap();
		let published: Vec<String> = studio
			.collection
			.scenes
			.iter()
			.filter(|scene| scene.published)
			.map(|scene| scene.name.clone())
			.collect();
		studio
			.compositor
			.set_outputs(published.iter().map(|scene| (scene.as_str(), true)).collect());
		let scene = studio.collection.scenes[0].name.clone();
		studio.compositor.set_preview(Some(scene));
		studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
		studio.compositor.set_preview(Some(preview.to_string()));
		let mut total = Duration::ZERO;
		for frame in 0..FRAMES * 2 {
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
	/// and preview (direct), the same items in a scene it shows through a
	/// scene source (nested), and the program shown again in preview through a
	/// program source (program).
	#[tokio::test]
	#[ignore = "a benchmark; run by hand on a GPU"]
	async fn nested_scenes() {
		local(async {
			println!("sources case     frame   passes copies");
			for sources in [4, 16, 64] {
				let direct = collection(sources, 0, sources);
				let scene = direct.scenes[0].name.clone();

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

				let mut program = direct.clone();
				program.sources.insert("on air".into(), Source::Program);
				program.scenes.push(crate::Scene {
					items: vec![Item::new("on air", fill)],
					..crate::Scene::new("multiview")
				});
				program.validate().unwrap();

				for (case, collection, preview) in [
					("direct", direct, scene.as_str()),
					("nested", nested, scene.as_str()),
					("program", program, "multiview"),
				] {
					let (frame, (passes, copies)) = cost(collection, preview).await;
					println!("{sources:>7} {case:<8} {frame:>7.2?} {passes:>6} {copies:>6}");
				}
			}
		})
		.await;
	}

	/// What going out in portrait too costs, over the program and the same
	/// scene in preview: landscape only, both formats at once, and the long
	/// way before it, a published portrait scene placing every source.
	#[tokio::test]
	#[ignore = "a benchmark; run by hand on a GPU"]
	async fn both_formats() {
		local(async {
			println!("sources case        frame   passes copies");
			for sources in [4, 16] {
				let landscape = collection(sources, 0, sources);
				let mut both = landscape.clone();
				both.portrait = true;
				both.validate().unwrap();
				let published = collection(sources, 1, sources);
				let scene = landscape.scenes[0].name.clone();
				for (case, collection) in [("landscape", landscape), ("both", both), ("published", published)] {
					let (frame, (passes, copies)) = cost(collection, &scene).await;
					println!("{sources:>7} {case:<10} {frame:>7.2?} {passes:>6} {copies:>6}");
				}
			}
		})
		.await;
	}

	/// What drawing sources published independently as layers costs, over the
	/// program and the same scene in preview: none, then the last of the
	/// sources, then the last four.
	#[tokio::test]
	#[ignore = "a benchmark; run by hand on a GPU"]
	async fn published_layers() {
		local(async {
			println!("sources published  frame   passes copies");
			for sources in [4, 16] {
				for published in [0, 1, 4] {
					let mut collection = collection(sources, 0, sources);
					let names = (sources - published..sources).map(|index| format!("color {index}"));
					collection
						.published
						.extend(names.map(|name| (name, Default::default())));
					collection.validate().unwrap();
					let scene = collection.scenes[0].name.clone();
					let (frame, (passes, copies)) = cost(collection, &scene).await;
					println!("{sources:>7} {published:>9} {frame:>7.2?} {passes:>6} {copies:>6}");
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
				let mut collection = collection(16, 0, 16);
				let items = collection.scenes[0].items.clone();
				for scene in 0..30 {
					collection.scenes.push(crate::Scene {
						items: (0..4).map(|at| items[(scene + at * 4) % items.len()].clone()).collect(),
						..crate::Scene::new(format!("scene {scene}"))
					});
				}
				collection.validate().unwrap();
				let mut studio = Studio::new(collection).await;
				let scene = studio.collection.scenes[0].name.clone();
				studio.compositor.set_preview(Some(scene));
				studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
				let thumbnails =
					(0..shown).map(|scene| (Thumbnail::Scene(format!("scene {scene}")), Detail::default()));
				studio.compositor.set_thumbnails(thumbnails);

				let (mut total, mut worst, mut ran) = (Duration::ZERO, Duration::ZERO, (0, 0));
				for frame in 0..FRAMES * 2 {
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

	/// What a multiview's 4x4 grid costs: eight scenes and eight sources, each
	/// source a 1080p picture, every scene placing four of them. The scene on
	/// program and the one cued are redrawn every render, the rest at `rest`
	/// times a second, all at `side` pixels; none is the program and preview
	/// alone. Prints the mean and worst frame, and the render passes and
	/// texture copies of the worst.
	#[tokio::test]
	#[ignore = "a benchmark; run by hand on a GPU"]
	async fn multiview() {
		local(async {
			let dir = tempfile::tempdir().unwrap();
			let mut collection = Collection::new();
			let canvas = collection.canvas;
			for index in 0..8u8 {
				let picture = image::RgbaImage::from_fn(canvas.width, canvas.height, |x, y| {
					image::Rgba([(x / 8) as u8 ^ index, (y / 8) as u8, index * 30, 255])
				});
				let path = format!("picture {index}.png");
				picture.save(dir.path().join(&path)).unwrap();
				collection
					.sources
					.insert(format!("picture {index}"), Source::Image { path: path.into() });
			}
			let quarter = |at: usize| Rect {
				x: (at % 2) as f32 * canvas.width as f32 / 2.0,
				y: (at / 2) as f32 * canvas.height as f32 / 2.0,
				width: canvas.width as f32 / 2.0,
				height: canvas.height as f32 / 2.0,
			};
			collection.scenes = (0..8)
				.map(|scene| crate::Scene {
					items: (0..4)
						.map(|at| Item::new(format!("picture {}", (scene + at) % 8), quarter(at)))
						.collect(),
					..crate::Scene::new(format!("scene {scene}"))
				})
				.collect();
			collection.validate().unwrap();

			let mut studio = Studio::with_files(collection, dir).await;
			studio.compositor.set_preview(Some("scene 0".into()));
			studio.compositor.cut(&studio.collection, &studio.sources).unwrap();
			studio.compositor.set_preview(Some("scene 1".into()));
			let framerate = canvas.framerate;
			println!("  side rest    mean   worst passes copies");
			for (side, rest) in [(0, 0), (256, 5), (720, 5), (720, 10), (720, 30), (1080, 10)] {
				let tiles = (0..8)
					.map(|scene| {
						let rate = if scene < 2 { framerate } else { rest };
						(Thumbnail::Scene(format!("scene {scene}")), Detail { side, rate })
					})
					.chain((0..8).map(|source| {
						let detail = Detail { side, rate: rest };
						(Thumbnail::Source(format!("picture {source}")), detail)
					}));
				studio.compositor.set_thumbnails([]);
				if side > 0 {
					studio.compositor.set_thumbnails(tiles);
				}

				let (mut total, mut worst, mut ran) = (Duration::ZERO, Duration::ZERO, (0, 0));
				for frame in 0..FRAMES * 2 {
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
				println!("{side:>6} {rest:>4} {mean:>7.2?} {worst:>7.2?} {passes:>6} {copies:>6}");
			}
		})
		.await;
	}

	/// Sources against published scenes, each placing every source (dense) or
	/// two (sparse). A sparse scene should cost about the same however many
	/// sources the collection has.
	#[tokio::test]
	#[ignore = "a benchmark; run by hand on a GPU"]
	async fn sources_against_published_scenes() {
		local(async {
			println!("sources published  dense   sparse");
			for sources in [4, 16, 64] {
				for published in [0, 1, 3] {
					let dense = frame(collection(sources, published, sources)).await;
					let sparse = frame(collection(sources, published, 2)).await;
					println!("{sources:>7} {published:>9} {dense:>7.2?} {sparse:>7.2?}");
				}
			}
		})
		.await;
	}
}
