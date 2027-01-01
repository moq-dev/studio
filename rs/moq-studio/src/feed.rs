//! Return feeds: what each guest in the room sees and hears of the show.
//!
//! Every guest the studio renews gets a broadcast at
//! `.return/<identity>/<generation>` in the room, which only their token may
//! read. Its video is the program's while on air: the studio's session in the
//! room serves the program broadcast once at `.program`, and each feed's catalog
//! lists its video renditions by reference, so a guest costs no video encode.
//! Off air it lists none. Its audio is its own, on air or not: a mix-minus of
//! the program mix without the guest's microphone, so they follow
//! the show without hearing themselves back.
//!
//! The studio's session in the room publishes them, holding only what the room
//! key signs. Each renewed guest costs one subtraction per camera strip per
//! block and one worker thread. Its Opus encoder runs only for subscribers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::Context;
use kio::clock::Instant;
use moq_mux::catalog::Stream;
use moq_net::Path;
use moq_scene::Collection;
use moq_scene::source::Sources;

use crate::engine::ProgramClock;
use crate::guests::{PROGRAM, Room};
use crate::mix;

mod video;

/// A guest's return audio: speech and the show's sound, for following along,
/// not for broadcast.
const BITRATE: moq_net::bandwidth::Rate = moq_net::bandwidth::Rate::from_kbps(64);

/// The program's broadcast while on air, and `None` off air.
pub type Program = tokio::sync::watch::Receiver<Option<moq_net::broadcast::Consumer>>;

/// The return feeds of every renewed guest, and the program they show.
pub struct Feeds {
	room: Arc<Room>,
	/// What the studio's session in the room publishes.
	origin: moq_net::origin::Producer,
	/// The program broadcast while on air, which each feed's video names.
	program: Program,
	/// The program catalog's clock, which each feed's catalog shares so its
	/// audio lines up with the program's video.
	clock: ProgramClock,
	/// Where the program audio's timestamps start on that clock.
	start: Instant,
	feeds: BTreeMap<String, Feed>,
	/// Serves the program at [`PROGRAM`] until dropped.
	serving: tokio::task::JoinHandle<()>,
	/// Enter the room's runtime (including its kio clock) on each feed thread.
	runtime: tokio::runtime::Handle,
	wake: tokio::sync::watch::Sender<()>,
}

impl Feeds {
	/// Serve the broadcast `program` holds while on air at [`PROGRAM`] in
	/// `room`, through `origin`, the studio's session there, and publish a feed
	/// for each guest [`sync`](Self::sync) finds renewed. `clock` and `start`
	/// are the program audio's, which the feeds' audio is stamped against.
	#[cfg(test)]
	pub fn new(
		room: Arc<Room>,
		origin: moq_net::origin::Producer,
		program: Program,
		clock: ProgramClock,
		start: Instant,
	) -> anyhow::Result<Self> {
		let (wake, _) = tokio::sync::watch::channel(());
		Self::new_with_wake(room, origin, program, clock, start, wake)
	}

	pub fn new_with_wake(
		room: Arc<Room>,
		origin: moq_net::origin::Producer,
		program: Program,
		clock: ProgramClock,
		start: Instant,
		wake: tokio::sync::watch::Sender<()>,
	) -> anyhow::Result<Self> {
		let (listed, video) = tokio::sync::watch::channel(None);
		let serving = tokio::spawn(video::serve(origin.clone(), program, clock.clock().clone(), listed));
		Ok(Self {
			room,
			origin,
			program: video,
			clock,
			start,
			feeds: BTreeMap::new(),
			serving,
			runtime: tokio::runtime::Handle::current(),
			wake,
		})
	}

	/// Publish a feed for each renewed guest and end the others', and point
	/// each at the program mix, without the guest's microphone as `sources` runs it.
	pub fn sync(&mut self, collection: &Collection, sources: &Sources) {
		let renewed = self.room.renewed();
		// A feed whose task stopped, having logged why, opens again below.
		self.feeds.retain(|identity, feed| {
			renewed.contains(&(identity.clone(), feed.generation))
				&& feed.task.as_ref().is_some_and(|task| !task.is_finished())
		});
		let program = sources.mix();
		for (identity, generation) in renewed {
			if !self.feeds.contains_key(&identity) {
				match self.open(&identity, generation, sources.context().audio.config()) {
					Ok(feed) => self.feeds.insert(identity.clone(), feed),
					Err(err) => {
						tracing::error!(%identity, error = format!("{err:#}"), "cannot publish a guest's return feed");
						continue;
					}
				};
			}
			// A camera can be open under several source names. Exclude every
			// copy, even if the producer unmutes one after picking this mix.
			let voices: BTreeSet<_> = self
				.room
				.voices(collection, &identity)
				.filter_map(|name| {
					let feed = sources.get(name)?;
					feed.strip()?;
					Some((name.to_owned(), feed.identity()))
				})
				.collect();
			let feed = self.feeds.get_mut(&identity).expect("opened above");
			if feed.excluded.as_ref() == Some(&voices) {
				continue;
			}
			let strips = voices
				.iter()
				.filter_map(|(name, _)| sources.get(name).and_then(|feed| feed.strip()));
			feed.pick.set(program.minus(strips));
			feed.excluded = Some(voices);
		}
	}

	/// Announce a feed for `identity` in `generation`, its audio following the
	/// mix-minus it is picked.
	fn open(&self, identity: &str, generation: u64, bus: &moq_audio::bus::Config) -> anyhow::Result<Feed> {
		let path = Room::feed_path(identity, generation)?;
		// Rendition references resolve against the feed's own path.
		let program = Path::new(PROGRAM)?
			.relative(&path)
			.context("the program cannot be named from a feed")?;
		let publication = self.origin.route(path, moq_net::origin::RouteOptions::hidden())?;
		let mut broadcast = publication.broadcast().clone();
		let config = moq_mux::catalog::Config::default().with_clock(self.clock.clock().clone());
		let catalog = moq_mux::catalog::Producer::new(&mut broadcast, config)?;

		let audio = Audio::new(&broadcast, &catalog, bus, self.clock.clone(), self.start)?;
		publication.announce()?;

		let pick = mix::Pick::default();
		let (stop, stopped) = tokio::sync::oneshot::channel();
		let running = Running {
			_publication: publication,
			catalog,
			audio,
			follow: pick.follow(),
			program: self.program.clone(),
			reference: program,
		};
		let identity = identity.to_string();
		// One independent reader per renewed guest. A slow encode can only
		// overrun this guest's bus history, never the I/O or program workers.
		let runtime = self.runtime.clone();
		let wake = self.wake.clone();
		let task = std::thread::Builder::new()
			.name("guest-audio-encode".into())
			.spawn(move || {
				let retry = match runtime.block_on(running.run(stopped)) {
					Ok(retry) => retry,
					Err(err) => {
						tracing::error!(%identity, error = format!("{err:#}"), "a guest's return feed stopped");
						true
					}
				};
				if retry {
					runtime.spawn(async move {
						kio::clock::sleep(std::time::Duration::from_secs(1)).await;
						let _ = wake.send(());
					});
				}
			})?;
		Ok(Feed {
			generation,
			pick,
			excluded: None,
			stop: Some(stop),
			task: Some(task),
		})
	}
}

impl Drop for Feeds {
	fn drop(&mut self) {
		self.serving.abort();
	}
}

/// One guest's return feed, which ends when dropped.
struct Feed {
	/// The generation it is published under.
	generation: u64,
	/// The mix-minus its audio reads.
	pick: mix::Pick,
	/// The source identities excluded from the last picked mix.
	excluded: Option<BTreeSet<(String, u64)>>,
	stop: Option<tokio::sync::oneshot::Sender<()>>,
	task: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Feed {
	fn drop(&mut self) {
		drop(self.stop.take());
		if let Some(task) = self.task.take()
			&& task.join().is_err()
		{
			tracing::error!("guest audio worker panicked");
		}
	}
}

struct Audio {
	producer: moq_audio::encode::Producer,
	demand: moq_net::track::Demand,
	frames: mix::Frames,
}

impl Audio {
	fn new(
		broadcast: &moq_net::broadcast::Producer,
		catalog: &moq_mux::catalog::Producer,
		bus: &moq_audio::bus::Config,
		clock: ProgramClock,
		start: Instant,
	) -> anyhow::Result<Self> {
		let input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
		let mut options = moq_audio::encode::Options::default();
		options.track = Some("audio".into());
		options.config = moq_audio::encode::Config::from_input(moq_audio::encode::Codec::Opus, &input);
		options.config.bitrate = Some(BITRATE);
		options.clock = Some(moq_audio::encode::Clock::Host);
		let producer = moq_audio::encode::Producer::new(broadcast, catalog.clone(), input, &options)?;
		Ok(Self {
			demand: producer.demand(),
			producer,
			frames: mix::Frames::new(clock, start, bus.sample_rate),
		})
	}

	fn write(&mut self, block: &moq_audio::bus::Block) -> anyhow::Result<()> {
		if !self.demand.wanted() {
			self.frames.idle();
			return Ok(());
		}
		let (frame, reanchor) = self.frames.frame(block)?;
		if reanchor {
			self.producer.reanchor();
		}
		self.producer.write(&frame)?;
		Ok(())
	}

	fn finish(mut self) -> Result<moq_audio::encode::Finished, moq_audio::Error> {
		// The listener may have left with a partial packet still buffered.
		if !self.demand.wanted() {
			self.producer.reanchor();
		}
		self.producer.finish()
	}
}

/// A feed's broadcast, as its task runs it.
struct Running {
	/// Ends the broadcast once the task returns.
	_publication: moq_net::origin::Route,
	catalog: moq_mux::catalog::Producer,
	audio: Audio,
	follow: mix::Follow,
	/// The program broadcast while on air, whose video renditions the catalog
	/// lists.
	program: Program,
	/// The program, relative to the feed.
	reference: moq_net::path::Relative,
}

impl Running {
	/// List the program's video while on air and encode the picked audio
	/// until `stopped` or the studio closes, then finish the audio track and
	/// the catalog.
	async fn run(mut self, mut stopped: tokio::sync::oneshot::Receiver<()>) -> anyhow::Result<bool> {
		let mut retry = true;
		{
			let listed = list(&mut self.program, &mut self.catalog, &self.reference);
			tokio::pin!(listed);
			loop {
				tokio::select! {
					biased;
					_ = &mut stopped => {
						retry = false;
						break;
					},
					result = &mut listed => { result?; break; }
					block = self.follow.read() => match block {
						Some(block) => self.audio.write(&block)?,
						None => break,
					}
				}
			}
		}
		// Held while the catalog finishes, which lists the track until then.
		let _audio = self.audio.finish()?;
		self.catalog.finish()?;
		Ok(retry)
	}
}

/// List in `catalog` the video renditions of the program on air, read from
/// the broadcast at `reference`, and none while it is off air, until the
/// studio closes.
async fn list(
	program: &mut Program,
	catalog: &mut moq_mux::catalog::Producer,
	reference: &moq_net::path::Relative,
) -> anyhow::Result<()> {
	loop {
		let on_air = program.borrow_and_update().clone();
		// Whether the program changed before this one ended.
		let changed = match &on_air {
			Some(on_air) => tokio::select! {
				changed = program.changed() => Some(changed.is_ok()),
				listed = list_one(on_air, catalog, reference) => {
					// The stream ending can cut its catalog, which says only that.
					if let Err(err) = listed {
						tracing::debug!(error = format!("{err:#}"), "the program's catalog ended");
					}
					None
				}
			},
			None => None,
		};
		let open = match changed {
			Some(open) => open,
			None => {
				catalog.mutate(|catalog| catalog.video = Default::default(), None)?;
				program.changed().await.is_ok()
			}
		};
		// The studio closed.
		if !open {
			return Ok(());
		}
	}
}

/// List the video renditions of each catalog `program` publishes in
/// `catalog`, read from the broadcast at `reference`, until the program ends.
async fn list_one(
	program: &moq_net::broadcast::Consumer,
	catalog: &mut moq_mux::catalog::Producer,
	reference: &moq_net::path::Relative,
) -> anyhow::Result<()> {
	let format = moq_mux::catalog::CatalogFormat::Hang;
	let mut listings = moq_mux::catalog::Consumer::<()>::new(program, format)
		.await
		.context("cannot read the program's catalog")?;
	while let Some(listed) = listings.next().await? {
		let mut video = listed.value.video;
		for rendition in video.renditions.values_mut() {
			rendition.broadcast = Some(reference.clone());
		}
		catalog.mutate(|catalog| catalog.video = video.clone(), None)?;
	}
	Ok(())
}

#[cfg(test)]
impl Feeds {
	pub(crate) fn exit_worker(&mut self, name: &str) {
		let feed = self.feeds.get_mut(name).unwrap();
		drop(feed.stop.take());
		// Leave the finished handle in place for sync to detect and reap.
		let worker = feed.task.as_ref().unwrap();
		while !worker.is_finished() {
			std::thread::yield_now();
		}
	}

	pub(crate) fn generation(&self, name: &str) -> Option<u64> {
		self.feeds
			.get(name)
			.filter(|feed| feed.task.as_ref().is_some_and(|task| !task.is_finished()))
			.map(|feed| feed.generation)
	}
}

#[cfg(test)]
mod tests {
	use moq_audio::bus::Live;
	use moq_scene::source::AudioBus;
	use moq_scene::{BroadcastPath, History, Source};
	use std::time::Duration;
	use url::Url;

	use super::*;
	use crate::guests::test::{EXPIRY, Relay, key};

	/// The default bus's 10 ms block.
	const BLOCK: usize = 480;

	const TIMEOUT: Duration = Duration::from_secs(10);

	/// A program broadcast listing one video rendition, `video`.
	fn program(clock: &ProgramClock) -> (moq_net::broadcast::Producer, moq_mux::catalog::Producer) {
		let mut broadcast = moq_net::broadcast::Info::new().produce();
		let mut catalog = moq_mux::catalog::Producer::new(
			&mut broadcast,
			moq_mux::catalog::Config::default().with_clock(clock.clock().clone()),
		)
		.unwrap();
		let codec: hang::catalog::VideoCodec = "avc1.64001f".parse().unwrap();
		let config = hang::catalog::VideoConfig::new(codec);
		catalog
			.mutate(
				|catalog| {
					catalog.video.renditions.insert("video".into(), config);
				},
				None,
			)
			.unwrap();
		(broadcast, catalog)
	}

	#[kio::test]
	async fn guest_opus_follows_video_across_drift_suspend_and_idle() {
		check_return(true).await;
		check_return(false).await;
	}

	async fn check_return(audible: bool) {
		use kio::clock::{now, sim};
		// Four cycles per bus block, at half scale. Repeat with a silent
		// input to check that the same detector rejects silence.
		let phase = |i: usize| std::f32::consts::TAU * 4.0 * i as f32 / BLOCK as f32;
		let pcm: Vec<u8> = (0..BLOCK)
			.flat_map(|i| {
				let sample = if audible { 0.5 * phase(i).sin() } else { 0.0 };
				[sample, sample].into_iter().flat_map(f32::to_le_bytes)
			})
			.collect();
		let start = now();
		let mut clock = ProgramClock::new();
		let epoch = clock.capture_video(start).unwrap().as_micros().unwrap();
		let (broadcast, catalog) = program(&clock);
		let (bus, mut driver) = moq_audio::bus::Bus::new(Default::default()).unwrap();
		let mix = bus.mix();
		let strip = moq_audio::bus::Strip::default();
		let mut live = bus.live(moq_audio::encode::Input::default(), strip.clone()).unwrap();
		mix.route(&strip);
		let mut reader = mix.reader();
		let mut audio = Audio::new(&broadcast, &catalog, bus.config(), clock.clone(), start).unwrap();
		let track = broadcast.consume().track("audio").unwrap();
		let hour = Duration::from_secs(3600);
		sim::set_drift(100);
		sim::advance(hour).await;
		driver.skip(hour.as_secs() * u64::from(bus.config().sample_rate));

		// Four 10 ms blocks cover a complete Opus packet plus resampler delay.
		let mut burst = async |audio: &mut Audio| {
			for _ in 0..4 {
				live.write(&pcm).unwrap();
				driver.advance(BLOCK);
				let block = reader.read().await.unwrap();
				audio.write(&block).unwrap();
				sim::advance(Duration::from_millis(10)).await;
			}
		};
		// Prime the bus past its input latency before the first listener.
		for _ in 0..5 {
			burst(&mut audio).await;
		}
		let mut listener = track.subscribe(None).await.unwrap();
		assert!(
			listener.poll_recv_group(&kio::Waiter::noop()).is_pending(),
			"idle audio published a packet"
		);

		// A new subscriber receives the latest group. Its first packet must
		// anchor at the program frame from the start of each burst.
		let check = async |video: u128| {
			let mut latest = track.subscribe(None).await.unwrap();
			let mut group = latest.recv_group().await.unwrap().unwrap();
			let packet = group.read_frame().await.unwrap().unwrap();
			assert_eq!(packet.timestamp.as_micros().unwrap(), video);
			let payload = hang::container::Frame::decode(packet.payload).unwrap().payload;
			let config = &catalog.snapshot().audio.renditions["audio"];
			let mut decoder = moq_audio::decode::Decoder::new(config, &Default::default()).unwrap();
			decoder.decode(&payload).unwrap();
			let samples = decoder.receive().unwrap().unwrap().samples;
			// Measure one whole block after Opus pre-skip, independent of
			// phase. As in the room test, require half the input amplitude.
			let (mut x, mut y) = (0.0, 0.0);
			for (i, sample) in samples[..BLOCK * 2].iter().step_by(2).enumerate() {
				let (sin, cos) = phase(i).sin_cos();
				x += sample * sin;
				y += sample * cos;
			}
			let amplitude = 2.0 * x.hypot(y) / BLOCK as f32;
			assert_eq!(amplitude > 0.25, audible, "decoded 400 Hz amplitude {amplitude}");
		};
		let video = clock.capture_video(now()).unwrap();
		assert!(
			video.as_micros().unwrap() > epoch + now().saturating_duration_since(start).as_micros(),
			"drift must be observable"
		);
		burst(&mut audio).await;
		check(video.as_micros().unwrap()).await;
		sim::suspend(Duration::from_secs(1));
		let video = clock.capture_video(now()).unwrap();
		burst(&mut audio).await;
		check(video.as_micros().unwrap()).await;

		drop(listener);
		assert!(!audio.demand.wanted());
		burst(&mut audio).await;
		let _resumed = track.subscribe(None).await.unwrap();
		let video = clock.capture_video(now()).unwrap();
		burst(&mut audio).await;
		check(video.as_micros().unwrap()).await;
	}

	/// Return feeds on `origin` for the guests in `room`, of a program that
	/// lives as long as the returned broadcast and catalog.
	fn feeds(room: &Arc<Room>, origin: &moq_net::origin::Producer) -> (Feeds, OnAir) {
		let clock = ProgramClock::new();
		let (broadcast, catalog) = program(&clock);
		let (on_air, program) = tokio::sync::watch::channel(Some(broadcast.consume()));
		let feeds = Feeds::new(room.clone(), origin.clone(), program, clock, kio::clock::now());
		(feeds.unwrap(), (on_air, broadcast, catalog))
	}

	/// The program on air, as the engine holds it, with its broadcast and
	/// catalog.
	type OnAir = (
		tokio::sync::watch::Sender<Option<moq_net::broadcast::Consumer>>,
		moq_net::broadcast::Producer,
		moq_mux::catalog::Producer,
	);

	/// Alice and bob in `room` with their cameras on, and a collection playing
	/// each camera on the program audio bus.
	fn guests(room: &Room, audio: AudioBus) -> (Collection, Sources) {
		let mut collection = Collection::new();
		for guest in ["alice", "bob"] {
			let camera = format!("{guest}/camera.hang");
			room.observe(&Path::new(&camera).unwrap(), true, &collection, &History::new());
			let path = format!("guests/{camera}");
			let mut draft = collection.draft("Set up test");
			draft
				.set_source(
					guest,
					Some(Source::Broadcast {
						path: BroadcastPath::new(&path).unwrap(),
					}),
				)
				.unwrap();
			draft
				.set_audio(guest, Some(moq_scene::Audio::default().with_heard(true)))
				.unwrap();
			collection.apply(&draft.finish().unwrap()).unwrap();
		}
		let origin = moq_tokio::origin::spawn();
		let mut sources = Sources::new(moq_scene::source::Context {
			audio,
			origin: origin.consume(),
			media_root: None,
			output: moq_video::Output::Cpu,
		});
		// Not run: the test feeds each guest's strip itself.
		drop(sources.sync(&collection));
		(collection, sources)
	}

	/// A stereo channel under the strip of the source `name`.
	fn channel(sources: &Sources, name: &str) -> Live {
		let strip = sources.get(name).unwrap().strip().unwrap().clone();
		let bus = sources.context().audio.bus();
		let mut input = moq_audio::encode::Input::new(bus.config().sample_rate, bus.config().layout);
		input.format = moq_audio::Format::F32;
		bus.live(input, strip).unwrap()
	}

	fn feed(channel: &mut Live, value: f32) {
		let data: Vec<u8> = std::iter::repeat_n(value, BLOCK * 2)
			.flat_map(f32::to_le_bytes)
			.collect();
		channel.write(&data).unwrap();
	}

	/// The catalog `broadcast` lists once it lists video.
	async fn listed(broadcast: &moq_net::broadcast::Consumer) -> hang::Catalog {
		let format = moq_mux::catalog::CatalogFormat::Hang;
		let mut listings = moq_mux::catalog::Consumer::<()>::new(broadcast, format).await.unwrap();
		loop {
			let catalog = listings.next().await.unwrap().expect("a catalog").value;
			if !catalog.video.renditions.is_empty() {
				return catalog;
			}
		}
	}

	#[tokio::test]
	async fn exited_return_worker_wakes_and_republishes_the_feed() {
		let clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
		let connect = Url::parse("https://relay.example/show").unwrap();
		let page = Url::parse("https://studio.example/join/").unwrap();
		let key = key("show/guests", &[""], &[""]);
		let room = Arc::new(Room::new(&connect, "guests", key, page, EXPIRY).unwrap());
		let origin = moq_tokio::origin::spawn();
		let (mut feeds, _program) = feeds(&room, &origin);
		let wake = feeds.wake.subscribe();
		let (_driver, audio) = AudioBus::new(Default::default(), kio::clock::now()).unwrap();
		let (collection, sources) = guests(&room, audio);
		room.stop_renewing("bob").unwrap();

		// Close only this worker's program input. Its stop sender stays live,
		// as it would on an unexpected exit rather than a revocation.
		let (input, video) = tokio::sync::watch::channel(None);
		let program = std::mem::replace(&mut feeds.program, video);
		feeds.sync(&collection, &sources);
		feeds.program = program;
		let path = Room::feed_path("alice", 0).unwrap();
		let first = origin.consume().request(path.clone(), None).await.unwrap();
		drop(input);
		let worker = feeds.feeds.get_mut("alice").unwrap().task.take().unwrap();
		worker.join().unwrap();
		first.closed().await;
		tokio::task::yield_now().await;
		assert!(!wake.has_changed().unwrap());
		clock.advance(Duration::from_secs(1));
		tokio::task::yield_now().await;
		assert!(wake.has_changed().unwrap(), "no wake after worker exit");

		feeds.sync(&collection, &sources);
		let replacement = origin.consume().request(path, None).await.unwrap();
		assert!(listed(&replacement).await.audio.renditions.contains_key("audio"));
	}

	/// Each guest's feed lists the program's video by reference and audio of
	/// its own, which hears everyone on program but that guest, and ends
	/// cleanly once the guest is no longer renewed.
	#[tokio::test]
	async fn each_guest_hears_the_program_without_themselves() {
		let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
		let connect = Url::parse("https://relay.example/show").unwrap();
		let page = Url::parse("https://studio.example/join/").unwrap();
		let key = key("show/guests", &[""], &[""]);
		let room = Arc::new(Room::new(&connect, "guests", key, page, EXPIRY).unwrap());
		let origin = moq_tokio::origin::spawn();
		let (mut feeds, _program) = feeds(&room, &origin);
		let (mut driver, audio) = AudioBus::new(Default::default(), kio::clock::now()).unwrap();
		let (mut collection, mut sources) = guests(&room, audio);
		// The return feed must exclude both audible copies of Alice's
		// microphone regardless of the other strips' mute and gain.
		let copies = [
			("Alice copy", moq_scene::Audio::default()),
			("Alice muted", moq_scene::Audio::default().with_muted(true)),
			("Alice silent", moq_scene::Audio::default().with_gain(0.0).unwrap()),
		];
		for (name, audio) in copies {
			let copy = collection.sources()["alice"].clone();
			let mut draft = collection.draft("Set up test");
			draft.set_source(name, Some(copy)).unwrap();
			draft.set_audio(name, Some(audio.with_heard(true))).unwrap();
			collection.apply(&draft.finish().unwrap()).unwrap();
		}
		drop(sources.sync(&collection));
		let mut alice = channel(&sources, "alice");
		let mut copy = channel(&sources, "Alice copy");
		let mut bob = channel(&sources, "bob");
		// From a thread of its own, as the program thread syncs: the feeds run
		// on the runtime they were made on, not the caller's.
		std::thread::scope(|scope| scope.spawn(|| feeds.sync(&collection, &sources)).join().unwrap());
		let excluded = feeds.feeds["alice"].excluded.clone();
		let mut draft = collection.draft("Set up test");
		draft
			.set_source(
				"aardvark",
				Some(Source::Color {
					color: moq_scene::Rgba([0; 4]),
				}),
			)
			.unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		drop(sources.sync(&collection));
		feeds.sync(&collection, &sources);
		assert_eq!(
			feeds.feeds["alice"].excluded, excluded,
			"an unrelated source does not rebuild mix-minus"
		);

		let path = Room::feed_path("alice", 0).unwrap();
		let broadcast = origin
			.consume()
			.follow(path, None)
			.unwrap()
			.available()
			.await
			.unwrap()
			.expect("an instance");
		let catalog = listed(&broadcast).await;
		let video = &catalog.video.renditions["video"];
		assert_eq!(video.broadcast.as_ref().unwrap().as_str(), "../../.program");
		assert!(catalog.audio.renditions.contains_key("audio"), "{catalog:?}");

		let mut heard_by_alice = feeds.feeds["alice"].pick.follow();
		let mut heard_by_bob = feeds.feeds["bob"].pick.follow();
		// Past the bus's latency, so each mix carries both guests.
		let mut last = (None, None);
		for _ in 0..20 {
			feed(&mut alice, 0.25);
			feed(&mut copy, 0.125);
			feed(&mut bob, 0.5);
			driver.advance(BLOCK);
			last = (heard_by_alice.read().await, heard_by_bob.read().await);
		}
		let (alice_hears, bob_hears) = (last.0.unwrap(), last.1.unwrap());
		assert_eq!(alice_hears.data[0], 0.5, "alice hears only bob");
		assert_eq!(bob_hears.data[0], 0.375, "bob hears both copies of alice");

		let path = Room::feed_path("bob", 0).unwrap();
		let bob = origin
			.consume()
			.follow(path, None)
			.unwrap()
			.available()
			.await
			.unwrap()
			.expect("an instance");
		let format = moq_mux::catalog::CatalogFormat::Hang;
		let mut listings = moq_mux::catalog::Consumer::<()>::new(&bob, format).await.unwrap();
		room.stop_renewing("bob").unwrap();
		feeds.sync(&collection, &sources);
		assert_eq!(feeds.feeds.keys().collect::<Vec<_>>(), ["alice"]);
		// A guest who is not renewed has no feed, whose catalog ends cleanly.
		while listings.next().await.expect("the catalog finishes").is_some() {}
		bob.closed().await;
	}

	/// Through a relay that verifies tokens, a guest reads their own feed and
	/// the program it shows, but not another guest's feed.
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn a_guest_reads_only_their_own_feed_through_a_relay() {
		let relay = Relay::start().await;
		let (room, _renewal) = relay.room();
		let origin = room.origin().unwrap().clone();
		let (mut feeds, _program) = feeds(&room, &origin);
		let (_driver, audio) = AudioBus::new(Default::default(), kio::clock::now()).unwrap();
		let (collection, sources) = guests(&room, audio);
		feeds.sync(&collection, &sources);

		let read = moq_tokio::origin::spawn();
		let link = room.invite("alice").unwrap().link;
		let _alice = relay.join(&link, &moq_tokio::origin::spawn(), &read);
		let follow = async |path: Path| {
			let broadcast = read.consume().follow(path, None)?.available().await?;
			moq_net::Result::Ok(broadcast.expect("the first change is an instance"))
		};

		let path = Room::feed_path("alice", 0).unwrap();
		let feed = kio::clock::timeout(TIMEOUT, follow(path.clone()))
			.await
			.expect("alice's feed reaches her")
			.unwrap();
		let catalog = kio::clock::timeout(TIMEOUT, listed(&feed)).await.unwrap();
		let reference = catalog.video.renditions["video"].broadcast.clone().unwrap();
		let program = path.resolve(&reference).unwrap();
		assert_eq!(program.as_str(), PROGRAM);
		let shown = kio::clock::timeout(TIMEOUT, follow(program))
			.await
			.expect("the program reaches alice")
			.unwrap();
		let shown = kio::clock::timeout(TIMEOUT, listed(&shown)).await.unwrap();
		assert!(shown.video.renditions.contains_key("video"));

		// Bob reads his own, so the relay routes it.
		let bob = moq_tokio::origin::spawn();
		let link = room.invite("bob").unwrap().link;
		let _bob = relay.join(&link, &moq_tokio::origin::spawn(), &bob);
		let path = Room::feed_path("bob", 0).unwrap();
		kio::clock::timeout(TIMEOUT, bob.consume().follow(path.clone(), None).unwrap().available())
			.await
			.expect("bob's feed reaches him")
			.unwrap();
		let other = kio::clock::timeout(TIMEOUT, read.consume().request(path, None))
			.await
			.expect("the relay answers");
		assert!(other.is_err(), "alice read bob's feed");
	}
}
