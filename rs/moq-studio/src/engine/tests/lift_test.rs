use super::*;

/// When the canvas encoder refuses its session, the ladder already has
/// grants and may have a second thread beside it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
async fn a_refused_encoder_returns_every_grant() {
	let (relay, _routes, _) = test_relay().await;
	let dir = tempfile::tempdir().unwrap();
	let launch = Launch {
		gpu: Gpu::new(Gpu::BACKENDS).await.unwrap(),
		recordings: dir.path().to_owned(),
		sessions: Sessions::capped(0),
		windowed: false,
	};
	let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
	let engine = Engine::start(launch, autosave, red_canvas()).await.unwrap();
	let destination = Destination {
		relays: vec![relay],
		broadcast: "studio".into(),
		on_demand: false,
		outputs: Vec::new(),
	};
	let err = engine.go_live(destination).await.expect_err("no free sessions");
	assert!(
		matches!(err.downcast_ref(), Some(moq_scene::Error::Sessions(0))),
		"{err:#}"
	);
	assert_eq!(engine.on_air(), OnAir::Off);
	assert!(engine.stats.grants().is_empty());

	shutdown_engine(engine).await;
}

/// A panic after the worker has excluded probes releases both gates.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GPU device; run by just render-sw"]
async fn a_panicking_go_live_admits_probes_and_another_press() {
	use crate::controls::{Controls, GoingGuard};

	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("show.toml");
	let (autosave, _) = Autosave::open(path.clone()).unwrap();
	let gpu = Gpu::new(Gpu::BACKENDS).await.unwrap();
	let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
		.await
		.unwrap();
	let stream = crate::stream::Stream::load(
		&path,
		Default::default(),
		Default::default(),
		Default::default(),
		crate::stream::Credentials::memory(),
	)
	.unwrap();
	let controls = Arc::new(Controls::new(engine.clone(), stream, tokio::runtime::Handle::current()));
	let going = GoingGuard::claim(&controls).unwrap();
	controls.probed().await.unwrap();
	assert!(controls.going());
	assert!(controls.probing().is_none());
	let worker = std::thread::spawn(move || {
		let _going = going;
		panic!("go live");
	});
	assert!(worker.join().is_err());
	assert!(!controls.going());
	assert!(controls.probing().is_some());
	drop(GoingGuard::claim(&controls).expect("another go-live is admitted"));

	drop(controls);
	shutdown_engine(engine).await;
}

/// Dropping a lift before handoff must join every encoder, even before audio
/// opens, and cancel any audio task already started.
#[tokio::test]
#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
async fn a_failed_lift_takes_back_video_and_audio() {
	let gpu = Gpu::new(Gpu::BACKENDS).await.unwrap();
	let stats = Arc::new(Stats::default());
	for with_audio in [false, true] {
		let mut broadcast = moq_net::broadcast::Info::new().produce();
		let config = moq_mux::catalog::Config::default().with_catalog(Default::default());
		let catalog = moq_scene::publish::Catalog::new(&mut broadcast, config).unwrap();
		let bandwidth = bandwidth::Allocator::unlimited();
		let renditions = Renditions {
			gpu: gpu.clone(),
			catalog: catalog.clone(),
			broadcast: broadcast.clone(),
			record: false,
			purpose: Purpose::Published,
			bandwidth: bandwidth.clone(),
			on_demand: false,
			live: true,
			stats: stats.clone(),
			video: stats.video.clone(),
			preference: 0,
			control: Arc::default(),
			control_ready: tokio::sync::watch::Sender::new(None),
			startup_error: Arc::default(),
			forced: Arc::default(),
			recording_watched: Arc::default(),
			retry: Arc::default(),
			video_failed: kio::Producer::default(),
			generation: Arc::default(),
		};
		let mut scope = air::LiftScope::open(renditions, red_canvas().canvas).await.unwrap();
		assert_eq!(stats.sessions.open(), 1);
		let track = broadcast.create_track("audio", None).unwrap();
		let grant = bandwidth.reserve(&track.demand(), AUDIO_BITRATE);
		let (running, ended) = tokio::sync::oneshot::channel::<()>();
		if with_audio {
			scope.register_audio("audio".into(), grant.consume());
			assert!(stats.grants().contains_key("audio"));
			let (started, ready) = tokio::sync::oneshot::channel();
			scope.audio = Some(tokio::spawn(async move {
				let _running = running;
				started.send(()).unwrap();
				std::future::pending().await
			}));
			ready.await.unwrap();
		}
		// The name is already taken, so the same early return as in lift.
		let attempt = || -> anyhow::Result<()> {
			let _scope = scope;
			let (input, options) = audio_options();
			moq_audio::encode::Producer::new(&broadcast, catalog, input, &options)?;
			Ok(())
		};
		attempt().expect_err("duplicate audio track");
		assert!(stats.grants().is_empty());
		assert_eq!(stats.sessions.open(), 0);
		// Each encode thread holds the video stats until it exits.
		assert_eq!(Arc::strong_count(&stats.video), 1);
		if with_audio {
			assert!(
				kio::clock::timeout(TIMEOUT, ended)
					.await
					.expect("audio stopped")
					.is_err()
			);
		}
	}
}
