//! Crash-safe file replacement helpers shared by the headless mixer.
//!
//! The former collection autosave loop lived here previously. The headless
//! service only needs the atomic write primitives, which keep a complete old
//! file or a complete new file across crashes and preserve replacement
//! permissions.

use std::io::Write;
use std::path::{Path, PathBuf};

const SUFFIX: &str = ".autosave";
const RANDOM: usize = 6;

/// Replace `path` with `text` atomically, preserving an existing file's
/// permissions. A temporary file is created exclusively in the destination
/// directory and synced before it is renamed into place.
pub(crate) fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
	if let Some(dir) = write(path, text, Over::Any)? {
		sync_or_log(&dir);
	}
	Ok(())
}

/// Replace a credential file. Never copy a previous file's broader permissions.
pub(crate) fn write_private(path: &Path, text: &str, expected: Option<&[u8]>) -> std::io::Result<bool> {
	replace(path, text, Over::Private(expected))
}

/// Replace `path` only when its contents still equal `expected`.
pub(crate) fn write_file_if_unchanged(path: &Path, text: &str, expected: Option<&[u8]>) -> std::io::Result<bool> {
	replace(path, text, Over::Only(expected))
}

fn replace(path: &Path, text: &str, over: Over<'_>) -> std::io::Result<bool> {
	match write(path, text, over)? {
		Some(dir) => {
			sync_or_log(&dir);
			Ok(true)
		}
		None => Ok(false),
	}
}

/// Write `text` only when `path` does not exist, returning whether it was
/// created. This is used for sidecar files that must never overwrite state.
pub(crate) fn write_new(path: &Path, text: &str) -> std::io::Result<bool> {
	write_file_if_unchanged(path, text, None)
}

/// Refuse a path that leaves no room for the temporary file name.
pub(crate) fn fits(path: &Path) -> anyhow::Result<()> {
	const ADDED: usize = 2 + RANDOM + SUFFIX.len();
	let name = path.file_name().unwrap_or_default().len();
	anyhow::ensure!(name + ADDED <= 255, "that name is too long");
	Ok(())
}

#[derive(Clone, Copy)]
enum Over<'a> {
	Private(Option<&'a [u8]>),
	Any,
	Only(Option<&'a [u8]>),
}

fn write(path: &Path, text: &str, over: Over) -> std::io::Result<Option<PathBuf>> {
	let path = resolve(path)?;
	let existing = match std::fs::metadata(&path) {
		Ok(metadata) => Some(metadata.permissions()),
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
		Err(err) => return Err(err),
	};
	if let Over::Only(held) | Over::Private(held) = over
		&& held.is_some() != existing.is_some()
	{
		return Ok(None);
	}
	fits(&path).map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
	if existing.is_some() {
		std::fs::OpenOptions::new().write(true).open(&path)?;
	}
	let dir = path
		.parent()
		.filter(|dir| !dir.as_os_str().is_empty())
		.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
	let mut prefix = std::ffi::OsString::from(".");
	prefix.push(path.file_name().unwrap_or_default());
	prefix.push(".");
	let mut builder = tempfile::Builder::new();
	builder.prefix(&prefix).suffix(SUFFIX).rand_bytes(RANDOM);
	#[cfg(unix)]
	if matches!(over, Over::Private(_)) {
		use std::os::unix::fs::PermissionsExt;
		builder.permissions(std::fs::Permissions::from_mode(0o600));
	} else if existing.is_none() {
		use std::os::unix::fs::PermissionsExt;
		builder.permissions(std::fs::Permissions::from_mode(0o666));
	}
	let file = builder
		.tempfile_in(&dir)
		.map_err(|err| std::io::Error::from(err.kind()))?;
	if let Some(permissions) = existing
		&& !matches!(over, Over::Private(_))
	{
		file.as_file().set_permissions(permissions)?;
	}
	file.as_file().write_all(text.as_bytes())?;
	file.as_file().sync_all()?;
	if let Over::Only(held) | Over::Private(held) = over {
		let Some(held) = held else {
			return match file.persist_noclobber(&path) {
				Ok(_) => Ok(Some(dir)),
				Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
				Err(err) => Err(err.error),
			};
		};
		if read(&path)?.as_deref() != Some(held) {
			return Ok(None);
		}
	}
	file.persist(&path).map_err(|err| err.error)?;
	Ok(Some(dir))
}

fn read(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
	match std::fs::read(path) {
		Ok(bytes) => Ok(Some(bytes)),
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
		Err(err) => Err(err),
	}
}

fn sync_or_log(dir: &Path) {
	if let Err(err) = sync(dir) {
		tracing::warn!(%err, dir = %dir.display(), "cannot sync a folder after writing into it");
	}
}

fn sync(dir: &Path) -> std::io::Result<()> {
	#[cfg(unix)]
	std::fs::File::open(dir)?.sync_all()?;
	#[cfg(not(unix))]
	let _ = dir;
	Ok(())
}

/// Resolve the final target of a symlink chain without requiring it to exist.
pub(crate) fn resolve(path: &Path) -> std::io::Result<PathBuf> {
	let mut path = path.to_path_buf();
	for _ in 0..40 {
		match std::fs::symlink_metadata(&path) {
			Ok(metadata) if metadata.file_type().is_symlink() => {
				let target = std::fs::read_link(&path)?;
				path = path.parent().unwrap_or(Path::new("")).join(target);
			}
			Ok(_) => return Ok(path),
			Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(path),
			Err(err) => return Err(err),
		}
	}
	Err(std::io::Error::other(format!(
		"{}: too many levels of symbolic links",
		path.display()
	)))
}

#[cfg(test)]
mod tests {
	use super::*;
	#[cfg(unix)]
	use std::os::unix::fs::PermissionsExt;

	#[test]
	fn writes_a_complete_file_and_preserves_permissions() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		write_file(&path, "first").unwrap();
		#[cfg(unix)]
		{
			std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
		}
		write_file(&path, "second").unwrap();
		assert_eq!(std::fs::read_to_string(path).unwrap(), "second");
		#[cfg(unix)]
		assert_eq!(
			std::fs::metadata(dir.path().join("show.toml"))
				.unwrap()
				.permissions()
				.mode() & 0o777,
			0o640
		);
	}

	#[cfg(unix)]
	#[test]
	fn writes_through_a_symlink_without_replacing_the_link() {
		let dir = tempfile::tempdir().unwrap();
		let target = dir.path().join("target.toml");
		let link = dir.path().join("show.toml");
		std::fs::write(&target, "before").unwrap();
		std::os::unix::fs::symlink(&target, &link).unwrap();

		write_file(&link, "after").unwrap();

		assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
		assert_eq!(std::fs::read_to_string(target).unwrap(), "after");
	}

	#[test]
	fn write_new_does_not_replace_an_existing_file() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("guests.toml");
		assert!(write_new(&path, "first").unwrap());
		#[cfg(unix)]
		std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
		assert!(!write_new(&path, "second").unwrap());
		assert_eq!(std::fs::read_to_string(path).unwrap(), "first");
	}

	#[test]
	fn conditional_write_refuses_an_external_revision() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		write_file(&path, "first").unwrap();
		assert!(!write_file_if_unchanged(&path, "second", Some(b"else")).unwrap());
		assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");

		std::fs::remove_file(&path).unwrap();
		assert!(!write_file_if_unchanged(&path, "second", Some(b"first")).unwrap());
		assert!(!write_private(&path, "second", Some(b"first")).unwrap());
		assert!(!path.try_exists().unwrap());
	}
}
