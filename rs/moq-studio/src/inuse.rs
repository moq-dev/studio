//! Which studios have a file open, through a lock file in a folder beside it: each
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
/// which does only briefly. Refuses a file in a folder this studio cannot
/// write, where it could not keep another from renaming the file away.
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
	Ok(Shared { _lock: lock })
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

/// Opens `at`'s lock file, making it and its folder if missing. Any account
/// that can write the show's folder can lock its shows, so what this makes
/// takes that folder's group and other permissions past the umask.
fn create(at: &Path) -> std::io::Result<File> {
	let dir = at.parent().expect("a lock file is in a folder");
	let show = dir.parent().expect("the lock folder is in a folder");
	match std::fs::create_dir(dir) {
		Ok(()) => widen(&File::open(dir)?, show, 0o077)?,
		Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
		Err(err) => return Err(err),
	}
	let mut options = std::fs::OpenOptions::new();
	options.write(true);
	match options.clone().create_new(true).open(at) {
		Ok(lock) => {
			widen(&lock, show, 0o066)?;
			Ok(lock)
		}
		Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => options.open(at),
		Err(err) => Err(err),
	}
}

/// Adds the `mask` bits `show` has to `made`, which only its maker may do.
#[cfg(unix)]
fn widen(made: &File, show: &Path, mask: u32) -> std::io::Result<()> {
	use std::os::unix::fs::PermissionsExt;
	let wanted = std::fs::metadata(show)?.permissions().mode() & mask;
	let mut perms = made.metadata()?.permissions();
	if perms.mode() & wanted != wanted {
		perms.set_mode(perms.mode() | wanted);
		made.set_permissions(perms)?;
	}
	Ok(())
}

/// Windows has no permission bits: what this makes inherits the folder's
/// access list, so it is already as writable as the folder.
#[cfg(not(unix))]
fn widen(_made: &File, _show: &Path, _mask: u32) -> std::io::Result<()> {
	Ok(())
}

fn read_only(err: &std::io::Error) -> bool {
	matches!(
		err.kind(),
		std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
	)
}

/// The folder (hidden on Unix) beside a file that holds its lock file, under the
/// file's own name, which any name the file has fits.
const DIR: &str = ".moq-studio.open";

/// Where `path`'s lock file is: under [`DIR`] beside the file every link at
/// `path` ends in, in its folder with links resolved, so each way of naming
/// the file finds the same lock.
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
	Ok(dir.join(DIR).join(name))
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

	/// A file with the longest name a folder holds has a lock, apart from
	/// the folder's claim.
	#[test]
	fn locks_any_name() {
		let dir = tempfile::tempdir().unwrap();
		let long = format!("{}.toml", "a".repeat(250));
		std::fs::write(dir.path().join(&long), "").unwrap();
		let _long = share(&dir.path().join(long)).unwrap();
		let _shared = share(&dir.path().join("moq-studio")).unwrap();
		let claim = File::create(dir.path().join(".moq-studio.lock")).unwrap();
		claim.try_lock().expect("the folder claim is free");
	}

	/// In a folder its group may write, the lock folder and lock file are
	/// group-writable too, whatever the umask, so another account in the group
	/// can open the show.
	#[cfg(unix)]
	#[test]
	fn shares_a_group_writable_folder() {
		use std::os::unix::fs::PermissionsExt;
		let dir = tempfile::tempdir().unwrap();
		std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
		let _shared = share(&dir.path().join("show.toml")).unwrap();
		let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
		assert_eq!(mode(dir.path().join(DIR)) & 0o070, 0o070);
		assert_eq!(mode(dir.path().join(DIR).join("show.toml")) & 0o060, 0o060);
		// Nothing the folder withholds from others is given to them.
		assert_eq!(mode(dir.path().join(DIR)) & 0o002, 0);
		// As a umask of 022 or stricter leaves a file it makes.
		let made = dir.path().join("made");
		std::fs::write(&made, "").unwrap();
		std::fs::set_permissions(&made, std::fs::Permissions::from_mode(0o644)).unwrap();
		widen(&File::open(&made).unwrap(), dir.path(), 0o066).unwrap();
		assert_eq!(mode(made), 0o664);
	}

	/// In a folder no studio may write, a file is refused, even one whose
	/// lock file another studio made.
	#[cfg(unix)]
	#[test]
	fn refuses_a_read_only_folder() {
		use std::os::unix::fs::PermissionsExt;
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let made = share(&path).unwrap();
		let other = dir.path().join("other.toml");
		std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
		std::fs::set_permissions(dir.path().join(DIR), std::fs::Permissions::from_mode(0o555)).unwrap();
		std::fs::set_permissions(
			dir.path().join(DIR).join("show.toml"),
			std::fs::Permissions::from_mode(0o444),
		)
		.unwrap();
		// Root writes it anyway, which leaves nothing to test.
		let writable = create(&dir.path().join("probe")).is_ok();
		let shared = (!writable).then(|| (share(&path), share(&other)));
		std::fs::set_permissions(dir.path().join(DIR), std::fs::Permissions::from_mode(0o755)).unwrap();
		std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
		if let Some((shared, other)) = shared {
			let err = shared.expect_err("refuses an existing lock file it cannot write");
			assert!(format!("{err:#}").contains("read-only"), "{err:#}");
			other.expect_err("refuses with no lock file to share");
		}
		drop(made);
	}
}
