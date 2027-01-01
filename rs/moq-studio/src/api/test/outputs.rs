//! The authenticated router, actual encoders, loopback ingests and decoded files.
use super::*;
use moq_mux::catalog::{CatalogFormat, Stream};
use moq_net::{broadcast, origin};

fn launch(dir: &FsPath, gpu: Gpu) -> Launch {
	let mut collection = Collection::new();
	let mut draft = collection.draft("Set up test");
	draft.set_canvas(Canvas::new(320, 180, 30).unwrap()).unwrap();
	collection.apply(&draft.finish().unwrap()).unwrap();
	let mut launch = Launch::new(gpu, collection);
	launch.scene_path = Some(dir.join("demo.toml"));
	launch.recordings = dir.join("videos");
	launch.destination_policy = kuic_sock::DialPolicy::any();
	launch
}

async fn wait(engine: &Engine, wanted: impl Fn(&TelemetrySnapshot) -> bool) -> Arc<TelemetrySnapshot> {
	let mut states = engine.subscribe();
	kio::clock::timeout(TIMEOUT, states.wait_for(|state| wanted(state)))
		.await
		.unwrap_or_else(|_| panic!("output did not progress: {:?}", engine.snapshot()))
		.unwrap()
		.clone()
}

// An origin announces a route as soon as it is reserved, before its
// catalog track exists. Open the importer before starting any readers.
fn importer(origin: &origin::Producer, path: &str) -> moq_rtmp::Importer {
	moq_rtmp::Import::new(origin, moq_net::Path::new(path).unwrap())
		.open()
		.unwrap()
}

async fn receive(publish: moq_rtmp::Publish, mut import: moq_rtmp::Importer) {
	let mut published = publish.open().await.unwrap();
	while let Ok(Some(message)) = published.next().await {
		import.push(&message).unwrap();
	}
}

pub(super) async fn rtmp(origin: origin::Producer, key: &'static str, path: &'static str) -> String {
	let mut server = moq_rtmp::Server::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
	let url = format!("rtmp://{}/live", server.local_addr().unwrap());
	let import = importer(&origin, path);
	tokio::spawn(async move {
		let moq_rtmp::Request::Publish(publish) = server.accept().await else {
			panic!("expected RTMP publish")
		};
		assert_eq!(publish.stream_key(), key);
		receive(publish, import).await;
	});
	url
}

async fn whip(origin: origin::Producer) -> String {
	let server = moq_webrtc::Server::bind("127.0.0.1:0".parse().unwrap(), Default::default())
		.await
		.unwrap();
	let router = server.publish_router(origin, Default::default(), None);
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let url = format!("http://{}/secret-ingest", listener.local_addr().unwrap());
	tokio::spawn(async move { axum::serve(listener, router).await });
	url
}

async fn decode(broadcast: &broadcast::Consumer, media: &hang::Catalog, codec: &str) -> moq_audio::decode::Consumer {
	decode_with_options(broadcast, media, codec, Default::default()).await
}

async fn decode_f32(
	broadcast: &broadcast::Consumer,
	media: &hang::Catalog,
	codec: &str,
) -> moq_audio::decode::Consumer {
	let mut options = moq_audio::decode::Options::new();
	options.output.format = moq_audio::Format::F32;
	options.start = moq_audio::decode::Start::Oldest;
	options.delay.max = None;
	decode_with_options(broadcast, media, codec, options).await
}

async fn decode_with_options(
	broadcast: &broadcast::Consumer,
	media: &hang::Catalog,
	codec: &str,
	options: moq_audio::decode::Options,
) -> moq_audio::decode::Consumer {
	let [(track, config)] = media.audio.renditions.iter().collect::<Vec<_>>().try_into().unwrap();
	assert_eq!(config.codec.to_string(), codec);
	let mut audio = moq_audio::decode::Consumer::new(broadcast, config, track, options)
		.await
		.unwrap();
	let [(track, config)] = media.video.renditions.iter().collect::<Vec<_>>().try_into().unwrap();
	assert!(matches!(config.codec, hang::catalog::VideoCodec::H264(_)));
	let mut video = moq_video::decode::Consumer::new(broadcast, config, track, Default::default())
		.await
		.unwrap();
	loop {
		if let moq_video::decode::Read::Frame(frame) = video.read().await.unwrap().expect("a decoded picture") {
			assert_eq!(
				frame.size(),
				moq_video::Size::new(config.coded_width.unwrap(), config.coded_height.unwrap())
			);
			break;
		}
	}
	pcm(&mut audio).await;
	audio
}

/// Open the only video rendition for a test that inspects its pictures.
/// The shared [`decode`] helper deliberately leaves video pixels unchecked for
/// tests whose fixture is an intentionally blank canvas.
async fn pictures(broadcast: &broadcast::Consumer, media: &hang::Catalog) -> moq_video::decode::Consumer {
	let [(track, config)] = media.video.renditions.iter().collect::<Vec<_>>().try_into().unwrap();
	assert!(matches!(config.codec, hang::catalog::VideoCodec::H264(_)));
	let mut options = moq_video::decode::Options::default();
	// Decode every cached group, so the test sees each picture an output carried.
	options.delay.max = None;
	moq_video::decode::Consumer::new(broadcast, config, track, options)
		.await
		.unwrap()
}

async fn pcm(audio: &mut moq_audio::decode::Consumer) -> moq_net::Timestamp {
	loop {
		if let moq_audio::decode::Read::Frame(frame) = audio.read().await.unwrap().expect("decoded PCM") {
			assert!(!frame.data.is_empty());
			return frame.timestamp;
		}
	}
}

async fn ingest(origin: &origin::Producer, path: &str, codec: &str, width: u32) -> moq_audio::decode::Consumer {
	let broadcast = origin
		.consume()
		.follow(path, None)
		.unwrap()
		.available()
		.await
		.unwrap()
		.unwrap();
	let mut listing = moq_mux::catalog::Consumer::<()>::new(&broadcast, CatalogFormat::Hang)
		.await
		.unwrap();
	loop {
		let media = listing.next().await.unwrap().unwrap().value;
		if !media.video.renditions.is_empty() && !media.audio.renditions.is_empty() {
			let video = media.video.renditions.values().next().unwrap();
			assert_eq!((video.coded_width, video.coded_height), (Some(width), Some(180)));
			return decode(&broadcast, &media, codec).await;
		}
	}
}

pub(super) async fn ingest_media(
	origin: &origin::Producer,
	path: &str,
	codec: &str,
	width: u32,
) -> (moq_audio::decode::Consumer, moq_video::decode::Consumer) {
	let broadcast = origin
		.consume()
		.follow(path, None)
		.unwrap()
		.available()
		.await
		.unwrap()
		.unwrap();
	let mut listing = moq_mux::catalog::Consumer::<()>::new(&broadcast, CatalogFormat::Hang)
		.await
		.unwrap();
	loop {
		let media = listing.next().await.unwrap().unwrap().value;
		if !media.video.renditions.is_empty() && !media.audio.renditions.is_empty() {
			let video = media.video.renditions.values().next().unwrap();
			assert_eq!((video.coded_width, video.coded_height), (Some(width), Some(180)));
			let audio = decode_f32(&broadcast, &media, codec).await;
			return (audio, pictures(&broadcast, &media).await);
		}
	}
}

fn redacted(value: &Value) {
	let json = value.to_string();
	for secret in ["secret-ingest", "secret-key", "secret-aac"] {
		assert!(!json.contains(secret), "{json}");
	}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires software Vulkan and OpenH264; run by just render-sw"]
async fn destinations_survive_restart_and_share_video_without_a_relay() {
	kio::clock::host_time();
	moq_tokio::crypto::install_default();
	let gpu = Gpu::new().await.unwrap();
	let dir = tempfile::tempdir().unwrap();
	let origin = moq_tokio::origin::spawn();
	let opus = rtmp(origin.clone(), "secret-key", "opus").await;
	let aac = rtmp(origin.clone(), "secret-aac", "aac").await;
	let whip = whip(origin.clone()).await;
	let engine = Engine::start(launch(dir.path(), gpu.clone())).await.unwrap();
	let client = Client::new(&engine);
	for path in ["/destinations", "/recording/start", "/recording/stop"] {
		let req = axum::http::Request::post(format!("/api/v1{path}"))
			.body(Body::empty())
			.unwrap();
		assert_eq!(
			client.0.clone().oneshot(req).await.unwrap().status(),
			StatusCode::UNAUTHORIZED
		);
	}
	for bad in [
		json!({"kind":"whip","url":whip,"audio":"aac"}),
		json!({"kind":"secret-key"}),
	] {
		let rejected = client.send("POST", "/destinations", bad).await;
		assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
		redacted(&json_body(rejected).await);
	}
	let settings = json!({"lines":180});
	let state = client
		.ok(
			"POST",
			"/destinations",
			json!({"kind":"rtmp","url":opus,"stream_key":"secret-key","encode":settings}),
		)
		.await;
	redacted(&state);
	let state = client
		.ok(
			"POST",
			"/destinations",
			json!({"kind":"whip","url":whip,"encode":settings}),
		)
		.await;
	redacted(&state);
	assert_eq!(state["destinations"].as_array().unwrap().len(), 2);
	assert_eq!(state["destinations"][0]["audio"], "opus");
	assert!(state["destinations"][1].get("url").is_none());
	engine.shutdown().await.unwrap();
	let sidecar = dir.path().join("demo.destinations.toml");
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		assert_eq!(sidecar.metadata().unwrap().permissions().mode() & 0o777, 0o600);
	}
	let saved = std::fs::read_to_string(&sidecar).unwrap();
	assert!(saved.contains("secret-key") && saved.contains(&whip));
	let engine = Engine::start(launch(dir.path(), gpu)).await.unwrap();
	let client = Client::new(&engine);
	let restored = client.ok("GET", "/state", Value::Null).await;
	assert_eq!(restored["destinations"], state["destinations"]);
	let mut socket = client.socket().await;
	redacted(&socket.next().await);
	redacted(&client.ok("POST", "/live/start", Value::Null).await);
	let state = client
		.ok(
			"POST",
			"/destinations",
			json!({"kind":"rtmp","url":aac,"stream_key":"secret-aac","audio":"aac","encode":settings}),
		)
		.await;
	redacted(&state);
	let path = format!("/destinations/{}", state["destinations"][2]["id"].as_str().unwrap());
	socket
		.until("three live destinations", |v| {
			redacted(v);
			v["type"] == "ops"
				&& v["destinations"]
					.as_array()
					.is_some_and(|rows| rows.len() == 3 && rows.iter().all(|row| row["state"] == "live"))
		})
		.await;
	let live = socket
		.until("live telemetry", |v| {
			redacted(v);
			v["type"] == "tick" && v["live"] == "live"
		})
		.await;
	assert_eq!(live["live"], "live");
	let (mut audio, _aac, _whip) = kio::clock::timeout(TIMEOUT, async {
		tokio::join!(
			ingest(&origin, "opus", "opus", 320),
			ingest(&origin, "aac", "mp4a.40.2", 320),
			ingest(&origin, "secret-ingest", "opus", 320)
		)
	})
	.await
	.unwrap_or_else(|_| panic!("ingest stalled: {:?}", engine.snapshot()));

	assert_eq!(engine.snapshot().destination_tracks, 1);
	assert_eq!(engine.snapshot().canvas_opens, 0);
	wait(&engine, |s| s.health.gpu_copies > 0 && s.health.encoder_load > 0).await;
	assert!(engine.program().request("destinations", None).await.is_err());
	let before = pcm(&mut audio).await;
	let state = client
		.ok("PATCH", &path, json!({"name":"alternate","enabled":false}))
		.await;
	assert_eq!(state["destinations"][2]["state"], "disabled");
	assert_eq!(state["destinations"][2]["name"], "alternate");
	redacted(&client.ok("PATCH", &path, json!({"enabled":true})).await);
	let state = client.ok("DELETE", &path, Value::Null).await;
	assert_eq!(state["destinations"].as_array().unwrap().len(), 2);
	assert!(!std::fs::read_to_string(&sidecar).unwrap().contains("secret-aac"));
	assert!(kio::clock::timeout(TIMEOUT, pcm(&mut audio)).await.unwrap() > before);
	assert_eq!(engine.snapshot().destination_tracks, 1);
	client.ok("POST", "/live/stop", Value::Null).await;
	// The encoder closes off the actor.
	wait(&engine, |s| s.destination_tracks == 0).await;
	engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_destination_policy_refuses_loopback_ingests() {
	kio::clock::host_time();
	moq_tokio::crypto::install_default();
	let dir = tempfile::tempdir().unwrap();
	let mut rtmp = moq_rtmp::Server::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
	let rtmp_url = format!("rtmp://{}/live", rtmp.local_addr().unwrap());
	let whip = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let whip_url = format!("http://{}/whip", whip.local_addr().unwrap());
	let mut collection = Collection::new();
	let mut draft = collection.draft("Set up test");
	draft.set_canvas(Canvas::new(320, 180, 30).unwrap()).unwrap();
	collection.apply(&draft.finish().unwrap()).unwrap();
	let mut config = Launch::new(Gpu::noop(), collection);
	config.scene_path = Some(dir.path().join("demo.toml"));
	config.recordings = dir.path().join("videos");
	assert_eq!(config.destination_policy, kuic_sock::DialPolicy::public());
	let engine = Engine::start(config).await.unwrap();
	let client = Client::new(&engine);
	for entry in [
		json!({"kind":"rtmp","url":rtmp_url,"stream_key":"key","encode":{"lines":180}}),
		json!({"kind":"whip","url":whip_url,"encode":{"lines":180}}),
	] {
		client.ok("POST", "/destinations", entry).await;
	}
	let mut socket = client.socket().await;
	client.ok("POST", "/live/start", Value::Null).await;
	let (ops, tick) = tokio::select! {
		messages = kio::clock::timeout(TIMEOUT, async {
			let mut ops = None;
			let mut tick = None;
			loop {
				let message = socket.next().await;
				match message["type"].as_str() {
					Some("ops") => ops = Some(message),
					Some("tick") => tick = Some(message),
					_ => {}
				}
				if let (Some(ops), Some(tick)) = (&ops, &tick)
					&& tick["live"] == "off"
					&& ops["destinations"].as_array().is_some_and(|rows| rows.len() == 2 && rows.iter().all(|row|
						row["state"] == "failed" && row["error"].as_str().is_some_and(|error| error.contains("--allow-private-destinations"))))
				{
					break (ops.clone(), tick.clone());
				}
			}
		}) => messages.unwrap_or_else(|_| panic!("no message with both destinations refused by policy")),
		_ = rtmp.accept() => panic!("dialed a loopback RTMP listener"),
		_ = whip.accept() => panic!("dialed a loopback WHIP listener"),
	};
	assert_eq!(ops["destinations"].as_array().unwrap().len(), 2);
	assert_eq!(tick["live"], "off");
	assert_eq!(engine.snapshot().canvas_opens, 0);
	let first = ops["destinations"][0]["id"].as_str().unwrap();
	let edited = client
		.ok("PATCH", &format!("/destinations/{first}"), json!({"name":"edited"}))
		.await;
	assert_eq!(edited["destinations"][0]["state"], "off");
	assert_eq!(edited["destinations"][1]["state"], "failed");
	engine.shutdown().await.unwrap();
}

async fn recording(path: &FsPath, size: moq_video::Size) {
	let bytes = std::fs::read(path).unwrap();
	assert!(bytes.windows(4).any(|word| word == b"moof"));
	let mut broadcast = moq_net::broadcast::Info::new().produce();
	let consumer = broadcast.consume();
	let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
	let mut import = moq_mux::container::fmp4::Import::new(broadcast, catalog.reserve());
	import.decode(&bytes).unwrap();
	let finished = import.finish().unwrap();
	assert!(finished.failed().is_empty());
	let media = catalog.snapshot();
	let config = media.video.renditions.values().next().unwrap();
	assert_eq!(
		(config.coded_width, config.coded_height),
		(Some(size.width), Some(size.height))
	);
	kio::clock::timeout(TIMEOUT, decode(&consumer, &media, "opus"))
		.await
		.unwrap();
}

pub(super) async fn recording_media(
	path: &FsPath,
	size: moq_video::Size,
) -> (moq_audio::decode::Consumer, moq_video::decode::Consumer) {
	let bytes = std::fs::read(path).unwrap();
	assert!(bytes.windows(4).any(|word| word == b"moof"));
	let mut broadcast = moq_net::broadcast::Info::new().produce();
	let consumer = broadcast.consume();
	let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
	let mut import = moq_mux::container::fmp4::Import::new(broadcast, catalog.reserve());
	import.decode(&bytes).unwrap();
	let finished = import.finish().unwrap();
	assert!(finished.failed().is_empty());
	let media = catalog.snapshot();
	let config = media.video.renditions.values().next().unwrap();
	assert_eq!(
		(config.coded_width, config.coded_height),
		(Some(size.width), Some(size.height))
	);
	let audio = kio::clock::timeout(TIMEOUT, decode_f32(&consumer, &media, "opus"))
		.await
		.unwrap();
	(audio, pictures(&consumer, &media).await)
}

async fn frames(engine: &Engine) {
	let first = wait(engine, |s| s.audio_pts.is_some() && s.health.gpu_copies > 0).await;
	let start = first.video_pts.unwrap().as_micros().unwrap();
	wait(engine, |s| {
		s.video_pts.unwrap().as_micros().unwrap() >= start + 500_000 && s.health.gpu_copies > first.health.gpu_copies
	})
	.await;
}

#[tokio::test]
#[ignore = "requires software Vulkan and OpenH264; run by just render-sw"]
async fn one_recording_and_one_encoder_across_go_live_and_end_stream() {
	let dir = tempfile::tempdir().unwrap();
	kio::clock::host_time();
	let relay = GuestRelay::start().await;
	let (publisher, _) = preview(&relay, read_only());
	let mut config = launch(dir.path(), Gpu::new().await.unwrap());
	config.relay = Some(publisher.clone());
	let engine = Engine::start(config).await.unwrap();
	let client = Client::new(&engine);
	let status = client.ok("POST", "/recording/start", Value::Null).await;
	assert_eq!(status["recording"]["done"], false);
	frames(&engine).await;
	client.ok("POST", "/live/start", Value::Null).await;
	wait(&engine, |s| s.live == LiveState::Live).await;
	let viewer = moq_tokio::origin::spawn();
	let _connection = publisher
		.client
		.with_subscriber(viewer.clone())
		.connect(relay.dial(&relay.key, read_only()))
		.await
		.unwrap();
	let _audio = kio::clock::timeout(TIMEOUT, ingest(&viewer, "program", "opus", 320))
		.await
		.unwrap();
	frames(&engine).await;
	assert_eq!(engine.snapshot().live, LiveState::Live);
	client.ok("POST", "/live/stop", Value::Null).await;
	frames(&engine).await;
	wait(&engine, |s| s.live == LiveState::Off).await;
	client.ok("POST", "/recording/stop", Value::Null).await;
	let end = wait(&engine, |s| s.ops.recording.as_ref().unwrap().done).await;
	assert_eq!(end.canvas_opens, 1);
	let [file] = end.ops.recording.as_ref().unwrap().files.as_slice() else {
		panic!("unexpected split")
	};
	assert_eq!(file.finished, Some(crate::record::Finished::Saved));
	engine.shutdown().await.unwrap();
	let videos = dir.path().join("videos");
	assert_eq!(videos.read_dir().unwrap().count(), 1);
	let path = videos.join(&file.path);
	recording(&path, moq_video::Size::new(320, 180)).await;
	// Each phase supplied at least half a second of new pictures and sound.
	// A file missing any phase could still have a decodable first keyframe.
	assert_span(&path, Duration::from_secs(1));
}

#[tokio::test]
#[ignore = "requires software Vulkan and OpenH264; run by just render-sw"]
async fn canvas_changes_roll_the_recording_and_shutdown_flushes_it() {
	let dir = tempfile::tempdir().unwrap();
	let engine = Engine::start(launch(dir.path(), Gpu::new().await.unwrap()))
		.await
		.unwrap();
	let client = Client::new(&engine);
	client.ok("POST", "/recording/start", Value::Null).await;
	frames(&engine).await;
	for (count, change) in [(2, json!({"width":384,"height":216})), (3, json!({"framerate":24}))] {
		client.ok("PATCH", "/show", change).await;
		wait(&engine, |s| s.ops.recording.as_ref().unwrap().files.len() == count).await;
		frames(&engine).await;
	}
	// Keep the recorder on real time while the HTTP grace period runs
	// on a separate, manually advanced runtime.
	let server_engine = engine.clone();
	tokio::task::spawn_blocking(move || {
		let runtime = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
			.unwrap();
		kio::clock::Manual::new().install(runtime.handle());
		runtime.block_on(shutdown_with_stalled_request(&server_engine));
	})
	.await
	.unwrap();
	let state = engine.snapshot();
	let session = state.ops.recording.as_ref().unwrap();
	assert!(session.done);
	assert_eq!(session.files.len(), 3);
	for (index, file) in session.files.iter().enumerate() {
		assert_eq!(file.finished, Some(crate::record::Finished::Saved));
		let size = if index == 0 {
			moq_video::Size::new(320, 180)
		} else {
			moq_video::Size::new(384, 216)
		};
		recording(&dir.path().join("videos").join(&file.path), size).await;
	}
}

pub(super) fn assert_span(path: &FsPath, minimum: Duration) {
	let tracks = crate::record::tests::tracks(path);
	assert_eq!(tracks.len(), 2);
	for (track, span) in tracks {
		assert!(span > minimum, "only {span:?} of {track} samples");
	}
}

#[tokio::test]
#[ignore = "requires software Vulkan and OpenH264; run by just render-sw"]
async fn an_unfunded_canvas_still_records_full_resolution() {
	use moq_net::bandwidth::{Allocator, Producer, Rate};
	let dir = tempfile::tempdir().unwrap();
	let mut config = launch(dir.path(), Gpu::new().await.unwrap());
	let mut draft = config.collection.draft("Set up test");
	draft
		.set_canvas(Canvas::new(640, 360, config.collection.canvas().framerate_value()).unwrap())
		.unwrap();
	config.collection.apply(&draft.finish().unwrap()).unwrap();
	let estimate = Producer::new();
	estimate.set(Some(Rate::ZERO)).unwrap();
	config.video_allocator = Allocator::new(estimate.consume());
	let _probe = moq_net::fuzz::ProbeTarget::new(&config.video_allocator);
	let engine = Engine::start(config).await.unwrap();
	let client = Client::new(&engine);
	client.ok("POST", "/recording/start", Value::Null).await;
	let broadcast = engine.program().request("program", None).await.unwrap();
	let mut catalogs = moq_mux::catalog::Consumer::<()>::new(&broadcast, CatalogFormat::Hang)
		.await
		.unwrap();
	kio::clock::timeout(TIMEOUT, async {
		loop {
			let media = catalogs.next().await.unwrap().unwrap().value;
			if media
				.video
				.renditions
				.values()
				.any(|config| config.coded_width == Some(640) && !config.enabled)
			{
				assert!(
					media
						.video
						.renditions
						.values()
						.any(|config| config.coded_width == Some(320) && config.enabled)
				);
				break;
			}
		}
	})
	.await
	.expect("congestion must disable the canvas for viewers");
	frames(&engine).await;
	engine.shutdown().await.unwrap();
	let state = engine.snapshot();
	let [file] = state.ops.recording.as_ref().unwrap().files.as_slice() else {
		panic!("unexpected segment")
	};
	assert_eq!(state.canvas_opens, 1);
	let path = dir.path().join("videos").join(&file.path);
	recording(&path, moq_video::Size::new(640, 360)).await;
	assert_span(&path, Duration::from_millis(250));
}

#[tokio::test]
async fn destination_changes_commit_only_after_a_private_save() {
	let dir = tempfile::tempdir().unwrap();
	let mut config = launch(dir.path(), Gpu::noop());
	let private = dir.path().join("private");
	let sidecar = private.join("other.toml");
	config.destinations = Some(sidecar.clone());
	let (engine, _) = start_manual(config).await;
	let client = Client::new(&engine);
	let entry = json!({"kind":"rtmp","url":"rtmps://example.com/live","stream_key":"secret-key","enabled":false});
	let failed = client.send("POST", "/destinations", entry.clone()).await;
	assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
	redacted(&json_body(failed).await);
	assert!(engine.snapshot().ops.destinations.is_empty());
	std::fs::create_dir(&private).unwrap();
	let state = client.ok("POST", "/destinations", entry).await;
	let before = state["destinations"].clone();
	let path = format!("/destinations/{}", before[0]["id"].as_str().unwrap());
	assert!(!dir.path().join("demo.destinations.toml").exists());
	let prior = std::fs::read(&sidecar).unwrap();
	let failed = client
		.send("PATCH", &path, json!({"url":"rtmps://other.example/live"}))
		.await;
	assert_eq!(failed.status(), StatusCode::BAD_REQUEST);
	assert_eq!(std::fs::read(&sidecar).unwrap(), prior);
	assert_eq!(client.ok("GET", "/state", Value::Null).await["destinations"], before);
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o644)).unwrap();
		client.ok("PATCH", &path, json!({"name":"changed"})).await;
		assert_eq!(sidecar.metadata().unwrap().permissions().mode() & 0o777, 0o600);
	}
	std::fs::write(&sidecar, "# operator edit").unwrap();
	let refused = client.send("DELETE", &path, Value::Null).await;
	assert!(!refused.status().is_success());
	assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "# operator edit");
	assert_eq!(engine.snapshot().ops.destinations.len(), 1);
	engine.shutdown().await.unwrap();
	let empty = crate::destinations::Store::load(sidecar).unwrap();
	assert_eq!(empty.settings().count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires software Vulkan and OpenH264; run by just render-sw"]
async fn opus_resumes_on_the_program_clock_while_aac_keeps_running() {
	kio::clock::host_time();
	moq_tokio::crypto::install_default();
	let dir = tempfile::tempdir().unwrap();
	let origin = moq_tokio::origin::spawn();
	let aac = rtmp(origin.clone(), "secret-aac", "aac").await;
	let engine = Engine::start(launch(dir.path(), Gpu::new().await.unwrap()))
		.await
		.unwrap();
	let client = Client::new(&engine);
	client
		.ok(
			"POST",
			"/destinations",
			json!({"kind":"rtmp","url":aac,"stream_key":"secret-aac","audio":"aac","encode":{"lines":180}}),
		)
		.await;
	client.ok("POST", "/live/start", Value::Null).await;
	let mut ingest = kio::clock::timeout(TIMEOUT, ingest(&origin, "aac", "mp4a.40.2", 320))
		.await
		.unwrap();
	let broadcast = engine.program().request("program", None).await.unwrap();
	let mut listings = moq_mux::catalog::Consumer::<()>::new(&broadcast, CatalogFormat::Hang)
		.await
		.unwrap();
	let catalog = listings.next().await.unwrap().unwrap().value;
	let subscribe = || {
		moq_audio::decode::Consumer::new(
			&broadcast,
			&catalog.audio.renditions["audio"],
			"audio",
			Default::default(),
		)
	};
	let mut opus = subscribe().await.unwrap();
	let first = kio::clock::timeout(TIMEOUT, pcm(&mut opus)).await.unwrap();
	drop(opus);
	let before = pcm(&mut ingest).await;
	// Leave both ends of the idle interval clear of queued audio and codec priming.
	frames(&engine).await;
	let start = engine.snapshot().audio_pts.unwrap();
	frames(&engine).await;
	let end = engine.snapshot().audio_pts.unwrap();
	frames(&engine).await;
	assert!(start > first && end > start);
	assert!(kio::clock::timeout(TIMEOUT, pcm(&mut ingest)).await.unwrap() > before);
	let mut opus = subscribe().await.unwrap();
	kio::clock::timeout(TIMEOUT, async {
		loop {
			let pts = pcm(&mut opus).await;
			assert!(
				!(start..end).contains(&pts),
				"Opus encoded an idle timestamp {pts:?} between {start:?} and {end:?}"
			);
			if pts >= end {
				break;
			}
		}
	})
	.await
	.unwrap();
	engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires software Vulkan and OpenH264; run by just render-sw"]
async fn restarting_a_proven_destination_survives_an_ingest_refusal() {
	kio::clock::host_time();
	moq_tokio::crypto::install_default();
	let dir = tempfile::tempdir().unwrap();
	let mut server = moq_rtmp::Server::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
	let url = format!("rtmp://{}/live", server.local_addr().unwrap());
	let origin = moq_tokio::origin::spawn();
	let sessions = [Some(importer(&origin, "first")), None, Some(importer(&origin, "again"))];
	tokio::spawn(async move {
		for import in sessions {
			let moq_rtmp::Request::Publish(publish) = server.accept().await else {
				panic!("expected RTMP publish")
			};
			if let Some(import) = import {
				tokio::spawn(receive(publish, import));
			} else {
				publish.reject("already publishing").await.unwrap();
			}
		}
	});
	let mut config = launch(dir.path(), Gpu::new().await.unwrap());
	let mut draft = config.collection.draft("Set up test");
	draft
		.set_canvas(
			Canvas::new(
				240,
				config.collection.canvas().height(),
				config.collection.canvas().framerate_value(),
			)
			.unwrap(),
		)
		.unwrap();
	config.collection.apply(&draft.finish().unwrap()).unwrap();
	let engine = Engine::start(config).await.unwrap();
	let client = Client::new(&engine);
	client
		.ok(
			"POST",
			"/destinations",
			json!({"kind":"rtmp","url":url,"stream_key":"secret-key","encode":{"lines":180}}),
		)
		.await;
	for path in ["first", "again"] {
		client.ok("POST", "/live/start", Value::Null).await;
		let _audio = kio::clock::timeout(TIMEOUT, ingest(&origin, path, "opus", 240))
			.await
			.unwrap();
		let stopped = client.ok("POST", "/live/stop", Value::Null).await;
		assert_eq!(stopped["destinations"][0]["state"], "off");
	}
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn retrying_a_failed_shared_encoder_replaces_it_for_every_user() {
	kio::clock::host_time();
	let dir = tempfile::tempdir().unwrap();
	let mut config = launch(dir.path(), Gpu::noop());
	// This is a valid canvas, but scaling the short side to 2160 lines
	// would exceed the adapter's maximum texture dimension.
	let mut draft = config.collection.draft("Set up test");
	draft
		.set_canvas(Canvas::new(1920, 32, config.collection.canvas().framerate_value()).unwrap())
		.unwrap();
	config.collection.apply(&draft.finish().unwrap()).unwrap();
	assert!(1920 * 2160 / 32 > config.gpu.device.limits().max_texture_dimension_2d);
	let engine = Engine::start(config).await.unwrap();
	let client = Client::new(&engine);
	for key in ["first", "second"] {
		client
			.ok(
				"POST",
				"/destinations",
				json!({"kind":"rtmp","url":"rtmp://127.0.0.1/live","stream_key":key,"encode":{"lines":2160}}),
			)
			.await;
	}
	let mut ws = client.socket().await;
	client.ok("POST", "/live/start", Value::Null).await;
	let failed = |state: &Value| {
		state["destinations"].as_array().is_some_and(|rows| {
			rows.len() == 2
				&& rows.iter().all(|row| {
					row["state"] == "failed" && row["error"].as_str().is_some_and(|e| e.contains("texture limit"))
				})
		})
	};
	ws.until("shared failure", failed).await;
	let retry = client.ok("POST", "/live/start", Value::Null).await;
	for row in retry["destinations"].as_array().unwrap() {
		assert_eq!(row["state"], "connecting");
		assert!(row["error"].is_null());
	}
	ws.until("both subscribers see the replacement fail", failed).await;
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_refused_relay_is_redialed_while_a_destination_sends() {
	kio::clock::host_time();
	moq_tokio::crypto::install_default();
	let dir = tempfile::tempdir().unwrap();
	let relay = GuestRelay::start().await;
	let late = crate::guests::test::key("show/guests", &[""], &[""]);
	let origin = moq_tokio::origin::spawn();
	let url = rtmp(origin.clone(), "secret-key", "direct").await;
	let mut config = launch(dir.path(), Gpu::noop());
	config.relay = Some(Relay {
		client: relay.settings.clone().init(Default::default()).unwrap(),
		url: relay.dial(&late, Claims::default().with_publish([Prefix::all()])),
	});
	let engine = Engine::start(config).await.unwrap();
	let client = Client::new(&engine);
	client
		.ok(
			"POST",
			"/destinations",
			json!({"kind":"rtmp","url":url,"stream_key":"secret-key","encode":{"lines":180}}),
		)
		.await;
	client.ok("POST", "/live/start", Value::Null).await;
	let refused = |s: &TelemetrySnapshot| {
		s.health
			.render_error
			.as_ref()
			.is_some_and(|error| error.contains("relay"))
	};
	assert_eq!(wait(&engine, refused).await.live, LiveState::Starting);
	relay.trust(&late);
	let state = wait(&engine, |s| {
		s.health.render_error.is_none() && s.live == LiveState::Live
	})
	.await;
	assert_eq!(state.live, LiveState::Live);
	engine.shutdown().await.unwrap();
}
