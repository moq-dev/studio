//! What a server that stops reading costs: its own media, and no memory.
//!
//! Alone in its binary, since it counts everything the process has allocated.

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use moq_egress::{Config, Dialer, Egress, Endpoint, State, Target};
use moq_net::{cache, origin};
use moq_rtmp::{MessageKind, Published, Request, Server};
use support::{HEAVY, Show};

/// The heap in use.
static LIVE: AtomicUsize = AtomicUsize::new(0);

struct Counting;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

// SAFETY: every call goes to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
	unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
		LIVE.fetch_add(layout.size(), Ordering::Relaxed);
		// SAFETY: the caller's.
		unsafe { System.alloc(layout) }
	}

	unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
		LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
		// SAFETY: the caller's.
		unsafe { System.dealloc(pointer, layout) }
	}
}

async fn accept(server: &mut Server) -> Published {
	let request = kio::clock::timeout(Duration::from_secs(10), server.accept()).await;
	let Request::Publish(publish) = request.expect("timed out") else {
		panic!("expected a publish");
	};
	publish.open().await.expect("accept")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_server_costs_no_memory() {
	kio::clock::host_time(); // real sockets
	// By default an origin keeps half a minute of media for late readers, which would hide what a
	// slow one holds.
	let mut cache = origin::Config::default();
	cache.pool = cache::Pool::new(cache::Config::default().with_expiry(Duration::from_millis(500)));
	let origin = moq_tokio::origin::spawn_config(cache);
	let mut show = Show::open(&origin, "live/cam", HEAVY);
	show.advance(Duration::from_millis(1));
	let broadcast = origin.consume().request("live/cam", None).await.expect("the broadcast");
	let mut config = Config::default();
	// Never give up on it here, so it stays stalled.
	config.stall = Duration::from_secs(600);
	let egress = Egress::new(&Dialer::new(config).unwrap(), origin.consume(), broadcast).unwrap();

	let mut servers = Vec::new();
	let mut destinations = Vec::new();
	for key in ["fine", "stuck"] {
		let server = Server::bind("127.0.0.1:0".parse().unwrap()).await.expect("bind");
		let url = format!("rtmp://{}/live", server.local_addr().unwrap());
		destinations.push(egress.add(Target::new(Endpoint::rtmp(url.parse().unwrap(), key).unwrap())));
		servers.push(server);
	}
	let mut fine = accept(&mut servers[0]).await;
	// Accepted, then never read.
	let _stuck = accept(&mut servers[1]).await;

	let frames = Arc::new(AtomicUsize::new(0));
	let counted = frames.clone();
	let reading = tokio::spawn(async move {
		while let Ok(Some(message)) = fine.next().await {
			if message.kind == MessageKind::Video && !message.is_sequence_header() {
				counted.fetch_add(1, Ordering::Relaxed);
			}
		}
	});

	// The socket's buffers and the broadcast's cache fill first, then 45 MB more goes by.
	let (settle, total) = (Duration::from_millis(3000), Duration::from_secs(6));
	let (mut settled, mut peak, mut elapsed) = (0, 0, Duration::ZERO);
	let start = kio::clock::Instant::now();
	let mut stuck_at = 0;
	while elapsed < total {
		kio::clock::sleep(Duration::from_millis(10)).await;
		elapsed = start.elapsed().min(total);
		show.advance(elapsed);
		let live = LIVE.load(Ordering::Relaxed);
		if elapsed < settle {
			settled = settled.max(live);
			stuck_at = destinations[1].stats().bytes;
		} else {
			peak = peak.max(live);
		}
	}

	// It did stall, and the heap kept none of what it missed since.
	let (fine, stuck) = (destinations[0].stats(), destinations[1].stats());
	assert_eq!(destinations[1].state(), State::Live);
	assert_eq!(stuck.bytes, stuck_at, "it was still reading");
	assert!(fine.bytes > stuck.bytes + 45_000_000, "{fine:?} {stuck:?}");
	assert!(peak < settled + 5_000_000, "the heap grew from {settled} to {peak}");
	// The other server missed nothing.
	let sent = (total.as_secs() * 30) as usize;
	let got = frames.load(Ordering::Relaxed);
	assert!(got + 30 >= sent, "{got} of {sent} frames");
	reading.abort();
}
