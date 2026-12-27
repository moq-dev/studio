use std::collections::BTreeMap;

use rand::RngExt as _;

use super::*;

#[test]
fn sizes_are_named_by_the_short_side() {
	let size = |lines, format| {
		let encode = Encode {
			lines,
			format,
			..Encode::default()
		};
		let size = encode.size();
		(size.width, size.height)
	};
	assert_eq!(size(1080, Format::Landscape), (1920, 1080));
	assert_eq!(size(1080, Format::Portrait), (1080, 1920));
	assert_eq!(size(720, Format::Landscape), (1280, 720));
	assert_eq!(size(480, Format::Landscape), (854, 480), "even");
}

#[test]
fn a_preset_is_known_until_a_field_changes() {
	for (name, preset) in PRESETS {
		preset.validate().unwrap();
		assert_eq!(preset.preset(), Some(name));
		let turned = Encode {
			format: Format::Portrait,
			..preset
		};
		assert_eq!(turned.preset(), Some(name), "either picture");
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

/// Whatever order destinations come and go in, one encoder is open for each
/// distinct setting in use, and none for any other. A list of who takes what
/// says which those are.
#[test]
fn one_encoder_for_each_setting_in_use() {
	let mut rng = rand::rng();
	for _ in 0..50 {
		let mut sharing = Sharing::<u8, u32>::default();
		let mut destinations: Vec<u8> = Vec::new();
		// Which encoder each setting has, and how many were ever opened.
		let mut open: BTreeMap<u8, u32> = BTreeMap::new();
		let mut opened = 0;
		for _ in 0..400 {
			if destinations.is_empty() || rng.random_bool(0.55) {
				let key = rng.random_range(0..6);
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
				let key = destinations.swap_remove(rng.random_range(0..destinations.len()));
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

#[test]
fn aac_requires_a_platform_encoder() {
	if cfg!(any(target_os = "macos", windows)) {
		assert_eq!(AudioCodec::Aac.unavailable(), None);
	} else {
		assert!(AudioCodec::Aac.unavailable().unwrap().contains("system encoder"));
	}
	assert_eq!(AudioCodec::Opus.unavailable(), None);
}
