use moq_rtmp::{Import, Request, Server};

use super::*;
use crate::destinations::Id;
use crate::health::Sending;
use crate::sharing::AudioCodec;

/// An RTMP server on loopback, and the output that publishes to it as `encode`
/// asks.
async fn server(name: &str, encode: Encode) -> (Server, Output) {
	let server = Server::bind("127.0.0.1:0".parse().unwrap()).await.expect("bind");
	let url: url::Url = format!("rtmp://{}/live", server.local_addr().unwrap()).parse().unwrap();
	let output = Output {
		id: Id::fresh(),
		name: name.into(),
		encode,
		audio: AudioCodec::Opus,
		url: url.clone(),
		endpoint: Ok(moq_egress::Endpoint::rtmp(url, "key").unwrap()),
	};
	(server, output)
}

/// What a server was sent, played into a broadcast of its own.
struct Taken {
	broadcast: moq_net::broadcast::Consumer,
	catalog: hang::Catalog,
	/// Whether the publisher ended the stream itself, once it is over.
	ended: tokio::task::JoinHandle<bool>,
	_origin: moq_net::origin::Producer,
}

/// Take the next publish `server` gets.
async fn take(server: &mut Server) -> Taken {
	let publish = async {
		match server.accept().await {
			Request::Publish(publish) => publish.open().await.expect("accept"),
			_ => panic!("expected a publish"),
		}
	};
	let mut published = kio::clock::timeout(TIMEOUT, publish).await.expect("a publish");
	let origin = moq_tokio::origin::spawn();
	let mut import = Import::new(&origin, moq_net::Path::new("taken").unwrap())
		.open()
		.expect("a free path");
	let ended = tokio::spawn(async move {
		loop {
			match published.next().await {
				Ok(Some(message)) => import.push(&message).expect("what it sends plays"),
				ended => return ended.is_ok(),
			}
		}
	});
	let (broadcast, mut catalogs, mut catalog) = routed(&origin.consume(), "taken").await;
	while catalog.audio.renditions.is_empty() {
		let next = kio::clock::timeout(TIMEOUT, catalogs.next()).await.expect("its sound");
		catalog = next.expect("catalog").expect("a catalog").value;
	}
	Taken {
		broadcast,
		catalog,
		ended,
		_origin: origin,
	}
}

/// Check that `taken` is one H.264 picture of `size` showing red in the middle,
/// and black `beside` it if given, with Opus sound.
async fn plays(taken: &Taken, size: (u32, u32), beside: Option<(u32, u32)>) {
	plays_with_audio(taken, size, beside, hang::catalog::AudioCodec::Opus).await;
}

/// Check that `taken` carries the requested audio codec and a picture.
async fn plays_with_audio(
	taken: &Taken,
	size: (u32, u32),
	beside: Option<(u32, u32)>,
	codec: hang::catalog::AudioCodec,
) {
	let audio: Vec<_> = taken.catalog.audio.renditions.values().collect();
	assert_eq!(audio.len(), 1);
	assert_eq!(audio[0].codec, codec);
	let video: Vec<_> = taken.catalog.video.renditions.iter().collect();
	let [(name, config)] = video[..] else {
		panic!("one picture, not {video:?}")
	};
	let mut pictures = subscribe(&taken.broadcast, name, config).await;
	red(&mut pictures, moq_video::Size::new(size.0, size.1))
		.await
		.expect("the program's picture");
	let Some((x, y)) = beside else { return };
	let frame = loop {
		match pictures.read().await.expect("decode") {
			Some(moq_video::decode::Read::Frame(frame)) => break frame,
			Some(_) => {}
			None => panic!("the video ended"),
		}
	};
	let rgba = frame.surface.to_rgba(&Default::default()).expect("rgba");
	let at = ((y * size.0 + x) * 4) as usize;
	let color: [u8; 3] = rgba.data()[at..at + 3].try_into().unwrap();
	assert!(shows(color, [0, 0, 0]), "{color:?} beside the picture");
}

/// A change of sound on air affects only that server, even when the new
/// codec cannot open. The other keeps the shared video encoder running.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
async fn a_server_changes_audio_on_air() {
	let (relay, _routes, _config) = test_relay().await;
	let dir = tempfile::tempdir().unwrap();
	let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
	let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
	let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
		.await
		.expect("the studio starts");
	let encode = Encode {
		lines: 360,
		framerate: 30,
		bitrate: 800,
		..Encode::default()
	};
	let (mut a, to_a) = server("A", encode).await;
	let (mut b, to_b) = server("B", encode).await;
	let destination = Destination {
		relays: vec![relay],
		broadcast: "studio".into(),
		on_demand: false,
		outputs: vec![to_a.clone(), to_b.clone()],
	};
	engine.go_live(destination).await.expect("the program goes live");
	let (taken_a, taken_b) = tokio::join!(take(&mut a), take(&mut b));
	plays(&taken_b, (640, 360), None).await;
	settled(&engine, &[live, live]).await;

	let aac = Output {
		audio: AudioCodec::Aac,
		..to_b.clone()
	};
	engine.send_to(vec![to_a, aac]);
	let _ = kio::clock::timeout(TIMEOUT, taken_b.ended).await.expect("B hangs up");
	let taken_b = if cfg!(any(target_os = "macos", windows)) {
		let taken = take(&mut b).await;
		let codec = hang::catalog::AudioCodec::AAC(hang::catalog::AAC { profile: 2 });
		plays_with_audio(&taken, (640, 360), None, codec).await;
		settled(&engine, &[live, live]).await;
		Some(taken)
	} else {
		settled(
			&engine,
			&[
				live,
				|state| matches!(state, Sending::Failed(why) if why.contains("AAC")),
			],
		)
		.await;
		None
	};
	// The relay has its own session and the servers share another.
	sessions(&engine, 2).await;
	plays(&taken_a, (640, 360), None).await;
	assert!(!taken_a.ended.is_finished(), "A never hung up");

	// Once no server takes sound, adding one back must still give it sound.
	engine.send_to(vec![]);
	let _ = kio::clock::timeout(TIMEOUT, taken_a.ended).await.expect("A hangs up");
	if let Some(taken_b) = taken_b {
		let _ = kio::clock::timeout(TIMEOUT, taken_b.ended).await.expect("B hangs up");
	}
	settled(&engine, &[]).await;
	sessions(&engine, 1).await;
	engine.send_to(vec![to_b]);
	let taken = take(&mut b).await;
	plays(&taken, (640, 360), None).await;
	settled(&engine, &[live]).await;
	sessions(&engine, 2).await;

	engine.end_stream().await.expect("the stream ends");
	shutdown_engine(engine).await;
}

/// Wait until every destination of `engine` is in a state `wanted` picks, in
/// order.
async fn settled(engine: &Engine, wanted: &[fn(&Sending) -> bool]) {
	let settle = async {
		loop {
			let now = engine.destinations();
			if now.len() == wanted.len() && now.iter().zip(wanted).all(|(now, wanted)| wanted(&now.state)) {
				return;
			}
			kio::clock::sleep(Duration::from_millis(20)).await;
		}
	};
	if kio::clock::timeout(TIMEOUT, settle).await.is_err() {
		panic!("never settled: {:?}", engine.destinations());
	}
}

/// Wait until `engine` holds `count` encode sessions.
async fn sessions(engine: &Engine, count: usize) {
	let opened = async {
		while engine.stats.sessions.open() != count {
			kio::clock::sleep(Duration::from_millis(20)).await;
		}
	};
	if kio::clock::timeout(TIMEOUT, opened).await.is_err() {
		panic!("{} sessions, not {count}", engine.stats.sessions.open());
	}
}

fn live(state: &Sending) -> bool {
	*state == Sending::Live
}

/// The program goes out to every server at once, each as it asks: two that ask
/// for the same from one encoder, another from its own, scaled, and between
/// bars where the canvas has another shape. On air, one dropped hangs up and
/// ends its encoder while the rest go on uninterrupted, one that cannot work
/// says so alone, and ending the stream ends each cleanly.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
async fn servers_take_the_program_beside_a_relay() {
	let (relay, routes, _config) = test_relay().await;
	let dir = tempfile::tempdir().unwrap();
	let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
	let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
	// Four by three, where a server takes sixteen by nine.
	let mut show = red_canvas();
	show.canvas.width = 480;
	show.scenes[0].items[0].rect = moq_scene::Rect::fill(&show.canvas);
	let engine = start(gpu, Vec::new(), dir.path(), autosave, show)
		.await
		.expect("the studio starts");

	let encode = Encode {
		lines: 360,
		// More than the canvas draws, which caps it.
		framerate: 60,
		bitrate: 800,
		keyframe: Duration::from_secs(1),
		..Encode::default()
	};
	let small = Encode {
		lines: 240,
		framerate: 15,
		..encode
	};
	let (mut a, to_a) = server("A", encode).await;
	let (mut b, to_b) = server("B", encode.at(30)).await;
	let (mut c, to_c) = server("C", small).await;
	let broken = Output {
		id: Id::fresh(),
		name: "D".into(),
		encode,
		audio: AudioCodec::Opus,
		url: to_a.url.clone(),
		endpoint: Err(NoEndpoint::Invalid("it has no key".into())),
	};
	let destination = Destination {
		relays: vec![relay],
		broadcast: "studio".into(),
		on_demand: false,
		outputs: vec![to_a.clone(), to_b.clone(), to_c, broken.clone()],
	};
	engine.go_live(destination).await.expect("the program goes live");
	let (taken_a, taken_b, taken_c) = tokio::join!(take(&mut a), take(&mut b), take(&mut c));
	tokio::join!(
		plays(&taken_a, (640, 360), Some((20, 180))),
		plays(&taken_b, (640, 360), Some((20, 180))),
		plays(&taken_c, (426, 240), Some((10, 120))),
	);
	let (_, _, catalog) = routed(&routes, "studio").await;
	assert_eq!(catalog.video.renditions.len(), 2, "viewers are offered none of theirs");
	settled(
		&engine,
		&[live, live, live, |state| {
			*state == Sending::Failed("it has no key".into())
		}],
	)
	.await;
	// The program's, the one two servers share, and the small one.
	sessions(&engine, 3).await;

	// The rest again: the one that failed still does, and the first two
	// connections close. The other's key cannot be read now, which is no
	// reason to hang up on it.
	let locked = Output {
		endpoint: Err(NoEndpoint::Unread("the store is locked".into())),
		..to_b.clone()
	};
	engine.send_to(vec![broken, locked.clone()]);
	let hung_up = |taken: Taken| async move { kio::clock::timeout(TIMEOUT, taken.ended).await.expect("it hangs up") };
	let _ = hung_up(taken_a).await;
	let _ = hung_up(taken_c).await;
	sessions(&engine, 2).await;
	settled(&engine, &[|state| matches!(state, Sending::Failed(_)), live]).await;
	assert!(!taken_b.ended.is_finished(), "the other goes on");
	plays(&taken_b, (640, 360), None).await;
	// Nor once it can, as it is the same.
	engine.send_to(vec![to_b]);
	settled(&engine, &[live]).await;
	assert!(!taken_b.ended.is_finished(), "it still goes on");

	// Back again, through the encoder the other holds.
	engine.send_to(vec![to_a]);
	let taken_a = take(&mut a).await;
	plays(&taken_a, (640, 360), None).await;
	let _ = hung_up(taken_b).await;
	settled(&engine, &[live]).await;
	sessions(&engine, 2).await;

	engine.end_stream().await.expect("the stream ends");
	assert!(hung_up(taken_a).await.unwrap(), "it is told the stream ended");
	assert!(engine.destinations().is_empty());
	sessions(&engine, 0).await;
	shutdown_engine(engine).await;
}

/// A server is sent the program no faster than it is drawn, as it changes on
/// air: one that asks for more is dialed again at the new rate, and one that
/// asks for less goes on.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
async fn servers_follow_the_frame_rate() {
	let (relay, _routes, _config) = test_relay().await;
	let dir = tempfile::tempdir().unwrap();
	let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
	let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
	let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
		.await
		.expect("the studio starts");
	let fast = Encode {
		lines: 360,
		framerate: 60,
		bitrate: 800,
		..Encode::default()
	};
	let ((mut a, to_a), (mut b, to_b)) = (server("Fast", fast).await, server("Slow", fast.at(10)).await);
	let destination = Destination {
		relays: vec![relay],
		broadcast: "studio".into(),
		on_demand: false,
		outputs: vec![to_a, to_b],
	};
	engine.go_live(destination).await.expect("the program goes live");
	let (taken_a, taken_b) = tokio::join!(take(&mut a), take(&mut b));
	settled(&engine, &[live, live]).await;

	{
		let mut state = engine.state.lock().unwrap();
		let mut draft = state.collection().draft("Slow the canvas");
		let canvas = moq_scene::Canvas {
			framerate: 15,
			..state.collection().canvas
		};
		assert_ne!(canvas, state.collection().canvas);
		draft.set_canvas(canvas).unwrap();
		state.commit(draft, None).unwrap();
	}
	let _ = kio::clock::timeout(TIMEOUT, taken_a.ended).await.expect("it hangs up");
	let taken_a = take(&mut a).await;
	plays(&taken_a, (640, 360), None).await;
	settled(&engine, &[live, live]).await;
	assert!(!taken_b.ended.is_finished(), "the other goes on");

	engine.end_stream().await.expect("the stream ends");
	shutdown_engine(engine).await;
}

/// A server that takes the portrait picture waits for the show to have one,
/// which then reaches it, and is hung up on once the show has none.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
async fn a_portrait_server_waits_for_the_picture() {
	let (relay, _routes, _config) = test_relay().await;
	let dir = tempfile::tempdir().unwrap();
	let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
	let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
	let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
		.await
		.expect("the studio starts");
	let encode = Encode {
		format: moq_scene::Format::Portrait,
		lines: 360,
		framerate: 30,
		bitrate: 800,
		..Encode::default()
	};
	let (mut server, output) = server("Tall", encode).await;
	let destination = Destination {
		relays: vec![relay],
		broadcast: "studio".into(),
		on_demand: false,
		outputs: vec![output],
	};
	engine.go_live(destination).await.expect("the program goes live");
	let waiting = |state: &Sending| *state == Sending::Waiting;
	settled(&engine, &[waiting]).await;

	let portrait = |on: bool| {
		let mut state = engine.state.lock().unwrap();
		let mut draft = state.collection().draft("Portrait");
		draft.set_portrait(on).unwrap();
		state.commit(draft, None).unwrap();
	};
	portrait(true);
	let taken = take(&mut server).await;
	plays(&taken, (360, 640), None).await;
	settled(&engine, &[live]).await;

	portrait(false);
	let _ = kio::clock::timeout(TIMEOUT, taken.ended).await.expect("it hangs up");
	settled(&engine, &[waiting]).await;

	engine.end_stream().await.expect("the stream ends");
	shutdown_engine(engine).await;
}
