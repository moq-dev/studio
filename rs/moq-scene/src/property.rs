use std::num::NonZeroU32;

use crate::{AssetPath, BroadcastPath, Collection, Crop, Item, Rect};
use proptest::prelude::*;

fn crop() -> impl Strategy<Value = Crop> {
	// Include pairs a single float below the sum limit. Two such crops
	// composed can round the sum all the way up to one.
	// All multiples of 2^-24 in [0, 1] are exactly representable.
	const UNIT: u32 = 1 << 24;
	let pair = || {
		(0..UNIT, prop_oneof![0..UNIT, Just(UNIT - 1)])
			.prop_map(|(a, b)| (a as f32 / UNIT as f32, b.saturating_sub(a) as f32 / UNIT as f32))
	};
	(pair(), pair()).prop_map(|((l, r), (t, b))| Crop::new(l, t, r, b).unwrap())
}

proptest! {
	#[test]
	fn crops_leave_a_finite_picture(a in crop(), b in crop(), shown in any::<f32>(), wanted in any::<f32>()) {
		for c in [a.then(&b), Crop::covering(shown, wanted)] {
			for edge in [c.left(), c.right(), c.top(), c.bottom()] {
				prop_assert!(edge.is_finite() && edge >= 0.);
			}
			prop_assert!(c.left() + c.right() < 1.);
			prop_assert!(c.top() + c.bottom() < 1.);
		}
	}

	#[test]
	fn resize_stays_finite(
		sides in prop::array::uniform2(prop_oneof![0.0f32..=f32::MAX, Just(f32::MAX), Just(0.)]),
		sizes in prop::array::uniform4(prop_oneof![1u32..=u32::MAX, Just(1)]),
	) {
		let [w, h, x, y] = sizes.map(|v| NonZeroU32::new(v).unwrap());
		let mut item = Item::new("camera", Rect::new(0., 0., sides[0], sides[1]).unwrap());
		item.resize((w, h), (x, y));
		for side in [item.rect.width(), item.rect.height()] {
			prop_assert!(side.is_finite() && side >= 0.);
		}
	}

	#[test]
	fn paths_reject_untrusted_components(s in any::<String>(), scheme in "[a-zA-Z][a-zA-Z0-9+.-]*",
		control in prop_oneof![0u8..=31, 127u8..=159]) {
		for path in [
			format!("/{s}"),
			format!("dir/../{s}"),
			format!("{scheme}://{s}"),
			format!("cam{}{s}", char::from(control)),
		] {
			prop_assert!(path.parse::<AssetPath>().is_err(), "{:?}", path);
			prop_assert!(path.parse::<BroadcastPath>().is_err(), "{:?}", path);
		}
		for path in [
			format!("./C:/{s}"),
			format!("dir/D:{s}"),
			format!("\\\\server\\{s}"),
		] {
			prop_assert!(path.parse::<AssetPath>().is_err(), "{:?}", path);
		}
		if let Ok(path) = s.parse::<AssetPath>() {
			prop_assert_eq!(path.to_string().parse::<AssetPath>().unwrap(), path);
		}
		if let Ok(path) = s.parse::<BroadcastPath>() {
			prop_assert_eq!(path.to_string().parse::<BroadcastPath>().unwrap(), path);
		}
	}

	#[test]
	fn arbitrary_toml_never_panics(text in any::<String>()) {
		// Also reach graph deserialization behind a valid version and canvas.
		let mut scene = Collection::new().to_toml().unwrap();
		scene.push_str("\n[sources.camera]\nkind = 'broadcast'\npath = ");
		scene.push_str(&toml::Value::String(text.clone()).to_string());
		for input in [&text, &scene] {
			if let Ok(show) = Collection::from_toml(input) {
				prop_assert_eq!(Collection::from_toml(&show.to_toml().unwrap()).unwrap(), show);
			}
		}
	}
}
