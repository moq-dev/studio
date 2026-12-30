//! Broadcasts sent to real RTMP and WHIP servers on loopback.

mod support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use moq_egress::{Backoff, Config, Destination, Dialer, Egress, Endpoint, State, Target};
use moq_mux::catalog::{self, CatalogFormat, Stream, hang::Catalog};
use moq_mux::select;
use moq_net::{Path, broadcast, origin};
use moq_rtmp::{MessageKind, Published, Request, Server};
use support::{HD, HEAVY, Show, Weight};

/// Longer than any wait here takes, so a lost wakeup fails rather than hangs.
const LIMIT: Duration = Duration::from_secs(10);

async fn within<T>(future: impl Future<Output = T>) -> T {
	kio::clock::timeout(LIMIT, future).await.expect("timed out")
}

/// Redials soon, and gives up on a stalled endpoint in seconds.
fn config() -> Config {
	let mut backoff = Backoff::default();
	backoff.initial = Duration::from_millis(50);
	backoff.max = Duration::from_millis(200);
	let mut config = Config::default();
	config.backoff = backoff;
	config.stall = Duration::from_secs(2);
	config.policy = kuic_sock::DialPolicy::any();
	config
}

/// A broadcast that plays until this drops.
struct Stage {
	origin: origin::Producer,
	stop: Option<tokio::sync::oneshot::Sender<()>>,
	show: tokio::task::JoinHandle<()>,
}

impl Stage {
	fn new() -> Self {
		Self::playing(HD)
	}

	fn playing(weight: Weight) -> Self {
		kio::clock::host_time(); // real sockets
		let origin = moq_tokio::origin::spawn();
		let mut show = Show::open(&origin, "live/cam", weight);
		let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
		let show = tokio::spawn(async move {
			tokio::select! {
				() = show.play(LIMIT * 2) => {}
				_ = stopped => {}
			}
			show.finish().await;
		});
		Self {
			origin,
			stop: Some(stop),
			show,
		}
	}

	async fn broadcast(&self) -> broadcast::Consumer {
		let request = self.origin.consume().request("live/cam", None);
		within(request).await.expect("the broadcast")
	}

	async fn egress(&self, config: Config) -> Egress {
		let dialer = Dialer::new(config).expect("a dialer");
		Egress::new(&dialer, self.origin.consume(), self.broadcast().await).expect("an egress")
	}

	/// End the broadcast cleanly, returning once every reader had time to finish.
	fn finish(&mut self) {
		self.stop.take().expect("ended once").send(()).expect("still playing");
	}
}

impl Drop for Stage {
	fn drop(&mut self) {
		self.show.abort();
	}
}

/// An RTMP server, and the target that publishes to it on `key`.
async fn server(key: &str) -> (Server, Target) {
	let server = Server::bind("127.0.0.1:0".parse().unwrap()).await.expect("bind");
	let url = format!("rtmp://{}/live", server.local_addr().expect("address"));
	let endpoint = Endpoint::rtmp(url.parse().unwrap(), key).expect("an endpoint");
	(server, Target::new(endpoint))
}

/// The next publish that reaches `server`.
async fn publish(server: &mut Server) -> moq_rtmp::Publish {
	match within(server.accept()).await {
		Request::Publish(publish) => publish,
		_ => panic!("expected a publish"),
	}
}

async fn accept(server: &mut Server) -> Published {
	publish(server).await.open().await.expect("accept")
}

/// Read until `count` messages of each kind arrived, returning each kind's timestamps.
async fn read(published: &mut Published, count: usize) -> BTreeMap<&'static str, Vec<u32>> {
	let mut read = BTreeMap::from([("audio", Vec::new()), ("video", Vec::new())]);
	while read.values().any(|kind| kind.len() < count) {
		let message = within(published.next()).await.expect("read").expect("still live");
		let kind = match message.kind {
			MessageKind::Audio => "audio",
			MessageKind::Video => "video",
			_ => continue,
		};
		read.get_mut(kind).expect("a kind").push(message.timestamp);
	}
	read
}

/// Wait until `destination` is in a state `wanted` picks.
async fn until(destination: &mut Destination, wanted: impl Fn(&State) -> bool) -> State {
	within(async {
		loop {
			let state = destination.next().await.expect("not final yet");
			if wanted(&state) {
				return state;
			}
		}
	})
	.await
}

/// Serve `source` at `live/tap` of a new origin, counting how often each of its tracks is asked
/// for.
fn tap(source: broadcast::Consumer) -> (origin::Producer, origin::Route, Arc<Mutex<BTreeMap<String, usize>>>) {
	let origin = moq_tokio::origin::spawn();
	let route = origin.route("live/tap", Default::default()).expect("a free path");
	let counts = Arc::new(Mutex::new(BTreeMap::new()));
	let (mut requests, counted) = (route.broadcast().requests(), counts.clone());
	tokio::spawn(async move {
		while let Ok(request) = requests.requested_track().await {
			*counted.lock().unwrap().entry(request.name().to_string()).or_default() += 1;
			let track = source.track(request.name()).expect("a track");
			tokio::spawn(async move {
				let producer = request.accept(track.info().await.expect("info"));
				// append_group requires increasing starts. An arrival-order reader
				// drains a backlog newest first, which would drop this producer and
				// make the tap count a fresh request for the same track.
				let mut groups = track.subscribe(None).await.expect("subscribe").ordered();
				while let Ok(Some(mut group)) = groups.next_group().await {
					let Ok(Some(first)) = group.read_frame().await else {
						continue;
					};
					let Ok(mut copy) = producer.append_group(first) else {
						return;
					};
					tokio::spawn(async move {
						while let Ok(Some(frame)) = group.read_frame().await {
							copy.write_frame(frame).expect("copy");
						}
						let end = copy.latest().expect("a timed track").value();
						copy.finish_at(end).expect("finish");
					});
				}
			});
		}
	});
	route.announce().expect("announce");
	(origin, route, counts)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn many_destinations_read_the_broadcast_once() {
	let stage = Stage::new();
	let (origin, _route, counts) = tap(stage.broadcast().await);
	let broadcast = within(origin.consume().request("live/tap", None))
		.await
		.expect("the tap");
	let egress = Egress::new(&Dialer::new(config()).unwrap(), origin.consume(), broadcast).unwrap();

	let mut destinations = Vec::new();
	for index in 0..4 {
		let (mut server, target) = server(&format!("key-{index}")).await;
		let destination = egress.add(target);
		destinations.push(tokio::spawn(async move {
			let mut published = accept(&mut server).await;
			assert_eq!(published.stream_key(), format!("key-{index}"));
			assert!(published.tc_url().expect("a tcUrl").ends_with("/live"));
			let read = read(&mut published, 60).await;
			for (kind, times) in read {
				assert!(times.is_sorted(), "{kind} out of order");
			}
			(destination, published)
		}));
	}
	for destination in destinations {
		let (mut destination, _published) = destination.await.expect("a destination");
		until(&mut destination, |state| *state == State::Live).await;
		let stats = destination.stats();
		assert!(stats.frames > 0 && stats.bytes > stats.frames, "{stats:?}");
	}

	let counts = counts.lock().unwrap();
	assert_eq!(counts.len(), 3, "the catalog, video, and audio: {counts:?}");
	assert!(counts.values().all(|count| *count == 1), "{counts:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_destination_takes_only_what_it_names() {
	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let (mut server, target) = server("key").await;
	let _destination = egress.add(
		target
			.with_renditions(select::Broadcast::default().audio(Default::default()))
			.unwrap(),
	);
	let mut published = accept(&mut server).await;
	for _ in 0..20 {
		let message = within(published.next()).await.unwrap().expect("live");
		assert_ne!(message.kind, MessageKind::Video);
	}
}

/// A rejected key is not worth asking about again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_key_is_final() {
	let stage = Stage::new();
	let (origin, _route, counts) = tap(stage.broadcast().await);
	let broadcast = within(origin.consume().request("live/tap", None)).await.unwrap();
	let egress = Egress::new(&Dialer::new(config()).unwrap(), origin.consume(), broadcast).unwrap();
	let (mut server, target) = server("sekrit").await;
	let destination = egress.add(target);
	publish(&mut server)
		.await
		.reject("no such stream: sekrit")
		.await
		.unwrap();

	let State::Failed { error, .. } = within(destination.closed()).await else {
		panic!("expected a refusal: {:?}", destination.state());
	};
	assert!(error.contains("no such stream"), "{error}");
	assert!(!error.contains("sekrit"), "{error}");
	let again = kio::clock::timeout(Duration::from_secs(1), server.accept()).await;
	assert!(again.is_err(), "it dialed again");
	assert_eq!(
		counts.lock().unwrap().len(),
		1,
		"only the catalog may be requested before acceptance"
	);
}

/// Some servers answer a bad key by hanging up rather than saying so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hanging_up_on_the_first_publish_is_a_refusal() {
	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let (mut server, target) = server("key").await;
	let destination = egress.add(target);
	drop(publish(&mut server).await);
	assert!(matches!(within(destination.closed()).await, State::Failed { .. }));
}

/// A server that never answers has not refused the key, which it may not even have been sent, as
/// when it is starting or overloaded: one that is silent, one that hangs up before it speaks, and
/// one that hears the publish and says nothing.
#[tokio::test(start_paused = true)]
async fn a_server_that_never_answers_is_redialed() {
	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let raw = async |hangs_up: bool| {
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let url = format!("rtmp://{}/live", listener.local_addr().unwrap());
		tokio::spawn(async move {
			let mut held = Vec::new();
			while let Ok((socket, _)) = listener.accept().await {
				held.extend((!hangs_up).then_some(socket));
			}
		});
		Target::new(Endpoint::rtmp(url.parse().unwrap(), "key").unwrap())
	};
	let (mut deaf, to_deaf) = server("key").await;
	let deaf = tokio::spawn(async move { (publish(&mut deaf).await, std::future::pending::<()>().await) });
	let targets = [
		("silent", raw(false).await),
		("gone", raw(true).await),
		("deaf", to_deaf),
	];
	for (name, mut destination) in targets.map(|(name, target)| (name, egress.add(target))) {
		let answered = async {
			loop {
				match destination.next().await.expect("not final yet") {
					State::Pending | State::Connecting => {}
					state => return state,
				}
			}
		};
		// More than the crate waits for an answer, and less than the broadcast plays.
		let state = kio::clock::timeout(Duration::from_secs(18), answered)
			.await
			.expect(name);
		assert!(matches!(state, State::Retrying { .. }), "{name}: {state:?}");
	}
	deaf.abort();
}

/// A server that took the key once is dialed until it takes it again, even through a refusal,
/// which one still holding the dropped session gives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_destination_is_redialed() {
	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let (mut server, target) = server("key").await;
	let mut destination = egress.add(target);

	let mut first = accept(&mut server).await;
	read(&mut first, 10).await;
	drop(first);
	let state = until(&mut destination, |state| matches!(state, State::Retrying { .. })).await;
	assert!(!state.is_final());
	publish(&mut server).await.reject("already publishing").await.unwrap();

	let mut second = accept(&mut server).await;
	read(&mut second, 10).await;
	until(&mut destination, |state| *state == State::Live).await;
}

/// An address nothing answers yet is dialed until something does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreachable_server_is_redialed() {
	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let (server, target) = server("key").await;
	let address = server.local_addr().unwrap();
	drop(server);
	let mut destination = egress.add(target);
	until(&mut destination, |state| matches!(state, State::Retrying { .. })).await;

	let mut server = Server::bind(address).await.expect("the same port");
	let mut published = accept(&mut server).await;
	read(&mut published, 10).await;
	until(&mut destination, |state| *state == State::Live).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_a_destination_hangs_up_and_spares_the_rest() {
	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let ((mut a, to_a), (mut b, to_b)) = (server("a").await, server("b").await);
	let (gone, _kept) = (egress.add(to_a), egress.add(to_b));
	let (mut a, mut b) = (accept(&mut a).await, accept(&mut b).await);
	tokio::join!(read(&mut a, 10), read(&mut b, 10));

	drop(gone);
	within(async { while let Ok(Some(_)) = a.next().await {} }).await;
	// What is already added keeps sending without the egress.
	drop(egress);
	read(&mut b, 30).await;
}

/// An endpoint that took the broadcast is one whose refusal may be of the session it still holds,
/// so taking it away and adding it again, as to change what it is sent, does not end in one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_endpoint_added_again_outlasts_a_refusal() {
	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let (mut server, target) = server("key").await;
	let first = egress.add(target.clone());
	let mut published = accept(&mut server).await;
	read(&mut published, 10).await;
	drop(first);

	let mut again = egress.add(target);
	publish(&mut server).await.reject("already publishing").await.unwrap();
	until(&mut again, |state| matches!(state, State::Retrying { .. })).await;
	let mut published = accept(&mut server).await;
	read(&mut published, 10).await;
	until(&mut again, |state| *state == State::Live).await;
}

/// The end of the broadcast reaches the server as an unpublish, not a lost connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_broadcast_ending_unpublishes() {
	let mut stage = Stage::new();
	let egress = stage.egress(config()).await;
	let (mut server, target) = server("key").await;
	let mut destination = egress.add(target);
	let mut published = accept(&mut server).await;
	read(&mut published, 10).await;
	stage.finish();
	within(async { while let Ok(Some(_)) = published.next().await {} }).await;
	assert!(published.unpublished());
	until(&mut destination, |state| *state == State::Ended).await;
	assert_eq!(destination.next().await, None);
}

/// A server host's policy covers what an address resolves to, before anything is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_private_address_is_refused_by_policy() {
	let stage = Stage::new();
	let mut config = config();
	config.policy = kuic_sock::DialPolicy::public();
	let egress = stage.egress(config).await;
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let port = listener.local_addr().unwrap().port();
	let rtmp = |host: &str| Endpoint::rtmp(format!("rtmp://{host}:{port}/live").parse().unwrap(), "key").unwrap();
	let whip = |host: &str| Endpoint::whip(format!("http://{host}:{port}/whip").parse().unwrap()).unwrap();
	let refused = async {
		for endpoint in [
			rtmp("127.0.0.1"),
			rtmp("localhost"),
			whip("127.0.0.1"),
			whip("localhost"),
		] {
			let destination = egress.add(Target::new(endpoint.clone()));
			let state = within(destination.closed()).await;
			assert!(matches!(state, State::Failed { .. }), "{endpoint}: {state:?}");
		}
	};
	tokio::select! {
		() = refused => {}
		_ = listener.accept() => panic!("dialed a private address"),
	}
}

/// Serve RTMPS from a certificate the client is told to trust.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rtmps_checks_the_certificate() {
	let stage = Stage::new();
	let identity = moq_tokio::tls::Identity::generate(["localhost"]).expect("a certificate");
	let pin = identity.fingerprint().to_string();
	let mut listen = moq_tokio::tls::Listen::default();
	listen.identity = Some(identity);
	let tls = listen.server_config(vec![]).expect("a configuration");
	let (server, _) = server("key").await;
	let mut server = server.with_tls(moq_rtmp::Tls::Required(tls));
	let url = format!("rtmps://localhost:{}/live", server.local_addr().unwrap().port());
	let target = Target::new(Endpoint::rtmp(url.parse().unwrap(), "key").unwrap());

	// The system's roots know nothing of it.
	let mut untrusted = stage.egress(config()).await.add(target.clone());
	tokio::select! {
		state = until(&mut untrusted, |state| matches!(state, State::Retrying { .. })) => drop(state),
		_ = server.accept() => panic!("published to an untrusted server"),
	}
	drop(untrusted);

	let mut trusting = config();
	trusting.tls.fingerprint = vec![pin];
	let mut destination = stage.egress(trusting).await.add(target);
	let mut published = accept(&mut server).await;
	read(&mut published, 10).await;
	until(&mut destination, |state| *state == State::Live).await;
}

/// A server that takes the publish and then never reads again is given up on, while the rest
/// carry on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_server_is_redialed() {
	let stage = Stage::playing(HEAVY);
	let mut config = config();
	// Less than one stats sample, so the first sample without progress counts.
	config.stall = Duration::from_millis(500);
	let egress = stage.egress(config).await;
	let ((mut stuck, to_stuck), (mut fine, to_fine)) = (server("stuck").await, server("fine").await);
	let (mut stalled, _kept) = (egress.add(to_stuck), egress.add(to_fine));
	let mut fine = accept(&mut fine).await;
	let _held = accept(&mut stuck).await;
	let reading = tokio::spawn(async move { while let Ok(Some(_)) = fine.next().await {} });

	let state = until(&mut stalled, |state| matches!(state, State::Retrying { .. })).await;
	assert!(format!("{state:?}").contains("stopped taking"), "{state:?}");
	let mut again = accept(&mut stuck).await;
	read(&mut again, 10).await;
	until(&mut stalled, |state| *state == State::Live).await;
	assert!(!reading.is_finished());
}

/// A catalog that names another broadcast's video under a different rendition name.
async fn alias_video(stage: &Stage, name: &str) -> Catalog {
	let origin = stage.origin.consume();
	let broadcast = within(origin.request(format!("live/{name}"), None)).await.unwrap();
	let source = moq_mux::Source::new(origin, broadcast);
	let mut catalogs = source.catalog::<()>(CatalogFormat::Hang).await.unwrap();
	let mut listed = within(catalogs.next()).await.unwrap().expect("a catalog").value;
	let elsewhere = moq_net::path::Relative::new(&format!("./{name}")).unwrap();
	let video = std::mem::take(&mut listed.video.renditions);
	for (track, mut config) in video {
		config.track.get_or_insert(track);
		config.broadcast = Some(elsewhere.clone());
		listed.video.renditions.insert("renamed".into(), config);
	}
	listed.audio.renditions.clear();
	listed
}

/// A rendition's name need not be its track's, and an endpoint that stops reading one is still
/// found out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stall_shows_on_a_renamed_track() {
	let stage = Stage::playing(HEAVY);
	let listed = alias_video(&stage, "cam").await;
	stall_on_alias(&stage, listed, None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stall_follows_a_replacement_video_track() {
	let stage = Stage::playing(HEAVY);
	// The first track stays open but never advances again. Only the replacement
	// can prove the broadcast is still moving once the socket fills.
	let mut still = Show::open(&stage.origin, "live/still", HD);
	still.advance(Duration::from_millis(1));
	let initial = alias_video(&stage, "still").await;
	let replacement = alias_video(&stage, "cam").await;
	stall_on_alias(&stage, initial, Some(replacement)).await;
}

async fn stall_on_alias(stage: &Stage, listed: Catalog, replacement: Option<Catalog>) {
	// A broadcast of no media, that lists the other's.
	let route = stage
		.origin
		.route("live/alias", Default::default())
		.expect("a free path");
	let mut alias = catalog::Producer::new(&mut route.broadcast().clone(), catalog::Config::default()).unwrap();
	alias.mutate(|catalog| *catalog = listed, None).unwrap();
	route.announce().expect("announce");
	let broadcast = within(stage.origin.consume().request("live/alias", None))
		.await
		.expect("the alias");
	let mut config = config();
	config.stall = Duration::from_millis(500);
	let dialer = Dialer::new(config).unwrap();
	let egress = Egress::new(&dialer, stage.origin.consume(), broadcast).unwrap();

	let (mut stuck, target) = server("stuck").await;
	let mut destination = egress.add(
		target
			.with_renditions(select::Broadcast::default().video(Default::default()))
			.unwrap(),
	);
	let mut held = accept(&mut stuck).await;
	if let Some(replacement) = replacement {
		let header = within(held.next()).await.unwrap().expect("initial video");
		assert!(header.is_sequence_header());
		until(&mut destination, |state| *state == State::Live).await;
		alias.mutate(|catalog| *catalog = replacement, None).unwrap();
	}
	let state = until(&mut destination, |state| matches!(state, State::Retrying { .. })).await;
	assert!(format!("{state:?}").contains("stopped taking"), "{state:?}");
}

/// Serve WHIP from an origin of its own, returning it and the URL to publish `ingest` at.
async fn whip() -> (origin::Producer, String) {
	let origin = moq_tokio::origin::spawn();
	let server = moq_webrtc::Server::bind("127.0.0.1:0".parse().unwrap(), Default::default())
		.await
		.expect("bind");
	let router = server.publish_router(origin.clone(), Default::default(), None);
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let url = format!("http://{}/ingest", listener.local_addr().unwrap());
	tokio::spawn(async move { axum::serve(listener, router).await });
	(origin, url)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whip_endpoint_takes_the_stream() {
	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let (origin, url) = whip().await;
	let mut destination = egress.add(Target::new(Endpoint::whip(url.parse().unwrap()).unwrap()));
	until(&mut destination, |state| *state == State::Live).await;

	let path = Path::new("ingest").unwrap();
	let mut routes = origin.consume().announced();
	within(async {
		while origin.consume().request(&path, None).await.is_err() {
			routes.next().await;
		}
	})
	.await;
	let ingest = origin.consume().request(&path, None).await.expect("the ingest");
	let source = moq_mux::Source::new(origin.consume(), ingest);
	let mut catalogs = source.catalog::<()>(CatalogFormat::Hang).await.unwrap();
	within(async {
		loop {
			let catalog = catalogs.next().await.unwrap().expect("live").value;
			if !catalog.video.renditions.is_empty() && !catalog.audio.renditions.is_empty() {
				return;
			}
		}
	})
	.await;
}

/// An endpoint that takes the offer has not taken the stream until its peer connection is up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whip_endpoint_is_live_once_connected() {
	use axum::{Router, http::StatusCode, routing::post};
	use moq_webrtc::server::whip::{Request, accept};

	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let origin = moq_tokio::origin::spawn();
	let server = moq_webrtc::Server::bind("127.0.0.1:0".parse().unwrap(), Default::default())
		.await
		.expect("bind");
	let (answered, answers) = tokio::sync::oneshot::channel();
	let answered = Arc::new(Mutex::new(Some(answered)));
	// Its answer names no address to connect to.
	let handler = move |offer: String| async move {
		let response = accept(&server, Request::new(&origin, Path::new("ingest").unwrap(), &offer))
			.await
			.expect("accept");
		let lines = response.answer.split_inclusive("\r\n");
		let unreachable: String = lines.filter(|line| !line.starts_with("a=candidate")).collect();
		answered
			.lock()
			.unwrap()
			.take()
			.expect("one offer")
			.send(())
			.expect("still waiting");
		(StatusCode::CREATED, unreachable)
	};
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let url = format!("http://{}/whip", listener.local_addr().unwrap());
	tokio::spawn(async move { axum::serve(listener, Router::new().route("/whip", post(handler))).await });

	let destination = egress.add(Target::new(Endpoint::whip(url.parse().unwrap()).unwrap()));
	within(answers).await.expect("an offer");
	// Longer than its stats take to be read.
	kio::clock::sleep(Duration::from_millis(1500)).await;
	assert_eq!(destination.state(), State::Connecting);
}

/// A WHIP endpoint holds its session until told it is over, so one taken away is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whip_endpoint_taken_away_is_told() {
	use axum::{Router, http::StatusCode, routing::post};
	use moq_webrtc::server::whip::{Request, accept};

	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let origin = moq_tokio::origin::spawn();
	let server = moq_webrtc::Server::bind("127.0.0.1:0".parse().unwrap(), Default::default())
		.await
		.expect("bind");
	let offered = move |offer: String| async move {
		let request = Request::new(&origin, Path::new("ingest").unwrap(), &offer);
		let response = accept(&server, request).await.expect("accept");
		let answer = response.answer.clone();
		tokio::spawn(response.run());
		(StatusCode::CREATED, [("location", "/session")], answer)
	};
	let (told, mut tells) = tokio::sync::mpsc::unbounded_channel();
	let ended = move || async move {
		told.send(()).expect("still waiting");
		StatusCode::OK
	};
	let router = Router::new()
		.route("/whip", post(offered))
		.route("/session", axum::routing::delete(ended));
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let url = format!("http://{}/whip", listener.local_addr().unwrap());
	tokio::spawn(async move { axum::serve(listener, router).await });

	let mut destination = egress.add(Target::new(Endpoint::whip(url.parse().unwrap()).unwrap()));
	until(&mut destination, |state| *state == State::Live).await;
	assert!(tells.try_recv().is_err(), "it is still sent to");
	drop(destination);
	within(egress.drained()).await;
	tells.try_recv().expect("DELETE completed before shutdown");
}

/// A WHIP endpoint's refusal is final, and its trouble is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whip_status_decides_what_is_retried() {
	use axum::{Router, http::StatusCode, routing::post};

	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let router = Router::new()
		.route("/denied", post(|| async { StatusCode::FORBIDDEN }))
		.route("/busy", post(|| async { StatusCode::SERVICE_UNAVAILABLE }))
		.route("/slow", post(|| async { StatusCode::TOO_MANY_REQUESTS }));
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	tokio::spawn(async move { axum::serve(listener, router).await });
	for (path, refused) in [("denied", true), ("busy", false), ("slow", false)] {
		let endpoint = Endpoint::whip(format!("http://{address}/{path}").parse().unwrap()).unwrap();
		let mut destination = egress.add(Target::new(endpoint));
		let state = until(&mut destination, |state| {
			!matches!(state, State::Pending | State::Connecting)
		})
		.await;
		assert_eq!(state.is_final(), refused, "{path}: {state:?}");
	}
}

/// A WHIP address is often its key, in the path as much as in the query, so no log has it:
/// neither for a server that takes the stream nor for one that refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whip_key_is_never_logged() {
	use axum::{Router, http::StatusCode, routing::post};
	use moq_webrtc::server::whip::{Request, accept};
	use tracing_subscriber::fmt::MakeWriter;

	// Capture all workers. With cargo test other endpoints can log too,
	// so match this listener's refusal and use a key unique to this test.
	static LOG: Mutex<Vec<u8>> = Mutex::new(Vec::new());
	tracing_subscriber::fmt()
		.with_max_level(tracing::Level::INFO)
		.with_writer(|| LOG.make_writer())
		.try_init()
		.expect("install the egress log capture");

	let stage = Stage::new();
	let egress = stage.egress(config()).await;
	let ingest = moq_tokio::origin::spawn();
	let server = moq_webrtc::Server::bind("127.0.0.1:0".parse().unwrap(), Default::default())
		.await
		.expect("bind");
	let offered = move |offer: String| async move {
		let request = Request::new(&ingest, Path::new("ingest").unwrap(), &offer);
		let response = accept(&server, request).await.expect("accept");
		let answer = response.answer.clone();
		tokio::spawn(response.run());
		(StatusCode::CREATED, answer)
	};
	let router = Router::new()
		.route("/in/whip-secret", post(offered))
		.route("/refused/whip-secret", post(|| async { StatusCode::FORBIDDEN }));
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	tokio::spawn(async move { axum::serve(listener, router).await });

	let add = |path: &str| {
		let url = format!("http://{address}/{path}/whip-secret?token=whip-secret");
		egress.add(Target::new(Endpoint::whip(url.parse().unwrap()).unwrap()))
	};
	let (mut taken, refused) = (add("in"), add("refused"));
	until(&mut taken, |state| *state == State::Live).await;
	let state = within(refused.closed()).await;
	assert!(matches!(state, State::Failed { .. }), "{state:?}");

	let log = String::from_utf8(LOG.lock().unwrap().clone()).unwrap();
	let endpoint = format!("http://{address}");
	assert!(
		log.lines()
			.any(|line| line.contains("a destination refused the stream") && line.contains(&endpoint)),
		"{log}"
	);
	assert!(!log.contains("whip-secret"), "{log}");
}
