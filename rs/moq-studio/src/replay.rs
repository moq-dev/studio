//! Instant replays and clips: a stretch of the recent past of the program or a
//! source, played in a replay source or saved to disk.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Context;
use kio::clock::Instant;
use moq_scene::Source;
use moq_scene::replay::{Take, Target};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::task::{JoinError, JoinSet};

use crate::engine::Engine;

/// How far back a replay reaches: as far as the tracks keep their past.
pub const WINDOW: Duration = moq_scene::replay::MAX_LENGTH;

/// The shortest stretch REVIEW's handles pick.
pub const MIN_STRETCH: Duration = Duration::from_millis(500);

/// How far before a marker its clip starts, and how far after it ends: a
/// marker is dropped once something has happened, so most of it is before.
pub const BEFORE: Duration = Duration::from_secs(10);
pub const AFTER: Duration = Duration::from_secs(5);

/// The speeds REVIEW offers: real time, and slow motion.
pub const SPEEDS: [f32; 3] = [1.0, 0.5, 0.25];

/// Which stretch of the recent past a replay or clip takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stretch {
	/// The last this long, up to the moment it is fired.
	Last(Duration),
	/// From one past moment to a later one, which stay put as time goes on,
	/// until they age out of the [`WINDOW`].
	Between(Instant, Instant),
}

impl Default for Stretch {
	fn default() -> Self {
		Self::Last(Duration::from_secs(10))
	}
}

impl Stretch {
	/// How long before `now` it ends, and how long it is: the part of it still
	/// inside the [`WINDOW`]. Refuses one that has aged out of it.
	pub fn span(&self, now: Instant) -> anyhow::Result<(Duration, Duration)> {
		let (from, to) = match *self {
			Self::Last(length) => (length, Duration::ZERO),
			Self::Between(from, to) => (now.saturating_duration_since(from), now.saturating_duration_since(to)),
		};
		anyhow::ensure!(
			to < WINDOW,
			"the picked stretch is older than the last {} s; pick another",
			WINDOW.as_secs()
		);
		let length = from.min(WINDOW).saturating_sub(to);
		anyhow::ensure!(!length.is_zero(), "the picked stretch is empty");
		Ok((to, length))
	}

	/// The stretch a clip around a marker dropped `at` takes: from [`BEFORE`]
	/// it to [`AFTER`] it, or to `now` when that is sooner. Refuses a marker
	/// that has aged out of the [`WINDOW`].
	pub fn around(at: Instant, now: Instant) -> anyhow::Result<Self> {
		anyhow::ensure!(
			now.saturating_duration_since(at) < WINDOW,
			"the marker is older than the last {} s, as far back as a clip reaches",
			WINDOW.as_secs()
		);
		Ok(Self::Between(
			at.saturating_sub(BEFORE),
			at.saturating_add(AFTER).min(now),
		))
	}

	/// The last stretch as long as this one, as a hotkey or the shell's clip
	/// button fires it: pressed away from REVIEW's strip, it means what just
	/// happened, not a moment picked there earlier, which would age out.
	pub fn last(self) -> Self {
		match self {
			Self::Between(from, to) => Self::Last(to.saturating_duration_since(from).min(WINDOW)),
			last => last,
		}
	}
}

/// What a replay or clip is of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Of {
	/// The program, as it was published.
	#[default]
	Program,
	/// A source, by name.
	Source(String),
}

impl std::fmt::Display for Of {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::Program => write!(f, "the program"),
			Self::Source(name) => write!(f, "`{name}`"),
		}
	}
}

impl Engine {
	/// What a replay of `of` could copy, ending now, the most wanted first:
	/// the program at each of its sizes, largest first, or a source's one.
	///
	/// The program has a past only on air, from while it was encoded, a local
	/// source, on air or not, only from while it was on program, shown or
	/// heard, or recorded, and a broadcast source once it shows a picture.
	pub fn targets(&self, of: &Of) -> anyhow::Result<Vec<Target>> {
		let name = match of {
			Of::Program => return self.program_targets(),
			Of::Source(name) => name,
		};
		let state = self.state.lock().unwrap();
		let capture = state.collection().capture(name);
		let target = match state.collection().sources.get(capture) {
			Some(Source::Broadcast { .. }) => state
				.sources
				.get(capture)
				.and_then(|feed| feed.target())
				.with_context(|| format!("`{name}` has shown nothing yet")),
			Some(Source::Browser { .. }) => {
				anyhow::bail!(
					"`{name}` is a web page, which publishes no track of its own, so it has no past to replay"
				)
			}
			Some(Source::Overlay { .. }) => {
				anyhow::bail!(
					"`{name}` is an overlay, which publishes no track of its own, so it has no past to replay"
				)
			}
			Some(Source::Lut { .. }) => anyhow::bail!("`{name}` has no picture or sound to replay"),
			// A local source's track is kept with or without a relay.
			Some(_) => self
				.program
				.source(capture)
				.with_context(|| format!("`{name}` publishes no video or sound to replay")),
			None => anyhow::bail!("there is no source named `{name}`"),
		};
		Ok(vec![target?])
	}
}

/// Hold the `length` of `of` that ended `ago`: to play in a replay source with
/// `play`, or as a clip to save.
///
/// Takes the target whose video covers the most of the span, the first of
/// those tied, such as the program's half size over a canvas size the grant
/// disabled partway, or else the first one tried.
pub fn take(engine: &Engine, of: &Of, ago: Duration, length: Duration, play: bool) -> anyhow::Result<Take> {
	let mut best: Option<anyhow::Result<Take>> = None;
	for mut target in engine.targets(of)? {
		target.end = before(target.end, ago)?;
		let next = match play {
			true => Take::new(&target, length),
			false => Take::clip(&target, length),
		};
		let coverage = |take: &anyhow::Result<Take>| {
			take.as_ref()
				.ok()
				.filter(|take| take.video.is_some())
				.map(|take| take.covered)
		};
		let next = next.map_err(anyhow::Error::from);
		if best.as_ref().is_none_or(|best| coverage(&next) > coverage(best)) {
			best = Some(next);
		}
	}
	let take = best.context("nothing to replay")?;
	take.with_context(|| match of {
		Of::Source(name) => {
			format!("cannot replay `{name}`, which keeps a past only while it is on program or recorded")
		}
		Of::Program => "cannot replay the program".into(),
	})
}

/// The moment `ago` before `end`, on `end`'s timeline and in its scale.
fn before(end: moq_net::Timestamp, ago: Duration) -> anyhow::Result<moq_net::Timestamp> {
	let at = Duration::try_from(end)?
		.checked_sub(ago)
		.context("the broadcast is younger than the picked stretch")?;
	let scale = end.scale().context("the broadcast's timeline has no timescale")?;
	Ok(moq_net::Timestamp::try_from(at)?.convert(scale)?)
}

/// Play `take` at `speed` in the replay source `into`.
pub fn play(engine: &Engine, take: Take, speed: f32, into: &str) -> anyhow::Result<()> {
	let state = engine.state.lock().unwrap();
	let feed = state
		.sources
		.get(into)
		.with_context(|| format!("the replay source `{into}` is not running"))?;
	feed.replay(take, speed)?;
	Ok(())
}

/// The clip saves for one show, drained on close before the runtime goes away.
pub struct Saves(Mutex<Option<JoinSet<()>>>);

impl Default for Saves {
	fn default() -> Self {
		Self(Mutex::new(Some(JoinSet::new())))
	}
}

impl Saves {
	/// Start tracking a save unless the show has begun shutting down.
	pub fn spawn(
		&self,
		runtime: &tokio::runtime::Handle,
		save: impl Future<Output = ()> + Send + 'static,
	) -> anyhow::Result<()> {
		let mut tasks = self.0.lock().unwrap();
		let tasks = tasks.as_mut().context("the show is closing")?;
		while let Some(result) = tasks.try_join_next() {
			Self::report(result);
		}
		tasks.spawn_on(save, runtime);
		Ok(())
	}

	/// Stop admitting saves now and return a future that waits for every admitted save.
	pub fn finish(&self) -> impl Future<Output = ()> + use<> {
		let tasks = self.0.lock().unwrap().take();
		async move {
			if let Some(mut tasks) = tasks {
				while let Some(result) = tasks.join_next().await {
					Self::report(result);
				}
			}
		}
	}

	fn report(result: Result<(), JoinError>) {
		if let Err(err) = result {
			tracing::error!(error = %err, "replay clip save task failed");
		}
	}
}

/// Save `take` as a finalized MP4 named for `show` in the recordings folder.
pub async fn save(take: Take, dir: &Path, show: &str) -> anyhow::Result<PathBuf> {
	save_as(dir, show, async move |file| {
		let broadcast = take.consume();
		let catalog = moq_mux::catalog::Consumer::<()>::new(&broadcast, moq_mux::catalog::CatalogFormat::Hang).await?;
		// A take refuses renditions served from other broadcasts, so nothing
		// resolves through this origin.
		let source = moq_mux::Source::new(moq_tokio::origin::spawn().consume(), broadcast);
		// A take is history, so nothing in it is late.
		let mut export = moq_mux::container::mp4::Export::new(source, catalog)
			.with_delay(moq_net::track::Delay::default().with_max(None));
		while let Some(data) = export.next().await? {
			file.write_all(&data).await?;
		}
		let finish = export.finish()?.context("the replay held nothing to save")?;
		file.set_len(finish.moov_offset).await?;
		file.seek(std::io::SeekFrom::Start(finish.moov_offset)).await?;
		file.write_all(&finish.moov).await?;
		file.seek(std::io::SeekFrom::Start(finish.mdat_offset)).await?;
		file.write_all(&finish.mdat).await?;
		Ok(())
	})
	.await
	.with_context(|| format!("cannot save a clip for `{show}` in {}", dir.display()))
}

async fn save_as(
	dir: &Path,
	show: &str,
	write: impl AsyncFnOnce(&mut tokio::fs::File) -> anyhow::Result<()>,
) -> anyhow::Result<PathBuf> {
	let dir = dir.to_owned();
	let staged = tokio::task::spawn_blocking({
		let dir = dir.clone();
		move || {
			std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
			let mut builder = tempfile::Builder::new();
			builder.prefix(".clip-");
			// Publishing keeps the staging file's permissions, so honor the umask.
			#[cfg(unix)]
			{
				use std::os::unix::fs::PermissionsExt;
				builder.permissions(std::fs::Permissions::from_mode(0o666));
			}
			Ok::<_, anyhow::Error>(builder.tempfile_in(&dir)?)
		}
	})
	.await??;
	{
		let mut file = tokio::fs::File::from_std(staged.as_file().try_clone()?);
		write(&mut file).await?;
		// Tokio can defer errors from write_all until flush.
		file.flush().await?;
		file.sync_all().await?;
	}
	let show = show.to_owned();
	tokio::task::spawn_blocking(move || publish(staged, &dir, &show)).await?
}

fn publish(mut staged: tempfile::NamedTempFile, dir: &Path, show: &str) -> anyhow::Result<PathBuf> {
	let show = crate::recording_name::Show::new(show);
	for n in 1..=u32::MAX {
		let path = dir.join(show.clip(n));
		match staged.persist_noclobber(&path) {
			Ok(_) => return Ok(path),
			Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => staged = err.file,
			Err(err) => return Err(err.error).with_context(|| format!("cannot publish {}", path.display())),
		}
	}
	anyhow::bail!("every numbered clip name is taken")
}

#[cfg(test)]
mod stretch_tests {
	use super::*;

	/// The last few seconds end now, and a stretch picked between two moments
	/// ends as long ago as its end, is cut where it leaves the window, and is
	/// refused once it is wholly out of it.
	#[test]
	fn a_stretch_spans_what_the_window_holds() {
		let secs = Duration::from_secs;
		let now = Instant::now().saturating_add(secs(100));
		let ago = |seconds| now.saturating_sub(secs(seconds));
		assert_eq!(Stretch::Last(secs(8)).span(now).unwrap(), (Duration::ZERO, secs(8)));
		let picked = Stretch::Between(ago(14), ago(6));
		assert_eq!(picked.span(now).unwrap(), (secs(6), secs(8)));
		// Twenty seconds on, its start has left the 30 s window.
		let later = now.saturating_add(secs(20));
		assert_eq!(picked.span(later).unwrap(), (secs(26), secs(4)));
		let gone = now.saturating_add(secs(24));
		assert!(picked.span(gone).is_err(), "aged out");
		let empty = Stretch::Between(ago(3), ago(3));
		assert!(empty.span(now).is_err(), "empty");
	}

	/// A clip around a marker takes the seconds before it and after it, ends
	/// now while those after have yet to happen, is cut where it leaves the
	/// window, and is refused once the marker has left it.
	#[test]
	fn a_clip_around_a_marker_spans_both_sides() {
		let secs = Duration::from_secs;
		let now = Instant::now().saturating_add(secs(100));
		let ago = |seconds| now.saturating_sub(secs(seconds));
		let span = |at| Stretch::around(at, now).and_then(|stretch| stretch.span(now));
		assert_eq!(span(ago(12)).unwrap(), (secs(7), BEFORE + AFTER));
		assert_eq!(span(ago(2)).unwrap(), (Duration::ZERO, BEFORE + secs(2)), "ends now");
		assert_eq!(span(now).unwrap(), (Duration::ZERO, BEFORE), "dropped this moment");
		assert_eq!(span(ago(25)).unwrap(), (secs(20), secs(10)), "cut at the window");
		assert!(span(ago(30)).is_err(), "aged out");
	}

	/// A hotkey takes the last stretch as long as the one picked, even once
	/// the picked one has aged out.
	#[test]
	fn a_hotkey_takes_the_last_stretch_as_long() {
		let secs = Duration::from_secs;
		let now = Instant::now().saturating_add(secs(100));
		let picked = Stretch::Between(now.saturating_sub(secs(14)), now.saturating_sub(secs(6)));
		assert_eq!(picked.last(), Stretch::Last(secs(8)));
		let later = now.saturating_add(secs(60));
		assert_eq!(picked.last().span(later).unwrap(), (Duration::ZERO, secs(8)));
		assert_eq!(Stretch::Last(secs(5)).last(), Stretch::Last(secs(5)));
	}
}

#[cfg(test)]
#[tokio::test]
async fn dropping_a_save_discards_partial_content() {
	let dir = tempfile::tempdir().unwrap();
	{
		let (partial, written) = tokio::sync::oneshot::channel();
		let save = save_as(dir.path(), "show", async move |file| {
			file.write_all(b"unfinished clip").await?;
			file.flush().await?;
			partial.send(()).unwrap();
			std::future::pending().await
		});
		tokio::pin!(save);
		tokio::select! {
			result = &mut save => panic!("an unfinished save returned {result:?}"),
			result = written => result.unwrap(),
		}
		assert!(!dir.path().join("show-clip-1.mp4").exists());
		assert_eq!(dir.path().read_dir().unwrap().count(), 1);
	}
	assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

// The software encoder is the one every test machine has.
#[cfg(all(test, feature = "openh264"))]
mod tests {
	use std::io::Seek;

	use super::*;

	/// A clip is a finished MP4 of the span, named in the recordings folder
	/// without overwriting an earlier one, that shows nothing after the span's
	/// end even when a picture inside it refers to one shown after.
	#[tokio::test]
	async fn a_clip_saves_its_span() {
		let mut broadcast = moq_net::broadcast::Info::new().produce();
		let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
		let mut config = moq_video::encode::Config::new(64, 64, moq_video::FrameRate::new(30, 1).unwrap());
		config.kind = moq_video::encode::Kind::Software;
		let rendition = config.probe().await.unwrap();
		let reserved = catalog.reserve().with_interval(config.effective_join());
		let track = broadcast
			.unique_track(".avc3", reserved.track_info(hang::catalog::PRIORITY.video))
			.unwrap();
		let mut producer = moq_video::encode::Producer::new(track, reserved, rendition).unwrap();
		let mut encoder = moq_video::encode::Encoder::new(&config).unwrap();
		let gray = vec![0x80; 64 * 64 * 4];
		let at = |index: u64| moq_net::Timestamp::from_micros(index * 1_000_000 / 30).unwrap();
		// Each second in the decode order of B-frames: I0 P2 B1 P4 B3 ... B27 P29.
		let shown = |index: u64| match index % 30 {
			0 | 29 => index,
			odd if odd % 2 == 1 => index + 1,
			_ => index - 1,
		};
		for index in 0..90u64 {
			if index % 30 == 0 {
				encoder.cut().unwrap();
			}
			let surface = moq_video::Surface::rgba(&gray, moq_video::Size::new(64, 64)).unwrap();
			encoder.encode(&moq_video::Frame::new(surface, at(index))).unwrap();
			// The software encoder writes each picture as it takes it.
			let mut unit = encoder.receive().unwrap().expect("an access unit per picture");
			assert!(encoder.receive().unwrap().is_none(), "one access unit per picture");
			unit.timestamp = at(shown(index));
			producer.publish(&unit).unwrap();
		}
		// Between the pictures shown at 2.433 and 2.467 s, which are decoded the
		// other way around.
		let end = Duration::from_millis(2_450);
		let target = Target {
			broadcast: broadcast.consume(),
			video: catalog.snapshot().video.renditions.into_iter().next(),
			audio: None,
			end: moq_net::Timestamp::from_micros(end.as_micros() as u64).unwrap(),
		};

		let temp = tempfile::tempdir().unwrap();
		let dir = temp.path().join("recordings");
		let take = Take::clip(&target, Duration::from_secs(1)).unwrap();
		let first = save(take, &dir, "show").await.unwrap();
		assert_eq!(first, dir.join("show-clip-1.mp4"));
		let earlier = std::fs::read(&first).unwrap();

		// Begin shutdown while the second clip is still in flight.
		let take = Take::clip(&target, Duration::from_secs(1)).unwrap();
		let saves = Saves::default();
		let runtime = tokio::runtime::Handle::current();
		let (resume, waiting) = tokio::sync::oneshot::channel();
		let (finished, mut result) = tokio::sync::oneshot::channel();
		let recordings = dir.clone();
		saves
			.spawn(&runtime, async move {
				waiting.await.unwrap();
				finished.send(save(take, &recordings, "show").await).unwrap();
			})
			.unwrap();
		let mut drain = std::pin::pin!(saves.finish());
		assert!(saves.spawn(&runtime, async {}).is_err());
		let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
		assert!(drain.as_mut().poll(&mut cx).is_pending());
		resume.send(()).unwrap();
		drain.await;
		let path = result.try_recv().unwrap().unwrap();
		assert_eq!(path, dir.join("show-clip-2.mp4"));
		assert_eq!(std::fs::read(&first).unwrap(), earlier);
		assert_eq!(dir.read_dir().unwrap().count(), 2);

		let long_show = "界".repeat(82);
		let take = Take::clip(&target, Duration::from_secs(1)).unwrap();
		let long_clip = save(take, &dir, &long_show).await.unwrap();
		let (listing, _) = crate::shelf::list(&dir, &[long_show], Default::default());
		let [card] = listing.cards.as_slice() else {
			panic!("expected one card for the long show name, got {:?}", listing.cards);
		};
		assert_eq!(card.path, long_clip);
		assert_eq!(card.kind, crate::shelf::Kind::Clip(1));

		// A regular MP4 needs no repair, unlike one a crash cut short.
		let mut file = std::fs::File::open(&path).unwrap();
		assert!(moq_mux::container::mp4::repair(&mut file).unwrap().is_none());

		// It shows from the keyframe at 1 s, before the span's start, to its
		// end at the latest, and at most a few pictures short of it.
		file.rewind().unwrap();
		let moov = std::iter::from_fn(|| mp4_atom::ReadFrom::read_from(&mut file).unwrap())
			.find_map(|atom| match atom {
				mp4_atom::Any::Moov(moov) => Some(moov),
				_ => None,
			})
			.expect("a moov");
		let shows = Duration::from_secs(1)
			+ Duration::from_secs_f64(moov.mvhd.duration as f64 / f64::from(moov.mvhd.timescale));
		assert!(shows <= end, "shows until {shows:?}, past {end:?}");
		assert!(shows >= end - Duration::from_millis(200), "shows only until {shows:?}");
	}
}
