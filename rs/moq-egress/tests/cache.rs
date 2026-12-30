//! Cover the spawned origin driver separately from stall.rs's synchronous heap samples.

use std::task::Poll;
use std::time::Duration;

use moq_net::{Error, StreamError, Timestamp, cache, frame::Frame, origin, track};

#[tokio::test]
async fn the_origin_sweeps_idle_groups_without_more_writes() {
	let clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	let expiry = Duration::from_millis(500);
	let mut config = origin::Config::default();
	config.pool = cache::Pool::new(cache::Config::default().with_expiry(expiry));
	let origin = moq_tokio::origin::spawn_config(config);
	let route = origin.route("live/cam", Default::default()).unwrap();
	let track = route
		.broadcast()
		.create_track("video", track::Info::default().with_max_age(None))
		.unwrap();
	let frame = |i| Frame::new(Timestamp::unscaled(i), b"frame".as_slice());
	let idle = track.append_group(frame(0)).unwrap();
	// The latest group is exempt from idle expiry. Keep both writers alive.
	let edge = track.append_group(frame(1)).unwrap();
	let mut reader = idle.consume();
	assert!(reader.read_frame().await.unwrap().is_some());
	assert!(reader.poll_read_frame(&kio::Waiter::noop()).is_pending());

	// Run the driver at each half-window through the two-window retention
	// bound documented by cache::Config::with_expiry.
	tokio::task::yield_now().await;
	for _ in 0..4 {
		clock.advance(expiry / 2).unwrap();
		tokio::task::yield_now().await;
	}
	assert!(matches!(
		reader.poll_read_frame(&kio::Waiter::noop()),
		Poll::Ready(Err(Error::Stream(StreamError::Evicted)))
	));
	assert!(edge.consume().read_frame().await.unwrap().is_some());
}
