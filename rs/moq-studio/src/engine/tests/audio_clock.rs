use super::*;
use std::task::Poll;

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
	mixer.advance_to(start.elapsed(), rate);
	let mut reader = mix.reader();
	clock.advance(Duration::from_secs(3600)).unwrap();
	mixer.advance_to(start.elapsed(), rate);
	assert_eq!(mixer.position(), 172_800_960);
	// What the sources had queued before the jump is mixed, and nothing in it.
	for position in (960..10_560).step_by(480) {
		let Poll::Ready(Some(block)) = reader.poll_read(&kio::Waiter::noop()) else {
			panic!("missing block at {position}");
		};
		assert_eq!((block.position, block.frames()), (position, 480));
	}
	assert!(reader.poll_read(&kio::Waiter::noop()).is_pending());

	clock.advance(packet).unwrap();
	mixer.advance_to(start.elapsed(), rate);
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
