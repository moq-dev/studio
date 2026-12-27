use super::*;

fn prepared(path: &str) -> String {
	let mut path = shell_path(path.encode_utf16());
	assert_eq!(path.pop(), Some(0), "ends in a null");
	String::from_utf16(&path).unwrap()
}

#[test]
fn the_shell_gets_plain_paths() {
	for (path, expected) in [
		(r"C:\Videos\a, b", r"C:\Videos\a, b"),
		("C:/Videos/día", r"C:\Videos\día"),
		(r"\\?\C:\Videos", r"C:\Videos"),
		(r"\\?\C:\Videos/show", r"C:\Videos\show"),
		(r"\\server\share\show", r"\\server\share\show"),
		(r"\\?\UNC\server\share\show", r"\\server\share\show"),
		(r"\\?\Volume{4c1b02c1}\show", r"\\?\Volume{4c1b02c1}\show"),
	] {
		assert_eq!(prepared(path), expected, "{path}");
	}
}

/// Without the prefix, a path holds at most 259 units before its null.
#[test]
fn a_long_path_keeps_its_prefix() {
	let fits = format!(r"C:\{}", "a".repeat(256));
	assert_eq!(prepared(&format!(r"\\?\{fits}")), fits);
	let long = format!(r"\\?\{fits}a");
	assert_eq!(prepared(&long), long);
}

#[test]
fn a_missing_folder_fails() {
	let dir = tempfile::tempdir().unwrap();
	let err = open_dir(&dir.path().join("missing")).unwrap_err();
	assert!(format!("{err:#}").contains("missing"), "{err:#}");
}

#[test]
fn rejects_regular_files() {
	let dir = tempfile::tempdir().unwrap();
	for name in ["recording.mp4", "run.exe", "run.bat", "run.lnk"] {
		let path = dir.path().join(name);
		std::fs::write(&path, b"").unwrap();
		let err = open_dir(&path).unwrap_err();
		assert!(format!("{err:#}").contains("not a directory"), "{err:#}");
	}
}

#[cfg(unix)]
#[test]
fn finder_only_reveals_application_bundles() {
	let dir = tempfile::tempdir().unwrap();
	let app = dir.path().join("Recordings.app");
	std::fs::create_dir(&app).unwrap();
	let command = folder_command(&directory(&app).unwrap(), true);
	assert_eq!(command.get_program(), "open");
	assert!(command.get_args().eq([std::ffi::OsStr::new("-R"), app.as_os_str()]));
}

#[cfg(unix)]
#[test]
fn a_leading_dash_is_part_of_an_absolute_path() {
	let dir = tempfile::Builder::new().prefix("--help").tempdir_in(".").unwrap();
	let name = Path::new(dir.path().file_name().unwrap());
	assert!(name.is_relative());
	let path = std::env::current_dir().unwrap().join(name);
	let command = folder_command(&directory(name).unwrap(), false);
	assert_eq!(command.get_program(), "xdg-open");
	assert!(command.get_args().eq([path.as_os_str()]));
}

#[test]
fn refuses_non_settings_urls() {
	for url in ["--help", "file:///tmp/foo", "https://example.com"] {
		assert!(open_url(url).is_err());
	}
}

#[test]
fn shell_errors_come_from_the_return_value() {
	for (code, reason) in [
		(0, "resources"),
		(2, "file not found"),
		(5, "access denied"),
		(31, "no application"),
		(32, "DLL"),
	] {
		let err = shell_result(code).unwrap_err().to_string();
		assert!(err.contains(reason) && err.contains(&code.to_string()), "{err}");
	}
	assert!(shell_result(33).is_ok());
}
