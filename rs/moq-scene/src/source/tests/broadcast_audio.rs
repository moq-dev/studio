use super::*;

// The default bus mixes 48 kHz stereo in 10 ms blocks. The publisher sends two
// blocks per packet. MoQ's cold target is 40 ms of jitter plus one packet.
const BLOCK: Duration = Duration::from_millis(10);
const FRAMES: usize = 480;
const COLD: u32 = 6;

fn packet(tick: u32, level: f32) -> moq_audio::Frame {
	let timestamp = moq_net::Timestamp::try_from(BLOCK * tick).unwrap();
	moq_audio::Frame::new(timestamp, level.to_ne_bytes().repeat(2 * FRAMES * 2).into())
}

/// Start the program before the guest joins so using the subscription time
/// for bus position zero would put every sample in the wrong block.
async fn guest(dir: &Path) -> (Live, Sources, Mixer, moq_audio::bus::Reader) {
	let (mut context, origin) = context(dir);
	let live = live(&origin, true).await;
	let (bus, driver) = Bus::new(Default::default()).unwrap();
	let (mut mixer, mixed) = Mixer::new(driver, kio::clock::now());
	context.bus = bus;
	context.mixed = mixed;
	until_time(context.mixed.start().saturating_add(BLOCK)).await;
	mixer.advance(FRAMES);
	let mut sources = Sources::new(context);
	let drivers = sources.sync(&collection());
	let reader = sources.mix(crate::AudioScene::DEFAULT).unwrap().reader();
	start(&sources, drivers).await;
	let mut demand = live.audio.as_ref().unwrap().demand();
	while !demand.wanted_changed().await.unwrap() {}
	(live, sources, mixer, reader)
}

/// Only the publisher's end marker declares the pause. Check the actual
/// program samples through the last queued packet and the next utterance.
#[tokio::test(start_paused = true)]
async fn a_declared_pause_carries_the_background_until_speech_resumes() {
	local(async {
		let dir = tempfile::tempdir().unwrap();
		let (mut live, sources, mut mixer, mut reader) = guest(dir.path()).await;
		let feed = sources.get("guest").unwrap();
		let audio = live.audio.as_mut().unwrap();
		let start = kio::clock::now();
		const QUIET: f32 = 0.0002;
		const END: u32 = 10;
		const RESUME: u32 = 30;
		for tick in 0..RESUME + COLD + 2 {
			if tick < END && tick % 2 == 0 {
				audio.write(&packet(tick, QUIET)).unwrap();
			} else if tick == END {
				audio.discontinuity().unwrap();
			} else if tick == RESUME {
				audio.write(&packet(tick, 0.5)).unwrap();
			}
			until_time(start.saturating_add(BLOCK * (tick + 1))).await;
			mixer.advance(FRAMES);
			let block = reader.read().await.unwrap();
			assert_eq!(feed.delay(), Some(BLOCK * COLD));
			if tick < COLD {
				assert!(block.data.iter().all(|&s| s == 0.0));
			} else if tick < END + COLD {
				assert!(block.data.iter().all(|&s| s == QUIET), "tail at {tick}");
			} else if tick < RESUME + COLD {
				// Same block RMS tolerance as moq-audio's declared_silence_is_comfort_noise.
				let power = block.data.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
				let rms = (power / block.data.len() as f64).sqrt();
				assert!((rms - f64::from(QUIET)).abs() < 0.00001, "block {tick}: {rms}");
				assert!(block.data.iter().any(|&s| s < 0.0));
			} else {
				assert!(block.data.iter().all(|&s| s == 0.5), "resume at {tick}");
			}
		}
	})
	.await;
}

/// The catalog moves the target while the same track keeps playing. A marker
/// partway through the stretch sounds between its old and new deadlines.
/// Exact placement would leave a hole and jump straight to the new one.
#[tokio::test(start_paused = true)]
async fn a_guest_stretches_onto_a_larger_delay() {
	local(async {
		let dir = tempfile::tempdir().unwrap();
		let (mut live, sources, mut mixer, mut reader) = guest(dir.path()).await;
		let feed = sources.get("guest").unwrap();
		let audio = live.audio.as_mut().unwrap();
		let mut delay = |extra| {
			live.catalog
				.mutate(
					|catalog| {
						catalog.audio.renditions.values_mut().next().unwrap().delay = Some(extra);
					},
					None,
				)
				.unwrap();
		};
		let start = kio::clock::now();
		const STEP: u32 = 6;
		const MARK: u32 = 40;
		let mut marker = None;
		for tick in 0..MARK + COLD + STEP + 1 {
			if tick == 10 {
				delay(BLOCK * STEP);
			} else if tick == 20 {
				// A stale catalog snapshot cannot undo the encoder's measurement.
				delay(BLOCK);
			}
			if tick % 2 == 0 {
				audio
					.write(&packet(tick, if tick < MARK { 0.25 } else { 0.5 }))
					.unwrap();
			}
			until_time(start.saturating_add(BLOCK * (tick + 1))).await;
			mixer.advance(FRAMES);
			let block = reader.read().await.unwrap();
			if tick >= COLD {
				assert!(block.data.iter().all(|&s| s > 0.0), "gap at {tick}");
				if block.data.iter().any(|&s| s > 0.375) {
					marker.get_or_insert(tick);
				}
			}
		}
		let marker = marker.expect("the marker played");
		assert!(MARK + COLD < marker && marker < MARK + COLD + STEP, "{marker}");
		assert_eq!(feed.delay(), Some(BLOCK * (COLD + STEP)));

		// Even an advertised offset this large cannot push the clock past MoQ's bound.
		delay(MAX_DELAY);
		until_time(kio::clock::now().saturating_add(BLOCK)).await;
		assert_eq!(feed.delay(), Some(moq_mux::container::DELAY_MAX));
	})
	.await;
}

/// After the first group, the publisher sees the shared delay as the skip
/// budget. A slower video encoder raises both, even while audio is stalled.
#[tokio::test(start_paused = true)]
async fn video_and_its_subscription_follow_the_larger_target() {
	local(async {
		let dir = tempfile::tempdir().unwrap();
		let (mut live, sources, _mixer, _reader) = guest(dir.path()).await;
		let feed = sources.get("guest").unwrap();
		let clock = feed.clock.as_ref().unwrap();
		let start = kio::clock::now();
		live.audio.as_mut().unwrap().write(&packet(0, 0.25)).unwrap();
		until(|| clock.due(moq_net::Timestamp::from_millis(0).unwrap())).await;
		picture(&mut live.video, &mut live.encoder, 0);
		until_time(start.saturating_add(BLOCK * COLD)).await;
		assert_eq!(shown(feed).await, Duration::ZERO);

		// A second group releases the container's startup headroom.
		until_time(start.saturating_add(BLOCK * 10)).await;
		live.encoder.cut().unwrap();
		picture(&mut live.video, &mut live.encoder, 100);
		until_time(start.saturating_add(BLOCK * (10 + COLD))).await;
		assert_eq!(shown(feed).await, BLOCK * 10);
		let budget = || match live.video_track.subscription().unwrap().ranges[0].start {
			moq_net::track::Start::Live { max, .. } => max,
			other => panic!("expected a live subscription, got {other:?}"),
		};
		assert_eq!(budget(), Some(BLOCK * COLD));

		let mut report = |extra| {
			live.catalog
				.mutate(
					|catalog| catalog.video.renditions.values_mut().next().unwrap().delay = Some(extra),
					None,
				)
				.unwrap();
		};
		// 40 ms of cold video jitter plus 80 ms of encoder delay.
		let target = BLOCK * 12;
		let before = clock.schedule();
		report(BLOCK * 8);
		assert_eq!(clock.changed(before).await.delay(), target);
		report(BLOCK * 2);
		// A widened join pins its start for one budget before returning to live.
		until_time(kio::clock::now().saturating_add(target + BLOCK)).await;
		assert_eq!(clock.delay(), target, "a stale report lowered the target");
		assert_eq!(budget(), Some(target));
	})
	.await;
}

/// The packet is already on the bus before its deadline, even if the track
/// ends and Studio gets no more driver polls until after it has sounded.
#[tokio::test(start_paused = true)]
async fn the_last_packet_is_written_ahead_and_drains_on_schedule() {
	let dir = tempfile::tempdir().unwrap();
	let drivers = tokio::task::LocalSet::new();
	let (mut live, sources, mut mixer, mut reader) = drivers.run_until(guest(dir.path())).await;
	let feed = sources.get("guest").unwrap();
	let mut audio = live.audio.take().unwrap();
	let start = kio::clock::now();
	audio.write(&packet(0, 0.25)).unwrap();
	let _finished = audio.finish().unwrap();
	drivers.run_until(until_time(start.saturating_add(BLOCK))).await;
	assert_eq!(feed.delay(), Some(BLOCK * COLD));

	// Advance just the program clock and mixer, without polling the source.
	for tick in 0..COLD + 2 {
		until_time(start.saturating_add(BLOCK * (tick + 1))).await;
		mixer.advance(FRAMES);
		let block = reader.read().await.unwrap();
		let expected = if tick < COLD { 0.0 } else { 0.25 };
		assert!(block.data.iter().all(|&s| s == expected), "block {tick}");
	}
	// Positioned::write allows a final packet to bridge up to 20 ms.
	until_time(start.saturating_add(BLOCK * (COLD + 4))).await;
	mixer.advance(2 * FRAMES);
	let clock = feed.clock.as_ref().unwrap();
	let drained = drivers.run_until(clock.changed(clock.schedule())).await;
	assert_eq!(drained.delay(), VIDEO_DELAY);
}
