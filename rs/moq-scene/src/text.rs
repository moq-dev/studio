//! Text sources: titles, lower thirds, and other plain text, set in one
//! bundled face and drawn once on the CPU, whenever the source is edited.

use std::collections::HashMap;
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

/// The longest a text's side may be, as a page's.
const MAX_SIDE: u32 = crate::browser::MAX_SIDE;

/// One glyph per pixel of the longest possible line, even when combining
/// marks have no advance. A glyph can have up to four canonical decomposed
/// scalars (Unicode Normalization, UAX #15). Allow CRLF for each line too.
const MAX_GLYPHS: usize = MAX_SIDE as usize;
const MAX_BYTES: usize = 4 * 4 * MAX_GLYPHS + 2 * MAX_SIDE as usize;

/// What a [`Source::Text`](crate::Source::Text) shows: lines of text in the
/// bundled face, over a box of its own if it has a background. Its picture is
/// exactly as large as the text and its padding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Text {
	/// The text, its line breaks kept and never wrapped. The bundled face
	/// covers Latin, Greek, and Cyrillic.
	pub text: String,
	/// The font size in pixels.
	#[serde(default = "size")]
	pub size: u32,
	/// The text's color, white unless set.
	#[serde(default = "color")]
	pub color: Rgba,
	/// The box behind the text, or `None` for the text alone.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub background: Option<Rgba>,
	/// Room around the text on every side, in pixels.
	#[serde(default, skip_serializing_if = "is_zero")]
	pub padding: u32,
	/// How round the box's corners are, in pixels: at most half its shorter
	/// side shows.
	#[serde(default, skip_serializing_if = "is_zero")]
	pub radius: u32,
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
	/// `text` in white at the default size, with no background.
	pub fn new(text: impl Into<String>) -> Self {
		Self {
			text: text.into(),
			size: size(),
			color: color(),
			background: None,
			padding: 0,
			radius: 0,
		}
	}

	/// The size of its picture in pixels, or why it cannot be drawn. Text
	/// must fit in 4096 pixels per side and 4096 glyphs after NFC composition.
	pub fn bounds(&self) -> Result<(u32, u32), Error> {
		self.layout().map(|layout| (layout.width, layout.height))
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
						 show it with a web page instead",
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
