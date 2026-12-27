//! Opening a show, creating it first when its scene file does not exist yet,
//! and the shows kept in the app's storage: naming a new one, renaming one,
//! and exporting a copy.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::Context;
use moq_scene::{Canvas, Collection, Source};
use tokio::sync::watch;

use crate::autosave::{self, Autosave};
use crate::engine::{self, Engine, Launch};
use crate::inuse::{self, Lock};
use crate::probe;
use crate::stream::{self, Stream};

/// What a new show is called, numbered past any show already called that.
const NAME: &str = "My Show";

/// What no file name holds on some system.
const RESERVED: [char; 9] = ['/', '\\', ':', '*', '?', '"', '<', '>', '|'];

/// Held while this studio makes a show or moves its files, so quitting waits
/// for them to land together; true once the studio is quitting, when neither
/// starts.
static MOVING: Mutex<bool> = Mutex::new(false);

/// Wait for a show being made or moved, and start no other, so the process
/// never ends with one split across two names or half made.
pub fn settle() {
	*MOVING.lock().unwrap_or_else(PoisonError::into_inner) = true;
}

/// Hold off quitting until what is returned drops.
fn moving() -> anyhow::Result<MutexGuard<'static, bool>> {
	let quitting = MOVING.lock().unwrap_or_else(PoisonError::into_inner);
	anyhow::ensure!(!*quitting, "the studio is quitting");
	Ok(quitting)
}

/// Where a new show is made.
pub enum New {
	/// The scene file named on the command line, unless it is there.
	At(PathBuf),
	/// The next free name in a folder, as [`new_path`] picks it with the
	/// folders its recordings may go to.
	In { dir: PathBuf, recordings: Vec<PathBuf> },
}

/// What the microphone a new show hears is called.
const MIC: &str = "Mic";

/// What opening a show takes besides its path.
#[derive(Clone)]
pub struct Opener {
	pub gpu: engine::Gpu,
	pub runtime: tokio::runtime::Handle,
	/// What the command line sets for every show this run opens.
	pub flags: stream::Flags,
	/// Every other client flag a relay is dialed with.
	pub client: moq_tokio::connect::Config,
	pub quic: moq_tokio::quic::Config,
	pub credentials: stream::Credentials,
	/// Whether the opened engine has a native window to protect.
	pub windowed: bool,
}

impl Opener {
	/// Make a show as [`New`] says, unless the file it names is there, then
	/// open it as [`open`](Self::open) does. It starts on the canvas this
	/// machine encodes smoothly, hearing the system's microphone if it has
	/// one. A show made here that cannot open is taken back, so a machine
	/// that cannot start one never collects them.
	pub async fn open_new(&self, new: New) -> anyhow::Result<(Arc<Engine>, Stream)> {
		if let New::At(path) = &new
			&& exists(path)?
		{
			return self.open(path.clone()).await;
		}
		let (canvas, mic) = tokio::join!(probe::first_canvas(self.gpu.clone()), microphone());
		let made = make(new, &first(canvas, mic)?)?;
		let opened = self.open(made.path.clone()).await;
		if opened.is_err() {
			made.undo();
		}
		opened
	}

	/// Open the show at `path` and start its engine. Nothing goes live, and
	/// its guests' room opens with the window, which follows the show's
	/// relays.
	pub async fn open(&self, path: PathBuf) -> anyhow::Result<(Arc<Engine>, Stream)> {
		self.launch(path.clone(), Autosave::open(path)?).await
	}

	/// [`open`](Self::open) the show at `path`, once no other studio has it
	/// open, as [`inuse::wait`] does: one quitting still ends its recordings
	/// and relay sessions.
	pub async fn reopen(&self, path: PathBuf, held: &watch::Sender<bool>) -> anyhow::Result<(Arc<Engine>, Stream)> {
		let lock = inuse::wait(&path, held).await?;
		self.launch(path.clone(), Autosave::locked(path, lock)?).await
	}

	/// Start the engine of the show at `path`, whose lock `autosave` holds, so
	/// no other studio saves the stream settings read here.
	async fn launch(
		&self,
		path: PathBuf,
		(autosave, collection): (Autosave, Collection),
	) -> anyhow::Result<(Arc<Engine>, Stream)> {
		anyhow::ensure!(autosave.exists(), "{} is no longer there", autosave.path().display());
		let stream = Stream::load(
			&path,
			self.flags.clone(),
			self.client.clone(),
			self.quic.clone(),
			self.credentials.clone(),
		)?;
		let launch = Launch {
			gpu: self.gpu.clone(),
			recordings: stream.recordings(),
			sessions: Default::default(),
			windowed: self.windowed,
		};
		let engine = Engine::start(launch, autosave, collection).await?;
		Ok((engine, stream))
	}
}

/// A show [`make`] made, and what it wrote, to take back if it cannot open.
struct Made {
	path: PathBuf,
	/// Each file written, through any links, what it held before (`None`
	/// for no file), and what it holds now, in the order written.
	wrote: Vec<(PathBuf, Option<String>, String)>,
}

impl Made {
	/// Put back the files it wrote, unless one changed since, or another
	/// studio has opened the show, which keeps them all, as that studio's
	/// show. Logs what it cannot put back.
	fn undo(self) {
		let result = (|| {
			let _moving = moving()?;
			let Some(_lock) = inuse::take(&self.path)? else {
				tracing::warn!(show = %self.path.display(), "keeping a new show another studio opened");
				return Ok(());
			};
			for (file, _, wrote) in &self.wrote {
				let now = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
				if now != *wrote {
					tracing::warn!(file = %file.display(), "keeping a new show changed since it was made");
					return Ok(());
				}
			}
			for (file, before, _) in self.wrote.iter().rev() {
				match before {
					Some(text) => autosave::write_file(file, text),
					None => std::fs::remove_file(file),
				}
				.with_context(|| format!("putting back {}", file.display()))?;
			}
			anyhow::Ok(())
		})();
		if let Err(err) = result {
			tracing::warn!(error = format!("{err:#}"), "cannot take back a show that did not open");
		}
	}
}

/// Make the show [`New`] names holding `collection`, holding its lock from
/// picking its name until its files are written, so no other studio's show
/// takes the name meanwhile. Its stream settings go first, sending its
/// recordings to the Videos folder when it is in the app's storage, then its
/// scene file, whose being there makes it a show. A show made at that file
/// meanwhile is left as it is, with nothing written.
fn make(new: New, collection: &Collection) -> anyhow::Result<Made> {
	let moving = moving()?;
	let (path, lock) = match new {
		New::At(path) => {
			let lock = inuse::take(&path)?
				.with_context(|| format!("{} is open in another window; close it there first", path.display()))?;
			if exists(&path)? {
				return Ok(Made {
					path,
					wrote: Vec::new(),
				});
			}
			(path, lock)
		}
		New::In { dir, recordings } => new_path(&dir, &recordings)?,
	};
	let mut made = Made {
		path,
		wrote: Vec::new(),
	};
	let path = made.path.clone();
	let result = (|| {
		let settings = stream::path(&path);
		// Kept out of the app's storage, where nobody would find them.
		if in_storage(&path)
			&& let Some(videos) = videos()
		{
			let before = match std::fs::read_to_string(&settings) {
				Ok(text) => Some(text),
				Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
				Err(err) => return Err(err).with_context(|| format!("reading {}", settings.display())),
			};
			let saved = stream::read(&settings)?;
			if saved.recordings.is_none() {
				let saved = stream::Saved {
					recordings: Some(videos),
					..saved
				};
				let text = toml::to_string(&saved).context("cannot write the stream settings")?;
				let file = autosave::resolve(&settings)?;
				autosave::write_file(&settings, &text).with_context(|| format!("writing {}", settings.display()))?;
				made.wrote.push((file, before, text));
			}
		}
		let text = collection.to_toml()?;
		// What a link there names, which a write makes and an undo removes,
		// leaving the link.
		let file = autosave::resolve(&path)?;
		engine::replace_scene(&path, || {
			let new = autosave::write_new(&path, &text).with_context(|| format!("writing {}", path.display()))?;
			anyhow::ensure!(new, "another program made {} meanwhile", path.display());
			Ok(())
		})?;
		made.wrote.push((file, None, text));
		Ok(())
	})();
	// The undo, or opening the show, takes it again.
	drop(lock);
	if let Err(err) = result {
		drop(moving);
		made.undo();
		return Err(err.context("cannot create the show"));
	}
	Ok(made)
}

/// A new show's collection: one empty scene on `canvas`, hearing the
/// system's microphone on program if there is a `mic`.
pub fn first(canvas: Canvas, mic: bool) -> anyhow::Result<Collection> {
	let mut collection = Collection::new();
	collection.canvas = canvas;
	if mic {
		let mut draft = collection.draft("Hear the microphone");
		draft.set_source(MIC, Some(Source::Microphone { id: None }))?;
		draft.hear(MIC)?;
		let edit = draft.finish()?;
		collection.apply(&edit)?;
	}
	Ok(collection)
}

/// Whether the system has a default microphone, the one a new show's `Mic`
/// opens: an input on another audio host alone is none. A listing that fails
/// is logged and counts as none, as a build without capture has.
async fn microphone() -> bool {
	#[cfg(feature = "capture")]
	match moq_audio::capture::devices().await {
		Ok(devices) => return devices.iter().any(|device| device.default),
		Err(err) => tracing::warn!(%err, "cannot list the microphones"),
	}
	false
}

/// Where new shows are kept: the app's storage.
pub fn dir() -> Option<PathBuf> {
	crate::data_dir().map(|dir| dir.join("shows"))
}

/// Whether the scene file at `path` is one of the app's own, in [`dir`].
fn in_storage(path: &Path) -> bool {
	let parent = path.parent().and_then(|parent| std::path::absolute(parent).ok());
	let dir = dir().and_then(|dir| std::path::absolute(dir).ok());
	parent.is_some() && parent == dir
}

/// The system's folder for videos, where a show in the app's storage
/// records.
pub fn videos() -> Option<PathBuf> {
	dirs::video_dir().or_else(dirs::home_dir)
}

/// A scene file in `dir` for a new show recording into `recordings`:
/// [`NAME`], numbered past any name a show there has, or that a recording
/// there is named after, created with the directory if need be; and its lock,
/// so no other studio takes the name before the show is made.
fn new_path(dir: &Path, recordings: &[PathBuf]) -> anyhow::Result<(PathBuf, Lock)> {
	std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
	for n in 1.. {
		let name = match n {
			1 => NAME.to_string(),
			n => format!("{NAME} {n}"),
		};
		let path = dir.join(format!("{name}.toml"));
		let mut recorded = false;
		for recordings in recordings {
			recorded |= self::recorded(recordings, &name)?;
		}
		if recorded || taken(&path)? {
			continue;
		}
		// Another studio making a show there has its lock before its files.
		if let Some(lock) = inuse::take(&path)?
			&& !taken(&path)?
		{
			return Ok((path, lock));
		}
	}
	unreachable!("a free name")
}

/// The show in `dir` whose scene file was written last, for a launch whose
/// recent list lost track of it, such as one after a crash before the list
/// was saved.
pub fn latest(dir: &Path) -> Option<PathBuf> {
	let entries = std::fs::read_dir(dir).ok()?;
	let scenes = entries.filter_map(|entry| {
		let entry = entry.ok()?;
		let name = entry.file_name().into_string().ok()?;
		// Older versions also saved histories and session markers beside the show.
		let sibling = [".history.toml", ".stream.toml", ".markers.toml"]
			.iter()
			.any(|suffix| name.ends_with(suffix));
		if !name.ends_with(".toml") || sibling {
			return None;
		}
		// Through a link, and never a folder that happens to end in `.toml`.
		let metadata = std::fs::metadata(entry.path()).ok()?;
		if !metadata.is_file() {
			return None;
		}
		Some((metadata.modified().ok()?, entry.path()))
	});
	scenes.max().map(|(_, path)| path)
}

/// The files a show keeps at `path`: its scene file, then the stream
/// settings beside it.
fn files(path: &Path) -> [PathBuf; 2] {
	[path.to_path_buf(), stream::path(path)]
}

/// Whether a show at `path` would meet any file already there.
fn taken(path: &Path) -> anyhow::Result<bool> {
	for file in files(path) {
		if occupied(&file)? {
			return Ok(true);
		}
	}
	Ok(false)
}

/// The show's name: its scene file's, without the extension.
pub fn name(path: &Path) -> String {
	path.file_stem()
		.unwrap_or(path.as_os_str())
		.to_string_lossy()
		.into_owned()
}

/// Rename the closed show at `path` to `name`: its scene file and stream
/// settings, in the same directory. Its recordings keep their
/// names. Refuses a name that is no file name, or that another show there
/// has; a rename that fails partway puts back the files it moved. Where it is
/// now.
pub fn rename(path: &Path, name: &str) -> anyhow::Result<PathBuf> {
	let name = name.trim();
	anyhow::ensure!(!name.is_empty(), "a show needs a name");
	anyhow::ensure!(
		!name.starts_with('.') && !name.contains(RESERVED) && !name.contains(char::is_control),
		"a show's name cannot start with a dot or hold any of {}",
		String::from_iter(RESERVED)
	);
	let lower = name.to_lowercase();
	anyhow::ensure!(
		![".history", ".stream"].iter().any(|end| lower.ends_with(end)),
		"a show's name cannot end in .history or .stream, as files beside a show do"
	);
	let to = path.with_file_name(format!("{name}.toml"));
	if to == path {
		return Ok(to);
	}
	// Moved to a longer name, it could never be saved again.
	for file in files(&to) {
		autosave::fits(&file)?;
	}
	let _moving = moving()?;
	let old = self::name(path);
	// Another studio with the show open would write it back under the old
	// name. Held until the files land or are put back.
	let from = inuse::take(path)?.with_context(|| format!("{old} is open in another window; close it there first"))?;
	anyhow::ensure!(exists(path)?, "{} is no longer there", path.display());
	let vacant = || -> anyhow::Result<()> {
		for (from, to) in files(path).into_iter().zip(files(&to)) {
			// A name only cased apart is the show's own on a case-insensitive
			// system; any other name for the same file, such as a hard link, is
			// not. A dangling link there counts, as a write would follow it.
			let recased = name.to_lowercase() == old.to_lowercase();
			let met = occupied(&to)? && !(recased && same_file::is_same_file(&from, &to).unwrap_or(false));
			anyhow::ensure!(!met, "another show is called {name}");
		}
		Ok(())
	};
	vacant()?;
	// One with a show open at `to` whose files were deleted would write over
	// this one. Taken after the checks, so a refused rename makes no lock file
	// for another show's name, then checked again, as that window may have
	// written its files back before letting go. A name only cased apart
	// shares the lock file on a case-insensitive system, which is held already.
	let _to = match from.holds(&to)? {
		true => None,
		false => Some(inuse::take(&to)?.with_context(|| format!("a show called {name} is open in another window"))?),
	};
	vacant()?;
	// Taken while the file is there to resolve.
	let key = engine::grant_key(path).with_context(|| format!("reading {}", path.display()))?;

	let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
	let result = (|| {
		for (from, to) in files(path).into_iter().zip(files(&to)) {
			if exists(&from)? {
				std::fs::rename(&from, &to).with_context(|| format!("renaming {}", from.display()))?;
				moved.push((from, to));
			}
		}
		// Without this, opening the renamed show could restore a different screen.
		engine::move_grants(&key, &to)
	})();
	if let Err(err) = result {
		for (from, to) in moved.into_iter().rev() {
			if let Err(err) = std::fs::rename(&to, &from) {
				tracing::error!(%err, from = %to.display(), to = %from.display(), "cannot put a show's file back");
			}
		}
		return Err(err);
	}
	Ok(to)
}

/// Whether `file` is there.
fn exists(file: &Path) -> anyhow::Result<bool> {
	file.try_exists().with_context(|| format!("reading {}", file.display()))
}

/// Whether anything is at `file`, a dangling link included, which a write
/// would follow into a folder that may be gone.
fn occupied(file: &Path) -> anyhow::Result<bool> {
	match std::fs::symlink_metadata(file) {
		Ok(_) => Ok(true),
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
		Err(err) => Err(err).with_context(|| format!("reading {}", file.display())),
	}
}

/// Whether `dir` holds a recording of a show called `show`.
fn recorded(dir: &Path, show: &str) -> anyhow::Result<bool> {
	let entries = match std::fs::read_dir(dir) {
		Ok(entries) => entries,
		// Nothing recorded yet.
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
		Err(err) => return Err(err).with_context(|| format!("reading {}", dir.display())),
	};
	let show = crate::recording_name::Show::new(show);
	for entry in entries {
		let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
		let file = entry.file_name();
		let file = file.to_string_lossy();
		// A marker a crash left names a recording, which a launch repairs.
		let recording = file.strip_suffix(crate::recording_name::UNFINISHED).unwrap_or(&file);
		if show.parse(recording).is_some() {
			return Ok(true);
		}
	}
	Ok(false)
}

/// Write `collection`, the show at `path`'s, to `to` as a scene file of its
/// own. A copy in another directory names each file it reads from the root,
/// so it reads the same files. Its stream settings stay with the show.
pub fn export(collection: &Collection, path: &Path, to: &Path) -> anyhow::Result<()> {
	let to_absolute = std::path::absolute(to)?;
	// Where the write lands through any links, which may not exist yet.
	let landing = std::path::absolute(autosave::resolve(to)?)?;
	for file in files(path) {
		let file_absolute = std::path::absolute(&file)?;
		let own = to_absolute == file_absolute
			|| landing == file_absolute
			// Through a link or a name cased apart, too.
			|| same_file::is_same_file(to, &file).unwrap_or(false);
		anyhow::ensure!(!own, "that is one of the show's own files");
	}
	let parent = |path: &Path| {
		let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
		std::path::absolute(dir.unwrap_or(Path::new(".")))
	};
	let dir = parent(path)?;
	let _lock = inuse::take(to)?
		.with_context(|| format!("{} is open in another window; close it there first", to.display()))?;
	// Opened as `to`, it reads beside the link; the file the write lands in,
	// through any links, may be read where it is. Beside the show both ways,
	// its paths hold as they are.
	let mut beside = true;
	for file in [&to_absolute, &landing] {
		let settings = stream::path(file);
		anyhow::ensure!(
			!occupied(&settings)?,
			"{} already has stream settings. Choose another name for the copy",
			file.display()
		);
		beside &= same_file::is_same_file(&dir, parent(file)?).unwrap_or(false);
	}
	let mut copy = collection.clone();
	if !beside {
		copy.root(&dir);
	}
	let text = copy.to_toml()?;
	engine::replace_scene(to, || {
		autosave::write_file(to, &text).with_context(|| format!("writing {}", to.display()))
	})
}

/// Follow broadcast sources and guests through `stream`'s
/// relays, read with their tokens. Each relay is set up on its own, so one
/// that cannot be is logged and the other still followed; going live says
/// why. Blocks on the credential store: call it off the window's thread,
/// outside an async task, inside the tokio runtime, and through
/// [`Controls`](crate::controls::Controls), which orders the follows.
/// Says whether every relay was set up, so a follow that was not can be
/// tried again.
#[must_use]
pub fn follow(engine: &Engine, stream: &Stream) -> bool {
	let each = [(true, false), (false, true)].map(|(relay, failover)| stream::Switched { relay, failover });
	let mut relays = Vec::new();
	let mut failed = false;
	for switched in each {
		match stream.relays(switched) {
			Ok(set) => relays.extend(set),
			Err(err) => {
				tracing::warn!(error = format!("{err:#}"), "cannot follow a relay");
				failed = true;
			}
		}
	}
	// None could be set up, such as a new relay on a fixed --connect-bind
	// port the sessions followed now still hold: those keep the broadcast
	// sources and guests rather than none.
	if relays.is_empty() && failed {
		tracing::warn!("keeping the relays followed before");
		return false;
	}
	engine.watch(&relays);
	!failed
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod tests {
	use super::*;

	/// Whether Windows lets this process use a plain path past `MAX_PATH`: its
	/// manifest asks, and the system's `LongPathsEnabled` setting allows it.
	#[cfg(windows)]
	fn long_paths() -> bool {
		#[link(name = "ntdll", kind = "raw-dylib")]
		unsafe extern "system" {
			fn RtlAreLongPathsEnabled() -> u8;
		}
		// SAFETY: it takes nothing and only reads the process's state.
		unsafe { RtlAreLongPathsEnabled() != 0 }
	}

	#[cfg(not(windows))]
	fn long_paths() -> bool {
		false
	}

	/// The longest name a show takes can still be saved, whether the system
	/// limits its name or, as Windows does, its whole path, and a longer one
	/// is refused with nothing moved. Where Windows allows long paths, that is
	/// shorter than it has to be, so the show still saves where it does not.
	#[test]
	fn renames_to_no_name_too_long_to_save() {
		let dir = tempfile::tempdir().unwrap();
		// Deep enough that Windows limits a name by its path in any letter.
		let deep = dir.path().join("d".repeat(100));
		std::fs::create_dir(&deep).unwrap();
		// Verbatim on Windows, which does not limit such a path.
		let verbatim = dir.path().join("v".repeat(100));
		std::fs::create_dir(&verbatim).unwrap();
		let verbatim = verbatim.canonicalize().unwrap();
		let save = |show: &Path| files(show).iter().try_for_each(|file| autosave::write_file(file, ""));
		for dir in [dir.path(), &deep, &verbatim] {
			// One to four bytes, the last in two UTF-16 units.
			for letter in ["a", "é", "配", "😀"] {
				let path = dir.join("Old.toml");
				std::fs::write(&path, "").unwrap();
				let (length, to) = (1..=255)
					.rev()
					.find_map(|length| match rename(&path, &letter.repeat(length)) {
						Ok(to) => Some((length, to)),
						Err(_) => {
							assert!(path.exists(), "a refused rename to {length} of {letter} moved the show");
							None
						}
					})
					.expect("a name short enough");
				save(&to).unwrap_or_else(|err| panic!("{length} of {letter} cannot be saved: {err}"));
				if letter == "a" {
					let longer = dir.join(format!("{}.toml", letter.repeat(length + 1)));
					let spare = long_paths() && dir != verbatim;
					assert_eq!(save(&longer).is_ok(), spare, "one more than {length} of {letter}");
				}
			}
		}
	}

	/// A new show takes the first name no show in the directory has, counting
	/// stream settings left behind but not a saved history from before, no
	/// other studio is making one at, and no recording is named after.
	#[test]
	fn names_a_new_show_past_the_taken_ones() {
		let dir = tempfile::tempdir().unwrap();
		let shows = dir.path().join("shows");
		let videos = dir.path().join("videos");
		let path = |recordings: &[PathBuf]| new_path(&shows, recordings).unwrap().0;
		assert_eq!(path(std::slice::from_ref(&videos)), shows.join("My Show.toml"));
		std::fs::write(shows.join("My Show.toml"), "").unwrap();
		std::fs::write(shows.join("My Show 2.stream.toml"), "").unwrap();
		std::fs::write(shows.join("My Show 3.history.toml"), "").unwrap();
		assert_eq!(path(&[]), shows.join("My Show 3.toml"));
		let making = inuse::take(&shows.join("My Show 3.toml")).unwrap().unwrap();
		assert_eq!(path(&[]), shows.join("My Show 4.toml"));
		std::fs::create_dir(&videos).unwrap();
		std::fs::write(videos.join("My Show 4 2026-11-03T12-00-00Z.mp4"), "").unwrap();
		assert_eq!(path(std::slice::from_ref(&videos)), shows.join("My Show 5.toml"));
		drop(making);
		assert_eq!(path(std::slice::from_ref(&videos)), shows.join("My Show 3.toml"));
		// Every folder a new show's recordings may go to counts.
		let flagged = dir.path().join("flagged");
		std::fs::create_dir(&flagged).unwrap();
		std::fs::write(flagged.join("My Show 3 2026-11-03T12-00-00Z.mp4"), "").unwrap();
		assert_eq!(path(&[flagged, videos]), shows.join("My Show 5.toml"));
	}

	/// The latest show is the scene file written last, never a history or stream
	/// settings beside one.
	#[test]
	#[expect(clippy::disallowed_types, reason = "a file's modified time, which std sets")]
	fn finds_the_latest_show() {
		let dir = tempfile::tempdir().unwrap();
		assert_eq!(latest(dir.path()), None);
		let at = |secs| std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
		for (name, secs) in [
			("My Show.toml", 10),
			("My Show 2.toml", 20),
			("My Show.history.toml", 30),
			("My Show.stream.toml", 30),
			("My Show 2026-11-25 10-00-00-0123456789abcdef.markers.toml", 35),
			("logo.png", 40),
		] {
			let file = std::fs::File::create(dir.path().join(name)).unwrap();
			file.set_modified(at(secs)).unwrap();
		}
		// A folder is no show, however its name ends.
		std::fs::create_dir(dir.path().join("Backup.toml")).unwrap();
		assert_eq!(latest(dir.path()), Some(dir.path().join("My Show 2.toml")));
	}

	/// A rename moves the show's files, leaving a saved history from before
	/// and its recordings where they are, and refuses a name another show has,
	/// or that is no file name.
	#[test]
	fn renames_a_show_with_its_files() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("My Show.toml");
		std::fs::write(&path, "scene").unwrap();
		std::fs::write(stream::path(&path), "on_demand = true").unwrap();
		let history = dir.path().join("My Show.history.toml");
		std::fs::write(&history, "history").unwrap();
		std::fs::write(dir.path().join("Taken.stream.toml"), "").unwrap();
		let recording = dir.path().join("My Show 2026-11-03T12-00-00Z.mp4");
		std::fs::write(&recording, "").unwrap();

		let refused = [
			"",
			"  ",
			".hidden",
			"a/b",
			"a\\b",
			"Taken",
			"Talk.history",
			"Talk.STREAM",
		];
		for refused in refused {
			assert!(rename(&path, refused).is_err(), "{refused:?} was taken");
		}
		assert!(path.exists(), "a refused rename moves nothing");

		let to = rename(&path, " Podcast ").unwrap();
		assert_eq!(to, dir.path().join("Podcast.toml"));
		assert_eq!(std::fs::read_to_string(&to).unwrap(), "scene");
		assert!(files(&path).iter().all(|file| !file.exists()));
		assert!(stream::read(&stream::path(&to)).unwrap().on_demand);
		assert!(history.exists() && recording.exists());
		assert_eq!(rename(&to, "Podcast").unwrap(), to, "the same name is no move");
		assert_eq!(rename(&to, "My Show").unwrap(), path, "and back, recordings and all");
	}

	/// A new show takes the next free name with its collection; one named on
	/// the command line that is there is left as it is, with nothing to take
	/// back, and one another studio is making is refused.
	#[test]
	fn makes_a_new_show() {
		let dir = tempfile::tempdir().unwrap();
		let collection = first(Canvas::default(), false).unwrap();
		let into = || New::In {
			dir: dir.path().to_path_buf(),
			recordings: Vec::new(),
		};
		let made = make(into(), &collection).unwrap();
		assert_eq!(made.path, dir.path().join("My Show.toml"));
		let read = |path: &Path| Collection::from_toml(&std::fs::read_to_string(path).unwrap()).unwrap();
		assert_eq!(read(&made.path), collection);
		assert_eq!(
			make(into(), &collection).unwrap().path,
			dir.path().join("My Show 2.toml")
		);

		let named = dir.path().join("Talk.toml");
		let making = inuse::take(&named).unwrap().unwrap();
		assert!(make(New::At(named.clone()), &collection).is_err());
		assert!(!named.exists(), "nothing is made");
		drop(making);
		assert_eq!(make(New::At(named.clone()), &collection).unwrap().path, named);
		Autosave::open(named.clone()).expect("the new show opens");

		std::fs::write(&named, "kept").unwrap();
		let again = make(New::At(named.clone()), &collection).unwrap();
		assert!(again.wrote.is_empty());
		again.undo();
		assert_eq!(std::fs::read_to_string(&named).unwrap(), "kept");
	}

	/// A show made that did not open is taken back, its stream settings as
	/// they were, unless a file changed since it was made, which is kept.
	#[test]
	fn takes_back_a_show_that_did_not_open() {
		let dir = tempfile::tempdir().unwrap();
		let collection = first(Canvas::default(), false).unwrap();
		let path = dir.path().join("Talk.toml");
		let settings = stream::path(&path);
		std::fs::write(&settings, "on_demand = true").unwrap();
		let made = make(New::At(path.clone()), &collection).unwrap();
		// As a show in the app's storage writes its recordings folder.
		std::fs::write(&settings, "recordings = \"videos\"").unwrap();
		let made = Made {
			wrote: [(
				settings.clone(),
				Some("on_demand = true".into()),
				"recordings = \"videos\"".into(),
			)]
			.into_iter()
			.chain(made.wrote)
			.collect(),
			..made
		};
		made.undo();
		assert!(!path.exists(), "the scene file goes");
		assert_eq!(std::fs::read_to_string(&settings).unwrap(), "on_demand = true");

		// One another studio opened is that studio's now.
		let made = make(New::At(path.clone()), &collection).unwrap();
		let theirs = inuse::take(&path).unwrap().unwrap();
		made.undo();
		assert!(path.exists());
		drop(theirs);
		std::fs::remove_file(&path).unwrap();

		// So is one changed since, settings and all.
		let made = make(New::At(path.clone()), &collection).unwrap();
		std::fs::write(&settings, "recordings = \"videos\"").unwrap();
		let made = Made {
			wrote: [(
				settings.clone(),
				Some("on_demand = true".into()),
				"recordings = \"videos\"".into(),
			)]
			.into_iter()
			.chain(made.wrote)
			.collect(),
			..made
		};
		std::fs::write(&path, "edited").unwrap();
		made.undo();
		assert_eq!(
			std::fs::read_to_string(&path).unwrap(),
			"edited",
			"an edit since is kept"
		);
		assert_eq!(std::fs::read_to_string(&settings).unwrap(), "recordings = \"videos\"");

		// Through a link to a file not made yet, the file goes and the link stays.
		#[cfg(unix)]
		{
			let target = dir.path().join("target.toml");
			let link = dir.path().join("Linked.toml");
			std::os::unix::fs::symlink(&target, &link).unwrap();
			let made = make(New::At(link.clone()), &collection).unwrap();
			assert!(target.exists());
			made.undo();
			assert!(!target.exists());
			assert!(
				link.symlink_metadata().unwrap().file_type().is_symlink(),
				"the link stays"
			);
		}
	}

	/// A show that never had stream settings renames too.
	#[test]
	fn renames_a_show_without_its_other_files() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		std::fs::write(&path, "scene").unwrap();
		let to = rename(&path, "Talk").unwrap();
		assert_eq!(std::fs::read_to_string(&to).unwrap(), "scene");
		assert!(!stream::path(&to).exists());
	}

	/// Another name for the same file, such as a hard link, is another
	/// show's, unlike the show's own name cased apart.
	#[cfg(unix)]
	#[test]
	fn a_rename_onto_a_hard_link_is_refused() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		std::fs::write(&path, "scene").unwrap();
		std::fs::hard_link(&path, dir.path().join("Talk.toml")).unwrap();
		assert!(rename(&path, "Talk").is_err());
		assert!(path.exists());
	}

	/// A show open in another studio, through any name, keeps its name until
	/// that studio closes it, and so does a show open under the new name.
	#[test]
	fn a_rename_of_a_show_open_elsewhere_is_refused() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		std::fs::write(&path, Collection::new().to_toml().unwrap()).unwrap();
		let (elsewhere, _) = Autosave::open(path.clone()).unwrap();
		let err = rename(&path, "Talk").unwrap_err();
		assert!(format!("{err:#}").contains("open in another window"), "{err:#}");
		assert!(path.exists());
		elsewhere.close();
		let talk = rename(&path, "Talk").unwrap();

		// Open as Again with its files deleted, so its autosave would write
		// over a show renamed there.
		let again = dir.path().join("Again.toml");
		let (_elsewhere, _) = Autosave::open(again.clone()).unwrap();
		assert!(rename(&talk, "Again").is_err());
		assert!(talk.exists() && !again.exists());
	}

	/// A show open under its own name cased apart, a show of its own on a
	/// case-sensitive system, keeps the rename from landing there.
	#[test]
	fn a_rename_only_cased_apart_checks_the_new_name() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("talk.toml");
		std::fs::write(&path, Collection::new().to_toml().unwrap()).unwrap();
		let cased = dir.path().join("Talk.toml");
		let sensitive = !cased.exists();
		let result = match sensitive {
			true => {
				let _elsewhere = Autosave::open(cased.clone()).unwrap();
				rename(&path, "Talk")
			}
			false => rename(&path, "Talk"),
		};
		assert_eq!(result.is_err(), sensitive, "{result:?}");
	}

	/// A dangling link at the new name is another show's, which a write
	/// would follow out of the folder.
	#[cfg(unix)]
	#[test]
	fn a_rename_onto_a_dangling_link_is_refused() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		std::fs::write(&path, "scene").unwrap();
		let gone = dir.path().join("gone");
		for file in files(&dir.path().join("Talk.toml")) {
			std::os::unix::fs::symlink(gone.join("file"), &file).unwrap();
			assert!(rename(&path, "Talk").is_err());
			assert!(path.exists() && !gone.exists());
			std::fs::remove_file(&file).unwrap();
		}
	}

	/// A rename that cannot tell whether a file is there, such as stream
	/// settings linked into a folder it may not read, puts back what it moved.
	#[cfg(unix)]
	#[test]
	fn a_rename_that_cannot_read_a_file_moves_nothing() {
		use std::os::unix::fs::PermissionsExt;
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		std::fs::write(&path, "scene").unwrap();
		let locked = dir.path().join("locked");
		std::fs::create_dir(&locked).unwrap();
		std::os::unix::fs::symlink(locked.join("settings"), stream::path(&path)).unwrap();
		std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
		// Root reads it anyway, which leaves nothing to test.
		let readable = std::fs::read_dir(&locked).is_ok();
		let result = (!readable).then(|| rename(&path, "Talk"));
		std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
		let Some(result) = result else { return };
		assert!(result.is_err());
		assert_eq!(std::fs::read_to_string(&path).unwrap(), "scene");
		assert!(!dir.path().join("Talk.toml").exists());
	}

	/// An exported copy reads the show's files from wherever it is kept, and
	/// is never written over the show itself.
	#[test]
	fn exports_a_copy_that_reads_the_same_files() {
		let dir = tempfile::tempdir().unwrap();
		let show = dir.path().join("shows/My Show.toml");
		std::fs::create_dir_all(show.parent().unwrap()).unwrap();
		std::fs::write(&show, "scene").unwrap();
		let mut collection = Collection::new();
		let mut draft = collection.draft("Add a logo");
		draft
			.set_source(
				"logo",
				Some(Source::Image {
					path: "logo.png".into(),
				}),
			)
			.unwrap();
		// Absolute on every platform, as a path without a drive is not on Windows.
		let third = dir.path().join("elsewhere/third.png");
		draft
			.set_source("lower third", Some(Source::Image { path: third.clone() }))
			.unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();

		let to = dir.path().join("copy.toml");
		export(&collection, &show, &to).unwrap();
		let copy = Collection::from_toml(&std::fs::read_to_string(&to).unwrap()).unwrap();
		let path = |name: &str| match &copy.sources[name] {
			Source::Image { path } => path.clone(),
			other => panic!("{other:?}"),
		};
		assert_eq!(path("logo"), dir.path().join("shows/logo.png"));
		assert_eq!(path("lower third"), third);

		// Beside the show, its paths hold as they are.
		let beside = dir.path().join("shows/copy.toml");
		export(&collection, &show, &beside).unwrap();
		let copy = Collection::from_toml(&std::fs::read_to_string(&beside).unwrap()).unwrap();
		assert_eq!(copy, collection);

		assert!(export(&collection, &show, &show).is_err());
		assert!(export(&collection, &show, &stream::path(&show)).is_err());
		#[cfg(unix)]
		{
			// A link beside the show to a file elsewhere roots, as the file is
			// read where it is.
			let elsewhere = dir.path().join("elsewhere.toml");
			let beside = dir.path().join("shows/linked.toml");
			std::fs::write(&elsewhere, "").unwrap();
			std::os::unix::fs::symlink(&elsewhere, &beside).unwrap();
			export(&collection, &show, &beside).unwrap();
			let copy = Collection::from_toml(&std::fs::read_to_string(&elsewhere).unwrap()).unwrap();
			assert!(matches!(&copy.sources["logo"], Source::Image { path } if path.is_absolute()));

			let link = dir.path().join("link.toml");
			std::os::unix::fs::symlink(&show, &link).unwrap();
			assert!(export(&collection, &link, &show).is_err(), "the show through a link");
			assert_eq!(std::fs::read_to_string(&show).unwrap(), "scene");

			// A link to a stream settings file not made yet would make it.
			let settings = stream::path(&show);
			let dangling = dir.path().join("dangling.toml");
			std::os::unix::fs::symlink(&settings, &dangling).unwrap();
			assert!(
				export(&collection, &show, &dangling).is_err(),
				"the settings through a link"
			);
			assert!(!settings.exists());
		}
	}
}
