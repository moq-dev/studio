//! Which studios have a file open, through a hidden lock file beside it: each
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
}

/// Held while this studio alone may change a file that no other has open.
#[derive(Debug)]
pub struct Exclusive {
	_lock: File,
}

/// Hold the file at `path` open, waiting for any studio changing it alone,
/// which does only briefly.
pub fn share(path: &Path) -> anyhow::Result<Shared> {
	let (lock, at) = open(path)?;
	lock.lock_shared()
		.with_context(|| format!("locking {}", at.display()))?;
	Ok(Shared { _lock: lock })
}

/// Hold the file at `path` alone, or `None` if another studio has it open.
pub fn take(path: &Path) -> anyhow::Result<Option<Exclusive>> {
	let (lock, at) = open(path)?;
	match lock.try_lock() {
		Ok(()) => Ok(Some(Exclusive { _lock: lock })),
		Err(std::fs::TryLockError::WouldBlock) => Ok(None),
		Err(std::fs::TryLockError::Error(err)) => Err(err).with_context(|| format!("locking {}", at.display())),
	}
}

/// The lock file for `path`, opened. It sits beside the file every link at
/// `path` ends in, in its folder with links resolved, so each way of naming
/// the file finds the same lock.
fn open(path: &Path) -> anyhow::Result<(File, PathBuf)> {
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
	let mut lock_name = std::ffi::OsString::from(".");
	lock_name.push(name);
	lock_name.push(".lock");
	let at = dir.join(lock_name);
	let lock = std::fs::OpenOptions::new()
		.create(true)
		.truncate(false)
		.write(true)
		.open(&at)
		.with_context(|| format!("opening {}", at.display()))?;
	Ok((lock, at))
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
}
