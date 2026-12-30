use std::task::Poll;

use super::*;

/// The blocks `reader` has waiting, by position, frames, and first sample.
fn blocks(reader: &mut moq_audio::bus::Reader) -> Vec<(u64, usize, f32)> {
	std::iter::from_fn(|| match reader.poll_read(&kio::Waiter::noop()) {
		Poll::Ready(block) => block.map(|block| (block.position, block.frames(), block.data[0])),
		Poll::Pending => None,
	})
	.collect()
}

fn ms(millis: u64) -> Duration {
	Duration::from_millis(millis)
}

fn at(millis: u64) -> Instant {
	Instant::ZERO.saturating_add(ms(millis))
}

#[test]
fn scene_audio_requires_stereo_and_a_nonzero_rate() {
	let mut config = moq_audio::bus::Config::default();
	for layout in [moq_audio::Layout::Mono, moq_audio::Layout::SevenPointOne] {
		config.layout = layout;
		assert!(AudioBus::new(config.clone(), Instant::ZERO).is_err());
	}
	config.layout = moq_audio::Layout::Stereo;
	config.sample_rate = 0;
	assert!(AudioBus::new(config, Instant::ZERO).is_err());
}

#[test]
fn the_mixer_tracks_the_configured_rate_without_rounding_drift() {
	let mut config = moq_audio::bus::Config::default();
	config.sample_rate = 44_100;
	let (mut mixer, audio) = AudioBus::new(config, Instant::ZERO).unwrap();
	for elapsed in 1..=1000 {
		mixer.advance_to(at(elapsed));
		assert_eq!(mixer.position(), elapsed * 441 / 10);
		assert_eq!(*audio.mixed().position.borrow(), mixer.position());
	}
}

#[test]
fn bounded_catchup_preserves_every_frame() {
	let (mut mixer, audio) = AudioBus::new(Default::default(), Instant::ZERO).unwrap();
	let mix = audio.bus().mix();
	let mut reader = mix.reader();

	// A clock that repeats or steps back mixes nothing twice.
	for elapsed in [25, 25, 20, 30] {
		mixer.advance_to(at(elapsed));
	}
	assert_eq!(
		blocks(&mut reader),
		[(0, 480, 0.0), (480, 480, 0.0), (960, 240, 0.0), (1200, 240, 0.0)]
	);
}

/// A reader that kept up until the clock stalled reads everything mixed as it
/// catches up, however long the stall: what the channels held, then the jump.
#[test]
fn a_stall_mixes_what_was_queued_and_jumps_the_rest() {
	for stall in [200, 201, 240, 3_600_000] {
		let (mut mixer, audio) = AudioBus::new(Default::default(), Instant::ZERO).unwrap();
		let bus = audio.bus();
		let rate = bus.config().sample_rate;
		let mut input = moq_audio::encode::Input::new(rate, bus.config().layout);
		input.format = moq_audio::Format::F32;
		let strip = Strip::default();
		let mut channel = bus.positioned(input, strip.clone(), Duration::ZERO).unwrap();
		let mix = bus.mix();
		mix.route(&strip);
		let mut reader = mix.reader();
		mixer.advance_to(at(10));
		assert_eq!(blocks(&mut reader), [(0, 480, 0.0)]);

		// All the bus holds, handed over just before the stall.
		let held = 9_600;
		channel
			.write(480, bytemuck::cast_slice(&vec![0.5f32; 2 * held as usize]))
			.unwrap();
		mixer.advance_to(at(10 + stall));
		let heard = blocks(&mut reader);
		let expected: Vec<_> = (0..held / 480).map(|index| (480 + index * 480, 480, 0.5)).collect();
		assert_eq!(heard, expected, "after a {stall} ms stall");

		assert_eq!(mixer.position(), 480 + 48 * stall);
		mixer.advance_to(at(20 + stall));
		assert_eq!(blocks(&mut reader), [(480 + 48 * stall, 480, 0.0)]);
	}
}
