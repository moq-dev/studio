use super::*;

#[test]
fn export_leaves_a_destination_with_settings_alone() {
	let dir = tempfile::tempdir().unwrap();
	let show = dir.path().join("show.toml");
	let copy = dir.path().join("copy.toml");
	let settings = stream::path(&copy);
	std::fs::write(&settings, "recordings = 'elsewhere'").unwrap();
	let export_to = |to: &Path| export(&Collection::new(), &show, to);
	let err = export_to(&copy).unwrap_err();
	assert!(err.to_string().contains("stream settings"), "{err}");
	assert!(!copy.exists());
	std::fs::write(&copy, "previous copy").unwrap();
	assert!(export_to(&copy).is_err());
	#[cfg(unix)]
	{
		let link = dir.path().join("alias.toml");
		std::os::unix::fs::symlink(&copy, &link).unwrap();
		assert!(export_to(&link).is_err(), "settings beside the link target");
	}
	assert_eq!(std::fs::read_to_string(&copy).unwrap(), "previous copy");
	assert_eq!(std::fs::read_to_string(&settings).unwrap(), "recordings = 'elsewhere'");
	std::fs::remove_file(settings).unwrap();
	let _held = inuse::take(&copy).unwrap().unwrap();
	assert!(export_to(&copy).is_err(), "an open show could restore its grants");
	assert_eq!(std::fs::read_to_string(&copy).unwrap(), "previous copy");
}

/// Exercise the real grants file in a child with its own XDG state directory.
#[cfg(target_os = "linux")]
#[test]
fn reused_show_paths_never_restore_a_previous_screen() {
	const ROOT: &str = "MOQ_STUDIO_TEST_GRANTS_DIR";
	let Some(dir) = std::env::var_os(ROOT).map(PathBuf::from) else {
		let temp = tempfile::tempdir().unwrap();
		let dir = temp.path().canonicalize().unwrap();
		let status = std::process::Command::new(std::env::current_exe().unwrap())
			.args([
				"--exact",
				"show::test::reused_show_paths_never_restore_a_previous_screen",
			])
			.env(ROOT, &dir)
			.env("XDG_STATE_HOME", &dir)
			.status()
			.unwrap();
		assert!(status.success() && dir.join("moq-studio/portal.toml").exists());
		return;
	};
	let file = dir.join("moq-studio/portal.toml");
	let collection = Collection::new();
	make(New::At(dir.join("First.toml")), &collection).unwrap();
	assert!(
		!file.parent().unwrap().exists(),
		"no state directory needed on first launch"
	);
	let lock = file.with_extension("lock");
	std::fs::create_dir_all(&lock).unwrap();
	let mut table = toml::Table::new();
	for name in ["My Show", "Named", "Export", "Renamed", "Original"] {
		let path = dir.join(format!("{name}.toml"));
		table.insert(
			path.to_str().unwrap().into(),
			toml::toml! { Screen = "previous" }.into(),
		);
	}
	std::fs::write(&file, toml::to_string(&table).unwrap()).unwrap();
	// Even an existing store needs no lock if the name has no grants.
	make(New::At(dir.join("Fresh.toml")), &collection).unwrap();
	std::fs::remove_dir(lock).unwrap();
	let original = dir.join("Original.toml");
	std::fs::write(&original, collection.to_toml().unwrap()).unwrap();
	make(New::At(original.clone()), &collection).unwrap();
	let new = New::In {
		dir: dir.clone(),
		recordings: Vec::new(),
	};
	let made = make(new, &collection).unwrap();
	assert_eq!(made.path, dir.join("My Show.toml"));
	make(New::At(dir.join("Named.toml")), &collection).unwrap();
	// A directory at the destination fails the write even as root.
	let copy = dir.join("Export.toml");
	std::fs::create_dir(&copy).unwrap();
	assert!(export(&collection, &original, &copy).is_err());
	let read = std::fs::read_to_string(&file).unwrap().parse::<toml::Table>().unwrap();
	assert_eq!(read[copy.to_str().unwrap()]["Screen"].as_str(), Some("previous"));
	std::fs::remove_dir(&copy).unwrap();
	export(&collection, &original, &copy).unwrap();
	rename(&made.path, "Renamed").unwrap();
	let read = std::fs::read_to_string(&file).unwrap().parse::<toml::Table>().unwrap();
	assert_eq!(read.len(), 1, "{read}");
	assert_eq!(read[original.to_str().unwrap()]["Screen"].as_str(), Some("previous"));

	// An unreadable store must never leave a new show under a stale key.
	std::fs::write(&file, "broken [").unwrap();
	let to = dir.join("Again.toml");
	assert!(export(&collection, &original, &to).is_err());
	assert!(make(New::At(to.clone()), &collection).is_err());
	assert!(rename(&original, "Again").is_err());
	assert!(original.exists() && !to.exists());
}
