use super::*;

/// The alpha at `x`, `y` of a picture.
fn alpha((size, pixels): &(moq_video::Size, Vec<u8>), x: u32, y: u32) -> u8 {
	pixels[(y * size.width + x) as usize * 4 + 3]
}

/// The picture is as large as `bounds` says, its ink whole within it: with
/// room around it, the same ink is there and none reaches the edge.
#[test]
fn draws_every_glyph_whole() {
	for text in ["Your text", "jÅgj\nẤy", "Ωμέγα", "Йод", "fJ", "", "\n"] {
		for size in [9, 48, 200] {
			let tight = Text {
				size,
				..Text::new(text).unwrap()
			};
			let roomy = Text {
				padding: 100,
				..tight.clone()
			};
			let ink = |text: &Text| {
				let picture = text.draw().unwrap();
				let bounds = text.bounds();
				assert_eq!((picture.0.width, picture.0.height), (bounds.0.get(), bounds.1.get()));
				assert_eq!(picture.1.len() as u32, picture.0.width * picture.0.height * 4);
				picture.1.chunks(4).map(|pixel| u64::from(pixel[3])).sum::<u64>()
			};
			assert_eq!(ink(&tight), ink(&roomy), "{text:?} at {size}");
			assert_eq!(ink(&tight) == 0, text.trim().is_empty(), "{text:?} at {size}");
		}
	}
}

/// Each line adds a line's height, a trailing one included, so the box grows
/// as a line is begun, and Windows line endings read as any other.
#[test]
fn lines_stack() {
	let bounds = |text: &str| Text::new(text).unwrap().bounds();
	let (width, one) = bounds("Live");
	let (same, two) = bounds("Live\n");
	assert_eq!(same, width);
	assert!(two.get().abs_diff(2 * one.get()) <= 1, "{one:?} then {two:?}");
	assert_eq!(bounds("Live\r\nLive"), bounds("Live\nLive"));
	assert_eq!(bounds("a\tb"), bounds("a b"));
}

/// An accent typed or pasted apart from its letter draws as the letter with
/// it does.
#[test]
fn accents_go_on_their_letters() {
	for (apart, whole) in [("e\u{302}", "ê"), ("ê\u{301}", "ế"), ("и\u{306}", "й")] {
		assert_eq!(
			Text::new(apart).unwrap().draw().unwrap(),
			Text::new(whole).unwrap().draw().unwrap(),
			"{whole}"
		);
	}
}

/// The box fills the picture to its edges but for its rounded corners, at
/// its own opacity, with the text over it in its own color.
#[test]
fn the_box_is_round_under_the_text() {
	let text = Text {
		color: Rgba([255, 0, 0, 255]),
		background: Some(Rgba([0, 0, 255, 0x80])),
		padding: 20,
		radius: 16,
		..Text::new("I").unwrap()
	};
	let picture = text.draw().unwrap();
	let (width, height) = (picture.0.width, picture.0.height);
	for (x, y) in [(0, 0), (width - 1, 0), (0, height - 1), (width - 1, height - 1)] {
		assert_eq!(alpha(&picture, x, y), 0, "corner {x}, {y}");
	}
	for (x, y) in [
		(width / 2, 0),
		(width / 2, height - 1),
		(0, height / 2),
		(width - 1, height / 2),
	] {
		assert_eq!(alpha(&picture, x, y), 0x80, "edge {x}, {y}");
	}
	assert!(
		picture.1.chunks(4).any(|pixel| pixel == [255, 0, 0, 255]),
		"the text is solid"
	);

	// Square corners fill it whole, and a radius past half its side is a pill.
	let square = Text {
		radius: 0,
		..text.clone()
	};
	assert_eq!(alpha(&square.draw().unwrap(), 0, 0), 0x80);
	let pill = Text { radius: 4000, ..text };
	assert_eq!(alpha(&pill.draw().unwrap(), 0, height / 2), 0x80);
}

/// What cannot be drawn says why rather than drawing something else.
#[test]
fn refuses_what_it_cannot_draw() {
	for (text, why) in [
		("Live 🎉".to_string(), "`🎉`"),
		("\0".to_string(), "control character"),
		("a\u{0007}".to_string(), "control character"),
		("\u{0301}".repeat(MAX_GLYPHS + 1), "glyphs"),
	] {
		let err = Text::new(text).unwrap_err().to_string();
		assert!(err.contains(why), "{err}");
	}
	assert!(Text::new("\u{0301}".repeat(MAX_GLYPHS)).is_ok());
	assert!(Text::new("а\u{0301}").unwrap().draw().is_ok());
}

/// A scene file needs only the words, and names no field it does not know.
#[test]
fn reads_only_the_words() {
	let text: Text = toml::from_str("text = \"Live\"").unwrap();
	assert_eq!(text, Text::new("Live").unwrap());
	assert!(toml::from_str::<Text>("text = \"Live\"\nfont = \"Comic Sans\"").is_err());
}

#[test]
fn style_getters_and_setters_are_direct() {
	let mut text = Text::new("Live").unwrap();
	let color = Rgba([1, 2, 3, 4]);
	text.set_color(color);
	text.set_background(Some(color));
	text.set_radius(12);
	assert_eq!(text.text(), "Live");
	assert_eq!(text.size(), 48);
	assert_eq!(text.color(), color);
	assert_eq!(text.background(), Some(color));
	assert_eq!(text.padding(), 0);
	assert_eq!(text.radius(), 12);
}
