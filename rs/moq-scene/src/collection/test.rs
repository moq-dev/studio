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
		("video", "[video.cam]\nfilters = []"),
		("blend", "[[top]]\nblend = 'screen'"),
		("keyframes", "[[top]]\nkeyframes = []"),
		("clone", "[sources.copy]\nkind = 'clone'"),
		("program", "[sources.air]\nkind = 'program'"),
		("lut", "[sources.grade]\nkind = 'lut'"),
		(
			"lut",
			"[[scenes]]\nname = 'Main'\nitems = [{ source = 'cam', rect = { x = 0, y = 0, width = 1, height = 1 }, filters = [{ kind = 'lut' }] }]",
		),
		(
			"mask",
			"[[scenes]]\nname = 'Main'\nitems = [{ source = 'cam', rect = { x = 0, y = 0, width = 1, height = 1 }, filters = [{ kind = 'mask' }] }]",
		),
		(
			"luma_key",
			"[[scenes]]\nname = 'Main'\nitems = [{ source = 'cam', rect = { x = 0, y = 0, width = 1, height = 1 }, filters = [{ kind = 'luma_key' }] }]",
		),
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

#[test]
fn deserialize_checks_the_whole_graph() {
	let canvas = "canvas = { width = 8, height = 8, framerate = 30 }";
	let item = "{ source = 'x', rect = { x = 0, y = 0, width = 8, height = 8 } }";
	for graph in [
		format!("top = [{item}]"),
		"scenes = [{ name = 'a' }, { name = 'a' }]".into(),
		"sources.x = { kind = 'image', path = 'logo.png' }\naudio.x = {}".into(),
		"sources.x = { kind = 'scene', scene = 'missing' }".into(),
		format!("sources.x = {{ kind = 'scene', scene = 'a' }}\nscenes = [{{ name = 'a', items = [{item}] }}]"),
	] {
		let body = format!("{canvas}\n{graph}");
		assert!(toml::from_str::<Collection>(&body).is_err(), "{body}");
		assert!(
			matches!(
				Collection::from_toml(&format!("version = 1\n{body}")),
				Err(Error::Invalid(_))
			),
			"{body}"
		);
	}
}

#[test]
fn versions_identify_snapshots_across_loads_clones_and_branches() {
	let original = Collection::new();
	let copy = original.clone();
	assert_eq!(copy.version(), original.version());
	let file = original.to_toml().unwrap();
	let body = toml::to_string(&original).unwrap();
	assert_eq!(file, format!("version = 1\n\n{body}"));
	assert!(
		toml::from_str::<Collection>(&file).is_err(),
		"the stamp is never accepted as input"
	);
	let mut previous = original.version();
	for loaded in [
		Collection::new(),
		Collection::from_toml(&file).unwrap(),
		toml::from_str::<Collection>(&body).unwrap(),
	] {
		assert_eq!(loaded, original);
		assert!(loaded.version() > previous);
		previous = loaded.version();
	}

	let mut draft = original.draft("Rename");
	assert_eq!(draft.collection().unwrap().version(), original.version());
	draft.rename_scene(0, "One").unwrap();
	let first = draft.collection().unwrap();
	draft.rename_scene(0, "Two").unwrap();
	let (second, edit) = draft.into_parts().unwrap();
	assert!(first.version() > previous);
	assert!(second.version() > first.version());
	let mut applied = copy;
	applied.apply(&edit).unwrap();
	assert_eq!(applied, second);
	assert!(applied.version() > second.version());
	let version = applied.version();
	applied.apply(&applied.draft("No change").finish().unwrap()).unwrap();
	assert_eq!(applied.version(), version);
	assert!(applied.apply(&edit).is_err());
	assert_eq!(applied.version(), version);
	assert_eq!(applied, second);
}

/// A visual change takes the new version as its visual one, drafted or applied.
#[test]
fn the_visual_version_never_passes_the_version() {
	let mut show = super::tests::example();
	let mut draft = show.draft("Visual, then audio");
	draft.set_canvas(super::Canvas::new(64, 64, 30).unwrap()).unwrap();
	let part = draft.collection().unwrap();
	assert_eq!(part.visual_version(), part.version());
	draft.set_audio("camera", Some(super::Audio::default())).unwrap();
	let (drafted, edit) = draft.into_parts().unwrap();
	assert_eq!(drafted.visual_version(), part.visual_version());
	assert!(drafted.visual_version() < drafted.version());
	show.apply(&edit).unwrap();
	assert_eq!(show.visual_version(), show.version());
}

#[test]
fn audio_edits_keep_the_visual_version() {
	let mut show = super::tests::example();
	let visual = show.visual_version();
	let version = show.version();
	let mut draft = show.draft("Audio only");
	draft.set_audio("camera", Some(super::Audio::default())).unwrap();
	let (audio, edit) = draft.into_parts().unwrap();
	assert_eq!(audio.visual_version(), visual);
	assert!(audio.version() > version);
	show.apply(&edit).unwrap();
	assert_eq!(show.visual_version(), visual);
	let version = show.version();
	let visual = show.visual_version();
	let (same, edit) = show.draft("No-op").into_parts().unwrap();
	assert!(edit.changes.is_empty());
	assert_eq!((same.version(), same.visual_version()), (version, visual));
}

#[test]
fn partial_edits_cannot_expose_duplicate_identities() {
	use super::{Item, Layer, Rect, Rgba, Source};

	let mut show = Collection::new();
	let mut draft = show.draft("Place red");
	draft
		.set_source(
			"red",
			Some(Source::Color {
				color: Rgba([255, 0, 0, 255]),
			}),
		)
		.unwrap();
	let item = Item::new("red", Rect::fill(&show.canvas()));
	draft.insert_item(&Layer::scene("Scene"), 0, item.clone()).unwrap();
	show.apply(&draft.finish().unwrap()).unwrap();

	let mut draft = show.draft("Duplicate scene identity");
	let mut scene = show.scenes()[0].clone();
	scene.name = "Other".into();
	scene.items.clear();
	draft.insert_scene(1, scene).unwrap();
	assert!(matches!(draft.collection(), Err(Error::Invalid(_))));
	assert!(matches!(draft.into_parts(), Err(Error::Invalid(_))));

	let mut draft = show.draft("Move to top");
	draft.insert_item(&Layer::top(), 0, item.clone()).unwrap();
	assert!(matches!(draft.collection(), Err(Error::Invalid(_))));
	draft.remove_item(&Layer::scene("Scene"), 0).unwrap();
	let snapshot = draft.collection().unwrap();
	assert_eq!(snapshot.top()[0].id(), item.id());
	assert_ne!(snapshot.version(), show.version());
}
