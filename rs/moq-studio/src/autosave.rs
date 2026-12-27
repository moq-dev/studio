//! The scene file, written once the collection settles after a change.
//!
//! Each edit to the collection is recorded in [`Edits`], and the file is
//! written [`QUIET`] after the last one, or [`LIMIT`] after the first unsaved
//! one if the edits never pause. A write compares the serialized collection
//! with what the file holds, so a change undone before it is written writes
//! nothing.
//!
//! One studio writes a show: it holds the show's [lock](crate::inuse) from
//! before it reads the file until it closes, and a second one is refused. A
//! change made outside the studio, such as by hand, is never written over:
//! each write first checks that the file still holds what the studio last
//! read or wrote there, and fails until it does again. A file deleted outside
//! the studio holds nothing to lose, so it is written again.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::task::Poll;
use std::time::Duration;

use anyhow::Context;
use kio::clock::Instant;
use moq_scene::Collection;

/// How long the collection must go unchanged before it is written, so a burst
/// such as a slider drag becomes one write.
pub const QUIET: Duration = Duration::from_secs(1);

/// The longest an edit waits for the collection to settle, so a continuous
/// drag is still written: the most edits a crash loses.
pub const LIMIT: Duration = Duration::from_secs(5);

/// The edits not yet written, shared by the studio's edit path and the autosave.
#[derive(Clone, Default)]
pub struct Edits(kio::Shared<Option<Unsaved>>);

#[derive(Clone, Copy)]
struct Unsaved {
	first: Instant,
	last: Instant,
}

impl Unsaved {
	/// [`QUIET`] after the last edit, but no later than [`LIMIT`] after the
	/// first. Another edit only moves it later.
	fn deadline(&self) -> Instant {
		(self.last.saturating_add(QUIET)).min(self.first.saturating_add(LIMIT))
	}
}

impl Edits {
	/// Note an edit to the collection, to be written once it settles.
	pub fn record(&self) {
		let now = kio::clock::now();
		let mut unsaved = self.0.lock();
		match unsaved.as_mut() {
			Some(unsaved) => unsaved.last = now,
			None => *unsaved = Some(Unsaved { first: now, last: now }),
		}
	}

	/// When the unsaved edits are due, if there are any.
	fn deadline(&self) -> Option<Instant> {
		self.0.read().as_ref().map(Unsaved::deadline)
	}

	/// Wait for an unsaved edit, and return when it is due.
	async fn next(&self) -> Instant {
		let unsaved = self
			.0
			.wait(|unsaved| match unsaved.is_some() {
				true => Poll::Ready(()),
				false => Poll::Pending,
			})
			.await;
		unsaved.expect("waited for an edit").deadline()
	}

	/// Wait until the unsaved edits are due.
	async fn due(&self) {
		let mut deadline = self.next().await;
		// Another edit only moves the deadline later, so sleep until it holds.
		loop {
			kio::clock::sleep_until(deadline).await;
			match self.deadline() {
				Some(next) if next > deadline => deadline = next,
				_ => return,
			}
		}
	}
}

pub struct Autosave {
	path: PathBuf,
	/// Held across each save, so two never interleave.
	written: Mutex<Written>,
	edits: Edits,
	/// Why the last save failed, until one succeeds.
	error: Mutex<Option<String>>,
}

struct Written {
	/// The show's lock, without which nothing is written; `None` once
	/// [closed](Autosave::close).
	lock: Option<crate::inuse::Lock>,
	/// The collection the file holds, serialized as the studio writes it.
	/// `None` until the file exists.
	collection: Option<String>,
	/// Exactly what the file held when the studio last read or wrote it, so
	/// anything else there is an outside edit. Compared by content, not time,
	/// so the studio's own write never reads as one. `None` for a missing file.
	disk: Option<Vec<u8>>,
	/// Whether the file was renamed into place without a sync, so it must be
	/// written again though it holds the collection.
	unsynced: bool,
}

impl Autosave {
	/// Lock the show at `path` and read its scene file, or start a new
	/// collection if there is none yet; the first save creates it, unless
	/// another program did meanwhile. Refused while another studio has the show
	/// open.
	pub fn open(path: PathBuf) -> anyhow::Result<(Self, Collection)> {
		let lock = crate::inuse::take(&path)?
			.with_context(|| format!("{} is open in another window; close it there first", path.display()))?;
		Self::locked(path, lock)
	}

	/// [`open`](Self::open) the show at `path`, whose `lock` is held already.
	pub fn locked(path: PathBuf, lock: crate::inuse::Lock) -> anyhow::Result<(Self, Collection)> {
		// Under the lock, so a rename under way has landed, and what is read is
		// what the last studio to write it left.
		let disk = read(&path)?;
		let (collection, written) = match &disk {
			Some(bytes) => {
				let collection = parse(&path, bytes)?;
				// Kept as the studio would write it, not as the file spells it, so
				// a hand-written file is rewritten only once the collection changes.
				let written = collection.to_toml()?;
				(collection, Some(written))
			}
			None => (Collection::new(), None),
		};
		let autosave = Self {
			path,
			written: Mutex::new(Written {
				lock: Some(lock),
				collection: written,
				disk,
				unsynced: false,
			}),
			edits: Edits::default(),
			error: Mutex::new(None),
		};
		Ok((autosave, collection))
	}

	pub fn path(&self) -> &Path {
		&self.path
	}

	/// Write the show no more, and let another studio open or rename it,
	/// without waiting for every holder of the engine to let go.
	pub fn close(&self) {
		self.written.lock().unwrap().lock = None;
	}

	/// Whether the scene file exists, as the studio last read or wrote it.
	pub fn exists(&self) -> bool {
		self.written.lock().unwrap().disk.is_some()
	}

	/// Where the studio records its edits to the collection.
	pub fn edits(&self) -> Edits {
		self.edits.clone()
	}

	/// Why the last save failed, until one succeeds.
	pub fn error(&self) -> Option<String> {
		self.error.lock().unwrap().clone()
	}

	/// Write the collection `text` serializes, unless the file already holds
	/// it. Fails, leaving the file as it is, if it changed outside the studio
	/// or cannot be written. A failure stays in [`Self::error`] until a save
	/// succeeds, and is tried again once the collection is quiet.
	pub fn save(&self, text: impl FnOnce() -> anyhow::Result<String>) -> anyhow::Result<()> {
		let mut written = self.written.lock().unwrap();
		// Before serializing, so an edit made after it is recorded anew.
		self.edits.0.lock().take();
		let result = text().and_then(|text| self.write(&mut written, text));

		let error = result.as_ref().err().map(|err| format!("{err:#}"));
		let mut last = self.error.lock().unwrap();
		// Logged once, not on every failed attempt.
		if error.is_some() && *last != error {
			tracing::error!(error = error.as_deref(), "autosave failed");
		}
		*last = error;
		if result.is_err() {
			self.edits.record();
		}
		result
	}

	fn write(&self, written: &mut Written, text: String) -> anyhow::Result<()> {
		anyhow::ensure!(written.lock.is_some(), "{} is closed", self.path.display());
		let now = read(&self.path)?;
		if now.is_some() && !written.unsynced && written.collection.as_ref() == Some(&text) {
			return Ok(());
		}
		let outside = || format!("{} changed outside the studio", self.path.display());
		// Before anything is written, as a refused save is tried every second.
		anyhow::ensure!(now.is_none() || now == written.disk, outside());
		if now.is_none() && written.disk.is_some() {
			tracing::warn!(path = %self.path.display(), "the scene file was deleted outside the studio; writing it again");
		}
		let context = || format!("writing {}", self.path.display());
		let dir = write(&self.path, &text, Over::Only(written.disk.as_deref()))
			.with_context(context)?
			.with_context(outside)?;
		// Noted only once it is in place, so a failed write leaves an outside
		// edit still told apart from the studio's own file.
		written.disk = Some(text.clone().into_bytes());
		written.collection = Some(text);
		written.unsynced = true;
		sync(&dir).with_context(context)?;
		written.unsynced = false;
		Ok(())
	}

	/// Save what `text` serializes now, which creates a missing scene file,
	/// and then whenever the recorded edits are due.
	pub async fn run(&self, text: impl Fn() -> anyhow::Result<String>) {
		loop {
			// Kept for the window until a save succeeds.
			let _ = self.save(&text);
			self.edits.due().await;
		}
	}
}

/// What a [`write`]'s temporary file adds to the name of the file it replaces,
/// with a dot on either side of that name and random characters between.
const SUFFIX: &str = ".autosave";
const RANDOM: usize = 6;

/// Refuse a `path` that leaves no room for the temporary file a [`write`] to it
/// goes through: in the 255 bytes a name has on most filesystems, and on
/// Windows in the length of a whole path.
pub(crate) fn fits(path: &Path) -> anyhow::Result<()> {
	const ADDED: usize = 2 + RANDOM + SUFFIX.len();
	let name = path.file_name().unwrap_or_default().len();
	anyhow::ensure!(name + ADDED <= 255, "that name is too long");
	// `std` opens a longer path, but `tempfile` renames through the plain one,
	// which Windows holds to 260 UTF-16 units with its terminator unless it is
	// verbatim (`\\?\`). The `longPathAware` manifest lifts this only where the
	// system allows long paths too, which is off by default.
	#[cfg(windows)]
	{
		use std::os::windows::ffi::OsStrExt;
		use std::path::Component;

		let path = std::path::absolute(resolve(path)?)?;
		let verbatim =
			matches!(path.components().next(), Some(Component::Prefix(prefix)) if prefix.kind().is_verbatim());
		let units = path.as_os_str().encode_wide().count();
		anyhow::ensure!(
			verbatim || units + ADDED < 260,
			"that name makes the show's path too long for Windows"
		);
	}
	Ok(())
}

/// Read the file at `path`, or `None` if there is none.
fn read(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
	match std::fs::read(path) {
		Ok(bytes) => Ok(Some(bytes)),
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
		Err(err) => Err(std::io::Error::new(
			err.kind(),
			format!("reading {}: {err}", path.display()),
		)),
	}
}

fn parse(path: &Path, bytes: &[u8]) -> anyhow::Result<Collection> {
	let text = std::str::from_utf8(bytes).with_context(|| format!("loading {}", path.display()))?;
	Collection::from_toml(text).with_context(|| format!("loading {}", path.display()))
}

/// What a [`write`] may replace.
#[derive(Clone, Copy)]
enum Over<'a> {
	/// Whatever is there.
	Any,
	/// No file, or one holding exactly this.
	Only(Option<&'a [u8]>),
}

/// Replace the file at `path` with `text` all at once, so a crash or a full
/// disk leaves either the old file or the new one, never part of either.
/// Returns the directory to [`sync`] once the caller notes the rename, or
/// `None`, leaving the file as it is, if `over` does not allow replacing it.
fn write(path: &Path, text: &str, over: Over) -> std::io::Result<Option<PathBuf>> {
	let path = resolve(path)?;
	let existing = match std::fs::metadata(&path) {
		Ok(metadata) => {
			// Refused as a write in place would be, so a read-only scene file
			// is not replaced.
			std::fs::OpenOptions::new().write(true).open(&path)?;
			Some(metadata.permissions())
		}
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
		Err(err) => return Err(err),
	};
	let dir = match path.parent() {
		Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
		_ => PathBuf::from("."),
	};

	// Named uniquely and created exclusively, so another program saving the
	// same file never writes into this one.
	let mut prefix = std::ffi::OsString::from(".");
	prefix.push(path.file_name().unwrap_or_default());
	prefix.push(".");
	let mut builder = tempfile::Builder::new();
	builder.prefix(&prefix).suffix(SUFFIX).rand_bytes(RANDOM);
	// A new file gets the umask's permissions, like any other.
	#[cfg(unix)]
	if existing.is_none() {
		use std::os::unix::fs::PermissionsExt;
		builder.permissions(std::fs::Permissions::from_mode(0o666));
	}
	// Its error names the file, which is another each try, so a save failing
	// over and over would never read as the same failure.
	let file = builder
		.tempfile_in(&dir)
		.map_err(|err| std::io::Error::from(err.kind()))?;
	// It replaces the old file, so it takes its permissions.
	if let Some(permissions) = existing {
		file.as_file().set_permissions(permissions)?;
	}
	file.as_file().write_all(text.as_bytes())?;
	// On disk before the rename, so a power loss cannot leave the new name
	// pointing at an empty file.
	file.as_file().sync_all()?;
	if let Over::Only(held) = over {
		// As late as it can be. An edit landing between this and the rename is
		// still lost, since nothing binds every editor to a lock, except that a
		// file made meanwhile is never replaced.
		match read(&path)? {
			Some(now) if Some(now.as_slice()) != held => return Ok(None),
			Some(_) => {}
			None => {
				return match file.persist_noclobber(&path) {
					Ok(_) => Ok(Some(dir)),
					Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
					Err(err) => Err(err.error),
				};
			}
		}
	}
	file.persist(&path)?;
	Ok(Some(dir))
}

/// Write `text` to the file at `path` whole, as a save does: through any
/// symlinks there, keeping the permissions of a file it replaces. An error
/// means the old file is still there.
pub(crate) fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
	if let Some(dir) = write(path, text, Over::Any)? {
		sync_or_log(&dir);
	}
	Ok(())
}

/// Write `text` to a new file at `path` as [`write_file`] does, or say false,
/// leaving the file as it is, if there is one.
pub(crate) fn write_new(path: &Path, text: &str) -> std::io::Result<bool> {
	let dir = write(path, text, Over::Only(None))?;
	if let Some(dir) = &dir {
		sync_or_log(dir);
	}
	Ok(dir.is_some())
}

/// [`sync`] `dir` after a file there was replaced, which a failure to sync
/// does not undo, so it is only logged.
fn sync_or_log(dir: &Path) {
	if let Err(err) = sync(dir) {
		tracing::warn!(%err, dir = %dir.display(), "cannot sync a folder after writing into it");
	}
}

/// Sync the directory `dir` a file was renamed into, so a power loss cannot
/// undo the rename.
fn sync(dir: &Path) -> std::io::Result<()> {
	#[cfg(unix)]
	std::fs::File::open(dir)?.sync_all()?;
	#[cfg(not(unix))]
	let _ = dir;
	Ok(())
}

/// The file a chain of symlinks at `path` ends in, which need not exist yet,
/// so a save replaces that file and every link survives.
pub(crate) fn resolve(path: &Path) -> std::io::Result<PathBuf> {
	let mut path = path.to_path_buf();
	// Linux's own limit on links followed in one lookup.
	for _ in 0..40 {
		match std::fs::symlink_metadata(&path) {
			Ok(metadata) if metadata.file_type().is_symlink() => {
				let target = std::fs::read_link(&path)?;
				// Relative to the link's directory; an absolute target replaces it.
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
	use std::sync::Arc;

	use super::*;

	fn collection(scene: &str) -> Collection {
		let mut collection = Collection::new();
		collection.scenes.push(moq_scene::Scene::new(scene));
		collection
	}

	/// Save `collection`.
	fn save(autosave: &Autosave, collection: &Collection) -> anyhow::Result<()> {
		autosave.save(|| Ok(collection.to_toml()?))
	}

	fn text(path: &Path) -> String {
		std::fs::read_to_string(path).unwrap()
	}

	/// The files in `dir`, but the lock files open shows keep.
	fn names(dir: &Path) -> Vec<std::ffi::OsString> {
		let mut names: Vec<_> = std::fs::read_dir(dir)
			.unwrap()
			.map(|e| e.unwrap().file_name())
			.filter(|name| !name.to_string_lossy().ends_with(".open"))
			.collect();
		names.sort();
		names
	}

	#[test]
	fn creates_a_missing_file_and_rewrites_only_a_change() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let (autosave, opened) = Autosave::open(path.clone()).unwrap();
		assert_eq!(opened, Collection::new());
		save(&autosave, &opened).unwrap();
		assert_eq!(text(&path), Collection::new().to_toml().unwrap());

		save(&autosave, &collection("Second")).unwrap();
		assert_eq!(text(&path), collection("Second").to_toml().unwrap());
		assert_eq!(
			names(dir.path()),
			["show.toml"],
			"the temporary file is renamed into place, and no history is written"
		);
	}

	/// A scene file another program creates after the studio found none is an
	/// outside edit, not replaced by the new show's collection.
	#[test]
	fn leaves_a_file_created_since_it_found_none() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let (autosave, _) = Autosave::open(path.clone()).unwrap();
		assert!(!autosave.exists());

		std::fs::write(&path, HAND_WRITTEN).unwrap();
		let err = format!("{:#}", save(&autosave, &collection("Proposed")).unwrap_err());
		assert!(err.contains("changed outside the studio"), "{err}");
		assert_eq!(text(&path), HAND_WRITTEN);
		assert!(!autosave.exists(), "the studio has not read it");
	}

	/// A new file gets the permissions any new file would, not a temporary
	/// file's owner-only ones.
	#[cfg(unix)]
	#[test]
	fn creates_a_file_with_the_umask_permissions() {
		use std::os::unix::fs::PermissionsExt;

		let dir = tempfile::tempdir().unwrap();
		let plain = dir.path().join("plain");
		std::fs::File::create(&plain).unwrap();
		let path = dir.path().join("show.toml");
		let (autosave, opened) = Autosave::open(path.clone()).unwrap();
		save(&autosave, &opened).unwrap();

		let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
		assert_eq!(mode(&path), mode(&plain));
	}

	const HAND_WRITTEN: &str = "# my show\nversion = 1\ncanvas = { width = 1280, height = 720, framerate = 30 }\n\n[[scenes]]\nname = \"Main\"\n";

	#[test]
	fn a_removed_source_refuses_the_show_without_rewriting_it() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let show = format!("{HAND_WRITTEN}\n[sources.highlights]\nkind = \"replay\"\n");
		std::fs::write(&path, &show).unwrap();

		let error = format!("{:#}", Autosave::open(path.clone()).err().expect("unsupported source"));
		assert!(error.contains("show.toml") && error.contains("replay"), "{error}");
		assert_eq!(text(&path), show);
	}

	/// A hand-written file keeps its comments and layout until the collection
	/// it describes changes.
	#[test]
	fn leaves_a_hand_written_file_alone_until_an_edit() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		std::fs::write(&path, HAND_WRITTEN).unwrap();

		let (autosave, opened) = Autosave::open(path.clone()).unwrap();
		save(&autosave, &opened).unwrap();
		assert_eq!(text(&path), HAND_WRITTEN);
		save(&autosave, &collection("Edited")).unwrap();
		assert_eq!(text(&path), collection("Edited").to_toml().unwrap());
	}

	/// An autosave running over a collection the test edits, as the engine's
	/// does over the studio's.
	struct Running {
		autosave: Arc<Autosave>,
		collection: Arc<Mutex<Collection>>,
		task: tokio::task::JoinHandle<()>,
	}

	impl Running {
		async fn start(path: PathBuf) -> Self {
			Self::with(Autosave::open(path).unwrap()).await
		}

		/// Run an autosave already open.
		async fn with((autosave, collection): (Autosave, Collection)) -> Self {
			let autosave = Arc::new(autosave);
			let collection = Arc::new(Mutex::new(collection));
			let task = tokio::spawn({
				let autosave = autosave.clone();
				let collection = collection.clone();
				async move { autosave.run(|| Ok(collection.lock().unwrap().to_toml()?)).await }
			});
			// Its first save, at once.
			tokio::task::yield_now().await;
			Self {
				autosave,
				collection,
				task,
			}
		}

		/// Add a scene, as an edit in the studio would, and return the
		/// collection it leaves serialized.
		fn edit(&self, scene: &str) -> String {
			let mut collection = self.collection.lock().unwrap();
			collection.scenes.push(moq_scene::Scene::new(scene));
			self.autosave.edits().record();
			collection.to_toml().unwrap()
		}

		/// Take the newest scene out again, as an undo in the studio would.
		fn undo(&self) {
			self.collection.lock().unwrap().scenes.pop();
			self.autosave.edits().record();
		}
	}

	impl Drop for Running {
		fn drop(&mut self) {
			self.task.abort();
		}
	}

	/// A burst of edits is written once, a quiet second after the last, and
	/// the studio's own writes never read as an outside edit.
	#[tokio::test(start_paused = true)]
	async fn writes_once_the_edits_pause() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let running = Running::start(path.clone()).await;
		let created = Collection::new().to_toml().unwrap();
		assert_eq!(text(&path), created, "a missing file is created at once");

		running.edit("A");
		kio::clock::sleep(QUIET / 2).await;
		let last = running.edit("B");
		kio::clock::sleep(QUIET - Duration::from_millis(100)).await;
		assert_eq!(text(&path), created, "written before the edits paused");
		kio::clock::sleep(Duration::from_millis(200)).await;
		assert_eq!(text(&path), last);

		let last = running.edit("C");
		kio::clock::sleep(QUIET * 2).await;
		assert_eq!(text(&path), last);
		assert_eq!(running.autosave.error(), None);
	}

	/// Edits that never pause are still written, [`LIMIT`] after the first.
	#[tokio::test(start_paused = true)]
	async fn writes_continuous_edits_within_the_limit() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let running = Running::start(path.clone()).await;
		let created = text(&path);

		// Off the limit's beat, so no edit lands on it.
		let every = QUIET * 2 / 5;
		let mut elapsed = Duration::ZERO;
		let mut last = None;
		while elapsed < LIMIT {
			assert_eq!(text(&path), created, "written before the limit");
			last = Some(running.edit(&elapsed.as_millis().to_string()));
			kio::clock::sleep(every).await;
			elapsed += every;
		}
		// Past the limit, and less than a quiet second after the last edit.
		assert_eq!(Some(text(&path)), last);
	}

	/// A failed write shows until a retry, a quiet second later, succeeds.
	#[tokio::test(start_paused = true)]
	async fn retries_a_failed_write_until_one_succeeds() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("missing").join("show.toml");
		// Opened while the folder is there for its lock file, then gone.
		std::fs::create_dir(path.parent().unwrap()).unwrap();
		let opened = Autosave::open(path.clone()).unwrap();
		std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
		let running = Running::with(opened).await;
		assert!(running.autosave.error().unwrap().contains("show.toml"));

		std::fs::create_dir(path.parent().unwrap()).unwrap();
		kio::clock::sleep(QUIET - Duration::from_millis(100)).await;
		assert!(!path.exists(), "retried before the collection was quiet");
		kio::clock::sleep(Duration::from_millis(200)).await;
		assert_eq!(running.autosave.error(), None);
		assert!(path.exists());
	}

	/// An outside edit is never written over, on a retry or on quit, and
	/// the save says why, until the file is back as it was, or gone, or the
	/// studio's own edit is undone. One made with nothing unsaved is left as
	/// it is.
	#[tokio::test(start_paused = true)]
	async fn never_writes_over_an_outside_edit() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let running = Running::start(path.clone()).await;
		let created = text(&path);

		std::fs::write(&path, HAND_WRITTEN).unwrap();
		kio::clock::sleep(LIMIT).await;
		assert_eq!(text(&path), HAND_WRITTEN);
		assert_eq!(running.autosave.error(), None, "nothing to save");

		let mine = running.edit("Mine");
		let refused = |running: &Running| {
			let error = running.autosave.error().expect("the save is refused");
			assert!(error.contains("changed outside the studio"), "{error}");
			assert_eq!(text(&path), HAND_WRITTEN);
			assert_eq!(names(dir.path()), ["show.toml"], "nothing is left beside it");
		};
		kio::clock::sleep(LIMIT * 2).await;
		refused(&running);
		let quit = (running.autosave).save(|| Ok(running.collection.lock().unwrap().to_toml()?));
		assert!(quit.is_err());
		refused(&running);

		running.undo();
		kio::clock::sleep(QUIET * 2).await;
		assert_eq!(running.autosave.error(), None, "nothing to save again");
		assert_eq!(text(&path), HAND_WRITTEN);

		running.edit("Mine");
		kio::clock::sleep(QUIET * 2).await;
		refused(&running);
		std::fs::write(&path, &created).unwrap();
		kio::clock::sleep(QUIET * 2).await;
		assert_eq!(running.autosave.error(), None, "the file is as the studio left it");
		assert_eq!(text(&path), mine);

		// Moved aside, the outside edit is safe, and the studio's is written.
		let mine = running.edit("More");
		std::fs::write(&path, HAND_WRITTEN).unwrap();
		kio::clock::sleep(QUIET * 2).await;
		refused(&running);
		std::fs::rename(&path, dir.path().join("theirs.toml")).unwrap();
		kio::clock::sleep(QUIET * 2).await;
		assert_eq!(running.autosave.error(), None);
		assert_eq!(text(&path), mine);
		assert_eq!(text(&dir.path().join("theirs.toml")), HAND_WRITTEN);
	}

	/// An outside edit landing after a save's first look, as the new file is
	/// about to replace the old one, is still left as it is, and so is a file
	/// made where there was none.
	#[test]
	fn checks_again_before_replacing_the_file() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		std::fs::write(&path, HAND_WRITTEN).unwrap();
		for held in [None, Some(&b"what the studio wrote"[..])] {
			assert!(write(&path, "mine", Over::Only(held)).unwrap().is_none());
			assert_eq!(text(&path), HAND_WRITTEN);
			assert_eq!(names(dir.path()), ["show.toml"], "the temporary file is removed");
		}
		assert!(!write_new(&path, "mine").unwrap());
		assert_eq!(text(&path), HAND_WRITTEN);
		let held = Some(HAND_WRITTEN.as_bytes());
		assert!(write(&path, "mine", Over::Only(held)).unwrap().is_some());
		assert_eq!(text(&path), "mine");
	}

	/// A failed write leaves the file whole and says why, and forgets neither
	/// that the studio's edit is unsaved nor that an outside one is not its
	/// own, so no retry writes over it.
	#[cfg(unix)]
	#[test]
	fn a_failed_write_keeps_the_file_and_the_outside_edit() {
		use std::os::unix::fs::PermissionsExt;

		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let (autosave, opened) = Autosave::open(path.clone()).unwrap();
		save(&autosave, &opened).unwrap();
		let before = text(&path);

		let mode = |mode| std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).unwrap();
		mode(0o555);
		if std::fs::write(dir.path().join("probe"), "").is_ok() {
			return mode(0o755); // Running as root, which may write it anyway.
		}
		let mine = collection("Mine");
		let failed = save(&autosave, &mine);
		let shown = autosave.error();
		let retried = save(&autosave, &mine);
		let still_shown = autosave.error();
		// The file itself can still be written in place, by another program.
		let kept = text(&path);
		std::fs::write(&path, HAND_WRITTEN).unwrap();
		let failed_again = save(&autosave, &mine);
		mode(0o755);
		assert!(format!("{:#}", failed.unwrap_err()).contains("show.toml"));
		assert!(retried.is_err());
		assert_eq!(still_shown, shown, "the same failure reads the same each try");
		assert_eq!(kept, before, "the old file is whole");
		assert!(failed_again.is_err());

		let err = format!("{:#}", save(&autosave, &mine).unwrap_err());
		assert!(err.contains("changed outside the studio"), "{err}");
		assert!(autosave.error().is_some());
		assert_eq!(text(&path), HAND_WRITTEN);

		std::fs::write(&path, &before).unwrap();
		save(&autosave, &mine).unwrap();
		assert_eq!(autosave.error(), None);
		assert_eq!(text(&path), mine.to_toml().unwrap());
	}

	/// A scene file that cannot be read shows as a failed save until it can.
	#[cfg(unix)]
	#[tokio::test(start_paused = true)]
	async fn shows_a_file_it_cannot_read() {
		use std::os::unix::fs::PermissionsExt;

		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let running = Running::start(path.clone()).await;
		std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
		if std::fs::File::open(&path).is_ok() {
			return; // Running as root, which may read it anyway.
		}

		let mine = running.edit("Mine");
		kio::clock::sleep(QUIET + Duration::from_millis(100)).await;
		let error = running.autosave.error().unwrap();
		assert!(error.contains("show.toml"), "{error}");

		std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
		kio::clock::sleep(QUIET + Duration::from_millis(100)).await;
		assert_eq!(running.autosave.error(), None);
		assert_eq!(text(&path), mine);
	}

	/// A file deleted outside the studio holds nothing to keep, so the next
	/// save writes it again, on quit even with nothing unsaved.
	#[tokio::test(start_paused = true)]
	async fn writes_a_deleted_file_again() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let running = Running::start(path.clone()).await;

		std::fs::remove_file(&path).unwrap();
		let saved = running.edit("A");
		kio::clock::sleep(QUIET + Duration::from_millis(100)).await;
		assert_eq!(text(&path), saved);

		std::fs::remove_file(&path).unwrap();
		(running.autosave)
			.save(|| Ok(running.collection.lock().unwrap().to_toml()?))
			.unwrap();
		assert_eq!(text(&path), saved);
	}

	/// A rename whose directory cannot be synced still replaced the file, so
	/// once the directory can be synced, the studio's own file is no outside
	/// edit, and it is written again so the save is durable.
	#[cfg(unix)]
	#[test]
	fn remembers_a_rename_it_could_not_sync() {
		use std::os::unix::fs::{MetadataExt, PermissionsExt};

		let dir = tempfile::tempdir().unwrap();
		let show = dir.path().join("show");
		std::fs::create_dir(&show).unwrap();
		let path = show.join("show.toml");
		let (autosave, opened) = Autosave::open(path.clone()).unwrap();
		save(&autosave, &opened).unwrap();

		// Files can be created and renamed in it, but it cannot be opened to sync.
		let mode = |mode| std::fs::set_permissions(&show, std::fs::Permissions::from_mode(mode)).unwrap();
		mode(0o333);
		if std::fs::File::open(&show).is_ok() {
			return mode(0o755); // Running as root, which may open it anyway.
		}
		let mine = collection("Mine");
		let err = save(&autosave, &mine);
		mode(0o755);
		let err = format!("{:#}", err.unwrap_err());
		assert!(err.contains("show.toml"), "{err}");
		assert_eq!(text(&path), mine.to_toml().unwrap(), "renamed before the sync failed");

		let inode = || std::fs::metadata(&path).unwrap().ino();
		let renamed = inode();
		save(&autosave, &mine).unwrap();
		assert_eq!(autosave.error(), None);
		assert_ne!(inode(), renamed, "written again, so its rename is synced");
		assert_eq!(text(&path), mine.to_toml().unwrap());
	}

	#[cfg(unix)]
	#[test]
	fn writes_through_a_symlink_and_keeps_permissions() {
		use std::os::unix::fs::PermissionsExt;

		let dir = tempfile::tempdir().unwrap();
		let target = dir.path().join("target.toml");
		std::fs::write(&target, Collection::new().to_toml().unwrap()).unwrap();
		std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
		let link = dir.path().join("show.toml");
		std::os::unix::fs::symlink(&target, &link).unwrap();

		let (autosave, _) = Autosave::open(link.clone()).unwrap();
		save(&autosave, &collection("Edited")).unwrap();
		// Written through the link, so its own write reads as no outside edit.
		save(&autosave, &collection("Again")).unwrap();

		assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
		assert_eq!(text(&target), collection("Again").to_toml().unwrap());
		let mode = std::fs::metadata(&target).unwrap().permissions().mode();
		assert_eq!(mode & 0o777, 0o640);
	}

	/// A chain of links to a file that does not exist yet creates that file,
	/// as a write through the links would.
	#[cfg(unix)]
	#[test]
	fn creates_the_file_a_dangling_symlink_chain_names() {
		let dir = tempfile::tempdir().unwrap();
		let target = dir.path().join("target.toml");
		let middle = dir.path().join("middle.toml");
		let link = dir.path().join("show.toml");
		std::os::unix::fs::symlink("target.toml", &middle).unwrap();
		std::os::unix::fs::symlink(&middle, &link).unwrap();

		let (autosave, opened) = Autosave::open(link.clone()).unwrap();
		save(&autosave, &opened).unwrap();

		assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
		assert!(std::fs::symlink_metadata(&middle).unwrap().file_type().is_symlink());
		assert_eq!(text(&target), Collection::new().to_toml().unwrap());
	}

	#[cfg(unix)]
	#[test]
	fn refuses_to_replace_a_read_only_file() {
		use std::os::unix::fs::PermissionsExt;

		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let before = Collection::new().to_toml().unwrap();
		std::fs::write(&path, &before).unwrap();
		std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
		if std::fs::OpenOptions::new().write(true).open(&path).is_ok() {
			return; // Running as root, which may write it anyway.
		}

		let (autosave, _) = Autosave::open(path.clone()).unwrap();
		assert!(save(&autosave, &collection("Edited")).is_err());
		assert_eq!(text(&path), before);
	}

	/// A show open in one studio is refused to a second until the first
	/// closes it, which then writes it no more.
	#[test]
	fn one_studio_has_a_show_open() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let (first, opened) = Autosave::open(path.clone()).unwrap();
		save(&first, &opened).unwrap();
		let refused = format!("{:#}", Autosave::open(path.clone()).err().unwrap());
		assert!(refused.contains("open in another window"), "{refused}");
		save(&first, &collection("First")).unwrap();

		first.close();
		let (second, opened) = Autosave::open(path.clone()).unwrap();
		assert_eq!(opened, collection("First"));
		save(&second, &collection("Second")).unwrap();
		assert!(save(&first, &collection("Late")).is_err(), "closed");
		assert_eq!(text(&path), collection("Second").to_toml().unwrap());
	}

	/// Where the child process of
	/// [`a_crashed_studio_lets_go_of_its_show`] finds the show.
	const HELD: &str = "MOQ_STUDIO_TEST_HELD_SHOW";

	/// Hold a show open until killed, as the other studio of
	/// [`a_crashed_studio_lets_go_of_its_show`]. Does nothing on its own.
	#[test]
	fn holds_a_show_until_killed() {
		let Some(path) = std::env::var_os(HELD) else { return };
		let (autosave, _) = Autosave::open(path.into()).unwrap();
		save(&autosave, &collection("Theirs")).unwrap();
		eprintln!("held");
		// Ends with the test that started it, even one that failed.
		let _ = std::io::stdin().read_line(&mut String::new());
	}

	/// Another studio's process holds its show against this one, and lets go
	/// when it is killed, as in a crash, with nothing left to clean up.
	#[test]
	fn a_crashed_studio_lets_go_of_its_show() {
		use std::io::BufRead;
		use std::process::{Command, Stdio};

		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		let mut studio = Command::new(std::env::current_exe().unwrap())
			.args(["--exact", "autosave::tests::holds_a_show_until_killed", "--nocapture"])
			.env(HELD, &path)
			.stdin(Stdio::piped())
			.stdout(Stdio::null())
			.stderr(Stdio::piped())
			.spawn()
			.unwrap();
		let said = std::io::BufReader::new(studio.stderr.take().unwrap()).lines();
		let held = said.map_while(Result::ok).any(|line| line == "held");
		assert!(held, "the other studio opened the show");

		let refused = format!("{:#}", Autosave::open(path.clone()).err().unwrap());
		assert!(refused.contains("open in another window"), "{refused}");
		studio.kill().unwrap();
		studio.wait().unwrap();

		let (autosave, opened) = Autosave::open(path.clone()).unwrap();
		assert_eq!(opened, collection("Theirs"));
		save(&autosave, &collection("Ours")).unwrap();
		assert_eq!(text(&path), collection("Ours").to_toml().unwrap());
	}

	/// A show from before, with a saved history, the folder's old lock file,
	/// and a lock file of its own beside it, opens, and what is there is left
	/// alone.
	#[test]
	fn opens_a_show_with_a_saved_history() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		std::fs::write(&path, HAND_WRITTEN).unwrap();
		let history = dir.path().join("show.history.toml");
		std::fs::write(&history, "not a history").unwrap();
		std::fs::write(dir.path().join(".moq-studio.lock"), "").unwrap();
		std::fs::write(dir.path().join(".show.toml.open"), "").unwrap();

		let (autosave, opened) = Autosave::open(path.clone()).unwrap();
		assert_eq!(opened, Collection::from_toml(HAND_WRITTEN).unwrap());
		save(&autosave, &collection("Edited")).unwrap();
		assert_eq!(text(&path), collection("Edited").to_toml().unwrap());
		assert_eq!(text(&history), "not a history");
	}
}
