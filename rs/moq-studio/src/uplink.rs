//! Measure the uplink to the relay, for the go-live sheet's check.
//!
//! The bandwidth grant alone measures nothing: a congestion controller only
//! learns what the path carries while something is sent. So this publishes a
//! short probe broadcast, subscribes to it back through the relay so the relay
//! pulls it, reserves the most the stream could need so the transport probes
//! up to that, and reads the congestion controller's send-rate estimate.

use std::time::Duration;

use anyhow::Context;
use bytes::Bytes;
use moq_net::bandwidth::Rate;

/// How long the estimate is watched once the probe flows. The transport's probe
/// reaches its target within about five seconds of the path opening up.
pub const WINDOW: Duration = Duration::from_secs(6);

/// The least filler sent per second, until the estimate says more fits.
const FLOOR: Rate = Rate::from_kbps(500);

/// Filler frames per second.
const RATE: u32 = 30;

/// The probe's one track.
const TRACK: &str = "probe";

/// The start of the path the probe publishes at beneath the broadcast, with a
/// random suffix: a path of its own, so neither a viewer of the show nor one
/// of a scene published beneath it resolves the probe, yet one the relay's
/// token for the broadcast covers. Not dot-prefixed, which moq hides from
/// subscribers that do not opt in.
const PROBE: &str = "probe";

/// Publish a probe beneath the broadcast at `path` on the relay at `url` for
/// `window` once it flows, probing up to `ceiling`, and return the send-rate
/// estimate it ends with.
///
/// Fails, rather than guessing, when either connection fails, the relay never
/// delivers the probe back, or the transport reports no estimate (WebSocket
/// has none), saying which.
pub async fn measure(
	client: &moq_tokio::Client,
	url: url::Url,
	path: &str,
	ceiling: Rate,
	window: Duration,
) -> Result<Rate, Failure> {
	// Random without a dependency: each `RandomState` is seeded anew.
	let suffix = std::hash::BuildHasher::hash_one(&std::collections::hash_map::RandomState::new(), ());
	let probe = format!("{PROBE}-{suffix:016x}");
	let unmeasured = |err: anyhow::Error| Failure::Unmeasured(format!("{err:#}"));
	let path = moq_net::Path::new(path)
		.and_then(|path| path.join(&moq_net::Path::new(&probe)?))
		.with_context(|| format!("cannot probe beneath `{path}`"))
		.map_err(unmeasured)?;
	let publish = moq_tokio::origin::spawn();
	let publication = publish
		.route(path.clone(), moq_net::origin::RouteOptions::hidden())
		.context("cannot create the probe broadcast")
		.map_err(unmeasured)?;
	let track = publication
		.broadcast()
		.create_track(TRACK, None)
		.context("cannot create the probe track")
		.map_err(unmeasured)?;
	publication
		.announce()
		.context("cannot announce the probe")
		.map_err(unmeasured)?;

	// One-shot, so a relay that refuses either side ends the probe with its reason
	// instead of being redialed.
	let client = client.clone().with_reconnect(false);
	let publisher = client.clone().with_publisher(&publish).connect(url.clone());
	let subscribe = moq_tokio::origin::spawn();
	let viewer = client.with_subscriber(subscribe.clone()).connect(url);

	// The transport probes up to the reservations' sum, so the estimate can rise
	// past what the filler sends.
	let reservation = publisher.allocator().reserve(&track.demand(), ceiling);

	let measured = async {
		// The window starts when the probe comes back, so a slow dial does not eat it.
		let Ok(received) = kio::clock::timeout(window, receive(subscribe.consume(), &path)).await else {
			return Err(match connected(&publisher) && connected(&viewer) {
				true => Failure::Unmeasured(format!(
					"the relay did not deliver the probe back within {} s",
					window.as_secs()
				)),
				false => Failure::Unreached(format!("cannot connect to the relay within {} s", window.as_secs())),
			});
		};
		let mut groups = received.map_err(unmeasured)?;
		// Drain the probe so the relay keeps pulling it; only the window ends this.
		let drained: Result<anyhow::Result<std::convert::Infallible>, _> = kio::clock::timeout(window, async {
			loop {
				groups.recv_group().await?.context("the probe ended early")?;
			}
		})
		.await;
		if let Ok(Err(err)) = drained {
			return Err(unmeasured(err));
		}
		// The controller's estimate is already a maximum over its recent rounds.
		publisher.send_bandwidth().peek().ok_or_else(|| {
			Failure::Unmeasured("the relay connection reports no bandwidth estimate, as over WebSocket".into())
		})
	};

	let result = tokio::select! {
		result = ended(&publisher) => Err(Failure::Unreached(format!("the relay connection ended: {}", describe(result)))),
		result = ended(&viewer) => Err(Failure::Unreached(format!("the probe's viewer connection ended: {}", describe(result)))),
		Err(err) = fill(track, &reservation, ceiling) => Err(unmeasured(err)),
		result = measured => result,
	};
	publication.broadcast().close();
	result
}

/// Why the uplink was not measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
	/// The relay could not be dialed, or a connection to it ended.
	Unreached(String),
	/// The relay was reached, but gave no measurement, such as over
	/// WebSocket, which reports no estimate.
	Unmeasured(String),
}

impl std::fmt::Display for Failure {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::Unreached(why) | Self::Unmeasured(why) => f.write_str(why),
		}
	}
}

/// Wait for the probe through the relay, and subscribe to its track.
async fn receive(
	origin: moq_net::origin::Consumer,
	path: &moq_net::Path,
) -> anyhow::Result<moq_net::track::Subscriber> {
	let broadcast = origin
		.follow(path.clone(), None)?
		.available()
		.await?
		.expect("the first change is an instance");
	let mut track = broadcast.track(TRACK)?.subscribe(None).await?;
	// Wait for the first group, so the window measures data that flows.
	track.recv_group().await?.context("the probe ended before it began")?;
	Ok(track)
}

/// Send filler at the rate the estimate grants, between [`FLOOR`] and `ceiling`.
///
/// Returns only on an error, since the probe ends by dropping it.
async fn fill(
	track: moq_net::track::Producer,
	reservation: &moq_net::bandwidth::Reservation,
	ceiling: Rate,
) -> anyhow::Result<()> {
	let largest = (ceiling.as_bps() / 8 / u64::from(RATE)) as usize;
	let filler = Bytes::from(vec![0u8; largest.max(1)]);
	let mut clock = kio::clock::interval(Duration::from_secs(1) / RATE);
	clock.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
	let mut group: Option<moq_net::group::Producer> = None;
	let mut frames = 0;

	loop {
		clock.tick().await;
		let rate = reservation.rate().unwrap_or(FLOOR).clamp(FLOOR, ceiling);
		let size = (rate.as_bps() / 8 / u64::from(RATE)) as usize;
		let payload = filler.slice(..size.clamp(1, filler.len()));
		// The probe's track has no timescale, so its groups count up, and each
		// frame carries its group's key.
		let key = moq_net::Timestamp::unscaled(u64::from(frames / RATE));
		if frames % RATE == 0 {
			if let Some(done) = group.take() {
				moq_net::group::Producer::finish(done)?;
			}
			group = Some(track.append_group(moq_net::frame::Frame::new(key, payload))?);
		} else {
			let group = group.as_mut().expect("opened on the first frame");
			group.write_frame(moq_net::frame::Frame::new(key, payload))?;
		}
		frames += 1;
	}
}

/// Whether a session to the relay serves now, no replacement dialing.
fn connected(connection: &moq_tokio::Connecting) -> bool {
	matches!(connection.monitor().state().phase, moq_tokio::connection::Phase::Connected { .. })
}

/// Until `connection` stops: its first dial failing, or its loop giving up.
async fn ended(connection: &moq_tokio::Connecting) -> moq_tokio::Result<()> {
	connection.clone().await?.closed().await
}

fn describe(result: moq_tokio::Result<()>) -> String {
	match result {
		Ok(()) => "closed".into(),
		Err(err) => err.to_string(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The probe reaches a relay and comes back with the congestion
	/// controller's estimate.
	#[tokio::test(flavor = "multi_thread")]
	async fn measures_the_uplink_to_a_relay() {
		let _ = moq_tokio::crypto::install_default();
		let fixture = moq_relay::test_relay().await.expect("test relay");
		let ready = fixture.relay.ready();
		tokio::spawn(fixture.relay.run());
		ready.wait().await.expect("relay ready");

		let mut client = moq_tokio::connect::Config::default();
		client.tls.fingerprint = vec![fixture.fingerprint.clone()];
		let client = client.init(Default::default()).expect("client");

		let rate = measure(
			&client,
			fixture.url.clone(),
			"studio",
			Rate::from_mbps(10),
			Duration::from_secs(2),
		)
		.await
		.expect("a measurement");
		assert!(rate > Rate::ZERO, "an estimate of {rate:?}");
	}

	/// A relay that cannot be reached fails the probe rather than reporting a rate.
	#[tokio::test(flavor = "multi_thread")]
	async fn reports_an_unreachable_relay() {
		let _ = moq_tokio::crypto::install_default();
		let client = moq_tokio::connect::Config::default()
			.init(Default::default())
			.expect("client");
		// Nothing listens on the discard port.
		let url = url::Url::parse("https://127.0.0.1:9").unwrap();
		let err = measure(&client, url, "studio", Rate::from_mbps(10), Duration::from_secs(2))
			.await
			.expect_err("no relay answers");
		assert!(matches!(err, Failure::Unreached(_)), "not reached: {err}");
		assert!(err.to_string().contains("connect"), "names the connection: {err}");
	}
}
