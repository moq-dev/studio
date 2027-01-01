use super::*;
use bytes::{Bytes, BytesMut};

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

fn aac_slot() -> (Track, Slot, std_mpsc::Receiver<Command>) {
	let (commands, receiver) = std_mpsc::channel();
	let (wake, _wakes) = std_mpsc::sync_channel(1);
	let track = Track::new(commands, wake, Kind::Aac, false);
	let slot = Slot::empty(Kind::Aac, track.state.clone());
	(track, slot, receiver)
}

fn install(slot: &mut Slot, receiver: &std_mpsc::Receiver<Command>) {
	let Command::Install(Kind::Aac, generation, producer) = receiver.try_recv().unwrap() else {
		panic!("expected an AAC replacement")
	};
	slot.install(generation, producer);
}

#[tokio::test]
async fn superseded_write_failure_cannot_retire_a_queued_replacement() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	moq_tokio::crypto::install_default();
	let (track, mut slot, receiver) = aac_slot();
	let (producer, _audio) = aac().await;
	track.set(Ok(producer));
	install(&mut slot, &receiver);
	assert!(slot.wanted());

	// Force the interleaving where the control thread has published generation
	// two while the encoder is still processing the last block of generation one.
	let (replacement, mut audio) = aac().await;
	track.set(Ok(replacement));
	let malformed = moq_audio::Frame::new(tone(0).timestamp, Bytes::from_static(&[0]));
	slot.write(&malformed, false).unwrap();
	assert!(slot.producer.is_none(), "the old producer failed");
	assert!(track.available());
	assert_eq!(track.error(), None);
	install(&mut slot, &receiver);
	assert_plays(&mut slot, &mut audio).await;
}

#[tokio::test]
async fn aac_mid_stream_failure_is_reported_and_reopens() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	moq_tokio::crypto::install_default();
	let (track, mut slot, receiver) = aac_slot();
	let (producer, mut audio) = aac().await;
	track.set(Ok(producer));
	install(&mut slot, &receiver);
	assert_plays(&mut slot, &mut audio).await;

	// One byte is not a whole stereo f32 frame, which the producer refuses before
	// its codec sees it, so every platform's AAC backend fails the same way.
	let malformed = moq_audio::Frame::new(tone(16).timestamp, Bytes::from_static(&[0]));
	let error = slot.write(&malformed, false).unwrap_err();
	assert_eq!(error, moq_audio::Error::Misaligned { got: 1, expected: 8 }.to_string());
	let assert_failed = || {
		assert_eq!(track.error().as_ref(), Some(&error));
		assert!(!track.available());
	};
	assert_failed();

	// The failed producer is gone: even the frame it refused is now a no-op.
	slot.write(&malformed, false).unwrap();
	slot.write(&tone(17), false).unwrap();
	assert_failed();

	let (replacement, mut audio) = aac().await;
	track.set(Ok(replacement));
	install(&mut slot, &receiver);
	assert!(track.available());
	assert_eq!(track.error(), None);
	assert_plays(&mut slot, &mut audio).await;
}

#[tokio::test]
async fn off_air_write_failure_republishes_audio_without_video_demand() {
	let clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	moq_tokio::crypto::install_default();
	let show = Arc::new(initial_show(Collection::new()));
	let ops = Arc::new(initial_ops());
	let mut program = Program::new(
		Launch::new(Gpu::noop(), Collection::new()),
		Publishers {
			show: watch::Sender::new(show.clone()),
			ops: watch::Sender::new(ops.clone()),
			telemetry: watch::Sender::new(Arc::new(initial_telemetry(show, ops))),
		},
		watch::Sender::new(false),
		Arc::new(AtomicBool::new(false)),
		tokio::runtime::Handle::current(),
		Default::default(),
	)
	.unwrap();
	let preview = program.handles.audio.off_air.clone();
	let broadcast = program.handles._off_air.broadcast().clone();
	let catalog = program.handles._off_air_catalog.clone();
	let mut pts = program.handles.audio.pts.clone();
	let tick = async |pts: &mut watch::Receiver<_>| {
		pts.borrow_and_update();
		clock.advance(AUDIO_PERIOD).unwrap();
		pts.changed().await.unwrap();
	};

	// Force a write failure on the actual preview route. A 480-frame stereo
	// block doesn't contain a whole number of seven-channel input frames.
	preview.clear();
	let options = program_audio_options(&moq_audio::encode::Input::default());
	let bad = moq_audio::encode::Input::new(RATE, moq_audio::Layout::SixPointOne);
	preview.set(Ok(Producer::new(&broadcast, catalog.clone(), bad, &options).unwrap()));
	let subscriber = broadcast
		.consume()
		.track("audio")
		.unwrap()
		.subscribe(None)
		.await
		.unwrap();
	// The first notification may be the mixer startup tick at position zero.
	tick(&mut pts).await;
	tick(&mut pts).await;
	assert!(!preview.available());
	assert!(preview.error().is_some());
	assert!(!catalog.snapshot().audio.renditions.contains_key("audio"));
	drop(subscriber);
	assert!(!program.handles.off_air_demand.wanted());
	program.observe_demand();
	assert!(preview.available(), "{:?}", preview.error());
	assert!(program.handles.audio.opus.available());

	let config = catalog.snapshot().audio.renditions["audio"].clone();
	let mut audio = moq_audio::decode::Consumer::new(&broadcast.consume(), &config, "audio", Default::default())
		.await
		.unwrap();
	let strip = moq_audio::bus::Strip::default();
	let bus = program.render.sources.context().audio.bus();
	let mut live = bus.live(moq_audio::encode::Input::default(), strip.clone()).unwrap();
	program.render.sources.mix().route(&strip);
	let mut heard = std::pin::pin!(async {
		loop {
			let Some(moq_audio::decode::Read::Frame(frame)) = audio.read().await.unwrap() else {
				panic!("expected contiguous preview audio");
			};
			let samples = moq_audio::Format::F32.as_interleaved_f32(&frame.data, 2).unwrap();
			if samples.iter().any(|sample| sample.abs() > 0.25) {
				return;
			}
		}
	});
	for index in 0..16 {
		live.write(&tone(index).data).unwrap();
		tokio::select! {
			biased;
			() = &mut heard => return,
			() = tick(&mut pts) => {}
		}
	}
	panic!("the replacement preview never played the half-scale tone");
}
