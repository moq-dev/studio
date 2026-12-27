//! Opens a folder or a file as the system opens it.

use std::path::Path;

/// Open `path`, a folder or a recording: a folder in the file manager, a
/// recording in the video player. On macOS, a URL opens a pane of System
/// Settings.
#[cfg(not(windows))]
pub fn open(path: &Path) -> anyhow::Result<()> {
	let program = match cfg!(target_os = "macos") {
		true => "open",
		false => "xdg-open",
	};
	let mut child = std::process::Command::new(program)
		.arg(path)
		.spawn()
		.map_err(|err| anyhow::anyhow!("cannot run {program} to open {}: {err}", path.display()))?;
	// Reaped once it exits, so it leaves no zombie.
	std::thread::spawn(move || child.wait());
	Ok(())
}

/// Open `path`, a folder or a recording: a folder in the file manager, a
/// recording in the video player. Asks the shell rather than `explorer`, which
/// opens Documents instead of a path it cannot parse.
#[cfg(windows)]
pub fn open(path: &Path) -> anyhow::Result<()> {
	use std::os::windows::ffi::OsStrExt;

	use anyhow::Context;
	use windows_sys::Win32::UI::Shell::ShellExecuteW;
	use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

	// The shell looks for a relative path on `PATH` too.
	let absolute = std::path::absolute(path).with_context(|| format!("cannot open {}", path.display()))?;
	let file = shell_path(absolute.as_os_str().encode_wide());
	// SAFETY: both strings end in a null and outlive the call, and every other
	// pointer may be null.
	let opened = unsafe {
		ShellExecuteW(
			std::ptr::null_mut(),
			windows_sys::w!("open"),
			file.as_ptr(),
			std::ptr::null(),
			std::ptr::null(),
			SW_SHOWNORMAL,
		)
	};
	// Not a handle: over 32 on success, by its documentation.
	if opened as usize <= 32 {
		return Err(std::io::Error::last_os_error()).with_context(|| format!("cannot open {}", path.display()));
	}
	Ok(())
}

/// The absolute path `path`, in UTF-16, as `ShellExecuteW` takes it: ending in
/// a null, with backslashes alone, and without the `\\?\` prefix, which not every
/// program it starts takes, unless the path is too long to go without.
#[cfg(any(windows, test))]
fn shell_path(path: impl Iterator<Item = u16>) -> Vec<u16> {
	/// `MAX_PATH`, which counts the null.
	const MAX: usize = 260;
	const SLASH: u16 = b'/' as u16;
	const BACKSLASH: u16 = b'\\' as u16;
	const COLON: u16 = b':' as u16;

	let wide = |text: &str| text.encode_utf16().collect::<Vec<_>>();

	let mut path: Vec<u16> = path.map(|unit| if unit == SLASH { BACKSLASH } else { unit }).collect();
	path.push(0);
	let plain = match path.strip_prefix(wide(r"\\?\").as_slice()) {
		// A share: `\\?\UNC\server\share` is `\\server\share`.
		Some(rest) if rest.starts_with(&wide(r"UNC\")) => [wide(r"\\").as_slice(), &rest[4..]].concat(),
		Some(rest) if rest.get(1) == Some(&COLON) => rest.to_vec(),
		// Already plain, or a volume's GUID, which has no plain form.
		_ => return path,
	};
	match plain.len() <= MAX {
		true => plain,
		false => path,
	}
}

#[cfg(test)]
mod tests {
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

	#[cfg(windows)]
	#[test]
	fn a_missing_folder_fails() {
		let dir = tempfile::tempdir().unwrap();
		let err = open(&dir.path().join("missing")).unwrap_err();
		assert!(format!("{err:#}").contains("missing"), "{err:#}");
	}
}
