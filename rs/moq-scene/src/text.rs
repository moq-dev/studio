//! Text sources: titles, lower thirds, and other plain text, set in one
//! bundled face and drawn once on the CPU, whenever the source is edited.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::LazyLock;

use fontdue::{Font, FontSettings};
use icu_normalizer::ComposingNormalizerBorrowed;
use serde::{Deserialize, Serialize};

use crate::Error;
use crate::collection::Rgba;

/// Noto Sans SemiBold, cut down to Latin, Greek, and Cyrillic by
/// `sh/scene-font.sh`, under the SIL Open Font License beside it.
static FACE: &[u8] = include_bytes!("../assets/NotoSans-SemiBold.ttf");

static FONT: LazyLock<Font> = LazyLock::new(|| {
	let settings = FontSettings {
		// Curves smooth at a title's size; larger text still looks round.
		scale: 160.0,
		load_substitutions: false,
		..FontSettings::default()
	};
	Font::from_bytes(FACE, settings).expect("the bundled face parses")
});

const NFC: ComposingNormalizerBorrowed = ComposingNormalizerBorrowed::new_nfc();

/// The longest a text's side may be.
const MAX_SIDE: u32 = 4096;

/// One glyph per pixel of the longest possible line, even when combining
/// marks have no advance. A glyph can have up to four canonical decomposed
/// scalars (Unicode Normalization, UAX #15). Allow CRLF for each line too.
const MAX_GLYPHS: usize = MAX_SIDE as usize;
const MAX_BYTES: usize = 4 * 4 * MAX_GLYPHS + 2 * MAX_SIDE as usize;

/// What a [`Source::Text`](crate::Source::Text) shows: lines of text in the
/// bundled face, over a box of its own if it has a background. Its picture is
/// exactly as large as the text and its padding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawText")]
pub struct Text {
	/// The text, its line breaks kept and never wrapped. The bundled face
	/// covers Latin, Greek, and Cyrillic.
	pub(crate) text: String,
	/// The font size in pixels.
	#[serde(default = "size")]
	pub(crate) size: u32,
	/// The text's color, white unless set.
	#[serde(default = "color")]
	pub(crate) color: Rgba,
	/// The box behind the text, or `None` for the text alone.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) background: Option<Rgba>,
	/// Room around the text on every side, in pixels.
	#[serde(default, skip_serializing_if = "is_zero")]
	pub(crate) padding: u32,
	/// How round the box's corners are, in pixels: at most half its shorter
	/// side shows.
	#[serde(default, skip_serializing_if = "is_zero")]
	pub(crate) radius: u32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawText {
	text: String,
	#[serde(default = "size")]
	size: u32,
	#[serde(default = "color")]
	color: Rgba,
	#[serde(default)]
	background: Option<Rgba>,
	#[serde(default)]
	padding: u32,
	#[serde(default)]
	radius: u32,
}

fn size() -> u32 {
	48
}

fn color() -> Rgba {
	Rgba([255; 4])
}

fn is_zero(value: &u32) -> bool {
	*value == 0
}

/// Where the glyphs of a [`Text`] go in its picture.
struct Layout {
	width: u32,
	height: u32,
	/// Each glyph with its origin: the pen's x, and its line's baseline.
	glyphs: Vec<(char, f32, f32)>,
}

impl Text {
	/// Try to construct text and validate its glyphs and bounds.
	pub fn new(text: impl Into<String>) -> Result<Self, Error> {
		let text = Self {
			text: text.into(),
			size: size(),
			color: color(),
			background: None,
			padding: 0,
			radius: 0,
		};
		text.layout()?;
		Ok(text)
	}

	/// Replace the words while preserving a valid layout.
	pub fn set_text(&mut self, text: impl Into<String>) -> Result<(), Error> {
		self.update(|value| value.text = text.into())
	}

	/// Set the font size while preserving a valid layout.
	pub fn set_size(&mut self, size: u32) -> Result<(), Error> {
		self.update(|value| value.size = size)
	}

	/// Set the text color.
	pub fn set_color(&mut self, color: Rgba) {
		self.color = color;
	}

	/// Set or clear the background color.
	pub fn set_background(&mut self, background: Option<Rgba>) {
		self.background = background;
	}

	/// Set padding while preserving a valid layout.
	pub fn set_padding(&mut self, padding: u32) -> Result<(), Error> {
		self.update(|value| value.padding = padding)
	}

	/// Set the box corner radius.
	pub fn set_radius(&mut self, radius: u32) {
		self.radius = radius;
	}

	fn update(&mut self, change: impl FnOnce(&mut Self)) -> Result<(), Error> {
		let before = self.clone();
		change(self);
		if let Err(err) = self.layout() {
			*self = before;
			return Err(err);
		}
		Ok(())
	}

	/// The text's words.
	pub fn text(&self) -> &str {
		&self.text
	}

	/// The font size in pixels.
	pub const fn size(&self) -> u32 {
		self.size
	}

	/// The text color.
	pub const fn color(&self) -> Rgba {
		self.color
	}

	/// The optional box color.
	pub const fn background(&self) -> Option<Rgba> {
		self.background
	}

	/// The padding around the text.
	pub const fn padding(&self) -> u32 {
		self.padding
	}

	/// The box corner radius.
	pub const fn radius(&self) -> u32 {
		self.radius
	}

	/// The size of its picture in pixels. Text is validated on construction and
	/// deserialization, so this cannot fail.
	pub fn bounds(&self) -> (NonZeroU32, NonZeroU32) {
		let layout = self.layout().expect("validated text layout");
		(
			NonZeroU32::new(layout.width).expect("text width is non-zero"),
			NonZeroU32::new(layout.height).expect("text height is non-zero"),
		)
	}

	fn layout(&self) -> Result<Layout, Error> {
		if self.size == 0 {
			return Err(Error::Text("its font size is 0 pixels".into()));
		}
		let too_large = || {
			Error::Text(format!(
				"it is over {MAX_SIDE} pixels on a side; use a smaller font, less padding, or fewer words"
			))
		};
		// Checked on their own first, so no sum below can lose precision.
		if self.size > MAX_SIDE || self.padding > MAX_SIDE {
			return Err(too_large());
		}
		// Bound even a single run of marks that NFC must buffer and reorder
		// before it can yield the first character.
		let too_long = || {
			Error::Text(format!(
				"use at most {MAX_GLYPHS} glyphs within {MAX_SIDE} pixels per side"
			))
		};
		if self.text.len() > MAX_BYTES {
			return Err(too_long());
		}
		let px = self.size as f32;
		let line = FONT.horizontal_line_metrics(px).expect("the face is horizontal");

		// Overlaid marks can cost many more bitmap samples than the picture
		// holds. Budget one full-size coverage mask, including repeated blits.
		let mut samples = (MAX_SIDE * MAX_SIDE) as usize;
		let mut glyphs = Vec::new();
		let padding = self.padding as f32;
		let side = |inner: f32| {
			let side = inner.ceil().max(1.0) + 2.0 * padding;
			(side <= MAX_SIDE as f32).then_some(side as u32).ok_or_else(too_large)
		};
		// How far the ink and advances of any line reach from its start.
		let (mut left, mut right) = (0.0f32, 0.0f32);
		let mut height = 0;
		for (lines, text) in self.text.split('\n').enumerate() {
			height = side((lines + 1) as f32 * line.new_line_size)?;
			let baseline = line.ascent + lines as f32 * line.new_line_size;
			let mut pen = 0.0;
			// Composed, since nothing here places an accent on its letter.
			let text = text.strip_suffix('\r').unwrap_or(text);
			for character in NFC.normalize_iter(text.chars()) {
				if glyphs.len() == MAX_GLYPHS {
					return Err(too_long());
				}
				// A tab, or any other space, is a word's.
				let character = if character.is_whitespace() { ' ' } else { character };
				if character.is_control() {
					return Err(Error::Text(format!(
						"it contains the control character `{}`",
						character.escape_debug()
					)));
				}
				if !FONT.has_glyph(character) {
					return Err(Error::Text(format!(
						"the bundled font has no `{}`, only Latin, Greek, and Cyrillic; \
						 show it with a different text source instead",
						character.escape_debug()
					)));
				}
				let metrics = FONT.metrics(character, px);
				samples = samples.checked_sub(metrics.width * metrics.height).ok_or_else(|| {
					Error::Text("its glyphs cover too many pixels; use a smaller font or fewer accents".into())
				})?;
				glyphs.push((character, pen, baseline));
				left = left.min(pen + metrics.bounds.xmin);
				pen += metrics.advance_width;
				right = right
					.max(pen)
					.max(pen - metrics.advance_width + metrics.bounds.xmin + metrics.bounds.width);
				side(right - left.floor())?;
			}
		}

		let left = left.floor();
		let width = side(right - left)?;
		for (_, x, y) in &mut glyphs {
			*x += padding - left;
			*y += padding;
		}
		Ok(Layout { width, height, glyphs })
	}

	/// Its picture, tightly packed RGBA with straight alpha.
	pub(crate) fn draw(&self) -> Result<(moq_video::Size, Vec<u8>), Error> {
		let Layout { width, height, glyphs } = self.layout()?;
		let (wide, tall) = (width as usize, height as usize);

		// How much of each pixel the text covers. Glyphs that touch, such as
		// an accent on its letter, cover it once.
		let mut ink = vec![0u8; wide * tall];
		let mut rasterized = HashMap::new();
		for (character, x, y) in glyphs {
			let (metrics, bitmap) = rasterized
				.entry(character)
				.or_insert_with(|| FONT.rasterize(character, self.size as f32));
			let x = x.round() as i32 + metrics.xmin;
			let y = y.round() as i32 - metrics.ymin - metrics.height as i32;
			for (row, coverage) in bitmap.chunks_exact(metrics.width.max(1)).enumerate() {
				let Some(row) = usize::try_from(y + row as i32).ok().filter(|row| *row < tall) else {
					continue;
				};
				for (column, coverage) in coverage.iter().enumerate() {
					if let Some(column) = usize::try_from(x + column as i32).ok().filter(|column| *column < wide) {
						let ink = &mut ink[row * wide + column];
						*ink = (*ink).max(*coverage);
					}
				}
			}
		}

		let background = self.background.unwrap_or(Rgba([0; 4]));
		let radius = (self.radius as f32).min(width.min(height) as f32 / 2.0);
		let mut pixels = Vec::with_capacity(ink.len() * 4);
		for (at, ink) in ink.into_iter().enumerate() {
			let filled = if self.background.is_some() && radius > 0.0 {
				inside(at % wide, at / wide, width, height, radius)
			} else {
				1.0
			};
			pixels.extend(over(self.color, f32::from(ink) / 255.0, background, filled));
		}
		Ok((moq_video::Size::new(width, height), pixels))
	}
}

impl TryFrom<RawText> for Text {
	type Error = String;

	fn try_from(raw: RawText) -> Result<Self, Self::Error> {
		let text = Self {
			text: raw.text,
			size: raw.size,
			color: raw.color,
			background: raw.background,
			padding: raw.padding,
			radius: raw.radius,
		};
		text.layout().map_err(|err| match err {
			Error::Text(reason) => reason,
			other => other.to_string(),
		})?;
		Ok(text)
	}
}

/// How much of the pixel at `x`, `y` a box filling `width` by `height` covers,
/// its corners rounded by `radius`.
fn inside(x: usize, y: usize, width: u32, height: u32, radius: f32) -> f32 {
	// How far the pixel's middle is past the middle of its nearest corner's
	// circle, along each side.
	let past = |at: usize, side: u32| {
		let middle = side as f32 / 2.0;
		(at as f32 + 0.5 - middle).abs() - (middle - radius)
	};
	let (across, down) = (past(x, width), past(y, height));
	// Beyond the box's edge if positive, and within it if negative.
	let edge = across.max(0.0).hypot(down.max(0.0)) + across.max(down).min(0.0) - radius;
	(0.5 - edge).clamp(0.0, 1.0)
}

/// `top` covering `ink` of a pixel over `bottom` covering `fill` of it, as
/// straight alpha.
fn over(top: Rgba, ink: f32, bottom: Rgba, fill: f32) -> [u8; 4] {
	let top_alpha = f32::from(top.0[3]) / 255.0 * ink;
	let bottom_alpha = f32::from(bottom.0[3]) / 255.0 * fill * (1.0 - top_alpha);
	let alpha = top_alpha + bottom_alpha;
	if alpha == 0.0 {
		return [0; 4];
	}
	let mix = |channel: usize| {
		let sum = f32::from(top.0[channel]) * top_alpha + f32::from(bottom.0[channel]) * bottom_alpha;
		(sum / alpha).round() as u8
	};
	[mix(0), mix(1), mix(2), (alpha * 255.0).round() as u8]
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod property;
