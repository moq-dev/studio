//! Opening a show, creating it first when its scene file does not exist yet,
//! and the shows kept in the app's storage: naming a new one, renaming one,
//! and exporting a copy.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use moq_scene::{Canvas, Collection, Source};

use crate::autosave::{self, Autosave};
use crate::engine::{self, Engine, Launch};
use crate::probe;
use crate::stream::{self, Stream};

/// What a new show is called, numbered past any show already called that.
const NAME: &str = "My Show";

/// What no file name holds on some system.
const RESERVED: [char; 9] = ['/', '\\', ':', '*', '?', '"', '<', '>', '|'];

/// Held while this studio claims a show's name or moves its files, so
/// quitting waits for them to land together; true once the studio is
/// quitting, when no claim starts.
static MOVING: std::sync::Mutex<bool> = std::sync::Mutex::new(false);

/// Wait for a claim under way, and start no other, so the process never
/// ends with a show split across two names or half made.
pub fn settle() {
	*MOVING.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
}

/// The file in a folder of shows that every studio locks while it claims a
/// name there or moves a show's files, from its checks until its files land
/// or are put back, and while it saves a show's stream settings.
const LOCK: &str = ".moq-studio.lock";

/// A folder of shows, held by this studio alone: against every other
/// studio, through the folder's lock file, and against this one quitting.
struct Claim {
	_quitting: std::sync::MutexGuard<'static, bool>,
	_lock: std::fs::File,
}

/// Hold `dir`, waiting for any other studio holding it, which does only
/// while it names, makes, or renames a show there, or saves a show's stream
/// settings.
fn claim(dir: &Path) -> anyhow::Result<Claim> {
	// The folder's lock first, so quitting never waits on another studio.
	let lock = lock(dir)?;
	let quitting = MOVING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
	anyhow::ensure!(!*quitting, "the studio is quitting");
	Ok(Claim {
		_quitting: quitting,
		_lock: lock,
	})
}

/// Hold `dir`'s lock file against every other studio, and every other
/// holder in this one, until the file returned drops: what a show's stream
/// settings save under, which quitting need not wait for.
pub(crate) fn lock(dir: &Path) -> anyhow::Result<std::fs::File> {
	let dir = match dir.as_os_str().is_empty() {
		true => Path::new("."),
		false => dir,
	};
	let path = dir.join(LOCK);
	let lock = std::fs::OpenOptions::new()
		.create(true)
		.truncate(false)
		.write(true)
		.open(&path)
		.with_context(|| format!("opening {}", path.display()))?;
	lock.lock().with_context(|| format!("locking {}", path.display()))?;
	Ok(lock)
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

/// What the computer's sound a new show hears is called.
const COMPUTER: &str = "Computer sound";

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
		let made = make(new, &first(canvas, mic, crate::devices::SYSTEM_AUDIO)?)?;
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
		// First, so its stream settings are read after any rename under way lands.
		let (autosave, loaded) = Autosave::open(path.clone())?;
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
		};
		let engine = Engine::start(launch, autosave, loaded).await?;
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
	/// Put back the files it wrote, under the folder's claim, unless one
	/// changed since, such as by another studio that opened the show, which
	/// keeps them all, as that studio's show. Logs what it cannot put back.
	fn undo(self) {
		let dir = self.path.parent().unwrap_or(Path::new(""));
		let result = claim(dir).and_then(|_claim| {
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
			Ok(())
		});
		if let Err(err) = result {
			tracing::warn!(error = format!("{err:#}"), "cannot take back a show that did not open");
		}
	}
}

/// Make the show [`New`] names holding `collection`, holding its folder from
/// picking its name until its files are written, so no other studio's show
/// takes the name meanwhile. Its stream settings go first, sending its
/// recordings to the Videos folder when it is in the app's storage, then its
/// scene file, whose being there makes it a show. A show another studio made
/// at that file meanwhile is left as it is, with nothing written.
fn make(new: New, collection: &Collection) -> anyhow::Result<Made> {
	let dir = match &new {
		New::At(path) => path.parent().unwrap_or(Path::new("")).to_path_buf(),
		New::In { dir, .. } => {
			std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
			dir.clone()
		}
	};
	let claim = claim(&dir)?;
	let path = match new {
		New::At(path) if exists(&path)? => {
			return Ok(Made {
				path,
				wrote: Vec::new(),
			});
		}
		New::At(path) => path,
		New::In { dir, recordings } => new_path(&dir, &recordings)?,
	};
	let mut made = Made {
		path,
		wrote: Vec::new(),
	};
	let path = made.path.clone();
	let result = (|| {
		// A history beside no scene file is a removed or moved show's, which
		// the user may still want: theirs to move aside, not ours to delete.
		let history = autosave::history_path(&path);
		anyhow::ensure!(
			!occupied(&history)?,
			"{} is there without its scene file: move it aside to make a new show here",
			history.display()
		);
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
		autosave::write_file(&path, &text).with_context(|| format!("writing {}", path.display()))?;
		made.wrote.push((file, None, text));
		Ok(())
	})();
	if let Err(err) = result {
		// Taken again by the undo.
		drop(claim);
		made.undo();
		return Err(err.context("cannot create the show"));
	}
	Ok(made)
}

/// A new show's collection: one scene on `canvas`, empty but for a sound
/// layer of the system's microphone if there is a `mic`, and of the
/// computer's sound if it can be `computer` captured, each linked across
/// every scene so it plays on through a cut.
pub fn first(canvas: Canvas, mic: bool, computer: bool) -> anyhow::Result<Collection> {
	let mut collection = Collection::new();
	collection.canvas = canvas;
	let sounds = [
		(mic, MIC, Source::Microphone { id: None }),
		(computer, COMPUTER, Source::SystemAudio),
	];
	let mut draft = collection.draft("Hear the microphone and the computer");
	for (_, name, source) in sounds.into_iter().filter(|(wanted, ..)| *wanted) {
		draft.set_source(name, Some(source))?;
		for scene in &collection.scenes {
			draft.insert_item(
				&moq_scene::Layer::scene(&scene.name),
				0,
				moq_scene::Item::new(name, moq_scene::Rect::default()),
			)?;
		}
	}
	let edit = draft.finish()?;
	collection.apply(&edit)?;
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
/// [`NAME`], numbered past any name a show there has or had, or that a
/// recording there is named after, created with the directory if need be.
pub fn new_path(dir: &Path, recordings: &[PathBuf]) -> anyhow::Result<PathBuf> {
	std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
	let claimed = claimed(dir, None)?;
	for n in 1.. {
		let name = match n {
			1 => NAME.to_string(),
			n => format!("{NAME} {n}"),
		};
		let path = dir.join(format!("{name}.toml"));
		let mut recorded = false;
		for recordings in recordings {
			recorded |= self::recorded(recordings, &name, &[])?;
		}
		if !taken(&path)? && !claimed.contains(&name) && !recorded {
			return Ok(path);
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
		// A show recording beside its scene file drops its markers there too.
		let sibling = [".history.toml", ".stream.toml", crate::recording_name::MARKERS]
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

/// The files a show keeps at `path`: its scene file, then the history and
/// the stream settings beside it.
fn files(path: &Path) -> [PathBuf; 3] {
	[path.to_path_buf(), autosave::history_path(path), stream::path(path)]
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

/// Rename the closed show at `path` to `name`: its scene file, history, and
/// stream settings, in the same directory. Its recordings and clips in
/// `recordings`, this run's folder for them, keep their names, which its stream settings note as an
/// earlier name of its, so REVIEW still lists them and media that reads one
/// still finds it. Refuses a name that is no file name, or that another show
/// there has, had, or recorded under; a rename that fails partway puts back
/// the files it moved. Where it is now.
pub fn rename(path: &Path, name: &str, recordings: &Path) -> anyhow::Result<PathBuf> {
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
		"a show's name cannot end in .history or .stream, as its other files' names do"
	);
	let to = path.with_file_name(format!("{name}.toml"));
	if to == path {
		return Ok(to);
	}
	let dir = path.parent().unwrap_or(Path::new(""));
	// Held from the checks until the files land or are put back, so no
	// other studio claims either name meanwhile.
	let _claim = claim(dir)?;
	let old = self::name(path);
	// Another studio with the show open would write it back under the old
	// name.
	let from =
		crate::inuse::take(path)?.with_context(|| format!("{old} is open in another window; close it there first"))?;
	anyhow::ensure!(exists(path)?, "{} is no longer there", path.display());
	let mut saved = stream::read(&stream::path(path))?;
	let ours = saved.earlier.iter().any(|earlier| earlier == name);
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
	anyhow::ensure!(
		!claimed(dir, Some(path))?.contains(name),
		"another show was called {name}"
	);
	// This run's folder, and the one the show saves, which a `--recordings`
	// flag only overrides for this run.
	let own: Vec<String> = saved.earlier.iter().cloned().chain([old.clone()]).collect();
	for folder in [recordings.to_path_buf(), saved.folder(path)] {
		anyhow::ensure!(
			ours || !recorded(&folder, name, &own)?,
			"{} holds recordings of another show called {name}",
			folder.display()
		);
	}
	// One with a show open at `to` whose files were deleted would write over
	// this one. Taken after the checks, so a refused rename makes no lock file
	// for another show's name, then checked again, as that window may have
	// written its files back before letting go. A name only cased apart
	// shares the lock file on a case-insensitive system, which is held already.
	let _to = match from.holds(&to)? {
		true => None,
		false => {
			Some(crate::inuse::take(&to)?.with_context(|| format!("a show called {name} is open in another window"))?)
		}
	};
	vacant()?;
	// Taken while the file is there to resolve.
	let key = engine::grant_key(path).with_context(|| format!("reading {}", path.display()))?;

	let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
	let put_back = |moved: Vec<(PathBuf, PathBuf)>| {
		for (from, to) in moved.into_iter().rev() {
			if let Err(err) = std::fs::rename(&to, &from) {
				tracing::error!(%err, from = %to.display(), to = %from.display(), "cannot put a show's file back");
			}
		}
	};
	for (from, to) in files(path).into_iter().zip(files(&to)) {
		let result = exists(&from).and_then(|there| match there {
			true => std::fs::rename(&from, &to)
				.map(|()| true)
				.with_context(|| format!("renaming {}", from.display())),
			false => Ok(false),
		});
		match result {
			Ok(true) => moved.push((from, to)),
			Ok(false) => {}
			Err(err) => {
				put_back(moved);
				return Err(err);
			}
		}
	}
	saved.earlier.retain(|earlier| earlier != name && *earlier != old);
	saved.earlier.push(old);
	let text = toml::to_string(&saved).context("cannot write the stream settings")?;
	let settings = stream::path(&to);
	if let Err(err) = autosave::write_file(&settings, &text) {
		// It left the old file as it was: only a file this made is there to
		// take back, and the moves put back the rest.
		if !moved.iter().any(|(_, to)| *to == settings) {
			let _ = std::fs::remove_file(&settings);
		}
		put_back(moved);
		return Err(err).with_context(|| format!("writing {}", settings.display()));
	}
	// The picker asks again for each screen without them, which is no reason
	// to undo the rename.
	if let Err(err) = engine::move_grants(&key, &to) {
		tracing::warn!(error = format!("{err:#}"), "cannot keep the screens' grants");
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

/// The names the shows in `dir`, but the one at `except`, had before, whose
/// recordings are still theirs. A show whose stream settings cannot be read
/// claims none, and is logged.
fn claimed(dir: &Path, except: Option<&Path>) -> anyhow::Result<std::collections::HashSet<String>> {
	let entries = match std::fs::read_dir(if dir.as_os_str().is_empty() {
		Path::new(".")
	} else {
		dir
	}) {
		Ok(entries) => entries,
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
		Err(err) => return Err(err).with_context(|| format!("reading {}", dir.display())),
	};
	let except = except.map(stream::path);
	let mut names = std::collections::HashSet::new();
	for entry in entries {
		let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
		let file = entry.path();
		let ours = except
			.as_deref()
			.is_some_and(|except| same_file::is_same_file(except, &file).unwrap_or(false));
		if ours || !entry.file_name().to_string_lossy().ends_with(".stream.toml") {
			continue;
		}
		match stream::read(&file) {
			Ok(saved) => names.extend(saved.earlier),
			Err(err) => tracing::warn!(error = format!("{err:#}"), "cannot read a show's earlier names"),
		}
	}
	Ok(names)
}

/// Whether `dir` holds a recording or clip of a show called `show`.
fn recorded(dir: &Path, show: &str, own: &[String]) -> anyhow::Result<bool> {
	let entries = match std::fs::read_dir(dir) {
		Ok(entries) => entries,
		// Nothing recorded yet.
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
		Err(err) => return Err(err).with_context(|| format!("reading {}", dir.display())),
	};
	let show = crate::recording_name::Show::new(show);
	let own: Vec<_> = own.iter().map(|name| crate::recording_name::Show::new(name)).collect();
	for entry in entries {
		let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
		let file = entry.file_name();
		let file = file.to_string_lossy();
		// A marker a crash left names a recording, which a launch repairs.
		let recording = file.strip_suffix(crate::recording_name::UNFINISHED).unwrap_or(&file);
		// One that reads as any of `own`'s names too is theirs, as a name
		// holding a stamp makes it.
		if show.parse(recording).is_some() && !own.iter().any(|name| name.parse(recording).is_some()) {
			return Ok(true);
		}
	}
	Ok(false)
}

/// Write `collection`, the show at `path`'s, to `to` as a scene file of its
/// own. A copy in another directory names each file it reads from the root,
/// so it reads the same files, and is refused if an overlay loads a file,
/// which only its own scene file's directory holds. Its history and stream
/// settings stay with the show.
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
	// Opened as `to`, it reads beside the link; the file the write lands in,
	// through any links, may be read where it is. Beside the show both ways,
	// its paths hold as they are.
	let mut beside = true;
	for to in [to.to_path_buf(), autosave::resolve(to)?] {
		beside &= same_file::is_same_file(&dir, parent(&to)?).unwrap_or(false);
	}
	let mut copy = collection.clone();
	if !beside {
		copy.root(&dir)?;
	}
	let text = copy.to_toml()?;
	autosave::write_file(to, &text).with_context(|| format!("writing {}", to.display()))?;
	Ok(())
}

/// Follow broadcast sources, guests, and viewers' reports through `stream`'s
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
mod tests {
	use super::*;

	/// A new show takes the first name no show in the directory has or had,
	/// counting a history or stream settings left behind, and no recording is
	/// named after.
	#[test]
	fn names_a_new_show_past_the_taken_ones() {
		let dir = tempfile::tempdir().unwrap();
		let shows = dir.path().join("shows");
		let videos = dir.path().join("videos");
		assert_eq!(
			new_path(&shows, std::slice::from_ref(&videos)).unwrap(),
			shows.join("My Show.toml")
		);
		std::fs::write(shows.join("My Show.toml"), "").unwrap();
		std::fs::write(shows.join("My Show 2.stream.toml"), "").unwrap();
		std::fs::write(shows.join("Podcast.stream.toml"), "earlier = [\"My Show 3\"]").unwrap();
		std::fs::create_dir(&videos).unwrap();
		std::fs::write(videos.join("My Show 4-clip-1.mp4"), "").unwrap();
		assert_eq!(
			new_path(&shows, std::slice::from_ref(&videos)).unwrap(),
			shows.join("My Show 5.toml")
		);
		assert_eq!(new_path(&shows, &[]).unwrap(), shows.join("My Show 4.toml"));
		// Every folder a new show's recordings may go to counts.
		let flagged = dir.path().join("flagged");
		std::fs::create_dir(&flagged).unwrap();
		std::fs::write(flagged.join("My Show 5-clip-1.mp4"), "").unwrap();
		assert_eq!(
			new_path(&shows, &[flagged, videos]).unwrap(),
			shows.join("My Show 6.toml")
		);
	}

	/// The latest show is the scene file written last, never a history,
	/// stream settings, or markers beside one.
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

	/// A rename moves the show's files, leaves its recordings where they are
	/// and notes its old name, so they stay its own, and refuses a name
	/// another show has, had, or recorded under, or that is no file name.
	#[test]
	fn renames_a_show_with_its_files() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("My Show.toml");
		std::fs::write(&path, "scene").unwrap();
		std::fs::write(autosave::history_path(&path), "history").unwrap();
		std::fs::write(stream::path(&path), "on_demand = true").unwrap();
		std::fs::write(dir.path().join("Taken.history.toml"), "").unwrap();
		std::fs::write(dir.path().join("Other.stream.toml"), "earlier = [\"Was\"]").unwrap();
		let videos = dir.path().join("videos");
		std::fs::create_dir(&videos).unwrap();
		let stamp = "2026-11-03T12-00-00Z";
		std::fs::write(videos.join(format!("My Show {stamp}.mp4")), "").unwrap();
		std::fs::write(videos.join(format!("Theirs {stamp}.mp4")), "").unwrap();

		let refused = [
			"",
			"  ",
			".hidden",
			"a/b",
			"a\\b",
			"Taken",
			"Was",
			"Theirs",
			"Talk.history",
			"Talk.STREAM",
		];
		for refused in refused {
			assert!(rename(&path, refused, &videos).is_err(), "{refused:?} was taken");
		}
		assert!(path.exists(), "a refused rename moves nothing");

		let to = rename(&path, " Podcast ", &videos).unwrap();
		assert_eq!(to, dir.path().join("Podcast.toml"));
		assert_eq!(std::fs::read_to_string(&to).unwrap(), "scene");
		let history = std::fs::read_to_string(autosave::history_path(&to)).unwrap();
		assert_eq!(history, "history");
		assert!(files(&path).iter().all(|file| !file.exists()));
		let settings = stream::read(&stream::path(&to)).unwrap();
		assert!(settings.on_demand, "the other settings stay");
		assert_eq!(settings.earlier, ["My Show"]);
		assert!(videos.join(format!("My Show {stamp}.mp4")).exists());
		assert_eq!(rename(&to, "Podcast", &videos).unwrap(), to, "the same name is no move");

		// Back to the name it recorded under, which is its own.
		let back = rename(&to, "My Show", &videos).unwrap();
		assert_eq!(stream::read(&stream::path(&back)).unwrap().earlier, ["Podcast"]);
	}

	/// A name recorded under in the folder the show saves is refused, even
	/// while this run records elsewhere, as `--recordings` makes it.
	#[test]
	fn a_rename_checks_the_saved_recordings_folder() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		std::fs::write(&path, "scene").unwrap();
		let saved = dir.path().join("saved");
		std::fs::create_dir(&saved).unwrap();
		std::fs::write(
			stream::path(&path),
			format!("recordings = {:?}", saved.display().to_string()),
		)
		.unwrap();
		std::fs::write(saved.join("Talk 2026-11-03T12-00-00Z.mp4"), "").unwrap();
		let flagged = dir.path().join("flagged");
		assert!(
			rename(&path, "Talk", &flagged).is_err(),
			"Talk recorded in the saved folder"
		);
		assert!(path.exists());
	}

	/// A claim holds its folder against every other studio until it ends,
	/// through a lock file there that each studio opens on its own.
	#[test]
	fn a_claim_holds_its_folder() {
		let dir = tempfile::tempdir().unwrap();
		let other = || std::fs::File::open(dir.path().join(LOCK)).unwrap();
		let held = claim(dir.path()).unwrap();
		assert!(matches!(other().try_lock(), Err(std::fs::TryLockError::WouldBlock)));
		drop(held);
		other().try_lock().expect("free once the claim ends");
	}

	/// A new show takes the next free name with its collection, and is
	/// refused beside a moved show's history; one named on the command line
	/// that is there is left as it is, with nothing to take back.
	#[test]
	fn makes_a_new_show() {
		let dir = tempfile::tempdir().unwrap();
		let collection = first(Canvas::default(), false, false).unwrap();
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
		std::fs::write(autosave::history_path(&named), b"\xff not a history").unwrap();
		assert!(
			make(New::At(named.clone()), &collection).is_err(),
			"a moved show's history is not ours to delete"
		);
		assert_eq!(
			std::fs::read(autosave::history_path(&named)).unwrap(),
			b"\xff not a history"
		);
		assert!(!named.exists(), "nothing is made");
		std::fs::remove_file(autosave::history_path(&named)).unwrap();
		// A dangling link is there too: the history's saves would follow it.
		#[cfg(unix)]
		{
			let gone = dir.path().join("gone").join("history");
			std::os::unix::fs::symlink(&gone, autosave::history_path(&named)).unwrap();
			assert!(make(New::At(named.clone()), &collection).is_err());
			std::os::unix::fs::symlink(&gone, autosave::history_path(&dir.path().join("My Show 3.toml"))).unwrap();
			assert_eq!(
				make(into(), &collection).unwrap().path,
				dir.path().join("My Show 4.toml")
			);
			std::fs::remove_file(autosave::history_path(&named)).unwrap();
		}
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
		let collection = first(Canvas::default(), false, false).unwrap();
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

		// A show changed since is another studio's now, settings and all.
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

	/// A recording that reads as the new name and as the show's own, as a
	/// name holding a stamp makes it, is the show's, while one that reads
	/// only as the new name still refuses it.
	#[test]
	fn a_rename_keeps_the_shows_own_recordings() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("Talk 2026-11-03T12-00-00Z.toml");
		std::fs::write(&path, "scene").unwrap();
		let videos = dir.path().join("videos");
		std::fs::create_dir(&videos).unwrap();
		let own = videos.join("Talk 2026-11-03T12-00-00Z 2026-11-04T12-00-00Z.mp4");
		std::fs::write(&own, "").unwrap();
		let theirs = videos.join("Talk 2026-11-05T12-00-00Z.mp4");
		std::fs::write(&theirs, "").unwrap();
		assert!(rename(&path, "Talk", &videos).is_err(), "Talk recorded on its own");
		std::fs::remove_file(&theirs).unwrap();
		let to = rename(&path, "Talk", &videos).unwrap();
		assert_eq!(to, dir.path().join("Talk.toml"));
	}

	/// A show that never had a history, stream settings, or recordings
	/// renames too, gaining stream settings that note its old name.
	#[test]
	fn renames_a_show_without_its_other_files() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		std::fs::write(&path, "scene").unwrap();
		let to = rename(&path, "Talk", &dir.path().join("never made")).unwrap();
		assert_eq!(std::fs::read_to_string(&to).unwrap(), "scene");
		assert!(!autosave::history_path(&to).exists());
		assert_eq!(stream::read(&stream::path(&to)).unwrap().earlier, ["show"]);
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
		assert!(rename(&path, "Talk", &dir.path().join("never made")).is_err());
		assert!(path.exists());
	}

	/// A show open in another studio, through any name, keeps its name until
	/// that studio closes it, and so does a show open under the new name.
	#[test]
	fn a_rename_of_a_show_open_elsewhere_is_refused() {
		let dir = tempfile::tempdir().unwrap();
		let recordings = dir.path().join("never made");
		let path = dir.path().join("show.toml");
		std::fs::write(&path, Collection::new().to_toml().unwrap()).unwrap();
		let (elsewhere, _) = Autosave::open(path.clone()).unwrap();
		let err = rename(&path, "Talk", &recordings).unwrap_err();
		assert!(format!("{err:#}").contains("open in another window"), "{err:#}");
		assert!(path.exists());
		elsewhere.close();
		let talk = rename(&path, "Talk", &recordings).unwrap();

		// Open as Again with its files deleted, so its autosave would write
		// over a show renamed there.
		let again = dir.path().join("Again.toml");
		let (_elsewhere, _) = Autosave::open(again.clone()).unwrap();
		assert!(rename(&talk, "Again", &recordings).is_err());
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
				rename(&path, "Talk", &dir.path().join("never made"))
			}
			false => rename(&path, "Talk", &dir.path().join("never made")),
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
			assert!(rename(&path, "Talk", &dir.path().join("never made")).is_err());
			assert!(path.exists() && !gone.exists());
			std::fs::remove_file(&file).unwrap();
		}
	}

	/// A rename that cannot tell whether a file is there, such as a history
	/// linked into a folder it may not read, puts back what it moved.
	#[cfg(unix)]
	#[test]
	fn a_rename_that_cannot_read_a_file_moves_nothing() {
		use std::os::unix::fs::PermissionsExt;
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("show.toml");
		std::fs::write(&path, "scene").unwrap();
		let locked = dir.path().join("locked");
		std::fs::create_dir(&locked).unwrap();
		std::os::unix::fs::symlink(locked.join("history"), autosave::history_path(&path)).unwrap();
		std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
		// Root reads it anyway, which leaves nothing to test.
		let readable = std::fs::read_dir(&locked).is_ok();
		let result = (!readable).then(|| rename(&path, "Talk", &dir.path().join("never made")));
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
		for sidecar in [autosave::history_path(&show), stream::path(&show)] {
			assert!(export(&collection, &show, &sidecar).is_err(), "{}", sidecar.display());
		}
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
