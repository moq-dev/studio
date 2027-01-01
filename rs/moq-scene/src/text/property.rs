use super::*;
use proptest::prelude::*;

proptest! {
	#![proptest_config(ProptestConfig::with_cases(48))]
	#[test]
	fn raster_matches_layout(words in prop_oneof!["[ -~\\n]{0,24}", "(?s).{0,24}"],
		size in 1u32..=64, padding in 0u32..32, radius in any::<u32>(), color in any::<[u8;4]>(),
		bg in prop::option::of(any::<[u8;4]>())) {
		let raw = RawText { text: words, size, padding, radius, color: Rgba(color), background: bg.map(Rgba) };
		if let Ok(text) = Text::try_from(raw) {
			let (w,h) = text.bounds();
			let (size, pixels) = text.draw().unwrap();
			prop_assert_eq!((size.width,size.height),(w.get(),h.get()));
			prop_assert!(w.get().max(h.get()) <= MAX_SIDE);
			prop_assert!(text.layout().unwrap().glyphs.len() <= MAX_GLYPHS);
			prop_assert_eq!(pixels.len(),(4*w.get()*h.get()) as usize);
		}
	}
}
