//! What a server that stops reading costs: its own media, and no memory.
//!
//! Alone in its binary, since it counts everything the process has allocated.

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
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
	let Request::Publish(publish) = server.accept().await else {
		panic!("expected a publish");
	};
	let mut stream = publish.open().await.expect("accept");
	// Wait for both exporters to start before advancing media time.
	let header = stream.next().await.expect("read").expect("live");
	assert!(header.is_sequence_header());
	stream
}

// Keep the clock driver and exporters on one thread. Advancing time in the middle of
// an exporter poll can shift its release clock past the frame we stop to wait for.
#[tokio::test]
async fn a_stalled_server_costs_no_memory() {
	// Bound real socket I/O on the host clock, even while the media clock stands still.
	kio::clock::host_time();
	kio::clock::timeout(Duration::from_secs(10), stream())
		.await
		.expect("RTMP timed out");
}

async fn stream() {
	let clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	// By default an origin keeps half a minute of media for late readers, which would hide what a
	// slow one holds.
	let mut cache = origin::Config::default();
	cache.pool = cache::Pool::new(cache::Config::default().with_expiry(Duration::from_millis(500)));
	let pool = cache.pool.clone();
	let origin = moq_tokio::origin::spawn_config(cache);
	let mut show = Show::open(&origin, "live/cam", HEAVY);
	show.advance(Duration::from_millis(1));
	let broadcast = origin.consume().request("live/cam", None).await.expect("the broadcast");
	let mut config = Config::default();
	config.policy = kuic_sock::DialPolicy::any();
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
	// Read the header, then no media.
	let _stuck = accept(&mut servers[1]).await;

	// A delayed task used to publish a burst before sampling, and a late cache sweep
	// could keep a whole extra 7.5 MB video group. Step both on the same clock.
	let (settle, total) = (Duration::from_secs(3), Duration::from_secs(6));
	let step = Duration::from_millis(10);
	let delay = Duration::from_millis(500); // moq_rtmp::Push's default release delay
	let (mut settled, mut peak, mut elapsed) = (0, 0, Duration::ZERO);
	let (mut got, mut stuck_at) = (0, 0);
	while elapsed < total {
		elapsed += step;
		let now = clock.advance(step).expect("clock range");
		pool.poll(now, &kio::Waiter::noop());
		show.advance(elapsed);

		// Drain every video frame due on the healthy socket before counting the heap.
		// Show starts at timestamp zero and publishes 30 fps.
		let due = (elapsed.saturating_sub(delay).as_millis() * 30).div_ceil(1000);
		while got < due {
			let message = fine.next().await.expect("read").expect("live");
			if message.kind == MessageKind::Video && !message.is_sequence_header() {
				got += 1;
			}
		}
		// Let the exporters poll at this instant before advancing to the next one.
		tokio::task::yield_now().await;
		let live = LIVE.load(Ordering::Relaxed);
		if elapsed < settle {
			settled = settled.max(live);
			stuck_at = stuck_at.max(destinations[1].stats().bytes);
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
	// The drain loop above required every healthy video frame due after the release delay.
}
