use super::{Collection, Error};

/// Version 1 shows that use retired features must fail with the name to fix.
#[test]
fn names_removed_scene_fields_and_kinds() {
	let show = "version = 1\n[canvas]\nwidth = 1280\nheight = 720\nframerate = 30";
	for (name, settings) in [
		("portrait", "portrait = true"),
		("safe", "[[scenes]]\nname = 'Main'\nsafe = true"),
		("recorded", "[[scenes]]\nname = 'Main'\nrecorded = true"),
		("audio_scenes", "[[audio_scenes]]\nname = 'Program'"),
		("blend", "[[top]]\nblend = 'screen'"),
		("keyframes", "[[top]]\nkeyframes = []"),
		("clone", "[sources.copy]\nkind = 'clone'"),
		("program", "[sources.air]\nkind = 'program'"),
		("lut", "[sources.grade]\nkind = 'lut'"),
		("lut", "[[video.cam.filters]]\nkind = 'lut'"),
		("mask", "[[video.cam.filters]]\nkind = 'mask'"),
		("luma_key", "[[video.cam.filters]]\nkind = 'luma_key'"),
		("move", "[transition]\nkind = 'move'"),
		("stinger", "[transition]\nkind = 'stinger'"),
	] {
		let err = Collection::from_toml(&format!("{show}\n{settings}")).unwrap_err();
		assert!(
			matches!(&err, Error::Format(why) if why.contains(name)),
			"{settings}: {err}"
		);
	}
}
