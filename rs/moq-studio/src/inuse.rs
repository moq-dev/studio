//! Which studio has a show open, through a dot-file lock beside its scene
//! file: one at a time holds it, from before it reads the file until it
//! closes the show, and so does a rename. The system lets go of it when the
//! process ends, however it ends, so a crash leaves nothing locked.
//!
//! The lock is on a file of its own, not the file it guards, since a save
//! replaces that file's inode. Lock files stay once made: deleting one while
//! another studio opens it would let two studios lock different files.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use tokio::sync::watch;

/// Held while this studio alone may write a show.
#[derive(Debug)]
pub struct Lock(File);

impl Lock {
	/// Whether this is `path`'s lock too, as another name for the same
	/// file has on a case-insensitive system.
	pub fn holds(&self, path: &Path) -> anyhow::Result<bool> {
		let at = at(path)?;
		let ours = same_file::Handle::from_file(self.0.try_clone()?)?;
		match same_file::Handle::from_path(&at) {
			Ok(theirs) => Ok(ours == theirs),
			Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
			Err(err) => Err(err).with_context(|| format!("reading {}", at.display())),
		}
	}
}

/// Lock the show at `path`, or `None` while another studio, or another
/// holder in this one, has it. Refuses one with no lock file yet in a folder
/// this studio cannot write, where it could not keep another from it.
pub fn take(path: &Path) -> anyhow::Result<Option<Lock>> {
	let at = at(path)?;
	let lock = match create(&at) {
		Ok(lock) => lock,
		Err(err) if read_only(&err) => {
			return Err(err).with_context(|| format!("cannot lock {}: its folder is read-only", path.display()));
		}
		Err(err) => return Err(err).with_context(|| format!("opening {}", at.display())),
	};
	match lock.try_lock() {
		Ok(()) => Ok(Some(Lock(lock))),
		Err(std::fs::TryLockError::WouldBlock) => Ok(None),
		Err(std::fs::TryLockError::Error(err)) => Err(err).with_context(|| format!("locking {}", at.display())),
	}
}

/// How often [`wait`] looks: soon enough that a show reopens as its last
/// studio ends, and rarely enough to cost nothing.
const LOOK: Duration = Duration::from_millis(100);

/// Lock the show at `path` as [`take`] does, waiting while another studio has
/// it, with `held` true meanwhile, until nothing receives `held`. It looks
/// again and again, since a wait in the system for the lock could not end then.
pub async fn wait(path: &Path, held: &watch::Sender<bool>) -> anyhow::Result<Lock> {
	loop {
		let taken = take(path)?;
		held.send_replace(taken.is_none());
		if let Some(lock) = taken {
			return Ok(lock);
		}
		tokio::select! {
			// First, since the clock may be gone once the window is.
			biased;
			() = held.closed() => anyhow::bail!("{} is no longer waited for", path.display()),
			() = kio::clock::sleep(LOOK) => {}
		}
	}
}

/// Opens `at`'s lock file, making it if missing.
/// One it cannot write is opened to read, which locks just the same, but on
/// NFS, where the lock then fails; with no lock file to open, the first error
/// stands.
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
/// as a show.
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

	/// One holder at a time has a show, through any link to it.
	#[test]
	fn one_holder_at_a_time() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let held = take(&path).unwrap().expect("free");
		assert!(take(&path).unwrap().is_none());
		#[cfg(unix)]
		{
			let link = dir.path().join("link.toml");
			std::os::unix::fs::symlink(&path, &link).unwrap();
			assert!(take(&link).unwrap().is_none(), "the link finds the same lock");
			assert!(held.holds(&link).unwrap());
		}
		assert!(!held.holds(&dir.path().join("other.toml")).unwrap());
		drop(held);
		assert!(take(&path).unwrap().is_some(), "free once let go");
	}

	/// A wait for a show ends once its holder lets go, saying meanwhile that
	/// it is held, or once nobody waits any more.
	#[tokio::test(start_paused = true)]
	async fn waits_for_the_holder() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let (waiting, held) = watch::channel(false);
		let holder = take(&path).unwrap().expect("free");
		let mut wait = std::pin::pin!(wait(&path, &waiting));
		assert!(kio::clock::timeout(LOOK * 50, wait.as_mut()).await.is_err(), "held");
		assert!(*held.borrow());
		drop(holder);
		let _lock = wait.await.unwrap();
		assert!(!*held.borrow());
		assert!(take(&path).unwrap().is_none(), "taken by the wait");

		drop(held);
		assert!(super::wait(&path, &waiting).await.is_err(), "nobody waits");
	}

	/// A file with a long name has a lock.
	#[test]
	fn locks_a_long_name() {
		let dir = tempfile::tempdir().unwrap();
		let long = format!("{}.toml", "a".repeat(235));
		assert!(take(&dir.path().join(long)).unwrap().is_some());
	}

	/// A lock file this account cannot write, as another account's under a
	/// strict umask, still locks, even in a folder it cannot write, where a
	/// show with no lock file is refused.
	#[cfg(unix)]
	#[test]
	fn locks_through_a_read_only_lock_file() {
		use std::os::unix::fs::PermissionsExt;
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		drop(take(&path).unwrap());
		let other = dir.path().join("other.toml");
		std::fs::set_permissions(at(&path).unwrap(), std::fs::Permissions::from_mode(0o444)).unwrap();
		std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
		// Root writes it anyway, which leaves nothing to test.
		let writable = std::fs::write(dir.path().join("probe"), "").is_ok();
		let checked = (!writable).then(|| {
			let held = take(&path);
			let again = take(&path).map(|taken| taken.is_some());
			(held, again, take(&other))
		});
		std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
		if let Some((held, again, other)) = checked {
			let _held = held.unwrap().expect("opens an existing lock file it cannot write");
			assert!(!again.unwrap(), "held");
			let err = other.expect_err("refuses with no lock file");
			assert!(format!("{err:#}").contains("read-only"), "{err:#}");
		}
	}
}
