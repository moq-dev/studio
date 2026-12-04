//! Which studios have a file open, through a dot-file lock beside it: each
//! holds a shared lock while it has the file open, and a change that would
//! pull the file out from under them, such as a rename, takes it alone.
//!
//! The lock is on a file of its own, not the file it guards, since a save
//! replaces that file's inode. Lock files stay once made: deleting one while
//! another studio waits on it would let two studios lock different files.

use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::Context;

/// Held while this studio has a file open.
#[derive(Debug)]
pub struct Shared {
	_lock: File,
	at: PathBuf,
}

impl Shared {
	/// Whether `path` still names the file this holds open, which a link
	/// repointed since stops it doing.
	pub fn holds(&self, path: &Path) -> anyhow::Result<bool> {
		Ok(at(path)? == self.at)
	}
}

/// Held while this studio alone may change a file that no other has open.
#[derive(Debug)]
pub struct Exclusive {
	lock: File,
}

impl Exclusive {
	/// Whether this holds `path`'s lock too, as another name for the same
	/// file does on a case-insensitive system.
	pub fn holds(&self, path: &Path) -> anyhow::Result<bool> {
		let at = at(path)?;
		let ours = same_file::Handle::from_file(self.lock.try_clone()?)?;
		match same_file::Handle::from_path(&at) {
			Ok(theirs) => Ok(ours == theirs),
			Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
			Err(err) => Err(err).with_context(|| format!("reading {}", at.display())),
		}
	}
}

/// Hold the file at `path` open, waiting for any studio changing it alone,
/// which does only briefly. Refuses a file with no lock file yet in a folder
/// this studio cannot write, where it could not keep another from renaming
/// the file away.
pub fn share(path: &Path) -> anyhow::Result<Shared> {
	let at = at(path)?;
	let lock = match create(&at) {
		Ok(lock) => lock,
		Err(err) if read_only(&err) => {
			return Err(err).with_context(|| format!("cannot lock {}: its folder is read-only", path.display()));
		}
		Err(err) => return Err(err).with_context(|| format!("opening {}", at.display())),
	};
	lock.lock_shared()
		.with_context(|| format!("locking {}", at.display()))?;
	Ok(Shared { _lock: lock, at })
}

/// Hold the file at `path` alone, or `None` if another studio has it open.
pub fn take(path: &Path) -> anyhow::Result<Option<Exclusive>> {
	let at = at(path)?;
	let lock = create(&at).with_context(|| format!("opening {}", at.display()))?;
	match lock.try_lock() {
		Ok(()) => Ok(Some(Exclusive { lock })),
		Err(std::fs::TryLockError::WouldBlock) => Ok(None),
		Err(std::fs::TryLockError::Error(err)) => Err(err).with_context(|| format!("locking {}", at.display())),
	}
}

/// Opens `at`'s lock file, making it if missing, like the folder claim's.
/// One it cannot write is opened to read, which locks just the same; with no
/// lock file to open, the first error stands.
fn create(at: &Path) -> std::io::Result<File> {
	let err = match std::fs::OpenOptions::new()
		.create(true)
		.truncate(false)
		.write(true)
		.open(at)
	{
		Ok(lock) => return Ok(lock),
		Err(err) if read_only(&err) => err,
		Err(err) => return Err(err),
	};
	File::open(at).map_err(|_| err)
}

fn read_only(err: &std::io::Error) -> bool {
	matches!(
		err.kind(),
		std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
	)
}

/// Where `path`'s lock file is: `.{name}.open` beside the file every link
/// at `path` ends in, in its folder with links resolved, so each way of naming
/// the file finds the same lock. It never ends in `.toml`, so it is never read
/// as a show, nor names the folder claim's `.moq-studio.lock`.
fn at(path: &Path) -> anyhow::Result<PathBuf> {
	let file = crate::autosave::resolve(path).with_context(|| format!("reading {}", path.display()))?;
	let name = file
		.file_name()
		.with_context(|| format!("{} names no file", path.display()))?;
	let dir = match file.parent() {
		Some(dir) if !dir.as_os_str().is_empty() => dir,
		_ => Path::new("."),
	};
	let dir = dir
		.canonicalize()
		.with_context(|| format!("reading {}", dir.display()))?;
	let mut lock = std::ffi::OsString::from(".");
	lock.push(name);
	lock.push(".open");
	Ok(dir.join(lock))
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A file shared by any number of studios cannot be taken until each
	/// lets go, through any link to it.
	#[test]
	fn shares_until_taken() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let first = share(&path).unwrap();
		let second = share(&path).unwrap();
		assert!(take(&path).unwrap().is_none());
		drop(first);
		#[cfg(unix)]
		{
			let link = dir.path().join("link.toml");
			std::os::unix::fs::symlink(&path, &link).unwrap();
			assert!(take(&link).unwrap().is_none(), "the link finds the same lock");
		}
		drop(second);
		let taken = take(&path).unwrap().expect("free once no studio has it open");
		assert!(take(&path).unwrap().is_none(), "held alone");
		drop(taken);
	}

	/// A file with a long name has a lock, apart from the folder's claim.
	#[test]
	fn locks_any_name() {
		let dir = tempfile::tempdir().unwrap();
		let long = format!("{}.toml", "a".repeat(235));
		std::fs::write(dir.path().join(&long), "").unwrap();
		let _long = share(&dir.path().join(long)).unwrap();
		let _shared = share(&dir.path().join("moq-studio")).unwrap();
		let claim = File::create(dir.path().join(".moq-studio.lock")).unwrap();
		claim.try_lock().expect("the folder claim is free");
	}

	/// A lock file this account cannot write, as another account's under a
	/// strict umask, is shared through a read-only handle, which still blocks
	/// a rename.
	#[cfg(unix)]
	#[test]
	fn shares_a_read_only_lock_file() {
		use std::os::unix::fs::PermissionsExt;
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		drop(share(&path).unwrap());
		let lock = at(&path).unwrap();
		std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o444)).unwrap();
		let shared = share(&path).unwrap();
		assert!(take(&path).unwrap().is_none());
		drop(shared);
		assert!(take(&path).unwrap().is_some());
	}

	/// In a folder no studio may write, a file with no lock file is refused,
	/// but one whose read-only lock file another studio made still opens and
	/// still blocks a rename.
	#[cfg(unix)]
	#[test]
	fn refuses_a_read_only_folder() {
		use std::os::unix::fs::PermissionsExt;
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		drop(share(&path).unwrap());
		let other = dir.path().join("other.toml");
		std::fs::set_permissions(at(&path).unwrap(), std::fs::Permissions::from_mode(0o444)).unwrap();
		std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
		// Root writes it anyway, which leaves nothing to test.
		let writable = std::fs::write(dir.path().join("probe"), "").is_ok();
		let checked = (!writable).then(|| {
			let shared = share(&path);
			let taken = take(&path).map(|taken| taken.is_some());
			(shared, taken, share(&other))
		});
		std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
		if let Some((shared, taken, other)) = checked {
			let _shared = shared.expect("opens an existing lock file it cannot write");
			assert!(!taken.unwrap(), "its lock still blocks a rename");
			let err = other.expect_err("refuses with no lock file to share");
			assert!(format!("{err:#}").contains("read-only"), "{err:#}");
		}
	}
}
