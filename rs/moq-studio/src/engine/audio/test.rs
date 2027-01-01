use super::*;
use bytes::Bytes;

const RATE: u32 = 48_000;
const CHUNK: u32 = 1024;

/// An AAC encoder on its own broadcast, and a real decoder subscribed to it.
async fn aac() -> (Producer, moq_audio::decode::Consumer) {
	let origin = moq_tokio::origin::spawn();
	let route = origin
		.route("aac-failure", moq_net::origin::RouteOptions::hidden())
		.unwrap();
	let mut broadcast = route.broadcast().clone();
	let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
	let input = moq_audio::encode::Input::new(RATE, moq_audio::Layout::Stereo);
	let mut options = moq_audio::encode::Options::default();
	options.track = Some("aac".into());
	options.config = moq_audio::encode::Config::from_input(moq_audio::encode::Codec::Aac, &input);
	let producer = Producer::new(&broadcast, catalog.clone(), input, &options).unwrap();
	let config = catalog.snapshot().audio.renditions["aac"].clone();
	let consumer = moq_audio::decode::Consumer::new(&broadcast.consume(), &config, "aac", Default::default())
		.await
		.unwrap();
	(producer, consumer)
}

/// The `index`th chunk of a 440 Hz stereo tone at half scale.
fn tone(index: u32) -> moq_audio::Frame {
	let start = index * CHUNK;
	let mut data = BytesMut::new();
	for position in start..start + CHUNK {
		let phase = position as f32 * 440.0 / RATE as f32 * std::f32::consts::TAU;
		let sample = (phase.sin() * 0.5).to_le_bytes();
		data.extend_from_slice(&sample);
		data.extend_from_slice(&sample);
	}
	let micros = u64::from(start) * 1_000_000 / u64::from(RATE);
	moq_audio::Frame::new(moq_net::Timestamp::from_micros(micros).unwrap(), data.freeze())
}

/// Write the tone through `slot` until `audio` decodes it.
async fn assert_plays(slot: &mut Slot, audio: &mut moq_audio::decode::Consumer) {
	assert!(slot.wanted(), "the decoder's subscription is the slot's demand");
	let mut heard = std::pin::pin!(async {
		loop {
			let Some(moq_audio::decode::Read::Frame(frame)) = audio.read().await.unwrap() else {
				panic!("expected only decoded PCM");
			};
			let samples = moq_audio::Format::F32.as_interleaved_f32(&frame.data, 2).unwrap();
			assert!(!samples.is_empty());
			if samples.iter().any(|sample| sample.abs() > 0.25) {
				return;
			}
		}
	});
	// The codec's priming can decode to silence ahead of the tone.
	for index in 0..16 {
		slot.write(&tone(index), false).unwrap();
		tokio::select! {
			biased;
			() = &mut heard => return,
			() = tokio::task::yield_now() => {}
		}
	}
	panic!("no tone decoded from 16 chunks of audio");
}

#[tokio::test]
async fn aac_mid_stream_failure_is_reported_and_reopens() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	moq_tokio::crypto::install_default();
	let state = Arc::new(Mutex::new(State::default()));
	let mut slot = Slot::empty(Kind::Aac, state.clone());
	let (producer, mut audio) = aac().await;
	slot.install(1, Ok(producer));
	assert_plays(&mut slot, &mut audio).await;

	// One byte is not a whole stereo f32 frame, which the producer refuses before
	// its codec sees it, so every platform's AAC backend fails the same way.
	let malformed = moq_audio::Frame::new(tone(16).timestamp, Bytes::from_static(&[0]));
	let error = slot.write(&malformed, false).unwrap_err();
	assert_eq!(error, moq_audio::Error::Misaligned { got: 1, expected: 8 }.to_string());
	let assert_failed = || {
		let state = state.lock().unwrap();
		assert_eq!(state.error.as_ref(), Some(&error));
		assert!(!state.ready);
	};
	assert_failed();

	// The failed producer is gone: even the frame it refused is now a no-op.
	slot.write(&malformed, false).unwrap();
	slot.write(&tone(17), false).unwrap();
	assert_failed();

	let (replacement, mut audio) = aac().await;
	slot.install(2, Ok(replacement));
	{
		let state = state.lock().unwrap();
		assert!(state.ready && state.error.is_none());
	}
	assert_plays(&mut slot, &mut audio).await;
}
