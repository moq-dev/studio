use super::*;
use proptest::prelude::*;

// One frame per millisecond makes the expected sample timeline integral.
// Advance only when requested or when backpressure parks a write.
proptest! {
	#![proptest_config(ProptestConfig::with_cases(64))]
	#[test]
	fn writes_never_overwrite(steps in prop::collection::vec((0u64..240, -100i64..250,1usize..100),1..12)) {
		let start = kio::clock::now();
		let mut config = bus::Config::default();
		config.sample_rate = 1000;
		let (mut mixer, audio) = AudioBus::new(config, start).unwrap();
		let strip = bus::Strip::default();
		let mix = audio.bus().mix();
		mix.route(&strip);
		let mut reader = mix.reader();
		let mut writer = Writer::new(&audio, strip).unwrap();
		let mut expected = Vec::new();
		let mut advance = |mixer: &mut crate::source::Mixer, expected: &[f32]| {
			let index = mixer.position() as usize;
			mixer.advance(1);
			let std::task::Poll::Ready(Some(block)) = reader.poll_read(&kio::Waiter::noop()) else {
				panic!("missing sample")
			};
			assert_eq!(block.position, index as u64);
			assert_eq!(block.data[0], expected.get(index).copied().unwrap_or_default());
		};
		for (index, (stall, jitter, frames)) in steps.into_iter().enumerate() {
			for _ in 0..stall {
				advance(&mut mixer, &expected);
			}
			let stamp = mixer.position().saturating_add_signed(jitter);
			let value = (index + 1) as f32;
			let data = vec![value; frames * 2];
			let at = start.saturating_add(Duration::from_millis(stamp));
			let pos = if stamp.abs_diff(expected.len() as u64) <= 1 {
				expected.len()
			} else {
				stamp as usize
			};
			let end = pos + frames;
			if end > mixer.position() as usize && end > expected.len() {
				expected.resize(pos.max(expected.len()).max(mixer.position() as usize), 0.);
				expected.resize(end, value);
			}
			{
				let mut write = std::pin::pin!(writer.write(at, bytemuck::cast_slice(&data)));
				loop {
					if let std::task::Poll::Ready(done) = kio::Waiter::noop().poll_future(write.as_mut()) {
						done.unwrap();
						break;
					}
					assert!(mixer.position() < end as u64);
					advance(&mut mixer, &expected);
				}
			}
			prop_assert_eq!(writer.end, expected.len() as i128);
		}
		while mixer.position() < expected.len() as u64 {
			advance(&mut mixer, &expected);
		}
	}
}
