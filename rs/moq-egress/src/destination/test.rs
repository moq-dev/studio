use super::*;
use hang::catalog::{AudioCodec, AudioConfig, VideoCodec, VideoConfig};
use moq_net::{Timestamp, frame::Frame, path::Relative, track};

#[tokio::test]
async fn only_a_changed_track_starts_a_new_baseline() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	let origin = moq_tokio::origin::spawn();
	let route = origin.route("cam", Default::default()).unwrap();
	let video = route.broadcast().create_track("v", track::Info::default()).unwrap();
	let audio = route.broadcast().create_track("a", track::Info::default()).unwrap();
	route.announce().unwrap();
	let frame = |i| Frame::new(Timestamp::unscaled(i), b"frame".as_slice());
	let _video = video.append_group(frame(0)).unwrap();
	let _audio = audio.append_group(frame(0)).unwrap();

	let mut catalog = Catalog::default();
	let mut picture = VideoConfig::new("avc3.42c01f".parse::<VideoCodec>().unwrap());
	picture.broadcast = Some(Relative::new("cam").unwrap());
	let mut sound = AudioConfig::new(AudioCodec::Opus, 48_000, 2);
	sound.broadcast = picture.broadcast.clone();
	catalog.video.renditions.insert("v".into(), picture);
	catalog.audio.renditions.insert("a".into(), sound);

	let origin = origin.consume();
	// A blocked exporter has not subscribed to either track.
	let mut monitor = None;
	assert!(
		refresh(
			&mut monitor,
			media(&origin, catalog.clone(), moq_net::Path::empty()).await
		)
		.changed
	);
	assert_eq!(monitor.as_ref().unwrap().video.as_ref().unwrap().name(), "v");
	assert_eq!(moved(&mut monitor), Motion::default());
	let _next_video = video.append_group(frame(1)).unwrap();
	assert!(
		!refresh(
			&mut monitor,
			media(&origin, catalog.clone(), moq_net::Path::empty()).await
		)
		.changed
	);
	assert!(moved(&mut monitor).video, "a repeated listing lost video progress");

	catalog.video.renditions.get_mut("v").unwrap().enabled = false;
	assert!(refresh(&mut monitor, media(&origin, catalog, moq_net::Path::empty()).await).changed);
	assert_eq!(
		moved(&mut monitor),
		Motion::default(),
		"pre-existing audio counted as progress"
	);
	let _next_audio = audio.append_group(frame(1)).unwrap();
	assert!(moved(&mut monitor).audio, "the monitor did not follow audio");
}

#[test]
fn progress_waits_from_first_unacked_motion() {
	let stall = Duration::from_secs(2);
	let mut progress = Progress {
		frames: 1,
		video_unacked_since: None,
		audio_unacked_since: None,
	};
	assert!(
		progress
			.sample(
				kio::clock::Instant::ZERO.saturating_add(Duration::from_nanos(1)),
				1,
				stall,
				false,
				|| Motion {
					video: true,
					..Default::default()
				}
			)
			.is_ok()
	);
	assert!(
		progress
			.sample(
				kio::clock::Instant::ZERO.saturating_add(Duration::from_secs(3)),
				1,
				stall,
				false,
				Motion::default
			)
			.is_err()
	);

	let mut progress = Progress {
		frames: 1,
		video_unacked_since: None,
		audio_unacked_since: None,
	};
	assert!(
		progress
			.sample(
				kio::clock::Instant::ZERO.saturating_add(Duration::from_secs(2)),
				1,
				stall,
				false,
				Motion::default
			)
			.is_ok()
	);
	assert!(matches!(
		progress.sample(
			kio::clock::Instant::ZERO.saturating_add(Duration::from_secs(3)),
			2,
			stall,
			false,
			Motion::default
		),
		Ok(Some(State::Live))
	));
}

/// Drive the real session loop one poll at a time. Only the transport is scripted:
/// sockets cannot place a catalog edit inside a jittered backoff, hold one frame
/// across a particular sample, or report a negotiation failure after going live.
struct Program {
	clock: kio::clock::Installed,
	_origin: origin::Producer,
	_route: origin::Route,
	catalog: catalog::Producer,
	video: track::Producer,
	audio: track::Producer,
	egress: Egress,
	seen: u64,
}

impl Program {
	async fn new() -> Self {
		let clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
		let origin = moq_tokio::origin::spawn();
		let route = origin.route("cam", Default::default()).unwrap();
		let video = route.broadcast().create_track("v", track::Info::default()).unwrap();
		let audio = route.broadcast().create_track("a", track::Info::default()).unwrap();
		let mut catalog = catalog::Producer::new(&mut route.broadcast().clone(), catalog::Config::default()).unwrap();
		catalog
			.mutate(
				|listed| {
					listed.video.renditions.insert(
						"v".into(),
						VideoConfig::new("avc3.42c01f".parse::<VideoCodec>().unwrap()),
					);
					listed
						.audio
						.renditions
						.insert("a".into(), AudioConfig::new(AudioCodec::Opus, 48_000, 2));
				},
				None,
			)
			.unwrap();
		route.announce().unwrap();
		let dialer = Dialer::new(crate::Config {
			stall: SAMPLE * 2,
			..Default::default()
		})
		.unwrap();
		let broadcast = origin.consume().request("cam", None).await.unwrap();
		let egress = Egress::new(&dialer, origin.consume(), broadcast).unwrap();
		let mut program = Self {
			clock,
			_origin: origin,
			_route: route,
			catalog,
			video,
			audio,
			egress,
			seen: 0,
		};
		program.updated().await;
		program
	}

	async fn updated(&mut self) {
		assert!(matches!(
			self.egress.follow.next(&mut self.seen).await,
			Update::Catalog(_)
		));
	}

	fn destination(&self) -> (Driver, Destination) {
		let endpoint = Endpoint::rtmp("rtmp://example.org/live".parse().unwrap(), "key").unwrap();
		Driver::new(&self.egress, Target::new(endpoint))
	}
}

fn step(mut drive: Pin<&mut impl Future<Output = State>>) {
	let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
	assert_eq!(drive.as_mut().poll(&mut cx), Poll::Pending);
}

fn frame(i: u64) -> Frame {
	Frame::new(Timestamp::unscaled(i), b"frame".as_slice())
}

/// Count a real track read in the same per-destination registry as an exporter.
async fn deliver(reader: &origin::Consumer, name: &str) {
	let source = reader.request("cam", None).await.unwrap();
	let mut groups = source.track(name).unwrap().subscribe(None).await.unwrap().ordered();
	let mut group = groups.next_group().await.unwrap().unwrap();
	assert_eq!(group.read_frame().await.unwrap().unwrap().payload, b"frame".as_slice());
}

#[tokio::test]
async fn redial_applies_a_replacement_before_negotiation() {
	redial(false).await;
}

#[tokio::test]
async fn redial_waits_for_a_removed_rendition_to_return() {
	redial(true).await;
}

async fn redial(remove: bool) {
	let mut program = Program::new().await;
	let (mut driver, destination) = program.destination();
	let attempts = std::cell::Cell::new(0);
	let mut drive = std::pin::pin!(driver.drive(|driver| {
		let listed = driver.view.as_ref().unwrap().catalog.snapshot();
		let name = listed.video.enabled().next().unwrap().0;
		let index = attempts.get();
		attempts.set(index + 1);
		if index == 0 {
			assert_eq!(name, "v");
			Box::pin(async { Err(Failure::Lost("lost".into())) })
		} else {
			assert_eq!(name, "new", "negotiation used a stale listing");
			Box::pin(std::future::pending())
		}
	}));
	step(drive.as_mut());
	assert!(matches!(destination.state(), State::Retrying { .. }));
	let replace = |listed: &mut Catalog| {
		listed.video.renditions.clear();
		listed.video.renditions.insert(
			"new".into(),
			VideoConfig::new("avc3.42c01f".parse::<VideoCodec>().unwrap()),
		);
	};
	if remove {
		program
			.catalog
			.mutate(|listed| listed.video.renditions.clear(), None)
			.unwrap();
	} else {
		program.catalog.mutate(replace, None).unwrap();
	}
	program.updated().await;
	program.clock.advance(program.egress.dialer.backoff.initial).unwrap();
	step(drive.as_mut());
	if remove {
		assert_eq!(attempts.get(), 1, "dialed without video");
		program.catalog.mutate(replace, None).unwrap();
		program.updated().await;
		step(drive.as_mut());
	}
	assert_eq!(attempts.get(), 2);
}

#[tokio::test]
async fn a_live_session_that_fails_permanently_proves_its_replacement() {
	prove_replacement(true).await;
}

#[tokio::test]
async fn delivery_before_the_first_sample_also_proves_a_replacement() {
	prove_replacement(false).await;
}

async fn prove_replacement(sample: bool) {
	let program = Program::new().await;
	let (mut driver, destination) = program.destination();
	let endpoint = driver.target.endpoint.clone();
	let reader = driver.reader.clone();
	let (fail, failed) = tokio::sync::oneshot::channel();
	let mut failed = Some(failed);
	let mut drive = std::pin::pin!(driver.drive(|_| {
		let signal = failed.take().unwrap();
		Box::pin(async move {
			signal.await.unwrap();
			Err(Failure::Permanent {
				error: "unsupported".into(),
				kind: FailureKind::Unsupported,
			})
		})
	}));
	step(drive.as_mut());
	let _video = program.video.append_group(frame(0)).unwrap();
	deliver(&reader, "v").await;
	if sample {
		program.clock.advance(SAMPLE).unwrap();
		step(drive.as_mut());
		assert_eq!(destination.state(), State::Live);
		assert!(
			program.egress.proven.check(&endpoint, false),
			"missing proof while live"
		);
	}
	fail.send(()).unwrap();
	assert!(matches!(
		drive.await,
		State::Failed {
			kind: FailureKind::Unsupported,
			..
		}
	));
	let (mut replacement, again) = program.destination();
	let mut refused = std::pin::pin!(replacement.drive(|_| Box::pin(async { Err(Failure::Rejected("busy".into())) })));
	step(refused.as_mut());
	assert!(matches!(again.state(), State::Retrying { .. }));
}

#[tokio::test]
async fn video_resume_gets_a_full_stall_window() {
	resume(false).await;
}

#[tokio::test]
async fn audio_resume_while_video_is_paused_gets_a_full_stall_window() {
	resume(true).await;
}

async fn resume(audio: bool) {
	let program = Program::new().await;
	let (mut driver, destination) = program.destination();
	let reader = driver.reader.clone();
	let mut drive = std::pin::pin!(driver.drive(|_| Box::pin(std::future::pending())));
	step(drive.as_mut());
	let _video = program.video.append_group(frame(0)).unwrap();
	let _audio = program.audio.append_group(frame(0)).unwrap();
	deliver(&reader, "v").await;
	program.clock.advance(SAMPLE).unwrap();
	step(drive.as_mut());
	assert_eq!(destination.state(), State::Live);
	// Poll discovery at fixed time until the driver subscribes to both tracks.
	let mut audio_demand = program.audio.demand();
	tokio::select! {
		state = &mut drive => panic!("session ended during discovery: {state:?}"),
		() = async { while !audio_demand.wanted_changed().await.unwrap() {} } => {}
	}
	step(drive.as_mut());
	assert!(program.video.demand().wanted());
	let mut tick = || {
		program.clock.advance(SAMPLE).unwrap();
		step(drive.as_mut());
		destination.state()
	};
	// Deliver once, then pause both tracks longer than the two-sample stall window.
	for _ in 0..3 {
		assert_eq!(tick(), State::Live);
	}
	let (track, name) = if audio {
		(&program.audio, "a")
	} else {
		(&program.video, "v")
	};
	let _resumed = track.append_group(frame(1)).unwrap();
	assert_eq!(tick(), State::Live, "resuming after silence is not a stall");
	deliver(&reader, name).await;
	assert_eq!(tick(), State::Live);
	// This time the resumed frame never reaches the endpoint.
	let _blocked = track.append_group(frame(2)).unwrap();
	assert_eq!(tick(), State::Live);
	assert_eq!(tick(), State::Live);
	assert!(matches!(tick(), State::Retrying { error } if error.contains("stopped taking")));
}

#[tokio::test]
async fn a_long_dial_does_not_reset_backoff() {
	let program = Program::new().await;
	let (mut driver, destination) = program.destination();
	let backoff = driver.dialer.backoff;
	let (fail, failed) = tokio::sync::oneshot::channel();
	let mut failed = Some(failed);
	let attempts = std::cell::Cell::new(0);
	let mut drive = std::pin::pin!(driver.drive(|_| {
		attempts.set(attempts.get() + 1);
		let wait = (attempts.get() == 3).then(|| failed.take().unwrap());
		Box::pin(async move {
			if let Some(wait) = wait {
				wait.await.unwrap();
			}
			Err(Failure::Lost("lost".into()))
		})
	}));
	step(drive.as_mut());
	for factor in [1, 2] {
		program.clock.advance(backoff.initial * factor).unwrap();
		step(drive.as_mut());
	}
	assert_eq!(attempts.get(), 3);
	program.clock.advance(backoff.max + SAMPLE).unwrap();
	fail.send(()).unwrap();
	step(drive.as_mut());
	assert!(matches!(destination.state(), State::Retrying { .. }));
	// Even with full jitter the third failure waits at least twice the initial delay.
	program.clock.advance(backoff.initial).unwrap();
	step(drive.as_mut());
	assert_eq!(attempts.get(), 3);
	program.clock.advance(backoff.initial * 3).unwrap();
	step(drive.as_mut());
	assert_eq!(attempts.get(), 4);
}

proptest::proptest! {
	#[test]
	fn silence_does_not_spend_the_resumed_tracks_stall_window(
		window in 1..=u32::MAX,
		cycles in proptest::collection::vec((1..=u32::MAX, proptest::bool::ANY, proptest::bool::ANY), 1..12),
	) {
		let stall = Duration::from_nanos(window.into());
		let mut progress = Progress { frames: 0, video_unacked_since: None, audio_unacked_since: None };
		let mut now = kio::clock::Instant::ZERO;
		for (frames, (quiet, audio, ended)) in cycles.into_iter().enumerate() {
			let frames = frames as u64;
			let motion = || Motion { audio, video: !audio, ..Default::default() };
			if ended {
				assert!(progress.sample(now, frames, stall, false, motion).is_ok());
				assert!(progress.sample(now, frames, stall, false, || Motion {
					audio_ended: audio, video_ended: !audio, ..Default::default()
				}).is_ok());
			}
			now = now.saturating_add(stall + Duration::from_millis(quiet.into()));
			assert!(progress.sample(now, frames, stall, false, Motion::default).is_ok());
			assert!(progress.sample(now, frames, stall, false, motion).is_ok());
			now = now.saturating_add(stall - Duration::from_nanos(1));
			assert!(progress.sample(now, frames, stall, false, motion).is_ok());
			now = now.saturating_add(Duration::from_nanos(1));
			assert!(matches!(progress.sample(now, frames, stall, false, motion), Err(Failure::Lost(_))));
			assert!(matches!(progress.sample(now, frames + 1, stall, false, motion), Ok(Some(State::Live))));
		}
	}
}
