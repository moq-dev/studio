//! What reaches the log while sending to servers whose addresses are secret.
//!
//! Alone in its binary, since it reads everything the process logs.

mod support;

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{Router, http::StatusCode, routing::post};
use moq_egress::{Dialer, Egress, Endpoint, State, Target};
use moq_net::Path;
use moq_webrtc::server::whip::{Request, accept};
use support::{HD, Show};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl io::Write for Log {
	fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
		self.0.lock().unwrap().write(bytes)
	}

	fn flush(&mut self) -> io::Result<()> {
		Ok(())
	}
}

/// A WHIP address is often its key, in the path as much as in the query, so no log has it: not
/// of a server that takes the stream, nor of one that refuses it.
#[tokio::test(flavor = "multi_thread")]
async fn a_whip_key_is_never_logged() {
	kio::clock::host_time(); // real sockets
	let log = Log::default();
	let writer = log.clone();
	tracing_subscriber::fmt()
		.with_max_level(tracing::Level::INFO)
		.with_writer(move || writer.clone())
		.init();

	let origin = moq_tokio::origin::spawn();
	let mut show = Show::open(&origin, "live/cam", HD);
	show.advance(Duration::from_millis(1));
	let broadcast = origin.consume().request("live/cam", None).await.expect("the broadcast");
	let egress = Egress::new(&Dialer::new(Default::default()).unwrap(), origin.consume(), broadcast).unwrap();
	let playing = tokio::spawn(async move { show.play(Duration::from_secs(20)).await });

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
		.route("/in/sekrit", post(offered))
		.route("/refused/sekrit", post(|| async { StatusCode::FORBIDDEN }));
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	tokio::spawn(async move { axum::serve(listener, router).await });

	let add = |path: &str| {
		let url = format!("http://{address}/{path}/sekrit?token=sekrit");
		egress.add(Target::new(Endpoint::whip(url.parse().unwrap()).unwrap()))
	};
	let (mut taken, refused) = (add("in"), add("refused"));
	let settled = async {
		while taken.next().await.expect("not final") != State::Live {}
		refused.closed().await
	};
	let state = kio::clock::timeout(Duration::from_secs(10), settled)
		.await
		.expect("timed out");
	assert!(matches!(state, State::Failed { .. }), "{state:?}");
	playing.abort();

	let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
	assert!(log.contains("a destination refused the stream"), "{log}");
	assert!(!log.contains("sekrit"), "{log}");
}
