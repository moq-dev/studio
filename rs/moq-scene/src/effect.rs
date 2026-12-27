//! The GPU passes that draw an item through its crop and filters.
//!
//! Per-pixel filters (color and chroma key) run in the shader that draws
//! the item, so an item without a blur or shadow costs one draw however many
//! it has. A blur or drop shadow needs the pixels around each one, so the
//! picture up to it is drawn into a raster first. A drop shadow blurs only the
//! picture's alpha, and as the last filter is drawn straight onto the target,
//! under the picture.
//!
//! A raster covers only what can still reach the canvas, at the target's own
//! texels, and never more than twice the target each way, so its memory is
//! bounded by the target rather than by the item, the filter, or the canvas a
//! thumbnail shrinks. A wide blur halves its raster until it is a few texels
//! across, so its cost is bounded too. Passes run in the order they are
//! recorded, so a raster nothing recorded later reads is drawn over within
//! the same render.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::{Arc, Weak};

use moq_video::render::{Conversion, Imported, Keepalive, Layout};

use crate::collection::{Canvas, Crop, Filter, Rect, Rgba, Shape};
use crate::compositor::FORMAT;

#[cfg(test)]
mod test;

const SHADER: &str = include_str!("effect.wgsl");

/// Per-pixel filters one draw runs; a longer run is split across rasters.
const OPS: usize = 8;

/// What rasters between passes hold: premultiplied, and fine enough that a
/// blur's faint tail does not band.
const RASTER: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// What a drop shadow's shape is blurred in: alpha alone, as fine as the
/// canvas it lands on.
const SHAPE: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

/// The widest blur, in texels, drawn without first halving its raster.
const SIGMA: f32 = 4.0;

/// At this three-sigma reach, f32 stops distinguishing adjacent canvas
/// pixels. Limit the radius before computing both the bounds and the kernel.
const MAX_RADIUS: f32 = (1u32 << f32::MANTISSA_DIGITS) as f32 / 3.0;

/// The most taps a blur takes each side of its center, each of two texels: all
/// of a [`SIGMA`] Gaussian's [`reach`].
const TAPS: usize = 6;

/// How far f32 rounding may leave a color matrix's output past 0 or 1 and
/// still count as within: a small fraction of an 8-bit level.
const ROUNDING: f32 = 1e-5;

/// Texture coordinates covering a whole texture.
const UNIT: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// Clip space covering a whole target, top-left then bottom-right.
const FULL: [f32; 4] = [-1.0, 1.0, 1.0, -1.0];

/// One per-pixel filter, as `effect.wgsl`'s `Op`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Op {
	kind: [u32; 4],
	params: [f32; 4],
	/// Column-major, as WGSL's `mat4x4`.
	matrix: [[f32; 4]; 4],
	offset: [f32; 4],
}

impl Op {
	const MATRIX: u32 = 0;
	const CHROMA_KEY: u32 = 1;
	const SHAPE: u32 = 2;

	/// `shape` cut over an item `width` by `height` canvas pixels, or `None`
	/// if it leaves the item as it is.
	fn shape(shape: &Shape, width: f32, height: f32) -> Option<Self> {
		if shape.is_square() {
			return None;
		}
		let color = shape.color.0.map(|channel| f32::from(channel) / 255.0);
		Some(Self {
			kind: [Self::SHAPE, 0, 0, 0],
			params: shape.corners,
			matrix: [[width, height, shape.border, 0.0], [0.0; 4], [0.0; 4], [0.0; 4]],
			offset: color,
		})
	}

	/// `rows` times straight RGBA, plus `offset`, clamped.
	fn matrix(rows: [[f32; 4]; 4], offset: [f32; 4]) -> Self {
		let mut matrix = [[0.0; 4]; 4];
		for (row, values) in rows.iter().enumerate() {
			for (column, value) in values.iter().enumerate() {
				matrix[column][row] = *value;
			}
		}
		Self {
			kind: [Self::MATRIX, 0, 0, 0],
			matrix,
			offset,
			..Default::default()
		}
	}

	/// A 3x3 color matrix, leaving alpha alone.
	fn color(rgb: [[f32; 3]; 3], offset: f32) -> Self {
		let row = |r: [f32; 3]| [r[0], r[1], r[2], 0.0];
		Self::matrix(
			[row(rgb[0]), row(rgb[1]), row(rgb[2]), [0.0, 0.0, 0.0, 1.0]],
			[offset, offset, offset, 0.0],
		)
	}

	/// Each color channel times `slope`, plus `intercept`.
	fn linear(slope: f32, intercept: f32) -> Self {
		Self::color([[slope, 0.0, 0.0], [0.0, slope, 0.0], [0.0, 0.0, slope]], intercept)
	}

	/// Whether it leaves every color as it is.
	fn is_identity(&self) -> bool {
		self.kind[0] == Self::MATRIX && self.matrix == IDENTITY && self.offset == [0.0; 4]
	}

	/// Whether it is a matrix whose clamp never clamps: no color takes any
	/// channel out of 0 to 1.
	fn is_bounded(&self) -> bool {
		self.kind[0] == Self::MATRIX
			&& (0..4).all(|row| {
				let sum = |keep: fn(f32, f32) -> f32| {
					let scales = self.matrix.iter().map(|column| keep(column[row], 0.0));
					self.offset[row] + scales.sum::<f32>()
				};
				sum(f32::min) >= -ROUNDING && sum(f32::max) <= 1.0 + ROUNDING
			})
	}

	/// The one matrix that does what this and then `next` do, or `None` if the
	/// clamp between them could matter.
	fn fold(&self, next: &Self) -> Option<Self> {
		if next.kind[0] != Self::MATRIX || !self.is_bounded() {
			return None;
		}
		let apply = |color: [f32; 4]| {
			let row = |row: usize| (0..4).map(|at| next.matrix[at][row] * color[at]).sum::<f32>();
			[row(0), row(1), row(2), row(3)]
		};
		let mut offset = apply(self.offset);
		for (channel, more) in offset.iter_mut().zip(next.offset) {
			*channel += more;
		}
		Some(Self {
			matrix: self.matrix.map(apply),
			offset,
			..*next
		})
	}

	/// The per-pixel filters that read nothing but the pixel, by the CSS Filter
	/// Effects spec's equivalents; `None` for every other filter.
	fn of(filter: &Filter) -> Option<Self> {
		Some(match *filter {
			Filter::Opacity { amount } => {
				let mut rows = IDENTITY;
				rows[3][3] = amount;
				Self::matrix(rows, [0.0; 4])
			}
			Filter::Brightness { amount } => Self::linear(amount, 0.0),
			Filter::Contrast { amount } => Self::linear(amount, 0.5 - 0.5 * amount),
			Filter::Invert { amount } => Self::linear(1.0 - 2.0 * amount, amount),
			Filter::Saturate { amount: s } => Self::color(
				[
					[0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s],
					[0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s],
					[0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s],
				],
				0.0,
			),
			Filter::Grayscale { amount } => {
				let a = 1.0 - amount;
				Self::color(
					[
						[0.2126 + 0.7874 * a, 0.7152 - 0.7152 * a, 0.0722 - 0.0722 * a],
						[0.2126 - 0.2126 * a, 0.7152 + 0.2848 * a, 0.0722 - 0.0722 * a],
						[0.2126 - 0.2126 * a, 0.7152 - 0.7152 * a, 0.0722 + 0.9278 * a],
					],
					0.0,
				)
			}
			Filter::Sepia { amount } => {
				let a = 1.0 - amount;
				Self::color(
					[
						[0.393 + 0.607 * a, 0.769 - 0.769 * a, 0.189 - 0.189 * a],
						[0.349 - 0.349 * a, 0.686 + 0.314 * a, 0.168 - 0.168 * a],
						[0.272 - 0.272 * a, 0.534 - 0.534 * a, 0.131 + 0.869 * a],
					],
					0.0,
				)
			}
			Filter::HueRotate { degrees } => {
				let (sin, cos) = degrees.to_radians().sin_cos();
				Self::color(
					[
						[
							0.213 + cos * 0.787 - sin * 0.213,
							0.715 - cos * 0.715 - sin * 0.715,
							0.072 - cos * 0.072 + sin * 0.928,
						],
						[
							0.213 - cos * 0.213 + sin * 0.143,
							0.715 + cos * 0.285 + sin * 0.140,
							0.072 - cos * 0.072 - sin * 0.283,
						],
						[
							0.213 - cos * 0.213 - sin * 0.787,
							0.715 - cos * 0.715 + sin * 0.715,
							0.072 + cos * 0.928 + sin * 0.072,
						],
					],
					0.0,
				)
			}
			Filter::ChromaKey {
				color,
				similarity,
				smoothness,
				spill,
			} => {
				let [r, g, b, _] = color.0.map(|channel| f32::from(channel) / 255.0);
				let cb = -0.1146 * r - 0.3854 * g + 0.5 * b;
				let cr = 0.5 * r - 0.4542 * g - 0.0458 * b;
				Self {
					kind: [Self::CHROMA_KEY, 0, 0, 0],
					params: [cb, cr, similarity, smoothness],
					offset: [spill, 0.0, 0.0, 0.0],
					..Default::default()
				}
			}
			Filter::Blur { .. } | Filter::DropShadow { .. } => return None,
		})
	}
}

const IDENTITY: [[f32; 4]; 4] = [
	[1.0, 0.0, 0.0, 0.0],
	[0.0, 1.0, 0.0, 0.0],
	[0.0, 0.0, 1.0, 0.0],
	[0.0, 0.0, 0.0, 1.0],
];

/// One draw's uniform before its ops, as `effect.wgsl`'s `Draw`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniform {
	rect: [f32; 4],
	input: [f32; 4],
	valid: [f32; 4],
	item: [f32; 4],
	count: [u32; 4],
	color: [f32; 4],
	blur: [f32; 4],
	taps: [[f32; 4]; TAPS],
	conversion: [f32; 16],
}

/// How much of the uniform buffer a draw binds: its uniform and the most ops.
/// One with fewer ops uploads only those, and binds what follows them unread.
const WINDOW: u64 = (size_of::<Uniform>() + OPS * size_of::<Op>()) as u64;

/// A Gaussian cut at its [`reach`], as the fewest bilinear taps that weigh each
/// texel exactly as it does.
#[derive(Clone, Copy, Debug, Default)]
struct Kernel {
	/// The center texel's weight.
	center: f32,
	/// How many of `taps` it has.
	count: usize,
	/// Each side's taps: how many texels away, and the weight.
	taps: [[f32; 4]; TAPS],
}

impl Kernel {
	/// One sample: a 2x2 average when halving a raster.
	const HALVE: Self = Self {
		center: 1.0,
		count: 0,
		taps: [[0.0; 4]; TAPS],
	};

	/// A Gaussian of `sigma` texels, at most [`SIGMA`].
	fn gaussian(sigma: f32) -> Self {
		debug_assert!(sigma <= SIGMA, "{sigma} texels is halved first");
		let last = reach(sigma) as u32;
		let spread = 2.0 * f64::from(sigma).powi(2);
		let weight = |away: u32| match away <= last {
			true => (-f64::from(away * away) / spread).exp(),
			false => 0.0,
		};
		let total = 1.0 + 2.0 * (1..=last).map(weight).sum::<f64>();
		let mut kernel = Self {
			center: (1.0 / total) as f32,
			..Default::default()
		};
		for near in (1..=last).step_by(2) {
			let far = weight(near + 1);
			let both = weight(near) + far;
			// Too narrow to reach its neighbors at all.
			if both == 0.0 {
				break;
			}
			// Between the two texels, nearer the heavier.
			let away = f64::from(near) + far / both;
			kernel.taps[kernel.count] = [away as f32, (both / total) as f32, 0.0, 0.0];
			kernel.count += 1;
		}
		kernel
	}
}

/// A region of the canvas, in canvas pixels: left, top, right, bottom.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
	x0: f32,
	y0: f32,
	x1: f32,
	y1: f32,
}

impl Area {
	fn of(rect: Rect) -> Self {
		Self {
			x0: rect.x,
			y0: rect.y,
			x1: rect.x + rect.width,
			y1: rect.y + rect.height,
		}
	}

	fn canvas(canvas: Canvas) -> Self {
		Self::of(Rect::fill(&canvas))
	}

	fn width(&self) -> f32 {
		self.x1 - self.x0
	}

	fn height(&self) -> f32 {
		self.y1 - self.y0
	}

	fn is_empty(&self) -> bool {
		!(self.x1 > self.x0 && self.y1 > self.y0)
	}

	fn grow(&self, x: f32, y: f32) -> Self {
		Self {
			x0: self.x0 - x,
			y0: self.y0 - y,
			x1: self.x1 + x,
			y1: self.y1 + y,
		}
	}

	fn shift(&self, x: f32, y: f32) -> Self {
		Self {
			x0: self.x0 + x,
			y0: self.y0 + y,
			x1: self.x1 + x,
			y1: self.y1 + y,
		}
	}

	fn intersect(&self, other: &Self) -> Self {
		Self {
			x0: self.x0.max(other.x0),
			y0: self.y0.max(other.y0),
			x1: self.x1.min(other.x1),
			y1: self.y1.min(other.y1),
		}
	}

	fn union(&self, other: &Self) -> Self {
		Self {
			x0: self.x0.min(other.x0),
			y0: self.y0.min(other.y0),
			x1: self.x1.max(other.x1),
			y1: self.y1.max(other.y1),
		}
	}

	/// What coordinates `uv`, given at this area's corners, are at `other`'s.
	fn map(&self, uv: [f32; 4], other: &Self) -> [f32; 4] {
		let u = |x: f32| uv[0] + (x - self.x0) / self.width() * (uv[2] - uv[0]);
		let v = |y: f32| uv[1] + (y - self.y0) / self.height() * (uv[3] - uv[1]);
		[u(other.x0), v(other.y0), u(other.x1), v(other.y1)]
	}
}

/// What a raster covers: whole texels of its target.
#[derive(Clone, Copy, Debug)]
struct Region {
	area: Area,
	/// How many texels it gets.
	size: (u32, u32),
}

/// A filter's place in the passes: per pixel, or reading around each pixel.
#[derive(Clone, Copy)]
enum Stage {
	Pixel(Op),
	Blur(f32),
	Shadow { x: f32, y: f32, blur: f32, color: Rgba },
}

impl Stage {
	/// `None` for a filter that leaves the picture as it is.
	fn of(filter: &Filter) -> Option<Self> {
		match *filter {
			Filter::Blur { radius } => (radius > 0.0).then_some(Self::Blur(radius.min(MAX_RADIUS))),
			Filter::DropShadow { x, y, blur, color } => (color.0[3] != 0).then_some(Self::Shadow {
				x,
				y,
				blur: blur.min(MAX_RADIUS),
				color,
			}),
			_ => Op::of(filter).filter(|op| !op.is_identity()).map(Self::Pixel),
		}
	}

	/// How far, in canvas pixels, an output pixel reads from.
	fn reach(&self) -> (f32, f32) {
		match *self {
			Self::Pixel(_) => (0.0, 0.0),
			Self::Blur(sigma) => (reach(sigma), reach(sigma)),
			Self::Shadow { x, y, blur, .. } => (x.abs() + reach(blur), y.abs() + reach(blur)),
		}
	}
}

/// Where a Gaussian of `sigma` is negligible: three standard deviations.
fn reach(sigma: f32) -> f32 {
	(3.0 * sigma).ceil()
}

/// Matches the selector in `fetch`. Only video ignores the alpha byte.
#[derive(Clone, Copy)]
#[repr(u32)]
enum Sampling {
	Premultiplied,
	Opaque,
	Nv12,
	I420,
}

/// A source's newest picture, bound to sample.
#[derive(Clone)]
pub(crate) struct Picture {
	view: wgpu::TextureView,
	bind: wgpu::BindGroup,
	sampling: Sampling,
	color: Option<moq_video::Color>,
	/// Keep producer storage while the layer can draw this picture again.
	keepalive: Option<Keepalive>,
	/// A second quad in normalized view coordinates, before crop.
	popup: Option<Arc<Input>>,
	/// Its width and height in pixels.
	size: (u32, u32),
}

impl Picture {
	/// Its width and height in pixels.
	pub fn size(&self) -> (u32, u32) {
		self.size
	}
}

/// What a draw samples: a picture covering `area` of the canvas, at texture
/// coordinates `uv` at its corners, reading nothing outside `valid`.
#[derive(Clone)]
struct Input {
	picture: Picture,
	area: Area,
	uv: [f32; 4],
	valid: [f32; 4],
	/// Keeps the pooled raster it is in from being drawn over.
	lease: Option<Lease>,
}

/// Held while a pass still to be recorded may read a raster.
type Lease = Arc<()>;

impl Input {
	/// Map the visible popup through exactly the view's crop and pose.
	fn popup(&self, bounds: &Area) -> Option<Self> {
		let popup = self.picture.popup.as_ref()?;
		let [x0, y0, x1, y1] = self.uv;
		let crop = Area { x0, y0, x1, y1 };
		if crop.is_empty() {
			return None;
		}
		let [x0, y0, x1, y1] = crop.map([self.area.x0, self.area.y0, self.area.x1, self.area.y1], &popup.area);
		let area = Area { x0, y0, x1, y1 };
		let visible = area.intersect(bounds);
		(!visible.is_empty()).then(|| Self {
			picture: popup.picture.clone(),
			area: visible,
			uv: area.map(popup.uv, &visible),
			valid: popup.valid,
			lease: popup.lease.clone(),
		})
	}
}

/// Per-pixel filters waiting to run when an input is sampled.
#[derive(Clone, Default)]
struct Segment {
	ops: Vec<Op>,
}

impl Segment {
	/// Run `op` last, folded into the one before where that changes nothing.
	/// `false` if there is no room for it.
	fn push(&mut self, op: Op) -> bool {
		let folded = self.ops.last().and_then(|last| last.fold(&op));
		if folded.is_some() {
			self.ops.pop();
		} else if self.ops.len() == OPS {
			return false;
		}
		self.ops.push(folded.unwrap_or(op));
		true
	}
}

/// A drop shadow: its blurred shape where it falls, and its color.
#[derive(Clone)]
struct Shadow {
	shape: Input,
	color: Rgba,
}

/// An item ready to draw onto a canvas-sized target: its last input, the
/// filters still to run, where on the canvas it can show, and the shadow under
/// it if that is its last filter.
#[derive(Clone)]
pub(crate) struct Prepared {
	shadow: Option<Shadow>,
	input: Input,
	segment: Segment,
	item: Area,
	bounds: Area,
}

/// A cross-frame cache entry can reuse a raster until the pool draws over
/// it. Only a pending draw may keep the pool from doing so.
pub(crate) struct Cached {
	prepared: Prepared,
	input: Option<Weak<()>>,
	shadow: Option<Weak<()>>,
}

impl Cached {
	pub fn new(mut prepared: Prepared) -> Self {
		let input = prepared.input.lease.take().as_ref().map(Arc::downgrade);
		let shadow = prepared
			.shadow
			.as_mut()
			.and_then(|shadow| shadow.shape.lease.take())
			.as_ref()
			.map(Arc::downgrade);
		Self {
			prepared,
			input,
			shadow,
		}
	}

	/// Drop obsolete texture bindings when the pool reuses or retires a raster.
	pub fn valid(&self) -> bool {
		self.input
			.iter()
			.chain(&self.shadow)
			.all(|lease| lease.strong_count() > 0)
	}

	/// Restore both leases or recompute the whole item.
	pub fn get(&self) -> Option<Prepared> {
		let mut prepared = self.prepared.clone();
		if let Some(input) = &self.input {
			prepared.input.lease = Some(input.upgrade()?);
		}
		if let Some(shadow) = &self.shadow {
			prepared.shadow.as_mut()?.shape.lease = Some(shadow.upgrade()?);
		}
		Some(prepared)
	}
}

/// Which shader a draw runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
	/// The input as it is.
	Blit,
	/// Per-pixel filters.
	Effect,
	/// The alpha per-pixel filters leave.
	Shape,
	/// A shape filled with a shadow's color.
	Shadow,
	/// One direction of a blur, or a halving.
	Blur,
}

impl Kind {
	/// Every shader and the formats it draws into.
	const ALL: [(Self, wgpu::TextureFormat); 9] = [
		(Self::Blit, FORMAT),
		(Self::Blit, RASTER),
		(Self::Effect, FORMAT),
		(Self::Effect, RASTER),
		(Self::Shape, SHAPE),
		(Self::Shadow, FORMAT),
		(Self::Shadow, RASTER),
		(Self::Blur, RASTER),
		(Self::Blur, SHAPE),
	];

	/// Its entry point in `effect.wgsl`.
	fn entry(self) -> &'static str {
		match self {
			Self::Blit => "fs_blit",
			Self::Effect => "fs_effect",
			Self::Shape => "fs_shape",
			Self::Shadow => "fs_shadow",
			Self::Blur => "fs_blur",
		}
	}

	/// How it lands on what is there. A blur or shape is alone in its raster.
	fn blend(self) -> Option<wgpu::BlendState> {
		match self {
			Self::Blit | Self::Effect | Self::Shadow => Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
			Self::Shape | Self::Blur => None,
		}
	}
}

struct Draw {
	kind: Kind,
	input: wgpu::BindGroup,
	keepalive: Option<Keepalive>,
	uniform: Uniform,
	ops: Vec<Op>,
}

impl Draw {
	/// `input` through `segment`, where it shows within `bounds`, onto what
	/// covers `onto`: `None` if none of it shows.
	fn new(input: &Input, segment: &Segment, item: &Area, onto: &Area, bounds: &Area) -> Option<Self> {
		let quad = input.area.intersect(bounds).intersect(onto);
		if quad.is_empty() {
			return None;
		}
		Some(Self {
			kind: match segment.ops.is_empty() {
				true => Kind::Blit,
				false => Kind::Effect,
			},
			input: input.picture.bind.clone(),
			keepalive: input.picture.keepalive.clone(),
			uniform: Uniform {
				rect: onto.map(FULL, &quad),
				input: input.area.map(input.uv, &quad),
				valid: input.valid,
				item: item.map(UNIT, &quad),
				count: [segment.ops.len() as u32, 0, input.picture.sampling as u32, 0],
				conversion: bytemuck::cast(input.picture.color.map(Conversion::new).unwrap_or_default().to_bytes()),
				..Default::default()
			},
			ops: segment.ops.clone(),
		})
	}

	/// `shadow` where it falls on what covers `onto`: `None` if none does.
	fn shadow(shadow: &Shadow, onto: &Area) -> Option<Self> {
		let shape = &shadow.shape;
		let mut draw = Self::new(shape, &Segment::default(), &shape.area, onto, onto)?;
		let [r, g, b, a] = shadow.color.0.map(|channel| f32::from(channel) / 255.0);
		draw.kind = Kind::Shadow;
		draw.uniform.color = [r * a, g * a, b * a, a];
		Some(draw)
	}
}

struct Pass {
	view: wgpu::TextureView,
	format: wgpu::TextureFormat,
	/// The texels drawn, from the top-left: all of a target, and the part of
	/// a pooled raster this use of it needs.
	size: (u32, u32),
	clear: wgpu::Color,
	draws: Vec<Draw>,
}

/// One render's passes: each target's after the rasters its items are
/// filtered through, and the targets in the order they are drawn, so an item
/// can show a target drawn before its own.
#[derive(Default)]
pub(crate) struct Frame {
	/// The passes of the targets finished, in order.
	done: Vec<Pass>,
	/// The rasters of the target drawn now.
	rasters: Vec<Pass>,
	/// The current target, drawn after its rasters.
	target: Option<Pass>,
	/// The canvas of the target drawn now, which items are prepared for.
	canvas: Canvas,
	/// The rasters the current target reads, which it is drawn after every
	/// raster of, so none of those may draw over them.
	leases: Vec<Lease>,
}

impl Frame {
	/// Start drawing `canvas` onto `target`, of any size, cleared to `clear`.
	pub fn target(&mut self, target: &Picture, canvas: Canvas, clear: wgpu::Color) {
		self.done.append(&mut self.rasters);
		self.done.extend(self.target.take());
		self.canvas = canvas;
		self.leases.clear();
		self.target = Some(Pass {
			view: target.view.clone(),
			format: FORMAT,
			size: target.size,
			clear,
			draws: Vec::new(),
		});
	}

	/// The target drawn now.
	fn current(&mut self) -> &mut Pass {
		self.target.as_mut().expect("a draw follows its target")
	}
}

/// A pooled texture, free to draw over while only the pool holds its lease.
struct Raster {
	format: wgpu::TextureFormat,
	picture: Picture,
	lease: Lease,
	/// Whether this render drew into it.
	used: bool,
	/// Clean frames since the raster was last used. A short grace period keeps
	/// scratch textures available across a source's cadence gap without making
	/// unused effects permanent.
	age: u8,
}

/// Keep an unused raster for half a second at the compositor's 60 Hz default.
/// This also covers the five clean ticks between a 24 fps source and a 120 Hz
/// compositor, with room for scheduling jitter.
const RASTER_IDLE_FRAMES: u8 = 30;

/// The side of the pooled texture that holds `texels`: up to an eighth of the
/// next power of two longer, 16 to 256 texels, so rasters of nearly the same
/// size share one and a layer resized by a texel keeps its own.
fn bucket(texels: u32) -> u32 {
	let step = (texels.next_power_of_two() / 8).clamp(16, 256);
	texels.next_multiple_of(step)
}

/// What an item draws, as [`Effects::prepare`] takes it.
pub(crate) struct Item<'a> {
	/// Its source's newest picture.
	pub picture: &'a Picture,
	/// Where on the canvas.
	pub rect: Rect,
	/// Its source's crop, then its own.
	pub crop: Crop,
	/// Its source's filters, then its own.
	pub filters: Vec<&'a Filter>,
	/// The outline it is cut to, before every filter.
	pub shape: Shape,
}

/// The GPU objects every effect draws with.
pub(crate) struct Effects {
	device: wgpu::Device,
	queue: wgpu::Queue,

	input_layout: wgpu::BindGroupLayout,
	uniform_layout: wgpu::BindGroupLayout,
	sampler: wgpu::Sampler,
	pipelines: HashMap<(Kind, wgpu::TextureFormat), wgpu::RenderPipeline>,

	uniforms: Uniforms,
	/// The longest side a texture can have.
	limit: u32,
	/// Every raster the last render or this one drew into.
	pool: Vec<Raster>,

	/// The render passes and texture copies the last submit ran, for the
	/// benchmarks.
	#[cfg(test)]
	pub(crate) ran: (usize, usize),
}

impl Effects {
	#[cfg(test)]
	pub(crate) fn raster_count(&self) -> usize {
		self.pool.len()
	}

	/// Effects drawn on `device`.
	pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
		let plane = |binding| wgpu::BindGroupLayoutEntry {
			binding,
			visibility: wgpu::ShaderStages::FRAGMENT,
			ty: wgpu::BindingType::Texture {
				sample_type: wgpu::TextureSampleType::Float { filterable: true },
				view_dimension: wgpu::TextureViewDimension::D2,
				multisampled: false,
			},
			count: None,
		};
		let input_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
			label: Some("moq-scene input"),
			entries: &[
				plane(0),
				plane(1),
				plane(2),
				wgpu::BindGroupLayoutEntry {
					binding: 3,
					visibility: wgpu::ShaderStages::FRAGMENT,
					ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
					count: None,
				},
			],
		});
		let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
			label: Some("moq-scene draw"),
			entries: &[wgpu::BindGroupLayoutEntry {
				binding: 0,
				visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
				ty: wgpu::BindingType::Buffer {
					ty: wgpu::BufferBindingType::Uniform,
					has_dynamic_offset: true,
					min_binding_size: NonZeroU64::new(WINDOW),
				},
				count: None,
			}],
		});
		let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
			label: Some("moq-scene"),
			bind_group_layouts: &[Some(&uniform_layout), Some(&input_layout)],
			immediate_size: 0,
		});
		let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
			label: Some("moq-scene"),
			source: wgpu::ShaderSource::Wgsl([Conversion::WGSL, SHADER].concat().into()),
		});
		let pipelines = Kind::ALL.map(|(kind, format)| {
			let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
				label: Some(kind.entry()),
				layout: Some(&layout),
				vertex: wgpu::VertexState {
					module: &shader,
					entry_point: Some("vs_main"),
					compilation_options: Default::default(),
					buffers: &[],
				},
				primitive: wgpu::PrimitiveState {
					topology: wgpu::PrimitiveTopology::TriangleStrip,
					..Default::default()
				},
				depth_stencil: None,
				multisample: Default::default(),
				fragment: Some(wgpu::FragmentState {
					module: &shader,
					entry_point: Some(kind.entry()),
					compilation_options: Default::default(),
					targets: &[Some(wgpu::ColorTargetState {
						format,
						blend: kind.blend(),
						write_mask: wgpu::ColorWrites::ALL,
					})],
				}),
				multiview_mask: None,
				cache: None,
			});
			((kind, format), pipeline)
		});
		let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
			label: Some("moq-scene"),
			mag_filter: wgpu::FilterMode::Linear,
			min_filter: wgpu::FilterMode::Linear,
			..Default::default()
		});

		let limits = device.limits();
		Self {
			pipelines: pipelines.into(),
			uniforms: Uniforms::new(device, &uniform_layout, limits.min_uniform_buffer_offset_alignment),
			limit: limits.max_texture_dimension_2d,
			device: device.clone(),
			queue: queue.clone(),
			input_layout,
			uniform_layout,
			sampler,
			pool: Vec::new(),
			#[cfg(test)]
			ran: (0, 0),
		}
	}

	/// `texture`, a source's picture or a canvas-sized target with
	/// premultiplied alpha, bound to sample.
	pub fn picture(&self, texture: &wgpu::Texture) -> Picture {
		let view = texture.create_view(&Default::default());
		Picture {
			bind: self.bind([&view; 3]),
			view,
			sampling: Sampling::Premultiplied,
			color: None,
			keepalive: None,
			popup: None,
			size: (texture.width(), texture.height()),
		}
	}

	/// The importer repeats the last view of a one- or two-plane frame.
	/// Only the bind group needs to retain the extra views.
	pub fn imported(&self, frame: Imported) -> Result<Picture, crate::Error> {
		let sampling = match (frame.layout, frame.color) {
			(Layout::Rgba, _) => Sampling::Opaque,
			(Layout::Nv12, Some(_)) => Sampling::Nv12,
			(Layout::I420, Some(_)) => Sampling::I420,
			other => return Err(crate::Error::Unsupported(format!("video layout and color {other:?}"))),
		};
		let bind = self.bind(frame.planes.each_ref());
		let [view, ..] = frame.planes;
		let texture = view.texture();
		Ok(Picture {
			size: (texture.width(), texture.height()),
			view,
			bind,
			sampling,
			color: frame.color,
			keepalive: frame.keepalive,
			popup: None,
		})
	}

	fn bind(&self, views: [&wgpu::TextureView; 3]) -> wgpu::BindGroup {
		let plane = |binding: u32| wgpu::BindGroupEntry {
			binding,
			resource: wgpu::BindingResource::TextureView(views[binding as usize]),
		};
		self.device.create_bind_group(&wgpu::BindGroupDescriptor {
			label: Some("moq-scene input"),
			layout: &self.input_layout,
			entries: &[
				plane(0),
				plane(1),
				plane(2),
				wgpu::BindGroupEntry {
					binding: 3,
					resource: wgpu::BindingResource::Sampler(&self.sampler),
				},
			],
		})
	}

	/// Bind a page's optional popup, reusing its cached texture binding when one
	/// is supplied. The popup's placement may still change between frames.
	pub fn page_from_with_popup(
		&self,
		mut picture: Picture,
		texture: &wgpu::Texture,
		popup: Option<&crate::source::Popup>,
		popup_picture: Option<&Picture>,
	) -> Picture {
		if let Some(popup) = popup {
			let rect = |origin: wgpu::Origin3d, texture: &wgpu::Texture| {
				let (w, h) = (texture.width() as f32, texture.height() as f32);
				Area {
					x0: origin.x as f32 / w,
					y0: origin.y as f32 / h,
					x1: (origin.x + popup.size.width) as f32 / w,
					y1: (origin.y + popup.size.height) as f32 / h,
				}
			};
			let source = rect(popup.from, &popup.texture);
			let uv = [source.x0, source.y0, source.x1, source.y1];
			picture.popup = Some(Arc::new(Input {
				picture: popup_picture.cloned().unwrap_or_else(|| self.picture(&popup.texture)),
				area: rect(popup.to, texture),
				uv,
				valid: uv,
				lease: None,
			}));
		}
		picture
	}

	/// Start a render's passes.
	pub fn frame(&mut self) -> Frame {
		// Do not reclaim a raster before this frame gets a chance to reuse it.
		// A source may deliver its next picture on this tick after a clean cache
		// hit on the preceding one.
		for raster in &mut self.pool {
			raster.used = false;
		}
		Frame::default()
	}

	/// Run `frame`'s passes.
	pub fn submit(&mut self, frame: Frame) -> (wgpu::SubmissionIndex, Vec<Keepalive>) {
		let Frame {
			mut done,
			rasters,
			target,
			..
		} = frame;
		done.extend(rasters.into_iter().chain(target));
		let commands = done;
		#[cfg(test)]
		{
			self.ran = (commands.len(), 0);
		}
		let draws = commands.iter().flat_map(|pass| &pass.draws);
		self.uniforms
			.upload(&self.device, &self.queue, &self.uniform_layout, draws);

		let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
			label: Some("moq-scene"),
		});
		let mut offset = 0;
		for Pass {
			view,
			format,
			size,
			clear,
			draws,
		} in &commands
		{
			let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
				label: Some("moq-scene"),
				color_attachments: &[Some(wgpu::RenderPassColorAttachment {
					view,
					depth_slice: None,
					resolve_target: None,
					ops: wgpu::Operations {
						load: wgpu::LoadOp::Clear(*clear),
						store: wgpu::StoreOp::Store,
					},
				})],
				depth_stencil_attachment: None,
				timestamp_writes: None,
				occlusion_query_set: None,
				multiview_mask: None,
			});
			pass.set_viewport(0.0, 0.0, size.0 as f32, size.1 as f32, 0.0, 1.0);
			for draw in draws {
				pass.set_pipeline(&self.pipelines[&(draw.kind, *format)]);
				pass.set_bind_group(0, &self.uniforms.bind, &[offset]);
				pass.set_bind_group(1, &draw.input, &[]);
				pass.draw(0..4, 0..1);
				offset += self.uniforms.stride(draw) as u32;
			}
		}
		let submission = self.queue.submit([encoder.finish()]);
		// Keep unused scratch textures through ordinary source cadence gaps.
		self.pool.retain_mut(|raster| {
			if raster.used || Arc::strong_count(&raster.lease) > 1 {
				raster.age = 0;
				true
			} else {
				raster.age = raster.age.saturating_add(1);
				raster.age < RASTER_IDLE_FRAMES
			}
		});
		// Include draws into rasters, even when the final pass reads only
		// the finished effect. Cached targets that didn't draw hold no lease here.
		let keepalives = commands
			.into_iter()
			.flat_map(|pass| pass.draws)
			.filter_map(|draw| draw.keepalive)
			.collect();
		(submission, keepalives)
	}

	/// `item` through its crop and filters, ready to draw onto targets: `None`
	/// if nothing of it reaches the canvas.
	pub fn prepare(&mut self, frame: &mut Frame, item: Item<'_>) -> Option<Prepared> {
		let area = Area::of(item.rect);
		let canvas = Area::canvas(frame.canvas);
		if area.is_empty() {
			return None;
		}
		let crop = [
			item.crop.left,
			item.crop.top,
			1.0 - item.crop.right,
			1.0 - item.crop.bottom,
		];
		let mut input = Input {
			picture: item.picture.clone(),
			area,
			uv: crop,
			valid: crop,
			lease: None,
		};

		let stages: Vec<Stage> = item.filters.iter().filter_map(|filter| Stage::of(filter)).collect();
		// How far past the canvas each stage's input must reach, for the stages
		// from it on.
		let mut margins = vec![(0.0, 0.0); stages.len() + 1];
		for (index, stage) in stages.iter().enumerate().rev() {
			let (x, y) = stage.reach();
			margins[index] = (margins[index + 1].0 + x, margins[index + 1].1 + y);
		}
		let clip = |index: usize| canvas.grow(margins[index].0, margins[index].1);

		// A filter or shaped border must see the two quads as one
		// image. Group them in a pooled effect raster only in that case.
		if input.picture.popup.is_some() && (!stages.is_empty() || !item.shape.is_square()) {
			let region = self.region(frame, &area.intersect(&clip(0)))?;
			let popup = input.popup(&region.area);
			let draws = [Some(&input), popup.as_ref()].into_iter().flatten();
			let draws = draws.filter_map(|input| Draw::new(input, &Segment::default(), &area, &region.area, &area));
			let draws = draws.collect();
			input = self.raster(frame, RASTER, region, draws);
		}
		let mut bounds = area;
		let mut segment = Segment::default();
		// First, so a filter such as a shadow sees the shape.
		segment.ops.extend(Op::shape(&item.shape, area.width(), area.height()));
		let mut shadow = None;
		for (index, stage) in stages.iter().enumerate() {
			// What this stage reads that can still reach the canvas.
			let seen = bounds.intersect(&clip(index));
			if seen.is_empty() {
				return None;
			}
			match *stage {
				Stage::Pixel(op) => {
					if !segment.push(op) {
						let region = self.region(frame, &seen)?;
						let draw = Draw::new(&input, &segment, &area, &region.area, &bounds);
						input = self.raster(frame, RASTER, region, draw.into_iter().collect());
						segment = Segment { ops: vec![op] };
					}
				}
				Stage::Blur(sigma) => {
					let spread = reach(sigma);
					let region = self.region(frame, &bounds.grow(spread, spread).intersect(&clip(index)))?;
					let draw = Draw::new(&input, &segment, &area, &region.area, &bounds)?;
					input = self.blur(frame, RASTER, region, draw, sigma);
					segment = Segment::default();
					bounds = region.area;
				}
				Stage::Shadow { x, y, blur, color } => {
					let spread = reach(blur);
					let region = self.region(frame, &bounds.grow(spread, spread).intersect(&clip(index)))?;
					let mut draw = Draw::new(&input, &segment, &area, &region.area, &bounds)?;
					draw.kind = Kind::Shape;
					let mut shape = self.blur(frame, SHAPE, region, draw, blur);
					shape.area = shape.area.shift(x, y);
					let cast = Shadow { shape, color };
					if index + 1 == stages.len() {
						shadow = Some(cast);
						break;
					}
					// A later filter sees the picture and its shadow as one.
					let both = bounds.union(&cast.shape.area).intersect(&clip(index + 1));
					let region = self.region(frame, &both)?;
					let draws = [
						Draw::shadow(&cast, &region.area),
						Draw::new(&input, &segment, &area, &region.area, &bounds),
					];
					input = self.raster(frame, RASTER, region, draws.into_iter().flatten().collect());
					segment = Segment::default();
					bounds = region.area;
				}
			}
		}

		let falls = shadow.as_ref().map(|shadow| shadow.shape.area.intersect(&canvas));
		if bounds.intersect(&canvas).is_empty() && falls.is_none_or(|falls| falls.is_empty()) {
			return None;
		}
		Some(Prepared {
			shadow,
			input,
			segment,
			item: area,
			bounds,
		})
	}

	/// A whole canvas-sized `picture` stretched over `at`, showing only within
	/// `within`, at `opacity`, to draw over another: `None` if none of it
	/// shows on the canvas.
	pub fn place(&self, frame: &Frame, picture: &Picture, at: Rect, within: Rect, opacity: f32) -> Option<Prepared> {
		let area = Area::of(at);
		let bounds = area.intersect(&Area::of(within)).intersect(&Area::canvas(frame.canvas));
		if bounds.is_empty() || opacity <= 0.0 {
			return None;
		}
		let mut segment = Segment::default();
		if opacity < 1.0 {
			segment.push(Op::of(&Filter::Opacity { amount: opacity }).expect("per pixel"));
		}
		Some(Prepared {
			shadow: None,
			input: Input {
				picture: picture.clone(),
				area,
				uv: UNIT,
				valid: UNIT,
				lease: None,
			},
			segment,
			item: area,
			bounds,
		})
	}

	/// Draw `prepared` onto the target `frame` last started.
	pub fn draw(&self, frame: &mut Frame, prepared: &Prepared) {
		let Prepared {
			shadow,
			input,
			segment,
			item,
			bounds,
		} = prepared;
		let canvas = Area::canvas(frame.canvas);
		let popup = input.popup(&bounds.intersect(&canvas));
		let draws = [
			shadow.as_ref().and_then(|shadow| Draw::shadow(shadow, &canvas)),
			Draw::new(input, segment, item, &canvas, bounds),
			popup.and_then(|popup| Draw::new(&popup, &Segment::default(), item, &canvas, bounds)),
		];
		frame.current().draws.extend(draws.into_iter().flatten());
		let shape = shadow.as_ref().map(|shadow| &shadow.shape);
		let leases = shape.into_iter().chain([input]).filter_map(|input| input.lease.clone());
		frame.leases.extend(leases);
	}

	/// The whole texels of `frame`'s target covering `area`, or `None` if it is
	/// empty: fewer, larger ones where that is more than twice the target or
	/// the device allows either way.
	fn region(&self, frame: &Frame, area: &Area) -> Option<Region> {
		if area.is_empty() {
			return None;
		}
		let size = frame.target.as_ref().expect("a raster is drawn for a target").size;
		// From `low` to `high` in texels, then back in canvas pixels.
		let axis = |low: f32, high: f32, texels: u32, pixels: u32| {
			let (texels, pixels) = (f64::from(texels), f64::from(pixels));
			// Multiplied first, so the canvas's edges are exactly the target's.
			let first = (f64::from(low) * texels / pixels).floor();
			let last = (f64::from(high) * texels / pixels).ceil();
			let back = |texel: f64| (texel * pixels / texels) as f32;
			(last - first, back(first), back(last))
		};
		let (width, x0, x1) = axis(area.x0, area.x1, size.0, frame.canvas.width);
		let (height, y0, y1) = axis(area.y0, area.y1, size.1, frame.canvas.height);
		let most = |side: u32| f64::from((side * 2).min(self.limit));
		let scale = 1f64.min(most(size.0) / width).min(most(size.1) / height);
		let texels = |length: f64| ((length * scale).ceil() as u32).max(1);
		Some(Region {
			area: Area { x0, y0, x1, y1 },
			size: (texels(width), texels(height)),
		})
	}

	/// A raster of `format` covering `region`, transparent but for `draws`.
	fn raster(&mut self, frame: &mut Frame, format: wgpu::TextureFormat, region: Region, draws: Vec<Draw>) -> Input {
		let (picture, lease) = self.acquire(format, region.size);
		frame.rasters.push(Pass {
			view: picture.view.clone(),
			format,
			size: region.size,
			clear: wgpu::Color::TRANSPARENT,
			draws,
		});
		let share = |texels: u32, side: u32| texels as f32 / side as f32;
		let uv = [
			0.0,
			0.0,
			share(region.size.0, picture.size.0),
			share(region.size.1, picture.size.1),
		];
		Input {
			picture,
			area: region.area,
			uv,
			valid: uv,
			lease: Some(lease),
		}
	}

	/// `draw` in a raster of `format` covering `region`, blurred by `sigma`
	/// canvas pixels.
	fn blur(
		&mut self,
		frame: &mut Frame,
		format: wgpu::TextureFormat,
		region: Region,
		draw: Draw,
		sigma: f32,
	) -> Input {
		let Region { area, mut size } = region;
		let mut current = self.raster(frame, format, region, vec![draw]);
		if sigma == 0.0 {
			return current;
		}
		let texels = |size: (u32, u32)| (size.0 as f32 / area.width(), size.1 as f32 / area.height());
		// Halve until the blur is a few texels wide; each texel of a halving
		// averages four, so nothing aliases.
		while sigma * texels(size).0.max(texels(size).1) > SIGMA && (size.0 > 1 || size.1 > 1) {
			size = (size.0.div_ceil(2), size.1.div_ceil(2));
			current = self.pass(frame, format, &current, size, (0.0, 0.0), &Kernel::HALVE);
		}
		let (x, y) = texels(size);
		current = self.pass(frame, format, &current, size, (1.0, 0.0), &Kernel::gaussian(sigma * x));
		self.pass(frame, format, &current, size, (0.0, 1.0), &Kernel::gaussian(sigma * y))
	}

	/// All of a raster `input` through `kernel` along `axis`, in a new raster
	/// of `size`.
	fn pass(
		&mut self,
		frame: &mut Frame,
		format: wgpu::TextureFormat,
		input: &Input,
		size: (u32, u32),
		axis: (f32, f32),
		kernel: &Kernel,
	) -> Input {
		let area = input.area;
		let (width, height) = input.picture.size;
		let draw = Draw {
			kind: Kind::Blur,
			input: input.picture.bind.clone(),
			keepalive: input.picture.keepalive.clone(),
			uniform: Uniform {
				rect: FULL,
				input: input.uv,
				valid: input.valid,
				count: [0, kernel.count as u32, 0, 0],
				blur: [axis.0 / width as f32, axis.1 / height as f32, kernel.center, 0.0],
				taps: kernel.taps,
				..Default::default()
			},
			ops: Vec::new(),
		};
		self.raster(frame, format, Region { area, size }, vec![draw])
	}

	/// A raster of `format` holding `size` texels, reusing one that no pass
	/// recorded from here on reads.
	fn acquire(&mut self, format: wgpu::TextureFormat, size: (u32, u32)) -> (Picture, Lease) {
		let size = (bucket(size.0).min(self.limit), bucket(size.1).min(self.limit));
		let matches = |raster: &Raster| raster.format == format && raster.picture.size == size;
		// Prefer scratch textures that no cached Prepared entry can observe.
		// A cached raster is safe to overwrite as a last resort because
		// `Arc::make_mut` below invalidates its weak lease and the compositor
		// will rebuild that entry.
		let free = self
			.pool
			.iter()
			.position(|raster| {
				matches(raster) && Arc::strong_count(&raster.lease) == 1 && Arc::weak_count(&raster.lease) == 0
			})
			.or_else(|| {
				self.pool
					.iter()
					.position(|raster| matches(raster) && Arc::strong_count(&raster.lease) == 1)
			});
		let index = free.unwrap_or_else(|| {
			let texture = self.device.create_texture(&wgpu::TextureDescriptor {
				label: Some("moq-scene raster"),
				size: wgpu::Extent3d {
					width: size.0,
					height: size.1,
					depth_or_array_layers: 1,
				},
				mip_level_count: 1,
				sample_count: 1,
				dimension: wgpu::TextureDimension::D2,
				format,
				usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
				view_formats: &[],
			});
			self.pool.push(Raster {
				format,
				picture: self.picture(&texture),
				lease: Lease::default(),
				used: false,
				age: 0,
			});
			self.pool.len() - 1
		});
		let raster = &mut self.pool[index];
		// The pool is the sole owner. Detach weak cache entries before
		// overwriting the pixels they describe.
		Arc::make_mut(&mut raster.lease);
		raster.used = true;
		(raster.picture.clone(), raster.lease.clone())
	}
}

/// A growable uniform buffer holding every draw of a render, each [`WINDOW`]
/// bound over its own uniform and ops.
struct Uniforms {
	buffer: wgpu::Buffer,
	bind: wgpu::BindGroup,
	/// What each draw's offset is a multiple of.
	alignment: u32,
	/// What the last render uploaded, whose memory the next reuses.
	bytes: Vec<u8>,
}

impl Uniforms {
	fn new(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, alignment: u32) -> Self {
		let (buffer, bind) = Self::buffer(device, layout, 1 << 14);
		Self {
			buffer,
			bind,
			alignment,
			bytes: Vec::new(),
		}
	}

	fn buffer(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, size: u64) -> (wgpu::Buffer, wgpu::BindGroup) {
		let buffer = device.create_buffer(&wgpu::BufferDescriptor {
			label: Some("moq-scene draws"),
			size,
			usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
			mapped_at_creation: false,
		});
		let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
			label: Some("moq-scene draws"),
			layout,
			entries: &[wgpu::BindGroupEntry {
				binding: 0,
				resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
					buffer: &buffer,
					offset: 0,
					size: NonZeroU64::new(WINDOW),
				}),
			}],
		});
		(buffer, bind)
	}

	/// The bytes from `draw`'s offset to the next draw's.
	fn stride(&self, draw: &Draw) -> usize {
		(size_of::<Uniform>() + size_of_val(draw.ops.as_slice())).next_multiple_of(self.alignment as usize)
	}

	/// Upload `draws` one [`stride`](Self::stride) after another, doubling a
	/// buffer they outgrow so a growing scene reallocates rarely.
	fn upload<'a>(
		&mut self,
		device: &wgpu::Device,
		queue: &wgpu::Queue,
		layout: &wgpu::BindGroupLayout,
		draws: impl Iterator<Item = &'a Draw>,
	) {
		self.bytes.clear();
		for draw in draws {
			let end = self.bytes.len() + self.stride(draw);
			self.bytes.extend_from_slice(bytemuck::bytes_of(&draw.uniform));
			self.bytes.extend_from_slice(bytemuck::cast_slice(&draw.ops));
			self.bytes.resize(end, 0);
		}
		if self.bytes.is_empty() {
			return;
		}
		// The last draw binds a whole window too.
		let size = self.bytes.len() as u64 + WINDOW;
		if size > self.buffer.size() {
			(self.buffer, self.bind) = Self::buffer(device, layout, size.next_power_of_two());
		}
		queue.write_buffer(&self.buffer, 0, &self.bytes);
	}
}
