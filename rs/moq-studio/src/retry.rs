//! Pacing for relay sessions redialed from the start.

use std::time::Duration;

use kio::clock::Instant;
use moq_net::reconnect::Backoff;

/// Delays each attempt as moq-net's own reconnects do, for work its connections cannot redo.
pub struct Retry {
	policy: Backoff,
	delay: Duration,
}

impl Default for Retry {
	fn default() -> Self {
		let policy = Backoff::default();
		Self {
			delay: policy.initial,
			policy,
		}
	}
}

impl Retry {
	/// Wait before the next attempt, given when the one that just ended `started`.
	pub async fn wait(&mut self, started: Instant) {
		let delay = self.next(started.elapsed());
		kio::clock::sleep(delay).await;
	}

	/// The delay before the next attempt, given how long the last one `lasted`.
	pub fn next(&mut self, lasted: Duration) -> Duration {
		if lasted >= self.policy.healthy {
			self.delay = self.policy.initial;
		}
		let delay = self.delay;
		let grown = delay.saturating_mul(self.policy.multiplier.max(1));
		self.delay = self.policy.max.map_or(grown, |max| grown.min(max));
		delay
	}
}

#[cfg(test)]
mod test;
