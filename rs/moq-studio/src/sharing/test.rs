use std::collections::BTreeMap;

use proptest::prelude::*;

use super::*;

#[test]
fn sizes_are_named_by_the_short_side() {
	let size = |lines, canvas| {
		let encode = Encode {
			lines,
			..Encode::default()
		};
		let size = encode.size(canvas);
		(size.width, size.height)
	};
	assert_eq!(size(1080, Canvas::new(1920, 1080, 30).unwrap()), (1920, 1080));
	assert_eq!(size(1080, Canvas::new(1080, 1920, 30).unwrap()), (1080, 1920));
	assert_eq!(size(720, Canvas::default()), (1280, 720));
	assert_eq!(size(480, Canvas::default()), (854, 480), "even");
	for (width, height, expected) in [
		(1080, 1080, (720, 720)),
		(1440, 1080, (960, 720)),
		(1080, 1440, (720, 960)),
	] {
		assert_eq!(size(720, Canvas::new(width, height, 30).unwrap()), expected);
	}
}

#[test]
fn a_preset_is_known_until_a_field_changes() {
	for (name, preset) in PRESETS {
		preset.validate().unwrap();
		assert_eq!(preset.preset(), Some(name));
		let slower = Encode {
			bitrate: preset.bitrate - 500,
			..preset
		};
		assert_eq!(slower.preset(), None);
	}
}

/// Two destinations that ask for more frames than the canvas draws are sent
/// the same stream.
#[test]
fn the_canvas_caps_the_frame_rate() {
	let encode = Encode::default();
	assert_eq!(encode.at(30).framerate, 30);
	assert_eq!(encode.at(144), encode);
	let slower = Encode {
		framerate: 30,
		..encode
	};
	assert_eq!(encode.at(30), slower);
}

#[test]
fn settings_no_encoder_takes_are_refused() {
	let encode = Encode::default();
	for wrong in [
		Encode { lines: 1081, ..encode },
		Encode { lines: 0, ..encode },
		Encode { lines: 4320, ..encode },
		Encode { framerate: 0, ..encode },
		Encode { bitrate: 0, ..encode },
		Encode {
			keyframe: Duration::ZERO,
			..encode
		},
	] {
		wrong.validate().expect_err("refused");
	}
}

proptest! {
	#![proptest_config(ProptestConfig {
		rng_seed: proptest::test_runner::RngSeed::Fixed(0x5a17),
		..ProptestConfig::with_cases(64)
	})]

	#[test]
	fn geometry(w in 1..=u32::MAX/2, h in 1..=u32::MAX/2, lines in 72u32..=1080, fps in 1u32..=240) {
		let canvas = Canvas::new(w * 2, h * 2, fps).unwrap();
		let encode = Encode {
			lines: lines * 2,
			..Default::default()
		};
		let size = encode.size(canvas);
		let long = (f64::from(lines) * f64::from(w.max(h)) / f64::from(w.min(h))).round() * 2.;
		let short = encode.lines;
		let (width, height) = if w < h {
			(short, long as u32)
		} else {
			(long as u32, short)
		};
		prop_assert_eq!((size.width, size.height), (width, height));
		prop_assert_eq!(encode.at(fps).framerate, encode.framerate.min(fps));
	}

	#[test]
	fn one_encoder_for_each_setting_in_use(ops in prop::collection::vec((any::<bool>(),0u8..6,any::<usize>()),1..=400)) {
		let mut sharing = Sharing::<u8, u32>::default();
		let mut destinations: Vec<u8> = Vec::new();
		// Which encoder each setting has, and how many were ever opened.
		let mut open: BTreeMap<u8, u32> = BTreeMap::new();
		let mut opened = 0;
		for (join, key, index) in ops {
			if destinations.is_empty() || join {
				match sharing.join(&key).copied() {
					Some(encoder) => assert_eq!(open.get(&key), Some(&encoder)),
					None => {
						assert!(!destinations.contains(&key), "one is open already");
						opened += 1;
						sharing.open(key, opened);
						open.insert(key, opened);
					}
				}
				destinations.push(key);
			} else {
				let key = destinations.swap_remove(index % destinations.len());
				match sharing.leave(&key) {
					Some(encoder) => {
						assert_eq!(open.remove(&key), Some(encoder));
						assert!(!destinations.contains(&key), "it was in use");
					}
					None => assert!(destinations.contains(&key), "nothing takes it"),
				}
			}
			let now: BTreeMap<u8, u32> = sharing.iter_mut().map(|(key, encoder)| (*key, *encoder)).collect();
			assert_eq!(now, open);
		}
		assert_eq!(sharing.take().len(), open.len());
		assert!(sharing.get(&0).is_none());
	}
}

#[test]
fn leaving_what_is_not_open_does_nothing() {
	assert_eq!(Sharing::<u8, ()>::default().leave(&1), None);
}
