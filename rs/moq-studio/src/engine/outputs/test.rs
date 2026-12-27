use super::*;

/// How many of `count` frames drawn at `from` a second are sent at `to`.
fn sent(from: u32, to: u32, count: u32) -> usize {
	let mut pace = Pace::new(to);
	let start = Duration::from_micros(1_234_567);
	(0..count)
		.filter(|frame| {
			// As a timestamp holds it, to the microsecond.
			let at = start + period(from) * *frame;
			pace.due(Duration::from_micros(at.as_micros() as u64))
		})
		.count()
}

/// A lower rate takes its share of the frames for as long as it runs, whether
/// or not it divides the program's.
#[test]
fn a_slower_rate_is_held() {
	for (from, to) in [(60, 60), (60, 30), (60, 50), (60, 24), (30, 30), (144, 60), (30, 1)] {
		// Ten minutes.
		let expected = (to * 600) as usize;
		let sent = sent(from, to, from * 600);
		assert!(sent.abs_diff(expected) <= 1, "{from} to {to}: {sent}, not {expected}");
	}
}

/// After a gap, such as while the canvas could not be drawn, frames go on at
/// the rate rather than in a burst.
#[test]
fn a_gap_is_not_made_up() {
	let mut pace = Pace::new(30);
	assert!(pace.due(Duration::ZERO));
	let after = Duration::from_secs(10);
	let sent = (0..60).filter(|frame| pace.due(after + period(60) * *frame)).count();
	assert_eq!(sent, 30);
}

#[test]
fn an_encoder_is_set_up_as_asked() {
	let mut encode = Encode {
		codec: crate::sharing::Codec::H265,
		bitrate: 8000,
		keyframe: Duration::from_secs(4),
		..Encode::default()
	};
	let framerate = moq_video::FrameRate::new(60, 1).unwrap();
	let configured = |encode: &Encode| {
		let mut config = moq_video::encode::Config::new(1920, 1080, framerate);
		configure(&mut config, encode);
		config
	};
	let config = configured(&encode);
	assert_eq!(config.codec, moq_video::encode::Codec::H265);
	assert_eq!(config.bitrate, Some(bandwidth::Rate::from_kbps(8000)));
	assert_eq!(config.join, Duration::from_secs(4));
	assert_eq!(config.qp.min, Some(0), "nothing stops it spending the bitrate");
	assert!(config.resize.is_none());

	encode.constant = false;
	encode.codec = crate::sharing::Codec::Av1;
	let config = configured(&encode);
	assert_eq!(config.qp, Default::default());
	assert!(config.resize.is_some(), "a size of whole blocks");
}

#[test]
fn destination_audio_options_keep_codec_and_track_selection_separate() {
	for codec in [moq_audio::encode::Codec::Opus, moq_audio::encode::Codec::Aac] {
		let (input, options) = crate::engine::mix_options(codec);
		assert_eq!(options.track, None, "destination tracks are named by the producer");
		assert_eq!(options.config.codec, codec);
		assert_eq!(options.config.sample_rate, input.sample_rate);
		assert_eq!(options.config.layout, input.layout);
		assert_eq!(
			options.config.frame_duration,
			moq_audio::encode::Config::from_input(codec, &input).frame_duration
		);
		assert_eq!(options.config.bitrate, Some(crate::engine::AUDIO_BITRATE));
	}
}

/// An encoder that stopped is what the next server with its settings is told
/// of, rather than one opened beside it, and once the servers that took it
/// have left, those settings work again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
async fn a_stopped_encoder_is_never_opened_beside() {
	kio::clock::host_time(); // a real device
	let shown = Shown {
		framerate: 30,
		portrait: false,
	};
	let origin = Origin {
		gpu: Gpu::new(Gpu::BACKENDS).await.expect("a GPU"),
		stats: Arc::default(),
		clock: moq_mux::Clock::default(),
		epoch: Duration::ZERO,
		audio: mix::Pick::default(),
		shown,
	};
	let mut worker = Worker {
		origin,
		feeding: Arc::new(Feeding {
			encoders: Mutex::default(),
			shown: watch::Sender::new(shown),
		}),
		rows: Rows::default(),
		broadcast: None,
		retired: Vec::new(),
	};
	// Nothing answers there, which its encoder does not wait for.
	let url: url::Url = "rtmp://127.0.0.1:9/live".parse().unwrap();
	let endpoint = Endpoint::rtmp(url.clone(), "key").unwrap();
	let encode = Encode {
		lines: 360,
		framerate: 30,
		..Encode::default()
	};

	let progress = worker
		.open(&endpoint, &encode, AudioCodec::Opus)
		.await
		.expect("an encoder opens");
	let Progress::Sending { video, .. } = &progress else {
		panic!("it is sent to")
	};
	video.fail("the session was refused");
	let refused = worker
		.open(&endpoint, &encode, AudioCodec::Opus)
		.await
		.err()
		.expect("it stopped");
	assert!(refused.to_string().contains("the session was refused"), "{refused}");
	assert_eq!(worker.feeding.encoders.lock().unwrap().iter_mut().count(), 1);

	worker.leave(Row {
		output: Output {
			id: Id::fresh(),
			name: "A".into(),
			encode,
			audio: AudioCodec::Opus,
			url,
			endpoint: Ok(endpoint.clone()),
		},
		encode,
		progress,
	});
	worker
		.open(&endpoint, &encode, AudioCodec::Opus)
		.await
		.expect("another opens");
	worker.finish().await;
}
