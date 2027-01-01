use super::*;
use bytes::Bytes;

fn aac_producer() -> (moq_audio::encode::Producer, moq_net::broadcast::Producer) {
	let origin = moq_tokio::origin::spawn();
	let route = origin
		.route("aac-failure", moq_net::origin::RouteOptions::hidden())
		.unwrap();
	let mut broadcast = route.broadcast().clone();
	let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
	let input = moq_audio::encode::Input::new(48_000, moq_audio::Layout::Stereo);
	let mut options = moq_audio::encode::Options::default();
	options.track = Some("aac".into());
	options.config = moq_audio::encode::Config::from_input(moq_audio::encode::Codec::Aac, &input);
	options.config.backend = moq_audio::encode::Backend::Auto;
	let producer = moq_audio::encode::Producer::new(&broadcast, catalog, input, &options).unwrap();
	(producer, broadcast)
}

#[tokio::test]
async fn aac_mid_stream_failure_is_reported_and_reopens() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	moq_tokio::crypto::install_default();
	let (producer, _broadcast) = aac_producer();
	let state = Arc::new(Mutex::new(State::default()));
	let mut slot = Slot::empty(Kind::Aac, state.clone());
	// Make the private slot behave like a demanded output without needing a network reader.
	slot.install(1, Ok(producer));
	slot.writing = true;
	let frame = moq_audio::Frame::new(
		moq_net::Timestamp::from_micros(0).unwrap(),
		Bytes::from(vec![0; 48_000 / 100 * 2 * size_of::<f32>()]),
	);
	assert!(slot.write(&frame, false).is_ok());
	// One byte is not a whole sample, so the open encoder rejects the write.
	let error = slot
		.write(
			&moq_audio::Frame::new(
				moq_net::Timestamp::from_micros(20_000).unwrap(),
				Bytes::from_static(&[0]),
			),
			false,
		)
		.unwrap_err();
	assert!(!error.is_empty());
	assert_eq!(state.lock().unwrap().error.as_deref(), Some(error.as_str()));
	assert!(!state.lock().unwrap().ready);

	let (replacement, _broadcast) = aac_producer();
	slot.install(2, Ok(replacement));
	let state = state.lock().unwrap();
	assert!(state.ready);
	assert!(state.error.is_none());
}
