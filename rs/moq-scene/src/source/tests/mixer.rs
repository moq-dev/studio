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

#[test]
fn bounded_catchup_preserves_every_frame() {
	let (bus, driver) = Bus::new(Default::default()).unwrap();
	let (mut mixer, _mixed) = Mixer::new(driver, Instant::ZERO);
	let mix = bus.mix();
	let mut reader = mix.reader();
	let rate = bus.config().sample_rate;

	// A clock that repeats or steps back mixes nothing twice.
	for elapsed in [25, 25, 20, 30] {
		mixer.advance_to(ms(elapsed), rate);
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
		let (bus, driver) = Bus::new(Default::default()).unwrap();
		let (mut mixer, _mixed) = Mixer::new(driver, Instant::ZERO);
		let rate = bus.config().sample_rate;
		let mut input = moq_audio::encode::Input::new(rate, bus.config().layout);
		input.format = moq_audio::Format::F32;
		let strip = Strip::default();
		let mut channel = bus.positioned(input, strip.clone(), Duration::ZERO).unwrap();
		let mix = bus.mix();
		mix.route(&strip);
		let mut reader = mix.reader();
		mixer.advance_to(ms(10), rate);
		assert_eq!(blocks(&mut reader), [(0, 480, 0.0)]);

		// All the bus holds, handed over just before the stall.
		let held = 9_600;
		channel
			.write(480, bytemuck::cast_slice(&vec![0.5f32; 2 * held as usize]))
			.unwrap();
		mixer.advance_to(ms(10 + stall), rate);
		let heard = blocks(&mut reader);
		let expected: Vec<_> = (0..held / 480).map(|index| (480 + index * 480, 480, 0.5)).collect();
		assert_eq!(heard, expected, "after a {stall} ms stall");

		assert_eq!(mixer.position(), 480 + 48 * stall);
		mixer.advance_to(ms(20 + stall), rate);
		assert_eq!(blocks(&mut reader), [(480 + 48 * stall, 480, 0.0)]);
	}
}
