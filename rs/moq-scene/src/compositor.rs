//! Draw scenes on the GPU: a preview, a program and the transition between
//! scenes on it, each scene an output reads on its own, and a thumbnail of
//! each scene or source the UI shows.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use kio::clock::Instant;
use moq_video::render::Renderer;

use crate::Error;
use crate::collection::{
	Background, Canvas, Collection, Crop, Direction, Filter, Item, Layer as Place, Rect, Source, Transition,
};
use crate::dark::{Probe, Prober};
use crate::effect::{self, Effects, Frame, Picture, Prepared};
use crate::format::Format;
use crate::matte::Matte;
use crate::source::{self, Sources, Status};

/// The format of every canvas texture: gamma-encoded RGBA, what
/// `moq_video::render` produces and what its exporter hands an encoder.
pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Draws a [`Collection`]'s scenes: one texture for the scene in preview, one
/// for the program, which a [`Transition`] takes from one scene to another,
/// and the textures used by the UI and program encoder.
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
/// from [`program`](Self::program), the one in preview from the preview while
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
	/// layer at its portrait place.
	portrait: Option<View>,
	/// Whether the next render draws the preview, which it skips while no
	/// one looks.
	previewing: bool,
	/// Whether the last render drew the preview.
	previewed: bool,
	/// The scenes drawn on their own for outputs, by name.
	outputs: BTreeMap<String, Output>,

	layers: HashMap<String, Layer>,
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
	/// How long the program scene had been on program as of the last render.
	program_shown: Duration,
	switch: Option<Switch>,
}

/// One picture the show goes out in, as of the last render: its program, its
/// preview, and the scenes they draw.
struct View {
	program: Program,
	/// The scene in preview.
	preview: Target,
	/// The textures scenes drawn through scene sources are drawn into, by
	/// scene: as many as the last render drew it at different moments,
	/// reused by the next.
	nested: HashMap<String, Vec<Target>>,
}

impl View {
	fn new(device: &wgpu::Device, effects: &Effects, canvas: Canvas) -> Self {
		Self {
			program: Program::new(device, effects, canvas),
			preview: Target::new(device, effects, canvas, "moq-scene preview"),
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
	}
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
}

impl Program {
	fn new(device: &wgpu::Device, effects: &Effects, canvas: Canvas) -> Self {
		let target = |label| Target::new(device, effects, canvas, label);
		Self {
			canvas,
			program: target("moq-scene program"),
			incoming: target("moq-scene incoming"),
			outgoing: target("moq-scene outgoing"),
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
	/// filters, or what a scene source shows.
	Source(String),
	/// The scene called this as the portrait picture shows it, while the
	/// show goes out in portrait.
	Portrait(String),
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
	/// The scene called this, drawn on its own.
	Scene(&'a str),
	/// The program, sampled.
	Program,
	/// The preview, showing the scene called this, sampled.
	Preview,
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

/// One source's newest picture on the GPU.
struct Layer {
	/// What the picture came from. An edited source starts a new layer, so it
	/// never shows the old source's last picture.
	source: Source,
	/// Converts video frames, created on the first one.
	renderer: Option<Renderer>,
	/// The newest picture as the source delivered it, and whether it is newer
	/// than what `picture` shows or `matte` started on.
	raw: Option<wgpu::Texture>,
	popup: Option<source::Popup>,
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
		self.popup = None;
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
			self.picture = self.raw.as_ref().map(|raw| effects.page(raw, self.popup.as_ref()));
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
					self.picture = Some(effects.page(cut, self.popup.as_ref()));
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

impl Compositor {
	/// A compositor drawing a program of `canvas` on `device`, and every
	/// scene at the program's size.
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
			prober: None,
			thumbnails: BTreeMap::new(),
			renders: 0,
			named: 0,
			preview_scene: None,
			program_scene: None,
			preview_start: None,
			program_start: None,
			program_shown: Duration::ZERO,
			switch: None,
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
		let mut width = program.width;
		let mut height = program.height;
		if let Some(canvas) = portrait {
			fits(&self.device, canvas)?;
			width = width.max(canvas.width);
			height = height.max(canvas.height);
		}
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

	/// The scene in preview under the top layer, as of the last [`render`](Self::render).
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

	/// Keep the scenes `outputs` names as outputs from now on, each with
	/// whether the next [`render`](Self::render) draws it, as it does while an
	/// output reads it. An output left out is forgotten.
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

	/// Put the scene called `scene` in preview, restarting its timeline.
	pub fn set_preview(&mut self, scene: Option<String>) {
		self.preview_scene = scene;
		self.preview_start = None;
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
	}

	/// Drop each scene `collection` does not have from preview, program, a
	/// transition under way, and the outputs, such as one an edit removed,
	/// so a scene that later takes its name does not go on program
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

	/// Put the preview on program at once, ending any transition.
	///
	/// Refused, changing nothing, unless the preview scene can go on program
	/// in `collection`, as [`Collection::takes`] says.
	pub fn cut(&mut self, collection: &Collection) -> Result<(), Error> {
		self.can_take(collection)?;
		self.end_transition();
		self.program_scene = self.preview_scene.clone();
		self.program_start = None;
		Ok(())
	}

	/// End the transition under way at once, leaving the scene on program as it is.
	pub fn end_transition(&mut self) {
		self.switch = None;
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
	/// starts from what that one was heading to.
	///
	/// Refused, changing nothing, as [`cut`](Self::cut) is.
	pub fn transition(&mut self, collection: &Collection, transition: Transition, now: Instant) -> Result<(), Error> {
		self.can_take(collection)?;
		let from = std::mem::replace(&mut self.program_scene, self.preview_scene.clone());
		let from_start = self.program_start.replace(now).unwrap_or(now);
		self.switch = (transition.duration() != Duration::ZERO).then_some(Switch {
			from,
			from_start,
			start: now,
			transition,
		});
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

	/// Draw the program, the preview unless no one looks at it, and each
	/// output being read as of `now`, from the newest picture each of
	/// `sources` has, and the portrait picture's program and preview too while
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

		let progress = self.progress(now);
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
		// Every draw below reads each picture's own places.
		let landscape = collection.formatted(Format::Landscape);
		let turned = turned.map(|_| collection.formatted(Format::Portrait));
		let collection = &*landscape;
		let turned = turned.as_deref();
		let thumbnails = self.thumbnail_targets(collection, turned, now);

		let preview_since = now.saturating_duration_since(preview_start);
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
			let canvas = program_canvas;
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
		pass.draw(&mut self.view, collection, &outputs, &strip(landscape));
		if let (Some(view), Some(turned)) = (&mut self.portrait, turned) {
			pass.draw(view, turned, &[], &strip(portrait));
		}
		self.previewed = self.previewing;

		self.effects.submit(frame);
		Ok(())
	}

	/// Pull the newest picture from every source onto the GPU, and forget the
	/// sources the collection no longer has or has since edited.
	fn update(&mut self, collection: &Collection, sources: &Sources, now: Instant) {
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
			let taken = feed.take();
			let mut layer = match self.layers.remove(name) {
				Some(layer) => layer,
				None if taken.is_some() => Layer {
					source: source.clone(),
					renderer: None,
					raw: None,
					popup: None,
					fresh: false,
					cleared: false,
					matte: None,
					picture: None,
					error: None,
					probe: None,
					holding: false,
				},
				None => continue,
			};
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
				self.take(name, source, &mut layer, taken.picture);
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

	/// Put `picture` from source `name` on the GPU as `layer`'s newest.
	fn take(&mut self, name: &str, source: &Source, layer: &mut Layer, picture: source::Picture) {
		// Every picture lands premultiplied, so scaling it mixes no
		// transparent texel's color: a page arrives so, moq-video renders
		// a frame opaque, and a still or text is premultiplied here.
		layer.popup = None;
		let texture = match picture {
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
			source::Picture::Texture { view, popup } => {
				layer.popup = popup;
				Ok(view)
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
			Shows::Preview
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
				Shows::Scene(_) | Shows::Output(_) | Shows::Preview | Shows::Program => Some(program),
				Shows::Source(source) => {
					let size = match collection.nested(source) {
						Some(_) => Some((program.width, program.height)),
						None => {
							let layer = self.layers.get(source);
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
	/// each picture the show goes out in, through the scenes they draw.
	pub fn on_air_sources<'a>(&self, collection: &'a Collection) -> HashSet<&'a str> {
		let pictures: Vec<_> = match collection.portrait {
			true => Format::ALL.iter().map(|format| collection.formatted(*format)).collect(),
			false => vec![Cow::Borrowed(collection)],
		};
		let mut shown = HashSet::new();
		for picture in &pictures {
			// Named as `collection` names them, rather than as the pictures do.
			let names = self.on_air_in(picture).into_iter();
			let names = names.filter_map(|name| collection.sources.get_key_value(name));
			shown.extend(names.map(|(name, _)| name.as_str()));
		}
		shown
	}

	/// The sources whose pictures program draws in one picture, as it places
	/// its scenes, as [`on_air_sources`](Self::on_air_sources) says.
	fn on_air_in<'a>(&self, collection: &'a Collection) -> HashSet<&'a str> {
		self.drawn(collection, self.on_air().map(Some).chain([None]))
	}

	/// The sources whose pictures `scenes` draw in one picture, `None` being
	/// the top layer, through nested scenes.
	fn drawn<'a, 'b>(
		&self,
		collection: &'a Collection,
		scenes: impl IntoIterator<Item = Option<&'b str>>,
	) -> HashSet<&'a str> {
		let places = scenes.into_iter().map(|scene| Place {
			scene: scene.map(str::to_string),
		});
		let mut shown = HashSet::new();
		for item in collection.visible(places, None) {
			shown.insert(item.source.as_str());
		}
		shown
	}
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
	/// picture.
	fn draw(
		&mut self,
		view: &mut View,
		collection: &Collection,
		outputs: &[(On, Target)],
		thumbnails: &[(Shows, Duration, Target)],
	) {
		let (preview, program, switch) = (self.preview, self.program, self.switch);
		let program_canvas = view.program.canvas;
		let previewing = self.previewing;
		if previewing {
			resize(
				&mut view.preview,
				self.device,
				self.effects,
				program_canvas,
				"moq-scene preview",
			);
		}

		// Each texture's scenes and top layer, and the scenes they draw.
		let mut roots = Vec::new();
		if previewing {
			roots.extend(preview.0.map(|scene| (Place::scene(scene), preview.1)));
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
		let roots = roots
			.iter()
			.map(|(place, since)| (collection.items(place).unwrap_or_default(), *since));
		let wholes = wholes.iter().map(|(item, since)| (std::slice::from_ref(item), *since));
		let nesting = Nesting::of(collection, roots.chain(wholes));
		let targets = nested_targets(&mut view.nested, self.device, self.effects, program_canvas, &nesting);

		let mut draw = Draw {
			collection,
			effects: self.effects,
			layers: self.layers,
			frame: self.frame,
			size: program_canvas,
			prepared: HashMap::new(),
			nesting: &nesting,
			scenes: HashMap::new(),
		};
		// Draw each nested scene before anything that samples it.
		for (index, (nest, target)) in nesting.order.iter().zip(&targets).enumerate() {
			draw.nest(index, nest, target);
		}
		draw.draw_program(&view.program, program, switch);
		if previewing {
			draw.draw_preview(&view.preview, preview);
		}
		for (on, target) in outputs {
			draw.size = target.canvas;
			draw.target(target);
			draw.scene(*on);
		}
		for (shows, since, target) in thumbnails {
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
				Shows::Preview => {
					draw.target(target);
					draw.picture(&view.preview, fill, fill, 1.0);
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
	pool: &mut HashMap<String, Vec<Target>>,
	device: &wgpu::Device,
	effects: &Effects,
	canvas: Canvas,
	nesting: &Nesting,
) -> Vec<Target> {
	let mut free = std::mem::take(pool);
	let mut targets = Vec::with_capacity(nesting.order.len());
	for nest in &nesting.order {
		let reused = free
			.get_mut(nest.scene)
			.and_then(Vec::pop)
			.filter(|target| target.canvas.size() == canvas.size());
		let target = reused.unwrap_or_else(|| Target::new(device, effects, canvas, "moq-scene nested"));
		pool.entry(nest.scene.to_string()).or_default().push(target.clone());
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
struct On<'a>(Option<&'a str>, Duration);

/// The scenes program draws: `program`, or those `switch` draws as it goes
/// to it.
fn on_program<'a>(program: On<'a>, switch: Option<(&Switch, On<'a>, f32)>) -> Vec<On<'a>> {
	match switch {
		Some((_, from, _)) => vec![from, program],
		None => vec![program],
	}
}

/// The scenes a render draws through scene sources.
struct Nesting<'a> {
	/// In an order that draws each after the scenes it shows.
	order: Vec<Nest<'a>>,
	/// Which of `order` draws a scene shown in a scene that went on a while
	/// ago, by the scene's name and that while.
	drawn: HashMap<(&'a str, Duration), usize>,
}

/// A scene drawn through a scene source.
struct Nest<'a> {
	scene: &'a str,
	/// How long ago the scene drawing it went on.
	since: Duration,
}

impl<'a> Nesting<'a> {
	/// Each scene the roots draw, directly or through other scenes.
	fn of<'r>(collection: &'a Collection, roots: impl IntoIterator<Item = (&'r [Item], Duration)>) -> Self
	where
		'a: 'r,
	{
		let mut nesting = Self {
			order: Vec::new(),
			drawn: HashMap::new(),
		};
		let mut walked = HashMap::new();
		for (items, since) in roots {
			nesting.walk(collection, items, since, &mut walked);
		}
		nesting
	}

	/// Add the scenes `items` show, from when the scene they are in went on
	/// `walked` holds the scenes already added or being walked.
	fn walk<'r>(
		&mut self,
		collection: &'a Collection,
		items: &'r [Item],
		since: Duration,
		walked: &mut HashMap<&'a str, Option<usize>>,
	) where
		'a: 'r,
	{
		/// A run of items being walked, with the scene they draw
		/// unless they are the root's.
		struct Walk<'a, 'r> {
			nest: Option<&'a str>,
			items: &'r [Item],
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
			if !item.visible {
				continue;
			}
			let Some(scene) = collection.nested(&item.source) else {
				continue;
			};
			match walked.get(scene) {
				Some(Some(index)) => {
					self.drawn.insert((scene, since), *index);
				}
				// A scene drawing itself, which validation refuses: it shows
				// nothing there rather than walking forever.
				Some(None) => {}
				None => {
					walked.insert(scene, None);
					let found = collection.scene(scene);
					let items = found.map_or(&[][..], |scene| scene.items.as_slice());
					stack.push(Walk {
						nest: Some(scene),
						items,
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
	/// Each item, filtered once though it is drawn onto several targets, by
	/// layer and index.
	prepared: HashMap<(Place, usize), Option<Prepared>>,
	/// The scenes drawn through scene sources this render.
	nesting: &'a Nesting<'a>,
	/// The picture of each of `nesting`'s scenes drawn so far, by its place
	/// in the order.
	scenes: HashMap<usize, Picture>,
}

impl Draw<'_> {
	/// Draw the scene `nest` names, the `index`th of the nesting, into
	/// `target`, transparent where it draws nothing, for items to show.
	fn nest(&mut self, index: usize, nest: &Nest, target: &Target) {
		self.size = target.canvas;
		self.frame.target(&target.picture, self.size, wgpu::Color::TRANSPARENT);
		self.layer(Place::scene(nest.scene), nest.since);
		self.scenes.insert(index, target.picture.clone());
	}

	/// Draw `preview` showing the scene `on` under the top layer.
	fn draw_preview(&mut self, preview: &Target, on: On) {
		self.size = preview.canvas;
		self.target(preview);
		self.scene(on);
		// The top layer goes over both preview and program, and over a
		// transition rather than through it, so it stays on across the switch.
		self.layer(Place::top(), Duration::ZERO);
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
						self.scene(from);
						self.picture(&output.incoming, canvas, canvas, progress);
					}
					// Uncovered where a slide would have moved it in.
					Transition::Wipe { direction, .. } => {
						self.whole(&output.incoming, to);
						self.target(&output.program);
						self.scene(from);
						let (x, y) = offset(*direction, progress, &canvas);
						let (dx, dy) = offset(*direction, 1.0, &canvas);
						let uncovered = shifted(canvas, x - dx, y - dy);
						self.picture(&output.incoming, canvas, uncovered, 1.0);
					}
					Transition::Slide { direction, .. } => {
						self.whole(&output.incoming, to);
						self.whole(&output.outgoing, from);
						self.target(&output.program);
						let (x, y) = offset(*direction, progress, &canvas);
						let (dx, dy) = offset(*direction, 1.0, &canvas);
						self.picture(&output.outgoing, shifted(canvas, x, y), canvas, 1.0);
						let entering = shifted(canvas, x - dx, y - dy);
						self.picture(&output.incoming, entering, canvas, 1.0);
					}
				}
			}
			None => {
				self.target(&output.program);
				self.scene(to);
			}
		}
		self.layer(top, Duration::ZERO);
	}

	/// Start drawing `target`, a canvas, opaque black where nothing is drawn.
	fn target(&mut self, target: &Target) {
		self.frame.target(&target.picture, self.size, wgpu::Color::BLACK);
	}

	/// Draw `on`'s items onto the current target. A missing scene draws nothing.
	fn scene(&mut self, on: On) {
		if let Some(scene) = on.0.filter(|name| self.collection.scene(name).is_some()) {
			self.layer(Place::scene(scene), on.1);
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
	fn layer(&mut self, place: Place, since: Duration) {
		let items = self.collection.items(&place).unwrap_or_default();
		for (index, item) in items.iter().enumerate().filter(|(_, item)| item.visible) {
			let key = (place.clone(), index);
			self.item(key, item, since);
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
			crop: collection.crop(&whole),
			filters: collection.filters(&whole).collect(),
			shape: whole.shape,
		};
		if let Some(prepared) = self.effects.prepare(self.frame, item) {
			self.effects.draw(self.frame, &prepared);
		}
	}

	/// Draw `item` where it is placed onto
	/// the current target, shared with every other draw of it under `key`.
	fn item(&mut self, key: (Place, usize), item: &Item, since: Duration) {
		let prepared = match self.prepared.get(&key) {
			Some(prepared) => prepared.clone(),
			None => {
				let prepared = self.prepare(item, since);
				self.prepared.insert(key, prepared.clone());
				prepared
			}
		};
		if let Some(prepared) = prepared {
			self.effects.draw(self.frame, &prepared);
		}
	}

	/// `item` `since` its scene went on, ready to draw: `None`
	/// while it shows nothing yet.
	fn prepare(&mut self, item: &Item, since: Duration) -> Option<Prepared> {
		let collection = self.collection;
		let picture = &self.shows(item, since)?;
		let filters: Vec<&Filter> = collection.filters(item).collect();
		let item = effect::Item {
			picture,
			rect: item.rect,
			crop: collection.crop(item),
			filters,
			shape: item.shape,
		};
		self.effects.prepare(self.frame, item)
	}
}

impl Draw<'_> {
	/// The picture `item` shows, `since` its scene went on: its source's
	/// newest picture or the nested scene drawn this render.
	fn shows(&self, item: &Item, since: Duration) -> Option<Picture> {
		match self.collection.nested(&item.source) {
			Some(scene) => {
				let index = self.nesting.drawn.get(&(scene, since))?;
				self.scenes.get(index).cloned()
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
	use crate::collection::{Id, Rgba, Scene, Video};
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

	/// Items draw where their rect says, later items over earlier ones, and
	/// a hidden item not at all.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn items_draw_in_place_and_in_order() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.cut(&studio.collection).unwrap();
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.transition(&studio.collection, FADE, start).unwrap();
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
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.cut(&studio.collection).unwrap();
			studio.render(start);
			assert_eq!(pixel(&studio.program(), 1, 6), BLUE);

			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.transition(&studio.collection, FADE, start).unwrap();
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
	/// The preview adds the top layer while the recording draws the scene alone.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn an_output_draws_its_scene_without_the_top_layer() {
		local(async {
			let mut collection = tall(vec![Item::new("red", BOTTOM)]);
			collection.top.push(Item::new("blue", BOTTOM));
			let mut studio = Studio::new(collection).await;
			studio.compositor.fit(&studio.collection).unwrap();
			let start = Instant::now();
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection).unwrap();
			studio.compositor.set_outputs(BTreeMap::from([("tall", true)]));
			studio.render(start);
			let output = studio.compositor.output("tall").unwrap();
			assert_eq!(output.canvas().unwrap(), studio.collection.canvas);
			let texture = output.texture().unwrap().clone();
			let rgba = studio.read(&texture);
			let pixel = |x: usize, y: usize| -> [u8; 4] { rgba[(y * 8 + x) * 4..][..4].try_into().unwrap() };
			assert_eq!(pixel(0, 0), RED, "the nested scene's red, shrunk");
			assert_eq!(pixel(3, 0), BLUE, "and its corner");
			assert_eq!(tall_pixels(&mut studio, &texture), (RED, RED), "its own item");
			assert_eq!(studio.compositor.layers.len(), 2, "each source is uploaded once");

			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.transition(&studio.collection, FADE, start).unwrap();
			studio.render(start.saturating_add(Duration::from_millis(500)));
			let texture = studio.compositor.output("tall").unwrap().texture().unwrap().clone();
			let rgba = studio.read(&texture);
			assert_eq!(&rgba[..4], &RED, "the nested scene stays red during the fade");

			studio.compositor.set_preview(Some("tall".into()));
			studio.render(start.saturating_add(Duration::from_secs(1)));
			assert_eq!(studio.compositor.preview_canvas(), studio.collection.canvas);
			let preview = studio.compositor.preview().clone();
			assert_eq!(tall_pixels(&mut studio, &preview), (BLUE, BLUE), "the top layer");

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
			studio.compositor.transition(&studio.collection, FADE, start).unwrap();
			studio.render(start.saturating_add(Duration::from_millis(500)));
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.set_preview(Some("a".into()));
			studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.transition(&studio.collection, FADE, start).unwrap();
			studio.render(start.saturating_add(Duration::from_millis(500)));
			let turned = portrait(&mut studio);
			let fading = texel(&turned, 4, 1, 6);
			assert!((126..=129).contains(&fading[1]) && fading[0] == 0, "{fading:?}");
			studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.set_preview(Some("c".into()));
			studio.compositor.cut(&studio.collection).unwrap();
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
	/// does, and the portrait preview the scene in preview.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_portrait_thumbnail_and_preview_draw_the_portrait_picture() {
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
				studio.compositor.cut(&studio.collection).unwrap();
				studio.compositor.set_preview(Some("blue".into()));
				studio
					.compositor
					.transition(&studio.collection, transition.clone(), start)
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

	/// A source with no new picture repeats its last one; an edited source never
	/// shows the old one's picture, and a removed source disappears.
	#[tokio::test]
	#[ignore = "needs a Vulkan device; run by just render-sw"]
	async fn a_stalled_source_repeats_its_last_picture() {
		local(async {
			let mut studio = Studio::new(collection()).await;
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.cut(&studio.collection).unwrap();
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
			popup: None,
			fresh: true,
			cleared: false,
			matte: None,
			picture: None,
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
			popup: None,
			fresh: true,
			cleared: false,
			matte: None,
			picture: None,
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
			source: Source::Camera { id: None },
			renderer: None,
			raw: Some(picture(256, 144)),
			popup: None,
			fresh: true,
			cleared: false,
			matte: None,
			picture: None,
			error: None,
			probe: None,
			holding: false,
		};
		let develop = |layer: &mut Layer| layer.develop("camera", Background::Remove, &device, &queue, &effects);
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
		studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.cut(&studio.collection).unwrap();
			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.transition(&studio.collection, FADE, start).unwrap();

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
			studio.compositor.set_preview(Some("red".into()));
			studio.compositor.cut(&studio.collection).unwrap();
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

			studio.compositor.set_preview(Some("scene".into()));
			studio.compositor.cut(&studio.collection).unwrap();
			studio.render(Instant::now());
			let program = studio.program();
			assert_eq!(pixel(&program, 0, 7), RED, "the red scene's red");
			assert_eq!(pixel(&program, 3, 4), BLUE, "the red scene's corner");
			assert_eq!(pixel(&program, 6, 6), BLUE, "under it");
			assert_eq!(pixel(&program, 0, 0), RED, "shown twice");
			assert_eq!(studio.compositor.view.nested.get("red").map(Vec::len), Some(1));

			studio.compositor.set_preview(Some("blue".into()));
			studio.compositor.cut(&studio.collection).unwrap();
			studio.render(Instant::now());
			let program = studio.program();
			assert_eq!(pixel(&program, 1, 1), RED, "through the nested scene");
			assert_eq!(pixel(&program, 6, 1), BLUE);
			let drawn: Vec<&String> = studio.compositor.view.nested.keys().collect();
			assert_eq!(drawn, ["corner"], "only what is drawn");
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
			studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.cut(&studio.collection).unwrap();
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
			studio.compositor.cut(&studio.collection).unwrap();
			studio.compositor.set_preview(Some("blue".into()));
			let blue = Thumbnail::Scene("blue".into());
			studio.compositor.set_thumbnails([(blue.clone(), Detail::default())]);
			studio.render(Instant::now());
			let texture = studio.compositor.thumbnail(&blue).unwrap().clone();
			let rgba = studio.read(&texture);
			assert_eq!(pixel(&rgba, 1, 1), RED, "the top layer, from the preview");
			assert_eq!(pixel(&rgba, 1, 6), BLUE);

			// Named anew, so this render draws it.
			studio.compositor.set_previewing(false);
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
}

/// What drawing the program costs. Run by hand:
/// `cargo nextest run -p moq-scene --run-ignored only --no-capture -E 'test(/^compositor::bench::/)'`.
#[cfg(test)]
mod bench {
	use std::time::Duration;

	use super::tests::Studio;
	use super::*;
	use crate::collection::Rgba;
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
	/// once with the first scene on program and `preview` in preview, and the
	/// render passes and texture copies each frame runs.
	async fn cost(collection: Collection, preview: &str) -> (Duration, (usize, usize)) {
		let mut studio = Studio::new(collection).await;
		studio.compositor.fit(&studio.collection).unwrap();
		let scene = studio.collection.scenes[0].name.clone();
		studio.compositor.set_preview(Some(scene));
		studio.compositor.cut(&studio.collection).unwrap();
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
	/// scene source (nested).
	#[tokio::test]
	#[ignore = "a benchmark; run by hand on a GPU"]
	async fn nested_scenes() {
		local(async {
			println!("sources case     frame   passes copies");
			for sources in [4, 16, 64] {
				let direct = collection(sources);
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

				for (case, collection, preview) in
					[("direct", direct, scene.as_str()), ("nested", nested, scene.as_str())]
				{
					let (frame, (passes, copies)) = cost(collection, preview).await;
					println!("{sources:>7} {case:<8} {frame:>7.2?} {passes:>6} {copies:>6}");
				}
			}
		})
		.await;
	}

	/// What going out in portrait too costs, over the program and the same
	/// scene in preview, in landscape only and in both formats at once.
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
				let scene = landscape.scenes[0].name.clone();
				for (case, collection) in [("landscape", landscape), ("both", both)] {
					let (frame, (passes, copies)) = cost(collection, &scene).await;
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
					collection.scenes.push(crate::Scene {
						items: (0..4).map(|at| items[(scene + at * 4) % items.len()].clone()).collect(),
						..crate::Scene::new(format!("scene {scene}"))
					});
				}
				collection.validate().unwrap();
				let mut studio = Studio::new(collection).await;
				let scene = studio.collection.scenes[0].name.clone();
				studio.compositor.set_preview(Some(scene));
				studio.compositor.cut(&studio.collection).unwrap();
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
}
