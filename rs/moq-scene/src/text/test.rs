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
				..Text::new(text)
			};
			let roomy = Text {
				padding: 100,
				..tight.clone()
			};
			let ink = |text: &Text| {
				let picture = text.draw().unwrap();
				assert_eq!((picture.0.width, picture.0.height), text.bounds().unwrap());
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
	let bounds = |text: &str| Text::new(text).bounds().unwrap();
	let (width, one) = bounds("Live");
	let (same, two) = bounds("Live\n");
	assert_eq!(same, width);
	assert!(two.abs_diff(2 * one) <= 1, "{one} then {two}");
	assert_eq!(bounds("Live\r\nLive"), bounds("Live\nLive"));
	assert_eq!(bounds("a\tb"), bounds("a b"));
}

/// An accent typed or pasted apart from its letter draws as the letter with
/// it does.
#[test]
fn accents_go_on_their_letters() {
	for (apart, whole) in [("e\u{302}", "ê"), ("ê\u{301}", "ế"), ("и\u{306}", "й")] {
		assert_eq!(
			Text::new(apart).draw().unwrap(),
			Text::new(whole).draw().unwrap(),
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
		..Text::new("I")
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
	let refused = |text: Text, why: &str| {
		let err = text.bounds().unwrap_err().to_string();
		assert!(err.contains(why), "{err}");
		assert!(text.draw().is_err());
	};
	refused(Text::new("Live 🎉"), "`🎉`");
	refused(
		Text {
			size: 0,
			..Text::new("Live")
		},
		"0 pixels",
	);
	refused(
		Text {
			size: u32::MAX,
			..Text::new("I")
		},
		"over 4096",
	);
	refused(
		Text {
			padding: u32::MAX,
			..Text::new("I")
		},
		"over 4096",
	);
	refused(Text::new("wide ".repeat(1000)), "over 4096");
	refused(Text::new("\n".repeat(1000)), "over 4096");
	refused(Text::new("\0"), "control character");
	refused(Text::new("a\u{0007}"), "control character");
	refused(Text::new("\u{0301}".repeat(MAX_GLYPHS + 1)), "glyphs");
	assert!(Text::new("\u{0301}".repeat(MAX_GLYPHS)).bounds().is_ok());
	refused(
		Text {
			size: 2048,
			..Text::new("\u{0301}".repeat(MAX_GLYPHS))
		},
		"too many pixels",
	);
	refused(Text::new(format!("{}\0", "W".repeat(1000))), "over 4096");
	refused(Text::new(format!("{}\0", "\n".repeat(1000))), "over 4096");
	refused(Text::new("\u{0301}".repeat(100_000)), "glyphs");
	refused(Text::new("a".repeat(1_000_000)), "glyphs");
	assert!(
		Text::new("а\u{0301}").draw().is_ok(),
		"combining Cyrillic accents remain supported"
	);
}

/// A scene file needs only the words, and names no field it does not know.
#[test]
fn reads_only_the_words() {
	let text: Text = toml::from_str("text = \"Live\"").unwrap();
	assert_eq!(text, Text::new("Live"));
	assert!(toml::from_str::<Text>("text = \"Live\"\nfont = \"Comic Sans\"").is_err());
}
