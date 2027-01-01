//! Drive the scheduler at pass boundaries. For broadcasts wait for real
//! track subscriptions before injecting a decoded picture.
use super::*;
use std::cell::Cell;
use std::task::Poll;

fn context(origin: &moq_net::origin::Producer) -> Context {
	let (_, audio) = AudioBus::new(Default::default(), kio::clock::now()).unwrap();
	Context {
		audio,
		origin: origin.consume(),
		media_root: None,
		output: moq_video::Output::Cpu,
	}
}

fn picture(play: u64) -> Arc<moq_video::Frame> {
	let surface = moq_video::Surface::rgba(&[128; 16], moq_video::Size::new(2, 2)).unwrap();
	Arc::new(moq_video::Frame::new(moq_net::Timestamp::unscaled(play), surface))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Event {
	Play,
	Stop,
	Program(bool),
	Late,
	Finish,
	Present,
}

struct Frames<'a> {
	finish: &'a Cell<bool>,
	passes: &'a Cell<usize>,
	now: Instant,
	duration: Duration,
	looping: bool,
}
impl Playback for Frames<'_> {
	type Clip = ();
	async fn decode(
		&self,
		_driver: &Driver,
		prepared: Option<Self::Clip>,
		_writer: Option<&mut Writer>,
		shows: &Shows,
		next: Option<Instant>,
		id: u64,
	) -> Result<(Instant, Instant, Option<Self::Clip>), Error> {
		let Self {
			finish,
			passes,
			now,
			duration,
			..
		} = *self;
		passes.set(passes.get() + 1);
		if let Some(at) = next {
			assert!(prepared.is_some());
			assert_eq!(at, now);
		}
		std::future::poll_fn(|_| {
			if finish.replace(false) {
				Poll::Ready(())
			} else {
				Poll::Pending
			}
		})
		.await;
		// A final frame handed over after its deadline, in the same
		// poll that completes the clip. It must precede Ended.
		shows.queue.lock().unwrap().push_back((now, id, picture(id)));
		shows.handed.notify_one();
		Ok((now.saturating_sub(duration), now, self.looping.then_some(())))
	}
}

struct Media {
	looping: bool,
	single: bool,
}
impl klaw::History for Media {
	type Event = Event;
	type Observation = ();
	fn events(&self, _: &[Event], _: &(), out: &mut Vec<Event>) {
		use Event::*;
		out.extend([Play, Stop, Program(true), Program(false), Late, Finish, Present]);
	}
	fn replay(&self, h: &[Event], cx: &mut klaw::ReplayCx) -> Result<(), klaw::Disabled> {
		let (origin, _driver) = moq_net::origin::Producer::new(Default::default());
		let mut sources = Sources::new(context(&origin));
		let source = Source::Media {
			path: "clip.mp4".parse().unwrap(),
			looping: self.looping,
			restart: true,
		};
		let (feed, driver) = open("clip", &source, sources.context(), sources.mix());
		sources.feeds.insert("clip".into(), feed);
		driver.silent.store(true, Ordering::Relaxed);
		let finish = Cell::new(false);
		let passes = Cell::new(0);
		let now = kio::clock::now();
		let duration = if self.single { Duration::ZERO } else { BLOCK };
		let mut future = std::pin::pin!(driver.play_passes(
			driver.cues.clone().unwrap(),
			(),
			Frames {
				finish: &finish,
				passes: &passes,
				now,
				duration,
				looping: self.looping
			}
		));
		// Either arm of select! can run first. Drain notifications from
		// the other arm before observing the mailbox.
		let wake = Arc::new(Wake(AtomicBool::new(false)));
		let waiter = kio::Waiter::new(wake.clone().into());
		let mut poll = || loop {
			wake.0.store(false, Ordering::Relaxed);
			assert!(waiter.poll_future(future.as_mut()).is_pending());
			if !wake.0.load(Ordering::Relaxed) {
				break;
			}
		};
		poll();
		let mut play = 0;
		let mut on = false;
		let mut resting = false;
		let mut ended = false;
		let mut visible = false;
		for event in h {
			let before = passes.get();
			let restart = matches!(event, Event::Play) || (*event == Event::Program(true) && !on);
			match *event {
				Event::Play => sources.get("clip").unwrap().play().unwrap(),
				Event::Stop => sources.get("clip").unwrap().stop().unwrap(),
				Event::Program(value) => {
					on = value;
					sources.set_on_program(&if on {
						BTreeSet::from(["clip".into()])
					} else {
						BTreeSet::new()
					});
				}
				Event::Late => {
					// A cancelled decoder delivering after stop or a new cue.
					if play > 0 || sources.get("clip").unwrap().is_stopped() {
						let old = if sources.get("clip").unwrap().is_stopped() {
							play
						} else {
							play - 1
						};
						driver.show_play(old, Picture::Frame(picture(old)));
					}
				}
				Event::Finish if !resting => finish.set(true),
				Event::Present if !resting => driver.show_play(play, Picture::Frame(picture(play))),
				_ => {}
			}
			let completed = finish.get();
			if restart {
				play += 1;
				resting = false;
				ended = false;
			}
			if *event == Event::Stop {
				resting = true;
				ended = true;
			}
			let replay = completed && self.looping && !self.single;
			if completed {
				resting = !replay;
				ended = !self.looping;
			}
			poll();
			let feed = sources.get("clip").unwrap();
			cx.require(feed.run().play == play, "restart on rising edge only");
			cx.require(
				passes.get() == before + usize::from(replay || restart),
				"replay iff loop makes progress",
			);
			if restart || *event == Event::Stop {
				visible = false;
			}
			if completed || (*event == Event::Present && !resting) {
				visible = true;
			}
			// Leave the frame in the mailbox across the next cue.
			let mailbox = feed.picture.lock().unwrap();
			cx.require(mailbox.picture.is_some() == visible, "cue clears old frames");
			if let Some(Picture::Frame(frame)) = &mailbox.picture {
				cx.require(
					frame.timestamp == moq_net::Timestamp::unscaled(play),
					"no superseded picture",
				);
			}
			drop(mailbox);
			if completed {
				cx.require(feed.run().ended.is_some(), "pass finished");
				cx.require(
					feed.status() == if ended { Status::Ended } else { Status::Live },
					"hold or end",
				);
			}
			if ended {
				cx.require(feed.status() == Status::Ended, "end is stable");
			}
		}
		Ok(())
	}
}

#[tokio::test(start_paused = true)]
async fn media_histories() {
	tokio::task::unconstrained(async {
		for (looping, single) in [(false, false), (true, true), (true, false)] {
			// Finish a pass, issue a cue, then poll a late delivery.
			klaw::history(Media { looping, single })
				.up_to(3)
				.audit()
				.check()
				.unwrap();
		}
	})
	.await;
}

struct Wake(AtomicBool);
impl std::task::Wake for Wake {
	fn wake(self: Arc<Self>) {
		self.0.store(true, Ordering::Relaxed);
	}
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Catalog {
	Empty,
	Audio,
	Video,
	Both,
	Still,
	Broken,
	RejectAudio,
	RejectVideo,
	Offline,
}

struct Publication {
	_route: moq_net::origin::Route,
	catalog: moq_mux::catalog::Producer,
	video: moq_net::track::Producer,
	audio: moq_net::track::Producer,
	still: moq_net::track::Producer,
	bad: moq_net::track::Producer,
	requests: moq_net::broadcast::Requests,
}

async fn wait_status(feed: &Feed, ready: impl Fn(&Status) -> bool) -> Status {
	feed.status
		.wait(|s| {
			if ready(s) {
				Poll::Ready((**s).clone())
			} else {
				Poll::Pending
			}
		})
		.await
		.unwrap()
}

impl Publication {
	fn new(origin: &moq_net::origin::Producer) -> Self {
		let route = origin.route("camera", moq_net::origin::RouteOptions::hidden()).unwrap();
		let mut broadcast = route.broadcast().clone();
		let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
		let track = |name: &str| broadcast.create_track(name, None).unwrap();
		let bad = track("bad");
		bad.append_group(moq_net::frame::Frame::new(
			moq_net::Timestamp::unscaled(1),
			"invalid PNG",
		))
		.unwrap()
		.finish_at(2)
		.unwrap();
		route.announce().unwrap();

		Self {
			_route: route,
			catalog,
			video: track("video"),
			audio: track("audio"),
			still: track("still"),
			requests: broadcast.requests(),
			bad,
		}
	}

	async fn switch(
		&mut self,
		event: Catalog,
		previous: Option<Catalog>,
		feed: &Feed,
		driver: &Driver,
		cx: &mut klaw::ReplayCx,
	) {
		use Catalog::*;
		let Self {
			catalog,
			video,
			audio,
			still,
			bad,
			requests,
			..
		} = self;
		let wants_video = matches!(event, Video | Both | RejectAudio | RejectVideo);
		let wants_audio = matches!(event, Audio | Both | RejectAudio | RejectVideo);
		catalog
			.mutate(
				|c: &mut hang::Catalog| {
					*c = Default::default();
					if wants_video {
						let mut config = hang::catalog::VideoConfig::new(
							"avc3.42c01f".parse::<hang::catalog::VideoCodec>().unwrap(),
						);
						config.coded_width = Some(64);
						config.coded_height = Some(64);
						let name = if event == RejectVideo { "missing" } else { "video" };
						c.video.renditions.insert(name.into(), config);
					}
					if wants_audio {
						c.audio.renditions.insert(
							if event == RejectAudio { "missing" } else { "audio" }.into(),
							hang::catalog::AudioConfig::new(hang::catalog::AudioCodec::Opus, 48000, 2),
						);
					}
					if matches!(event, Still | Broken) {
						let mut config = hang::catalog::BinaryConfig::new(hang::catalog::Mode::Snapshot);
						config.mime = Some("image/png".into());
						c.binary
							.tracks
							.insert(if event == Still { "still" } else { "bad" }.into(), config);
					}
				},
				None,
			)
			.unwrap();
		wait_status(feed, |s| matches!(s, Status::Live | Status::Failed(_))).await;
		let failed = |s: &Status| matches!(s, Status::Failed(_));
		if matches!(event, RejectAudio | RejectVideo) {
			let request = requests.requested_track().await.unwrap();
			assert_eq!(request.name(), "missing");
			request.reject(moq_net::Error::Stream(moq_net::StreamError::NotFound));
		}
		if matches!(event, Broken | RejectAudio | RejectVideo) {
			wait_status(feed, failed).await;
			for track in [bad, audio, video, still] {
				let mut demand = track.demand();
				while demand.wanted() {
					demand.wanted_changed().await.unwrap();
				}
			}
			cx.require(feed.picture_size().is_none(), "failure blanks picture");
			return;
		}
		for (track, wanted) in [(video, wants_video), (audio, wants_audio), (still, event == Still)] {
			let mut demand = track.demand();
			while wanted != demand.wanted() {
				tokio::select! {
					result = demand.wanted_changed() => { result.unwrap(); }
					status = wait_status(feed, failed) => panic!("track failed: {status:?}"),
				}
			}
			cx.require(demand.wanted() == wanted, "exact track demand");
		}
		cx.require(feed.status() == Status::Live, "live while available");
		let now = kio::clock::now();
		if wants_video || event == Still {
			if !matches!(previous, Some(Video | Both)) {
				cx.require(
					feed.stalled(now.saturating_add(STALL)).is_none(),
					"no stall before delivery",
				);
			}
			driver.show(Picture::Frame(picture(0)));
		} else {
			cx.require(feed.picture_size().is_none(), "removed video blanked");
		}
		cx.require(feed.stalled(now.saturating_add(STALL / 2)).is_none(), "no early stall");
		cx.require(
			feed.stalled(now.saturating_add(STALL)).is_some() == wants_video,
			"only motion stalls",
		);
	}
}

async fn exercise(
	origin: &moq_net::origin::Producer,
	feed: &Feed,
	driver: &Driver,
	h: &[Catalog],
	cx: &mut klaw::ReplayCx,
) {
	use Catalog::*;
	let mut live = None;
	for (index, &event) in h.iter().enumerate() {
		if event == Offline || matches!(feed.status(), Status::Failed(_)) {
			drop(live.take());
			wait_status(feed, |s| *s == Status::Offline).await;
			cx.require(
				feed.picture_size().is_none() && feed.stalled(kio::clock::now().saturating_add(STALL)).is_none(),
				"offline is blank",
			);
			if event == Offline {
				continue;
			}
		}

		live.get_or_insert_with(|| Publication::new(origin))
			.switch(event, index.checked_sub(1).map(|i| h[i]), feed, driver, cx)
			.await;
	}
}

struct Broadcast(tokio::runtime::Runtime);
impl klaw::History for Broadcast {
	type Event = Catalog;
	type Observation = ();
	fn events(&self, h: &[Catalog], _: &(), out: &mut Vec<Catalog>) {
		use Catalog::*;
		if h.len() == 2 && h.last() != Some(&Offline) {
			return;
		}
		// Reject either track of a live pair, leaving the sibling subscribed
		// until the driver tears both down.
		if h == [Both] {
			out.extend([RejectAudio, RejectVideo]);
		}
		out.extend(
			[Empty, Audio, Video, Both, Still, Broken, Offline]
				.into_iter()
				.filter(|e| Some(e) != h.last()),
		);
	}
	fn quiet(&self, _: &()) -> Result<(), &'static str> {
		Ok(())
	}
	fn replay(&self, h: &[Catalog], cx: &mut klaw::ReplayCx) -> Result<(), klaw::Disabled> {
		self.0.block_on(run_broadcast(h, cx));
		Ok(())
	}
}

async fn run_broadcast(h: &[Catalog], cx: &mut klaw::ReplayCx) {
	let (origin, pool) = moq_net::origin::Producer::new(Default::default());
	let context = context(&origin);
	let source = Source::Broadcast {
		path: "camera".parse().unwrap(),
	};
	let (feed, driver) = open("camera", &source, &context, &context.audio.bus().mix());

	tokio::select! {
		biased;
		_ = moq_net::clock::run(pool) => panic!("origin stopped"),
		result = driver.broadcast("camera") => panic!("driver exited: {result:?}"),
		() = exercise(&origin, &feed, &driver, h, cx) => {}
	}
}

#[test]
fn broadcast_histories() {
	let runtime = tokio::runtime::Builder::new_current_thread()
		.enable_time()
		.start_paused(true)
		.build()
		.unwrap();
	klaw::history(Broadcast(runtime)).up_to(3).audit().check().unwrap();
}
