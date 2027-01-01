//! The complete producer loop over the authenticated control API.

use super::*;
use crate::engine::Relay;
use crate::guests::test::Relay as GuestRelay;
use crate::guests::{Joining, MIN_EXPIRY};
use std::path::Path as FsPath;

async fn recording_file(engine: &Engine, dir: &FsPath) -> std::path::PathBuf {
	let snapshot = engine.snapshot();
	let status = snapshot.ops.recording.as_ref().unwrap();
	let [file] = status.files.as_slice() else {
		panic!("unexpected recording split: {status:?}")
	};
	assert_eq!(file.finished, Some(crate::record::Finished::Saved));
	dir.join("videos").join(&file.path)
}

const ALICE: [u8; 4] = [220, 50, 50, 255];
const BOB: [u8; 4] = [50, 80, 220, 255];
/// H.264 quantisation and the round trip through limited-range YUV can each
/// move a flat colour by a few code values.
const VIDEO_TOLERANCE: u8 = 16;

/// Whether each guest's screen fills the box where the scene places it.
fn shows_guest_screens(pixels: &[u8]) -> bool {
	assert_eq!(pixels.len(), 320 * 180 * 4);
	// Stay clear of the box edges, where scaling and chroma blend the two.
	let shows = |rows: std::ops::Range<usize>, colour: [u8; 4]| {
		rows.flat_map(|y| (60..90).map(move |x| (y * 320 + x) * 4)).all(|at| {
			pixels[at..at + 3]
				.iter()
				.zip(colour)
				.all(|(pixel, want)| pixel.abs_diff(want) <= VIDEO_TOLERANCE)
		})
	};
	shows(10..40, ALICE) && shows(60..90, BOB)
}

/// Wait for both guests' screens, then require them to last: for `frames` more
/// pictures, or without a count until the track ends. Taking the scene fades it
/// in, so an output's first pictures may be darker.
async fn check_screens_settle(video: &mut moq_video::decode::Consumer, frames: Option<usize>) {
	let mut settled = None;
	while settled.is_none() || settled != frames {
		let Some(read) = video.read().await.unwrap() else {
			assert!(frames.is_none(), "the output ended early");
			break;
		};
		let moq_video::decode::Read::Frame(frame) = read else {
			assert!(settled.is_none(), "the output lost video: {read:?}");
			continue;
		};
		assert_eq!(frame.size(), moq_video::Size::new(320, 180));
		let shown = shows_guest_screens(&frame.surface.to_rgba(&Default::default()).unwrap().into_data());
		settled = match settled {
			Some(count) => {
				assert!(shown, "a guest's screen changed after {count} pictures");
				Some(count + 1)
			}
			None => shown.then_some(0),
		};
	}
	assert!(
		settled.is_some_and(|count| count > 0),
		"the output never held both screens"
	);
}

/// Check one output's pictures and mix.
async fn check_output(
	name: &str,
	(mut audio, mut video): (moq_audio::decode::Consumer, moq_video::decode::Consumer),
	frames: Option<usize>,
	windows: Option<usize>,
) {
	kio::clock::timeout(TIMEOUT, async {
		tokio::join!(
			check_screens_settle(&mut video, frames),
			room::check_mix_settles(name, &mut audio, [true, true, false], windows),
		)
	})
	.await
	.unwrap_or_else(|_| panic!("the {name} output never settled"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires software Vulkan and OpenH264; run by just render-sw"]
async fn headless_show_end_to_end() {
	kio::clock::host_time();
	moq_tokio::crypto::install_default();
	let relay = GuestRelay::start().await;
	let dir = tempfile::tempdir().unwrap();
	let mut guest_config = crate::guests::Config {
		room: Some("guests".into()),
		guest_expiry: Some(MIN_EXPIRY.into()),
		..Default::default()
	};
	guest_config
		.prepare(Some(&relay.connect), Some(&dir.path().join("show.toml")), None)
		.unwrap();
	let room_key = moq_auth::Key::from_file(guest_config.room_key.as_ref().unwrap()).unwrap();
	// Trust the generated room key before the real guest connections start.
	relay.trust(&room_key);
	let join = || {
		Joining::connect(&guest_config, Some(&relay.connect), &relay.settings, Default::default())
			.unwrap()
			.map(|joining| joining.with_renewal_period(Duration::from_secs(1)))
	};

	let studio_origin = moq_tokio::origin::spawn();
	let studio = relay.settings.clone().init(Default::default()).unwrap();
	let _room_session = studio
		.clone()
		.with_subscriber(studio_origin.clone())
		.connect(relay.connect.clone())
		.await
		.unwrap();
	let collection = Collection::new();
	let output_origin = moq_tokio::origin::spawn();
	let rtmp_url = outputs::rtmp(output_origin.clone(), "headless-e2e", "rtmp").await;
	let mut launch = Launch::new(Gpu::new().await.unwrap(), collection);
	launch.origin = Some(studio_origin.consume());
	launch.relay = Some(Relay {
		client: studio,
		url: relay.connect.clone(),
	});
	launch.guests = join();
	launch.recordings = dir.path().join("videos");
	launch.scene_path = Some(dir.path().join("show.toml"));
	launch.destination_policy = kuic_sock::DialPolicy::any();
	let engine = Engine::start(launch).await.unwrap();
	let api = Client::new(&engine);
	let mut socket = api.socket().await;
	assert_eq!(socket.next().await["type"], "state");

	let invite = |name: &'static str| {
		let api = api.clone();
		async move {
			let reply = api.ok("POST", "/guests/invite", json!({"name": name})).await;
			assert_eq!(reply["generation"], 0);
			url::Url::parse(reply["link"].as_str().unwrap()).unwrap()
		}
	};
	let alice_link = invite("alice").await;
	let bob_link = invite("bob").await;
	let canvas_ack = socket
		.command(
			json!("canvas"),
			"patch_show",
			json!({"width":320,"height":180,"framerate":30}),
		)
		.await;
	assert_eq!(canvas_ack["ok"], true);
	let alice_publish = moq_tokio::origin::spawn();
	let alice_read = moq_tokio::origin::spawn();
	let bob_publish = moq_tokio::origin::spawn();
	let bob_read = moq_tokio::origin::spawn();
	let alice_tone = room::tone(&alice_publish, "alice/camera.hang", room::HZ[0]);
	let bob_tone = room::tone(&bob_publish, "bob/camera.hang", room::HZ[1]);
	let alice_video = room::publish_video(&alice_publish, "alice/screen.hang", ALICE).await;
	let bob_video = room::publish_video(&bob_publish, "bob/screen.hang", BOB).await;
	let _alice = relay.join(&alice_link, &alice_publish, &alice_read).await.unwrap();
	let _bob = relay.join(&bob_link, &bob_publish, &bob_read).await.unwrap();
	let mut states = engine.subscribe();
	states
		.wait_for(|state| {
			["alice", "bob", "alice screen", "bob screen"]
				.into_iter()
				.all(|name| state.sources.contains_key(name))
				&& state.sources["alice screen"].size == Some((320, 180))
				&& state.sources["bob screen"].size == Some((320, 180))
		})
		.await
		.unwrap();
	socket
		.until("active guest connections", |message| {
			message["type"] == "ops"
				&& message["guests"]["alice"]["renewal"] == "active"
				&& message["guests"]["bob"]["renewal"] == "active"
		})
		.await;
	let state = api.ok("POST", "/scenes", json!({"name":"Opening"})).await;
	let scene = scene_ids(&state).last().unwrap().0;
	api.ok(
		"POST",
		&format!("/scenes/{scene}/items"),
		json!({"source":"alice","rect":rect(50.)}),
	)
	.await;
	api.ok(
		"POST",
		&format!("/scenes/{scene}/items"),
		json!({"source":"bob","rect":rect(50.)}),
	)
	.await;
	api.ok(
		"POST",
		&format!("/scenes/{scene}/items"),
		json!({"source":"alice screen","rect":{"x":50.0,"y":0.0,"width":50.0,"height":50.0}}),
	)
	.await;
	api.ok(
		"POST",
		&format!("/scenes/{scene}/items"),
		json!({"source":"bob screen","rect":{"x":50.0,"y":50.0,"width":50.0,"height":50.0}}),
	)
	.await;
	api.ok("PATCH", "/audio/bob", json!({"muted":true})).await;
	assert!(engine.snapshot().sources["bob"].muted);
	let taken = api.ok("POST", &format!("/scenes/{scene}/take"), Value::Null).await;
	assert_eq!(taken["program_scene"], scene);
	api.ok("PATCH", "/audio/bob", json!({"muted":false})).await;
	api.ok(
		"POST",
		"/destinations",
		json!({"kind":"rtmp","url":rtmp_url,"stream_key":"headless-e2e","encode":{"lines":180}}),
	)
	.await;
	api.ok("POST", "/recording/start", Value::Null).await;
	api.ok("POST", "/live/start", Value::Null).await;
	room::fresh_mix(&engine, &["alice", "bob"]).await;
	let alice_feed = room::follow(&alice_read.consume(), ".return/alice/0").await;
	let program = room::follow(&engine.program(), "program").await;
	let mut alice_mix = room::audio(&alice_feed, 64_000).await;
	let mut on_air = room::audio(&program, 128_000).await;
	let at = engine.snapshot().audio_pts.unwrap().as_micros().unwrap();
	tokio::join!(
		room::check_mix("alice_mix", &mut alice_mix, at, [false, true, false]),
		room::check_mix("on_air", &mut on_air, at, [true, true, false]),
	);

	let relay_viewer = moq_tokio::origin::spawn();
	let relay_connection = relay
		.settings
		.clone()
		.init(Default::default())
		.unwrap()
		.with_subscriber(relay_viewer.clone())
		.connect(relay.connect.clone())
		.await
		.unwrap();
	relay_connection.tokens().answered().await.unwrap();
	let relay_media = kio::clock::timeout(TIMEOUT, outputs::ingest_media(&relay_viewer, "program", "opus", 320))
		.await
		.unwrap_or_else(|_| panic!("MoQ output decode: {:?}", engine.snapshot()));
	let rtmp_media = kio::clock::timeout(TIMEOUT, outputs::ingest_media(&output_origin, "rtmp", "opus", 320))
		.await
		.unwrap_or_else(|_| panic!("RTMP output decode: {:?}", engine.snapshot()));
	// Half a second of steady pictures and sound on each live output.
	tokio::join!(
		check_output("MoQ", relay_media, Some(15), Some(5)),
		check_output("RTMP", rtmp_media, Some(15), Some(5)),
	);

	api.ok("POST", "/live/stop", Value::Null).await;
	api.ok("POST", "/recording/stop", Value::Null).await;
	let mut snapshots = engine.subscribe();
	snapshots
		.wait_for(|state| state.ops.recording.as_ref().is_some_and(|recording| recording.done))
		.await
		.unwrap();
	engine.shutdown().await.unwrap();
	let path = recording_file(&engine, dir.path()).await;
	// The finished file must stay steady to its end.
	let recording = outputs::recording_media(&path, moq_video::Size::new(320, 180)).await;
	check_output("recording", recording, None, None).await;
	outputs::assert_span(&path, Duration::from_millis(500));

	alice_tone.stop().await;
	bob_tone.stop().await;
	alice_video.stop().await;
	bob_video.stop().await;
}

#[test]
fn guest_screens_must_both_be_present_at_full_strength() {
	let canvas = |alice: [u8; 4], bob: [u8; 4]| {
		let mut pixels = [0, 0, 0, 255].repeat(320 * 180);
		for (top, colour) in [(0, alice), (50, bob)] {
			for y in top..top + 50 {
				for x in 50..100 {
					pixels[(y * 320 + x) * 4..][..4].copy_from_slice(&colour);
				}
			}
		}
		pixels
	};
	let blank = [0, 0, 0, 255];
	assert!(shows_guest_screens(&canvas(ALICE, BOB)));
	assert!(!shows_guest_screens(&canvas(blank, blank)), "blank canvas");
	assert!(!shows_guest_screens(&canvas(ALICE, blank)), "missing Bob");
	assert!(!shows_guest_screens(&canvas(blank, BOB)), "missing Alice");
	assert!(!shows_guest_screens(&canvas(BOB, ALICE)), "swapped");
	let faded = |colour: [u8; 4]| colour.map(|channel| channel / 2);
	assert!(!shows_guest_screens(&canvas(faded(ALICE), faded(BOB))), "mid-fade");
}
