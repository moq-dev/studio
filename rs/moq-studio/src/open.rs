//! Open the recording directory or a macOS System Settings pane.

use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Command;

use anyhow::Context;

/// A recording directory can come from a show. Never hand a file or a
/// relative argument (possibly an option) to the desktop.
pub fn open_dir(path: &Path) -> anyhow::Result<()> {
	directory(path)
		.and_then(|dir| explore(&dir))
		.with_context(|| format!("cannot open {}", path.display()))
}

fn directory(path: &Path) -> anyhow::Result<PathBuf> {
	let path = std::path::absolute(path)?;
	anyhow::ensure!(std::fs::metadata(&path)?.is_dir(), "not a directory");
	Ok(path)
}

/// Only Studio's privacy panes can go through the URL opener.
pub fn open_url(url: &str) -> anyhow::Result<()> {
	anyhow::ensure!(
		url.starts_with("x-apple.systempreferences:"),
		"expected a System Settings URL"
	);
	#[cfg(target_os = "macos")]
	return launch(Command::new("open").arg(url));
	#[cfg(not(target_os = "macos"))]
	anyhow::bail!("System Settings is only available on macOS")
}

#[cfg(not(windows))]
fn explore(dir: &Path) -> anyhow::Result<()> {
	launch(&mut folder_command(dir, cfg!(target_os = "macos")))
}

#[cfg(not(windows))]
fn folder_command(dir: &Path, macos: bool) -> Command {
	let mut command = Command::new(if macos { "open" } else { "xdg-open" });
	if macos {
		// An application bundle is a directory too. Only reveal it in Finder.
		command.arg("-R");
	}
	// xdg-open rejects --. The absolute path begins with /.
	command.arg(dir);
	command
}

#[cfg(not(windows))]
fn launch(command: &mut Command) -> anyhow::Result<()> {
	let mut child = command
		.spawn()
		.with_context(|| format!("cannot run {}", command.get_program().to_string_lossy()))?;
	// Reap the child so it leaves no zombie.
	std::thread::spawn(move || child.wait());
	Ok(())
}

#[cfg(windows)]
fn explore(dir: &Path) -> anyhow::Result<()> {
	use std::os::windows::ffi::OsStrExt;

	use windows_sys::Win32::UI::Shell::ShellExecuteW;
	use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

	let file = shell_path(dir.as_os_str().encode_wide());
	// Request the folder verb even if the directory changes after the check.
	// SAFETY: both strings end in a null and outlive the call, and every other
	// pointer may be null.
	let opened = unsafe {
		ShellExecuteW(
			std::ptr::null_mut(),
			windows_sys::w!("explore"),
			file.as_ptr(),
			std::ptr::null(),
			std::ptr::null(),
			SW_SHOWNORMAL,
		)
	};
	shell_result(opened as isize)
}

/// ShellExecuteW returns an INT_PTR. Its SE_ERR_* codes overlap unrelated
/// Win32 errors, so neither GetLastError nor FormatMessage can decode them.
#[cfg(any(windows, test))]
fn shell_result(code: isize) -> anyhow::Result<()> {
	let why = match code {
		33.. => return Ok(()),
		0 | 8 => "out of memory or resources",
		2 => "file not found",
		3 => "path not found",
		5 => "access denied",
		11 => "invalid executable format",
		26 => "sharing violation",
		27 => "incomplete file association",
		28 => "DDE request timed out",
		29 => "DDE request failed",
		30 => "DDE is busy",
		31 => "no application associated with this operation",
		32 => "required DLL not found",
		_ => "unknown shell error",
	};
	anyhow::bail!("ShellExecuteW failed ({code}): {why}")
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
mod test;
