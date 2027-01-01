//! Exercise the same control, relay and codec surfaces as a producer and two guests.

use super::*;
use crate::guests::{self, Joining, MIN_EXPIRY};
use moq_mux::catalog::{CatalogFormat, Consumer};
use moq_net::{broadcast, origin};
use std::f32::consts::TAU;
use url::Url;

// Separate spectral bins for both microphones and Alice's screen. Ten
// milliseconds at 48 kHz contains whole cycles of all three tones.
pub(super) const HZ: [f32; 3] = [400., 700., 1100.];
const LEVEL: f32 = 0.2;
const RATE: usize = 48_000;

// Real guests capture independently of the studio. A delayed input can have
// several ticks ready together, so neither its timer nor its synchronous codec
// work should share an I/O worker with the mixer or another guest.
pub(super) struct Publisher {
	stop: tokio::sync::oneshot::Sender<()>,
	task: tokio::task::JoinHandle<()>,
}

impl Publisher {
	fn start(publish: impl Future<Output = ()> + Send + 'static) -> Self {
		let (stop, stopped) = tokio::sync::oneshot::channel();
		let task = tokio::task::spawn_blocking(move || {
			let runtime = tokio::runtime::Builder::new_current_thread()
				.enable_all()
				.build()
				.unwrap();
			runtime.block_on(async {
				tokio::select! {
					_ = stopped => {}
					() = publish => panic!("guest publisher exited early"),
				}
			});
		});
		Self { stop, task }
	}

	pub(super) async fn stop(self) {
		drop(self.stop);
		self.task.await.unwrap();
	}
}

pub(super) fn tone(origin: &origin::Producer, path: &str, hz: f32) -> Publisher {
	let route = origin.route(path, moq_net::origin::RouteOptions::hidden()).unwrap();
	let mut broadcast = route.broadcast().clone();
	let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
	let input = moq_audio::encode::Input::default();
	let mut options = moq_audio::encode::Options::default();
	options.config = moq_audio::encode::Config::from_input(moq_audio::encode::Codec::Opus, &input);
	let mut audio = moq_audio::encode::Producer::new(&broadcast, catalog.clone(), input, &options).unwrap();
	let pcm: bytes::Bytes = (0..RATE / 100)
		.flat_map(|i| {
			let sample = LEVEL * (TAU * i as f32 * hz / RATE as f32).sin();
			[sample, sample].into_iter().flat_map(f32::to_le_bytes)
		})
		.collect();
	route.announce().unwrap();
	Publisher::start(async move {
		let _route = route;
		let mut ticks = kio::clock::interval(Duration::from_millis(10));
		loop {
			let at = ticks.tick().await;
			let timestamp = catalog.clock().capture(at).unwrap();
			audio.write(&moq_audio::Frame::new(timestamp, pcm.clone())).unwrap();
		}
	})
}

pub(super) async fn publish_video(origin: &origin::Producer, path: &str, rgba: [u8; 4]) -> Publisher {
	let route = origin.route(path, moq_net::origin::RouteOptions::hidden()).unwrap();
	let mut broadcast = route.broadcast().clone();
	let catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
	let mut encoder = moq_video::encode::Producer::new(
		&broadcast,
		catalog.clone(),
		moq_video::encode::Options::new(moq_video::encode::Config::new(
			320,
			180,
			moq_video::FrameRate::new(30, 1).unwrap(),
		)),
	)
	.await
	.unwrap();
	route.announce().unwrap();
	Publisher::start(async move {
		let _route = route;
		let pixels = rgba.repeat(320 * 180);
		let mut ticks = kio::clock::interval(Duration::from_millis(33));
		// A camera resumes at the next exposure instead of encoding a burst of stale pictures.
		ticks.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
		loop {
			let at = ticks.tick().await;
			let timestamp = catalog.clock().capture(at).unwrap();
			let surface = moq_video::Surface::rgba(&pixels, moq_video::Size::new(320, 180)).unwrap();
			encoder.write(moq_video::Frame::new(timestamp, surface)).await.unwrap();
		}
	})
}

pub(super) async fn follow(origin: &origin::Consumer, path: &str) -> broadcast::Consumer {
	origin.follow(path, None).unwrap().available().await.unwrap().unwrap()
}

pub(super) async fn audio(broadcast: &broadcast::Consumer, bitrate: u64) -> moq_audio::decode::Consumer {
	let mut catalogs = Consumer::<()>::new(broadcast, CatalogFormat::Hang).await.unwrap();
	let config = loop {
		let catalog = catalogs.next().await.unwrap().unwrap().value;
		if let Some(config) = catalog.audio.renditions.get("audio") {
			break config.clone();
		}
	};
	assert_eq!(config.bitrate, Some(bitrate));
	assert_eq!(config.codec.to_string(), "opus");
	let mut options = moq_audio::decode::Options::new();
	options.output.format = moq_audio::Format::F32;
	// The test pauses these readers while issuing edits and following video.
	// Read the retained audio in order so a newer group cannot replace part
	// of the measured window with Opus loss concealment.
	options.start = moq_audio::decode::Start::Oldest;
	options.delay.max = None;
	moq_audio::decode::Consumer::new(broadcast, &config, "audio", options)
		.await
		.unwrap()
}

pub(super) async fn fresh_mix(engine: &Engine, strips: &[&str]) {
	// The first meter read after the edit can still include pre-edit samples.
	// Wait for that window to turn over before trusting any held peak.
	let mut snapshots = engine.subscribe();
	let previous = snapshots.borrow().peak_window_start;
	let first = snapshots
		.wait_for(|s| s.peak_window_start > previous)
		.await
		.unwrap()
		.peak_window_start;
	let active = snapshots
		.wait_for(|s| {
			s.peak_window_start > first && s.audio_pts.is_some() && strips.iter().all(|name| s.sources[*name].peak > 0.)
		})
		.await
		.unwrap()
		.audio_pts;
	snapshots.wait_for(|s| s.audio_pts > active).await.unwrap();
}

#[derive(Debug, Default)]
struct Breaks {
	gaps: usize,
	ends: usize,
}

#[derive(Debug, Default)]
struct Window {
	frames: Vec<OpusBlock>,
	before: Breaks,
	inside: Breaks,
}

#[derive(Clone, Copy, Debug)]
struct OpusBlock {
	pts_us: u128,
	frames: usize,
	packet_us: u128,
}

impl OpusBlock {
	fn read(decoder: &moq_audio::decode::Consumer, frame: &moq_audio::Frame) -> Self {
		Self {
			pts_us: frame.timestamp.as_micros().unwrap(),
			frames: frame.data.len() / 8,
			packet_us: decoder.stats().arrival.unwrap().timestamp.as_micros().unwrap(),
		}
	}

	fn end(self) -> u128 {
		self.pts_us + self.frames as u128 * 1_000_000 / RATE as u128
	}

	// These immediate, unresampled decoders place a packet inside its PCM
	// block (offset by Opus pre-skip). Concealment reuses the previous
	// packet's timestamp or has already read a future one.
	fn has_packet(self) -> bool {
		(self.pts_us..self.end()).contains(&self.packet_us)
	}
}

/// Inspect the left channel after the edit, past the strip's 10 ms ramp
/// and the two 20 ms Opus encoders. Measure each tone independently of phase.
pub(super) async fn check_mix(name: &str, decoder: &mut moq_audio::decode::Consumer, after: u128, expected: [bool; 3]) {
	use moq_audio::decode::Read;

	let start = after + 100_000;
	let mut window = Window::default();
	let mut samples = Vec::new();
	while samples.len() < RATE / 10 {
		let read = decoder
			.read()
			.await
			.unwrap_or_else(|error| panic!("{name} after={after} {window:?}: {error}"))
			.unwrap_or_else(|| panic!("{name} after={after} {window:?}: unexpected EOF"));
		let before = match &read {
			Read::Frame(frame) => {
				let block = OpusBlock::read(decoder, frame);
				if block.end() <= start && window.frames.is_empty() {
					continue;
				}
				let previous = window.frames.last().copied();
				window.frames.push(block);
				assert!(
					block.has_packet(),
					"{name} after={after} {window:?}: concealed Opus loss"
				);
				if let Some(last) = previous {
					assert!(
						block.pts_us == last.end() && block.packet_us == last.packet_us + 20_000,
						"{name} after={after} {window:?}: discontinuous audio"
					);
				} else {
					// An End before the window can resume late without a Gap.
					assert!(
						block.pts_us <= start,
						"{name} after={after} {window:?}: missing window start"
					);
				}
				// Keep the original whole-frame selection for the tone measurement.
				if block.pts_us >= start {
					samples.extend(left(frame));
				}
				continue;
			}
			Read::Gap {
				timestamp, duration, ..
			} => {
				let at = timestamp.as_micros().unwrap();
				at < start && at + duration.as_micros() <= start
			}
			Read::End { end, .. } => end.as_micros().unwrap() < start,
			_ => panic!("{name} after={after} {window:?}: unexpected {read:?}"),
		};
		let draining = before && window.frames.is_empty();
		let breaks = if draining {
			&mut window.before
		} else {
			&mut window.inside
		};
		if matches!(read, Read::Gap { .. }) {
			breaks.gaps += 1;
		} else {
			breaks.ends += 1;
		}
		assert!(draining, "{name} after={after} {window:?}: {read:?}");
		eprintln!("{name} after={after} draining {read:?}");
	}
	let levels = levels(&samples[..RATE / 10]);
	assert!(
		matches(levels, expected),
		"{name} after={after} {window:?}: decoded {levels:?} vs {expected:?}"
	);
}

/// A synchronous encoder can hold its thread until the mixer and another
/// input have both run. This test's I/O runtime has only the calling thread.
#[tokio::test]
async fn a_blocked_camera_leaves_the_mixer_and_microphone_running() {
	let mixer = std::thread::current().id();
	let (started, ready) = tokio::sync::oneshot::channel();
	let (release, held) = std::sync::mpsc::channel();
	let camera = Publisher::start(async move {
		assert_ne!(std::thread::current().id(), mixer);
		started.send(()).unwrap();
		held.recv().unwrap();
		std::future::pending().await
	});
	ready.await.unwrap();
	let (wrote, audio) = tokio::sync::oneshot::channel();
	let mic = Publisher::start(async move {
		wrote.send(std::thread::current().id()).unwrap();
		std::future::pending().await
	});
	assert_ne!(audio.await.unwrap(), mixer);
	release.send(()).unwrap();
	camera.stop().await;
	mic.stop().await;
}

// Send silence so the tone check alone would pass even across packet loss.
// The Opus decoder conceals a single missing 20 ms packet without a Gap.
async fn check_silent_track(missing: std::ops::Range<u64>, end: Option<u64>, after: u128) {
	use moq_audio::encode::{Config, Encoder};
	use moq_mux::container::{Frame, Kind, Producer};

	let broadcast = broadcast::Info::new().produce();
	let track = broadcast
		.create_track("audio", hang::container::track_info(hang::catalog::PRIORITY.audio))
		.unwrap();
	let mut producer = Producer::new(track, moq_mux::catalog::hang::Wire::legacy(Kind::Audio));
	let mut encoder = Encoder::new(&Config::new(RATE as u32, moq_audio::Layout::Stereo)).unwrap();
	let mut options = moq_audio::decode::Options::new();
	options.delay.max = None;
	let mut decoder = moq_audio::decode::Consumer::new(&broadcast.consume(), &encoder.catalog(), "audio", options)
		.await
		.unwrap();
	let silence = vec![0.; encoder.frame_size() * 2];
	for i in 0..20 {
		if end == Some(i) {
			producer.discontinuity().unwrap();
		}
		encoder.encode(&silence).unwrap();
		let packet = encoder.receive().unwrap().unwrap();
		if !missing.contains(&i) {
			let pts = moq_net::Timestamp::from_micros(i * 20_000).unwrap();
			producer
				.write(Frame::new(pts, packet.payload).with_keyframe(true))
				.unwrap();
			producer.cut(None).unwrap();
		}
	}
	let _finished = producer.finish().unwrap();
	check_mix("silence", &mut decoder, after, [false; 3]).await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "concealed Opus loss")]
async fn a_missing_packet_cannot_pass_as_silence() {
	check_silent_track(7..8, None, 0).await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "concealed Opus loss")]
async fn a_concealed_packet_cannot_cover_the_window_start() {
	check_silent_track(5..6, None, 0).await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "missing window start")]
async fn an_earlier_restart_cannot_delay_the_window() {
	check_silent_track(4..9, Some(4), 0).await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "End {")]
async fn a_restart_cannot_split_the_window() {
	check_silent_track(0..0, Some(8), 0).await;
}

#[tokio::test(start_paused = true)]
async fn an_earlier_restart_can_be_drained() {
	check_silent_track(0..0, Some(3), 0).await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "Gap {")]
async fn a_gap_cannot_cover_the_start_of_the_window() {
	// After 100 ms of concealment the gap spans 120..180 ms. Start at 140 ms.
	check_silent_track(1..9, None, 40_000).await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "missing window start")]
async fn decoder_warmup_after_a_gap_cannot_delay_the_window() {
	// The gap ends at 180 ms but decoded PCM only resumes at 240 ms.
	check_silent_track(1..9, None, 100_000).await;
}

#[tokio::test(start_paused = true)]
async fn an_earlier_gap_can_be_drained() {
	check_silent_track(1..9, None, 150_000).await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "unexpected EOF")]
async fn a_short_track_cannot_pass_as_silence() {
	check_silent_track(8..20, None, 0).await;
}

/// Wait for the expected tones, then require them to last: for `windows` more
/// 100 ms windows, or without a count until the track ends. An output opens on
/// audio from before the mix settled, so the first windows may not have them.
pub(super) async fn check_mix_settles(
	name: &str,
	decoder: &mut moq_audio::decode::Consumer,
	expected: [bool; 3],
	windows: Option<usize>,
) {
	let mut samples = Vec::new();
	let mut settled = None;
	while settled.is_none() || settled != windows {
		let Some(read) = decoder.read().await.unwrap() else {
			assert!(windows.is_none(), "{name} ended early");
			break;
		};
		let moq_audio::decode::Read::Frame(frame) = read else {
			assert!(settled.is_none(), "{name} lost audio: {read:?}");
			continue;
		};
		if let Some(count) = settled {
			let block = OpusBlock::read(decoder, &frame);
			assert!(
				block.has_packet(),
				"{name} concealed Opus loss after {count} windows: {block:?}"
			);
		}
		samples.extend(left(&frame));
		while samples.len() >= RATE / 10 && (settled.is_none() || settled != windows) {
			let window: Vec<f32> = samples.drain(..RATE / 10).collect();
			let levels = levels(&window);
			let present = matches(levels, expected);
			settled = match settled {
				Some(count) => {
					assert!(
						present,
						"{name} tones changed after {count} windows at {:?}, latest packet {:?}: {levels:?} vs {expected:?}",
						frame.timestamp,
						decoder.stats().arrival
					);
					Some(count + 1)
				}
				None => present.then_some(0),
			};
		}
	}
	assert!(settled.is_some_and(|count| count > 0), "{name} never held {expected:?}");
}

/// The left channel of interleaved stereo `f32` audio.
fn left(frame: &moq_audio::Frame) -> impl Iterator<Item = f32> {
	frame
		.data
		.as_chunks::<8>()
		.0
		.iter()
		.map(|pair| f32::from_le_bytes(pair[..4].try_into().unwrap()))
}

/// The amplitude of each tone, whatever its phase.
fn levels(samples: &[f32]) -> [f32; 3] {
	HZ.map(|hz| {
		let (mut x, mut y) = (0., 0.);
		for (i, sample) in samples.iter().enumerate() {
			let (sin, cos) = (TAU * hz * i as f32 / RATE as f32).sin_cos();
			x += sample * sin;
			y += sample * cos;
		}
		2. * x.hypot(y) / samples.len() as f32
	})
}

/// Require most of the input amplitude for a routed tone, and at least 20 dB
/// suppression for an excluded one after lossy coding.
fn matches(levels: [f32; 3], expected: [bool; 3]) -> bool {
	levels.into_iter().zip(expected).all(|(level, present)| {
		if present {
			level > LEVEL / 2.
		} else {
			level < LEVEL / 10.
		}
	})
}

async fn video(read: &origin::Consumer, feed: &broadcast::Consumer) {
	let mut updates = Consumer::<()>::new(feed, CatalogFormat::Hang).await.unwrap();
	loop {
		let catalog = updates.next().await.unwrap().unwrap().value;
		if catalog.video.renditions.len() == 2 {
			for video in catalog.video.renditions.values() {
				assert_eq!(video.broadcast.as_ref().unwrap().as_str(), "../../.program");
			}
			break;
		}
	}
	let program = follow(read, ".program").await;
	let mut catalogs = Consumer::<()>::new(&program, CatalogFormat::Hang).await.unwrap();
	let renditions = loop {
		let catalog = catalogs.next().await.unwrap().unwrap().value;
		assert!(catalog.audio.renditions.is_empty());
		if catalog.video.renditions.len() == 2 {
			break catalog.video.renditions;
		}
	};
	assert!(program.track("audio").unwrap().subscribe(None).await.is_err());
	// Leaving the smaller size makes the encoder close that GOP and
	// publish a discontinuity. Returning must yield fresh pictures.
	let mut previous = None;
	for width in [320, 640, 320] {
		let (name, config) = renditions
			.iter()
			.find(|(_, config)| config.coded_width == Some(width))
			.unwrap();
		let mut options = moq_video::decode::Options::new();
		options.start = moq_video::decode::Start::Latest;
		let mut decoder = moq_video::decode::Consumer::new(&program, config, name, options)
			.await
			.unwrap();
		loop {
			if let moq_video::decode::Read::Frame(frame) = decoder.read().await.unwrap().unwrap() {
				let pts = frame.timestamp.as_micros().unwrap();
				if previous.is_none_or(|before| pts > before) {
					previous = Some(pts);
					break;
				}
			}
		}
	}
}

#[tokio::test]
async fn invite_clearing_only_live_heard_pushes_state() {
	check_live_heard_reset("POST", "/guests/invite", json!({"name": "alice"})).await;
}

#[tokio::test]
async fn removal_clearing_only_live_heard_pushes_state() {
	check_live_heard_reset("DELETE", "/guests/alice", Value::Null).await;
}

async fn check_live_heard_reset(method: &str, path: &str, body: Value) {
	let relay = GuestRelay::start().await;
	let (room, renewal) = relay.room();
	let sources = moq_tokio::origin::spawn();
	let mut show = Collection::new();
	let mut draft = show.draft("Set up guest");
	draft
		.set_source(
			"alice",
			Some(Source::Broadcast {
				path: "guests/alice/camera.hang".parse().unwrap(),
			}),
		)
		.unwrap();
	draft.set_audio("alice", Some(Audio::default())).unwrap();
	draft.insert_scene(1, Scene::new("Guest")).unwrap();
	show.apply(&draft.finish().unwrap()).unwrap();
	let guest_scene = show.scenes()[1].id();
	let mut launch = Launch::new(Gpu::noop(), show);
	launch.origin = Some(sources.consume());
	launch.guests = Some(Joining {
		room,
		renewal,
		runtime: tokio::runtime::Handle::current(),
	});
	let engine = Engine::start(launch).await.unwrap();
	let api = Client::new(&engine);

	// Cut in an off-air placement, then undo the placement. A new edit
	// discards its redo, leaving only the automatic route for Alice.
	let items = format!("/scenes/{}/items", guest_scene.as_u64());
	api.ok("POST", &items, json!({"source": "alice", "rect": rect(100.)}))
		.await;
	engine.cut(Some(guest_scene)).await.unwrap();
	engine.undo().await.unwrap();
	api.ok("PATCH", "/show", json!({"framerate": 24})).await;
	let before = engine.snapshot();
	assert!(!before.show.collection.audio()["alice"].heard());
	assert!(before.show.redo.is_none());
	let mut socket = api.socket().await;
	let first = socket.next().await;
	assert_eq!(first["type"], "state");
	assert_eq!(first["collection"]["audio"]["alice"]["heard"], true);

	api.ok(method, path, body).await;
	let after = engine.snapshot();
	assert_eq!(after.show.collection, before.show.collection);
	assert_eq!(after.show.undo, before.show.undo);
	assert_eq!(after.show.redo, before.show.redo);
	assert_eq!(after.show.revision, before.show.revision + 1);
	let frame = socket
		.until("the new guest audio state", |msg| msg["type"] == "state")
		.await;
	assert_eq!(frame["revision"], after.show.revision);
	assert_eq!(frame["collection"]["audio"]["alice"]["heard"], false);
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn guest_invites_require_auth_and_rotate_after_removal() {
	let relay = GuestRelay::start().await;
	let (room, renewal) = relay.room();
	let sources = moq_tokio::origin::spawn();
	let mut launch = Launch::new(Gpu::noop(), Collection::new());
	launch.origin = Some(sources.consume());
	launch.guests = Some(Joining {
		room,
		renewal,
		runtime: tokio::runtime::Handle::current(),
	});
	let engine = Engine::start(launch).await.unwrap();
	let api = Client::new(&engine);
	let unauthorized = api
		.0
		.clone()
		.oneshot(Request::post("/api/v1/guests/invite").body(Body::empty()).unwrap())
		.await
		.unwrap();
	assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

	// The literal invite route also handles DELETE for a guest named "invite".
	let invite = || api.ok("POST", "/guests/invite", json!({"name":"invite"}));
	let before = api.ok("GET", "/state", Value::Null).await;
	assert_eq!(invite().await["generation"], 0);
	let state = api.ok("GET", "/state", Value::Null).await;
	assert_eq!(state["revision"], before["revision"]);
	assert_eq!(state["guests"]["invite"]["invited"], true);
	assert!(!state.to_string().contains("jwt"));
	let removed = api.ok("DELETE", "/guests/invite", Value::Null).await;
	assert_eq!(removed["revision"], before["revision"]);
	assert_eq!(removed["guests"]["invite"]["renewal"], "revoked");
	assert_eq!(invite().await["generation"], 1);
	engine.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires software Vulkan and the OpenH264 encoder; run by just render-sw"]
async fn guests_join_renew_mix_and_leave() {
	kio::clock::host_time();
	kio::clock::timeout(TIMEOUT, room())
		.await
		.expect("guest room lifecycle");
}

async fn room() {
	let relay = GuestRelay::start().await;
	let dir = tempfile::tempdir().unwrap();
	let mut config = guests::Config {
		room: Some("guests".into()),
		guest_expiry: Some(MIN_EXPIRY.into()),
		..Default::default()
	};
	config
		.prepare(Some(&relay.connect), Some(&dir.path().join("show.toml")), None)
		.unwrap();
	let key = moq_auth::Key::from_file(config.room_key.as_ref().unwrap()).unwrap();
	let join = || {
		Joining::connect(&config, Some(&relay.connect), &relay.settings, Default::default())
			.unwrap()
			.map(|joining| joining.with_renewal_period(Duration::from_secs(1)))
	};
	let studio = relay.settings.clone().init(Default::default()).unwrap();
	let sources = moq_tokio::origin::spawn();
	let _studio = studio
		.clone()
		.with_subscriber(sources.clone())
		.connect(relay.connect.clone())
		.await
		.unwrap();
	let mut show = Collection::new();
	let mut draft = show.draft("Set up test");
	draft
		.set_canvas(Canvas::new(640, 360, show.canvas().framerate_value()).unwrap())
		.unwrap();
	draft
		.set_source(
			"alice",
			Some(Source::Broadcast {
				path: "guests/alice/camera.hang".parse().unwrap(),
			}),
		)
		.unwrap();
	draft
		.set_audio("alice", Some(Audio::default().with_heard(true).with_muted(true)))
		.unwrap();
	show.apply(&draft.finish().unwrap()).unwrap();
	let mut launch = Launch::new(Gpu::new().await.unwrap(), show);
	launch.origin = Some(sources.consume());
	launch.relay = Some(Relay {
		client: studio,
		url: relay.connect.clone(),
	});
	launch.guests = join();
	let engine = Engine::start(launch).await.unwrap();
	let api = Client::new(&engine);
	let mut ws = api.socket().await;
	let invite = async |name: &str| {
		let reply = api.ok("POST", "/guests/invite", json!({"name": name})).await;
		assert_eq!(reply["generation"], 0);
		assert!(reply["expires"].is_u64());
		Url::parse(reply["link"].as_str().unwrap()).unwrap()
	};
	// Saved off-air audio starts silent. A fresh invite also clears an
	// explicit Hear from a previous appearance, preserving producer mute.
	assert!(!engine.snapshot().sources["alice"].heard);
	api.ok("PATCH", "/audio/alice", json!({"heard":true})).await;
	let alice = invite("alice").await;
	assert!(!engine.snapshot().sources["alice"].heard);
	assert!(engine.snapshot().sources["alice"].muted);
	api.ok("PATCH", "/audio/alice", json!({"muted":false})).await;
	let bob = invite("bob").await;
	let roster = ws
		.until("invited guests", |msg| msg["guests"]["bob"]["invited"] == true)
		.await;
	assert!(!roster.to_string().contains("jwt"));
	assert_eq!(roster["guests"]["alice"]["camera"], false);
	// The generated key was unknown at startup. Trust it only after
	// seeing the refusal, then use the same mixer and room publications.
	let mut session = engine.subscribe();
	session
		.wait_for(|s| s.ops.guests["alice"].renewal == "failed")
		.await
		.unwrap();
	relay.trust(&key);
	session
		.wait_for(|s| s.ops.guests["alice"].renewal == "idle")
		.await
		.unwrap();
	let a = moq_tokio::origin::spawn();
	let b = moq_tokio::origin::spawn();
	let a_read = moq_tokio::origin::spawn();
	let b_read = moq_tokio::origin::spawn();
	let tasks = [
		tone(&a, "alice/camera.hang", HZ[0]),
		tone(&b, "bob/camera.hang", HZ[1]),
		tone(&a, "alice/screen.hang", HZ[2]),
	];
	let alice = relay.join(&alice, &a, &a_read).await.unwrap();
	let (bob_session, _) = tokio::join!(
		relay.join(&bob, &b, &b_read),
		api.ok("PATCH", "/audio/alice", json!({"pan":0.0})),
	);
	let _bob = bob_session.unwrap();
	ws.until("connected guests", |msg| {
		msg["type"] == "ops"
			&& msg["guests"]["alice"]["renewal"] == "active"
			&& msg["guests"]["alice"]["screen"] == true
			&& msg["guests"]["bob"]["camera"] == true
	})
	.await;
	let state = api.ok("GET", "/state", Value::Null).await;
	assert!(scene_ids(&state).iter().all(|(_, items)| items.is_empty()));
	assert_eq!(state["sources"]["alice"]["heard"], false);
	let renewal = follow(&a_read.consume(), ".renew/alice/0").await;
	let mut tokens = renewal.track("token").unwrap().subscribe(None).await.unwrap();
	let mut next_token = async || {
		loop {
			let Some(mut group) = tokens.recv_group().await.unwrap() else {
				panic!("the token track ended before a token arrived")
			};
			match group.read_frame().await {
				Ok(Some(frame)) => break String::from_utf8(frame.payload.to_vec()).unwrap(),
				Ok(None) | Err(moq_net::Error::Stream(moq_net::StreamError::Old)) => continue,
				Err(err) => panic!("cannot read the renewed token: {err}"),
			}
		}
	};
	let first = next_token().await;
	let first_expiry = key.verify(&first).unwrap().expires.unwrap();
	alice.tokens().set(vec![first.try_into().unwrap()]);
	alice.tokens().answered().await.unwrap();
	assert_eq!(alice.connects(), 1);

	let feed = follow(&a_read.consume(), ".return/alice/0").await;
	let other = follow(&b_read.consume(), ".return/bob/0").await;
	let program = follow(&engine.program(), "program").await;
	let mut alice_mix = audio(&feed, 64_000).await;
	let mut bob_mix = audio(&other, 64_000).await;
	let mut on_air = audio(&program, 128_000).await;
	api.ok("POST", "/live/start", Value::Null).await;
	video(&a_read.consume(), &feed).await;
	let state = api.ok("POST", "/scenes", json!({"name":"green room"})).await;
	let first_scene = scene_ids(&state)[0].0;
	let scene = scene_ids(&state)[1].0;
	api.ok("POST", &format!("/scenes/{scene}/off-air"), Value::Null).await;
	let item = |source: &str| json!({"source": source, "rect": rect(80.)});
	let state = api.ok("POST", &format!("/scenes/{scene}/items"), item("alice")).await;
	assert_eq!(state["state"]["sources"]["alice"]["heard"], false);
	api.ok("PATCH", "/audio/bob", json!({"heard":true})).await;
	fresh_mix(&engine, &["alice", "bob", "alice screen"]).await;
	// Both returns and the program are stamped from the same mixer blocks.
	// The most recent video tick can precede an edit by several audio blocks.
	let pts = || engine.snapshot().audio_pts.unwrap().as_micros().unwrap();
	// Hold the render thread until we decode beyond everything a source
	// could already have queued. Both decoding and mixing must keep running.
	let (resume, hold) = std::sync::mpsc::channel();
	engine.dispatch(Command::HoldRender(hold)).await.unwrap();
	let at = pts();
	for at in [at, at + moq_audio::bus::REACH.as_micros()] {
		tokio::join!(
			check_mix("on_air", &mut on_air, at, [false, true, false]),
			check_mix("bob_mix", &mut bob_mix, at, [false, false, false]),
			check_mix("alice_mix", &mut alice_mix, at, [false, true, false])
		);
	}
	drop(resume);
	let take = format!("/scenes/{scene}/take");
	let rename = format!("/scenes/{first_scene}");
	tokio::join!(
		api.ok("POST", &take, Value::Null),
		api.ok("PATCH", &rename, json!({"name":"opening"})),
	);
	api.ok("POST", "/top/items", item("alice screen")).await;
	let at = pts();
	tokio::join!(
		check_mix("on_air", &mut on_air, at, [true, true, true]),
		check_mix("bob_mix", &mut bob_mix, at, [true, false, true]),
		check_mix("alice_mix", &mut alice_mix, at, [false, true, true])
	);
	api.ok("PATCH", "/audio/alice", json!({"muted":true})).await;
	api.ok("POST", &format!("/scenes/{first_scene}/cut"), Value::Null).await;
	let cut = api.ok("POST", &format!("/scenes/{scene}/cut"), Value::Null).await;
	assert_eq!(cut["sources"]["alice"]["muted"], true);
	check_mix("bob_mix", &mut bob_mix, pts(), [false, false, true]).await;
	api.ok("PATCH", "/audio/alice", json!({"muted":false})).await;
	let stale = (*engine.snapshot().show.collection).clone();

	// The timer starts before Alice joins. Its first tick can fall in
	// the same whole second as her first token.
	let later = loop {
		let token = next_token().await;
		let expiry = key.verify(&token).unwrap().expires.unwrap();
		assert!(expiry >= first_expiry);
		if expiry > first_expiry {
			break token;
		}
	};
	alice.tokens().set(vec![later.try_into().unwrap()]);
	alice.tokens().answered().await.unwrap();
	assert_eq!(alice.connects(), 1);
	let removed = api.ok("DELETE", "/guests/alice", Value::Null).await;
	let removed_at = kio::clock::wall();
	assert_eq!(removed["guests"]["alice"]["renewal"], "revoked");
	assert_eq!(removed["sources"]["alice"]["heard"], false);
	assert_eq!(removed["sources"]["alice screen"]["heard"], false);
	assert!(scene_ids(&removed).iter().all(|(_, items)| items.is_empty()));
	assert!(ids(&removed["collection"]["top"]).is_empty());
	// Traverse the producer's earlier edits in both directions. No
	// intermediate state may put Alice back on air.
	let mut undone = 0;
	while engine.snapshot().show.undo.is_some() {
		let state = api.ok("POST", "/undo", Value::Null).await;
		assert_eq!(state["sources"]["alice"]["heard"], false);
		assert!(ids(&state["collection"]["top"]).is_empty());
		undone += 1;
	}
	assert!(undone > 0);
	assert_eq!(engine.snapshot().show.collection.scenes().len(), 1);
	// Cancelling an unused invite leaves every pending redo available.
	invite("charlie").await;
	api.ok("DELETE", "/guests/charlie", Value::Null).await;
	for _ in 0..undone {
		let state = api.ok("POST", "/redo", Value::Null).await;
		assert_eq!(state["sources"]["alice"]["heard"], false);
		assert!(ids(&state["collection"]["top"]).is_empty());
	}
	assert_eq!(engine.snapshot().show.collection.scenes().len(), 2);
	// Drain to closure. Renewals already in flight when the deletion
	// completed may still arrive, but none may have been issued since.
	while let Ok(Some(mut group)) = tokens.recv_group().await {
		match group.read_frame().await {
			Ok(Some(frame)) => {
				let token = std::str::from_utf8(&frame.payload).unwrap();
				assert!(key.verify(token).unwrap().issued.unwrap() <= removed_at);
			}
			Ok(None) | Err(moq_net::Error::Stream(moq_net::StreamError::Old)) => {}
			Err(err) => panic!("cannot drain the renewed token: {err}"),
		}
	}
	drop(alice_mix);
	feed.closed().await;
	// Undo removed Bob's route and redo restored it.
	fresh_mix(&engine, &["bob"]).await;
	let at = pts();
	tokio::join!(
		check_mix("on_air", &mut on_air, at, [false, true, false]),
		check_mix("bob_mix", &mut bob_mix, at, [false, false, false])
	);
	engine.shutdown().await.unwrap();

	let mut launch = Launch::new(Gpu::noop(), stale);
	launch.origin = Some(sources.consume());
	launch.guests = join();
	let restarted = Engine::start(launch).await.unwrap();
	let mut snapshots = restarted.subscribe();
	snapshots.wait_for(|s| s.ops.guests["alice"].camera).await.unwrap();
	let state = restarted.snapshot();
	assert!(state.ops.guests["alice"].removed);
	assert!(!state.sources["alice"].heard);
	assert!(state.show.collection.top().is_empty());
	assert!(
		state
			.show
			.collection
			.scenes()
			.iter()
			.all(|scene| scene.items.is_empty())
	);
	let api = Client::new(&restarted);
	let invite = api.ok("POST", "/guests/invite", json!({"name":"alice"})).await;
	assert_eq!(invite["generation"], 1);
	restarted.shutdown().await.unwrap();
	for task in tasks {
		task.stop().await;
	}
}
