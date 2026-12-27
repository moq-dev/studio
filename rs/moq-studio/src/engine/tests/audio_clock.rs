use super::*;
use std::task::Poll;

#[test]
fn bounded_catchup_preserves_every_frame() {
	let (bus, driver) = moq_audio::bus::Bus::new(Default::default()).unwrap();
	let (mut mixer, _mixed) = source::Mixer::new(driver, Instant::ZERO);
	let mix = bus.mix();
	let mut reader = mix.reader();
	let rate = bus.config().sample_rate;

	advance_audio(&mut mixer, Duration::from_millis(25), rate);
	advance_audio(&mut mixer, Duration::from_millis(25), rate);
	advance_audio(&mut mixer, Duration::from_millis(20), rate);
	advance_audio(&mut mixer, Duration::from_millis(30), rate);
	let waiter = kio::Waiter::noop();
	for expected in [(0, 480), (480, 480), (960, 240), (1200, 240)] {
		let Poll::Ready(Some(block)) = reader.poll_read(&waiter) else {
			panic!("missing block at {}", expected.0);
		};
		assert_eq!((block.position, block.frames()), expected);
	}
	assert!(reader.poll_read(&waiter).is_pending());
}

#[test]
fn a_reader_can_drain_the_entire_largest_burst() {
	let (bus, driver) = moq_audio::bus::Bus::new(Default::default()).unwrap();
	let (mut mixer, _mixed) = source::Mixer::new(driver, Instant::ZERO);
	let mix = bus.mix();
	let rate = bus.config().sample_rate;
	let mut reader = mix.reader();
	advance_audio(&mut mixer, Duration::from_millis(200), rate);
	assert_eq!(mixer.position(), 9_600);
	let waiter = kio::Waiter::noop();
	for position in (0..9_600).step_by(480) {
		let Poll::Ready(Some(block)) = reader.poll_read(&waiter) else {
			panic!("missing block at {position}");
		};
		assert_eq!((block.position, block.frames()), (position, 480));
	}
	assert!(reader.poll_read(&waiter).is_pending());

	// One sample over the limit, measured from the last mixed position.
	advance_audio(&mut mixer, Duration::from_micros(400_021), rate);
	assert_eq!(mixer.position(), 19_201);
	assert!(reader.poll_read(&waiter).is_pending());
}

#[tokio::test]
async fn an_hour_jump_leaves_a_gap_and_reanchors_opus() {
	let clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	let start = clock.now();
	let (bus, driver) = moq_audio::bus::Bus::new(Default::default()).unwrap();
	let (mut mixer, _mixed) = source::Mixer::new(driver, start);
	let rate = bus.config().sample_rate;
	let pick = mix::Pick::default();
	let mix = bus.mix();
	pick.set(mix.clone());
	let mut follow = pick.follow();

	// Put a complete Opus packet on either side of the discontinuity.
	let packet = 2 * AUDIO_PERIOD;
	clock.advance(packet).unwrap();
	advance_audio(&mut mixer, start.elapsed(), rate);
	let mut reader = mix.reader();
	clock.advance(Duration::from_secs(3600)).unwrap();
	advance_audio(&mut mixer, start.elapsed(), rate);
	assert_eq!(mixer.position(), 172_800_960);
	assert!(reader.poll_read(&kio::Waiter::noop()).is_pending());

	clock.advance(packet).unwrap();
	advance_audio(&mut mixer, start.elapsed(), rate);
	drop(mixer);
	let resumed = kio::wait(|waiter| reader.poll_read(waiter)).await.unwrap();
	assert_eq!(resumed.position, 172_800_960);
	assert_eq!(resumed.frames(), 480);

	let mut broadcast = moq_net::broadcast::Info::new().produce();
	let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
	let (input, options) = audio_options();
	let mut audio = moq_audio::encode::Producer::new(&broadcast, catalog, input, &options).unwrap();
	let mut track = broadcast
		.consume()
		.track("audio")
		.unwrap()
		.subscribe(None)
		.await
		.unwrap();
	mix::encode(&mut follow, &mut audio, Duration::ZERO, rate)
		.await
		.unwrap();
	let _finished = audio.finish().unwrap();
	let resumed = track.recv_group().await.unwrap().unwrap();
	assert_eq!(resumed.start, 3_600_020_000);
}
