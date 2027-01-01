//! What each video frame costs to reach every RTMP destination, over loopback.
//!
//! `fan_out` sweeps concurrent broadcasts (1, 8, 32) by destinations per broadcast (1, 4, 16).
//! Every broadcast is a 720p stream with audio. A call writes one frame of each and returns once
//! every server has another frame. An RTMP publisher sends media as fast as it plays, so a call
//! takes one frame interval, 33 ms, for as long as every destination keeps up, and fails once one
//! does not. What the sweep compares is the CPU time and instructions of each call, which count
//! the servers too: they read on a thread of their own.
//!
//! Run with `nix run .#swole -- bench -p moq-egress --all-details`.

#[path = "../tests/support/mod.rs"]
mod support;

use std::fmt;
use std::time::Duration;

use moq_egress::{Destination, Dialer, Egress, Endpoint, Target};
use moq_rtmp::{MessageKind, Request, Server};
use support::{HD, Show};
use tokio::runtime::Runtime;

/// 30 fps, as [`Show`] writes.
const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 30);

/// How many frames behind the source each server may be, past what the muxer holds to interleave
/// audio and video.
const HELD: u64 = 3;

/// Longer than any call takes, so a stall fails instead of hanging.
const LIMIT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy)]
struct Case {
	broadcasts: usize,
	destinations: usize,
}

impl fmt::Display for Case {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{}broadcasts-{}destinations", self.broadcasts, self.destinations)
	}
}

fn cases() -> impl Iterator<Item = Case> {
	[1, 8, 32].into_iter().flat_map(|broadcasts| {
		[1, 4, 16].map(|destinations| Case {
			broadcasts,
			destinations,
		})
	})
}

/// Every broadcast live at all its destinations.
struct Fixture {
	runtime: Runtime,
	/// Where the servers read.
	_servers: Runtime,
	shows: Vec<Show>,
	/// How many frames each server has, counted from the first one written.
	received: Vec<kio::Consumer<u64>>,
	/// How many frames each broadcast has written.
	written: u64,
	_destinations: Vec<Destination>,
}

fn setup(case: Case) -> Fixture {
	kio::clock::host_time(); // real sockets
	let runtime = tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()
		.expect("a runtime");
	let servers = tokio::runtime::Builder::new_multi_thread()
		.worker_threads(1)
		.enable_all()
		.build()
		.expect("a runtime");
	let mut fixture = Fixture {
		shows: Vec::new(),
		received: Vec::new(),
		written: 0,
		_destinations: Vec::new(),
		runtime,
		_servers: servers,
	};
	let mut config = moq_egress::Config::default();
	config.policy = kuic_sock::DialPolicy::any();
	let dialer = Dialer::new(config).expect("a dialer");
	for broadcast in 0..case.broadcasts {
		let path = format!("live/{broadcast}");
		let origin = {
			let _entered = fixture.runtime.enter();
			moq_tokio::origin::spawn()
		};
		fixture.shows.push(Show::open(&origin, &path, HD));
		let consumer = origin.consume();
		let resolved = fixture.runtime.block_on(consumer.request(path.as_str(), None));
		let _entered = fixture.runtime.enter();
		let egress = Egress::new(&dialer, consumer, resolved.expect("the broadcast")).expect("an egress");
		for _ in 0..case.destinations {
			let (url, received) = serve(&fixture._servers);
			let endpoint = Endpoint::rtmp(url.parse().expect("a URL"), "key").expect("an endpoint");
			fixture._destinations.push(egress.add(Target::new(endpoint)));
			fixture.received.push(received);
		}
	}
	// Past every server's first keyframe, so each call after this is the steady state. Written as
	// fast as it plays, since the publishers would only fall behind a source that runs ahead.
	while fixture.received.iter().any(|received| *received.read() == 0) {
		fixture.write();
		fixture.runtime.block_on(async { kio::clock::sleep(FRAME).await });
	}
	fixture
}

/// Take one publish, reporting the timestamp of its newest video frame as a count of frames.
fn serve(servers: &Runtime) -> (String, kio::Consumer<u64>) {
	let mut server = servers
		.block_on(Server::bind("127.0.0.1:0".parse().expect("an address")))
		.expect("bind");
	let url = format!("rtmp://{}/live", server.local_addr().expect("bound"));
	let producer = kio::Producer::new(0);
	let received = producer.consume();
	servers.spawn(async move {
		let Request::Publish(publish) = server.accept().await else {
			panic!("expected a publish");
		};
		let mut published = publish.open().await.expect("accept");
		while let Ok(Some(message)) = published.next().await {
			if message.kind == MessageKind::Video && !message.is_sequence_header() {
				// Timestamps are whole milliseconds, so a frame's index rounds back up.
				let frame = u64::from(message.timestamp) * 30 / 1000 + 1;
				*producer.write().ok().expect("open") = frame;
			}
		}
	});
	(url, received)
}

impl Fixture {
	/// Write the next frame of every broadcast.
	fn write(&mut self) {
		self.written += 1;
		for show in &mut self.shows {
			show.advance(Duration::from_secs(self.written) / 30);
		}
	}
}

#[swole::bench(args = cases(), setup = setup)]
fn fan_out(fixture: &mut Fixture) {
	fixture.write();
	let due = fixture.written - HELD;
	let received = &fixture.received;
	let arrived = async {
		for received in received {
			let arrived = kio::wait(|waiter| {
				received.poll(waiter, |frame| match **frame >= due {
					true => std::task::Poll::Ready(()),
					false => std::task::Poll::Pending,
				})
			});
			arrived.await.ok().expect("the server hung up");
		}
	};
	fixture
		.runtime
		.block_on(async { kio::clock::timeout(LIMIT, arrived).await })
		.expect("a destination stalled");
}

fn main() {
	swole::main();
}
