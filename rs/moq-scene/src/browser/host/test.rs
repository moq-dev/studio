use super::*;

#[test]
fn a_rejected_audio_start_disables_packet_reads_until_a_valid_start() {
	let audio = AudioStream::default();
	let bus = Open {
		channels: 2,
		sample_rate: 48_000,
		..Default::default()
	};
	let left = [0.25, 0.5];
	let right = [-0.25, -0.5];
	let stereo = [left.as_ptr(), right.as_ptr()];
	let mono = [left.as_ptr()];
	// SAFETY: Both planes hold two samples and outlive every packet.
	let packet = || unsafe { audio.packet(stereo.as_ptr(), 2) };
	assert_eq!(packet(), None);
	assert!(audio.start(&bus, 2, Some(48_000)));
	assert_eq!(packet().unwrap(), [0.25, -0.25, 0.5, -0.5]);

	// A failed start must forget even a previously accepted stereo count.
	assert!(!audio.start(&bus, 1, Some(48_000)));
	// Catch a stale count with both planes still available first.
	assert_eq!(packet(), None);
	// SAFETY: The packet has the one plane CEF announced, with two samples.
	assert_eq!(unsafe { audio.packet(mono.as_ptr(), 2) }, None);

	assert!(audio.start(&bus, 2, Some(48_000)));
	assert!(packet().is_some());
	assert!(!audio.start(&bus, 2, Some(44_100)));
	assert_eq!(packet(), None);
	assert!(audio.start(&bus, 2, Some(48_000)));
	audio.stop();
	assert_eq!(packet(), None);
}

#[test]
fn mono_audio_skips_empty_packets() {
	let audio = AudioStream::default();
	let bus = Open {
		channels: 1,
		sample_rate: 48_000,
		..Default::default()
	};
	assert!(audio.start(&bus, 1, Some(48_000)));
	let samples = [0.25, 0.5];
	let mono = [samples.as_ptr()];
	// SAFETY: Each non-null packet has the one plane CEF announced and
	// requests at most the two samples it holds.
	unsafe {
		assert_eq!(audio.packet(std::ptr::null(), 2), None);
		assert_eq!(audio.packet(mono.as_ptr(), 0), None);
		assert_eq!(audio.packet(mono.as_ptr(), -1), None);
		assert_eq!(audio.packet(mono.as_ptr(), 2).unwrap(), samples);
	}
}

/// Exhaust all transitions between software and accelerated callbacks. A
/// closed answer channel stands in for a completion that hasn't happened:
/// an accelerated callback must never succeed with that answer missing.
#[test]
fn a_loan_needs_its_own_completion_even_after_a_software_paint() {
	for previous in [false, true] {
		for software in [false, true] {
			let needed = usize::from(previous) + usize::from(!software);
			for answers in 0..=needed {
				let (tx, rx) = mpsc::channel();
				let mut paints = Painted {
					answers: rx,
					pending: false,
				};
				if previous {
					paints.wait(true).unwrap();
				}
				for _ in 0..answers {
					tx.send(()).unwrap();
				}
				drop(tx);
				assert_eq!(paints.wait(software).is_ok(), answers == needed);
			}
		}
	}
}
