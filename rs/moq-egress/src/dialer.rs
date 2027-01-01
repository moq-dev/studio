use std::sync::Arc;
use std::time::Duration;

use kuic_sock::DialPolicy;
use rand::RngExt;
use tracing::instrument::WithSubscriber;
use url::Url;

use crate::endpoint::Protocol;
use crate::{Endpoint, Error, Result};

/// How destinations are dialed.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Config {
	/// Which addresses may be dialed, checked after resolving a name and after each redirect.
	/// Defaults to public addresses. A trusted operator can opt into every address.
	pub policy: DialPolicy,

	/// Which certificates `rtmps://` trusts. Defaults to the system's roots, which WHIP always
	/// uses.
	pub tls: moq_tokio::tls::Connect,

	/// How long a dropped destination waits before each redial.
	pub backoff: Backoff,

	/// How long an endpoint may take nothing, while the broadcast moves on, before it is dialed
	/// again. Defaults to 30 seconds, as long as an RTMP server commonly waits on a silent
	/// publisher, so it has given up on the session too. TCP alone would take many minutes to.
	pub stall: Duration,
}

impl Default for Config {
	fn default() -> Self {
		Self {
			policy: DialPolicy::public(),
			tls: Default::default(),
			backoff: Default::default(),
			stall: Duration::from_secs(30),
		}
	}
}

/// How long a dropped destination waits before each redial: twice as long after each failure in a
/// row, less up to half at random, so broadcasts an ingest dropped together do not return
/// together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Backoff {
	/// The first wait. Defaults to a second.
	pub initial: Duration,

	/// The longest wait, which a session must also outlast to start over from
	/// [`initial`](Self::initial). Defaults to 30 seconds.
	pub max: Duration,
}

impl Default for Backoff {
	fn default() -> Self {
		Self {
			initial: Duration::from_secs(1),
			max: Duration::from_secs(30),
		}
	}
}

impl Backoff {
	/// The wait after `failures` drops in a row.
	pub(crate) fn delay(&self, failures: u32) -> Duration {
		let nanos = kio::clock::rng().random_range(self.delay_range(failures));
		Duration::new((nanos / 1_000_000_000) as u64, (nanos % 1_000_000_000) as u32)
	}

	/// Sample whole nanoseconds. Even the largest duration fits in u128,
	/// and rounding the lower bound up keeps a positive delay positive.
	pub(crate) fn delay_range(&self, failures: u32) -> std::ops::RangeInclusive<u128> {
		let power = failures.saturating_sub(1).min(u128::BITS - 1);
		let longest = self
			.initial
			.as_nanos()
			.saturating_mul(1u128 << power)
			.min(self.max.as_nanos());
		longest.div_ceil(2)..=longest
	}
}

/// Dials destinations. Clones share its connection pool and certificates, so a host makes one for
/// all its broadcasts.
#[derive(Clone)]
pub struct Dialer {
	policy: DialPolicy,
	tls: Arc<rustls::ClientConfig>,
	whip: moq_webrtc::Client,
	pub(crate) backoff: Backoff,
	pub(crate) stall: Duration,
}

/// Why a destination reached a final failed state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(Hash))]
#[non_exhaustive]
pub enum FailureKind {
	/// The configured dial policy excluded the destination.
	Policy,
	/// The remote endpoint rejected the stream.
	Rejected,
	/// The endpoint cannot take the selected renditions or protocol.
	Unsupported,
}

/// Why a session failed.
pub(crate) enum Failure {
	/// Dialing the same endpoint again would fail the same way.
	Permanent { error: String, kind: FailureKind },
	/// The endpoint answered, and did not take the stream.
	Rejected(String),
	/// The connection failed, or the endpoint could not answer.
	Lost(String),
}

impl Dialer {
	/// A dialer configured by `config`.
	pub fn new(config: Config) -> Result<Self> {
		if config.stall.is_zero() {
			return Err(Error::Config("stall must be greater than zero"));
		}
		if config.backoff.initial.is_zero() {
			return Err(Error::Config("backoff.initial must be greater than zero"));
		}
		if config.backoff.max < config.backoff.initial {
			return Err(Error::Config("backoff.max must be at least backoff.initial"));
		}
		let tls = config.tls.build().map_err(|err| Error::Tls(Arc::new(err)))?;
		let mut whip = moq_webrtc::client::Config::default();
		whip.policy = config.policy.clone();
		Ok(Self {
			policy: config.policy,
			tls: Arc::new(tls),
			whip: moq_webrtc::Client::with_config(whip)?,
			backoff: config.backoff,
			stall: config.stall,
		})
	}

	/// Publish `source` to `endpoint` until the broadcast ends or the endpoint hangs up, both `Ok`.
	pub(crate) async fn publish(
		&self,
		endpoint: &Endpoint,
		source: moq_mux::Source,
	) -> std::result::Result<(), Failure> {
		match &endpoint.0 {
			Protocol::Rtmp { url, key } => self.publish_rtmp(url, key, source).await,
			Protocol::Whip { url } => self.publish_whip(url, source).await,
		}
	}

	async fn publish_rtmp(&self, url: &Url, key: &str, source: moq_mux::Source) -> std::result::Result<(), Failure> {
		use moq_rtmp::Error;

		let mut connect = moq_rtmp::Connect::new(url.clone()).with_tls(self.tls.clone());
		connect.policy = self.policy.clone();
		let client = match moq_rtmp::Client::connect(connect).await {
			Ok(client) => client,
			Err(err @ Error::DialRefused) => {
				return Err(Failure::Permanent {
					error: err.to_string(),
					kind: FailureKind::Policy,
				});
			}
			Err(err) => return Err(Failure::Lost(err.to_string())),
		};
		match client.publish(moq_rtmp::Push::new(key, source)).await {
			Ok(()) => Ok(()),
			Err(err @ Error::Unsupported(_)) => Err(Failure::Permanent {
				error: err.to_string(),
				kind: FailureKind::Unsupported,
			}),
			Err(Error::Session(why)) if refused(&why) => Err(Failure::Rejected(why)),
			Err(err) => Err(Failure::Lost(err.to_string())),
		}
	}

	async fn publish_whip(&self, url: &Url, source: moq_mux::Source) -> std::result::Result<(), Failure> {
		use moq_webrtc::Error;

		// It logs the address with its path, which may be the key (https://github.com/moq-dev/moq/issues/14575). What
		// fails is returned, so little else is lost.
		let silent = tracing::Dispatch::none();
		match self.whip.publish(url.clone(), source).with_subscriber(silent).await {
			Ok(()) => Ok(()),
			Err(err @ Error::DialRefused) => Err(Failure::Permanent {
				error: err.to_string(),
				kind: FailureKind::Policy,
			}),
			Err(err @ (Error::NoRenditions | Error::UnsupportedCodec(_))) => Err(Failure::Permanent {
				error: err.to_string(),
				kind: FailureKind::Unsupported,
			}),
			// A client error is the request's fault, save the three that ask for it again later
			// (RFC 9110 15.5.9, RFC 8470 5.2, RFC 6585 4).
			Err(err @ Error::HttpStatus(400..=407 | 409..=424 | 426..=428 | 430..=499)) => {
				Err(Failure::Rejected(err.to_string()))
			}
			Err(err) => Err(Failure::Lost(err.to_string())),
		}
	}
}

/// Whether an RTMP session ended by the server refusing the publish, saying so or hanging up on it,
/// rather than by never answering, as an overloaded one does before it has seen the key.
///
/// The crate says which in words alone (https://github.com/moq-dev/moq/issues/14568).
fn refused(why: &str) -> bool {
	why.starts_with("rtmp ") && why.contains(" rejected by remote: ")
		|| why.starts_with("rtmp server closed before publish was accepted")
		|| why.starts_with("rtmp: the server ended the stream: ")
}
