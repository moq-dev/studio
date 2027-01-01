use super::*;
use proptest::prelude::*;

proptest! {
	#[test]
	fn portable_component(show in ".{0,300}", number in any::<u32>()) {
		let stamp = kio::clock::Manual::WALL_START;
		let name = stem(&show, stamp);
		let suffix = stem("", stamp);
		let prefix = name.strip_suffix(&suffix[4..]).unwrap();
		prop_assert!(!prefix.is_empty());
		prop_assert_eq!(prefix, prefix.trim_matches([' ', '.']));
		let file = segment(&name, number);
		prop_assert!(file.chars().all(|c| !c.is_control() && !r#"\/:*?"<>|"#.contains(c)));
		prop_assert!(file.ends_with(".mp4"));
		prop_assert!(segment(&name, u32::MAX).len() <= 255);
	}
}
