//! Sampling and aggregation for the mixer benchmark, free of GPU types so the
//! binary's tests cover it without the `mixer-bench` feature.

#[cfg(test)]
mod test;

/// One measured tick. Both GPU times start when the tick does.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Tick {
	/// To the return of the tick's last `queue.submit()`.
	pub(crate) cpu_submit_ns: u64,
	/// To the queue going idle, so this includes `cpu_submit_ns`.
	pub(crate) gpu_complete_ns: u64,
	/// The whole tick, with its pacing sleep, encoding, and readback.
	pub(crate) elapsed_ns: u64,
	pub(crate) copies: u64,
	pub(crate) scene_submits: u64,
	pub(crate) studio_submits: u64,
	pub(crate) exporter_submits: u64,
	pub(crate) readback_submits: u64,
	pub(crate) encoded: u64,
}

impl Tick {
	fn total_submits(&self) -> u64 {
		self.scene_submits + self.studio_submits + self.exporter_submits + self.readback_submits
	}
}

/// Run `warmup` ticks and discard them, then return the next `measured`.
pub(crate) fn sample<T, E>(
	warmup: usize,
	measured: usize,
	mut tick: impl FnMut() -> Result<T, E>,
) -> Result<Vec<T>, E> {
	for _ in 0..warmup {
		tick()?;
	}
	(0..measured).map(|_| tick()).collect()
}

/// The nearest-rank percentile: the smallest of the `sorted` values that at
/// least `percent` of them do not exceed.
fn percentile(sorted: &[u64], percent: usize) -> u64 {
	let rank = (percent * sorted.len()).div_ceil(100);
	sorted[rank.clamp(1, sorted.len()) - 1]
}

/// How one timing spreads over the measured ticks, in nanoseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Spread {
	pub(crate) p50: u64,
	pub(crate) p95: u64,
	/// Only from 100 samples up, below which it is always `max`.
	pub(crate) p99: Option<u64>,
	pub(crate) max: u64,
}

impl Spread {
	fn new(mut values: Vec<u64>) -> Self {
		values.sort_unstable();
		Self {
			p50: percentile(&values, 50),
			p95: percentile(&values, 95),
			p99: (values.len() >= 100).then(|| percentile(&values, 99)),
			max: percentile(&values, 100),
		}
	}
}

impl std::fmt::Display for Spread {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "p50={} p95={}", self.p50, self.p95)?;
		if let Some(p99) = self.p99 {
			write!(f, " p99={p99}")?;
		}
		write!(f, " max={}", self.max)
	}
}

/// What a run of ticks reports. Copies and submits are medians per tick.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Summary {
	pub(crate) samples: usize,
	pub(crate) cpu_submit_ns: Spread,
	pub(crate) gpu_complete_ns: Spread,
	pub(crate) copies: u64,
	pub(crate) scene_submits: u64,
	pub(crate) studio_submits: u64,
	pub(crate) exporter_submits: u64,
	pub(crate) readback_submits: u64,
	pub(crate) total_submits: u64,
	/// Encoded frames per second across every encoder.
	pub(crate) encoder_load: u64,
}

impl Summary {
	/// Panics without a tick, which has nothing to report.
	pub(crate) fn new(ticks: &[Tick]) -> Self {
		assert!(!ticks.is_empty(), "no measured ticks");
		let spread = |metric: fn(&Tick) -> u64| Spread::new(ticks.iter().map(metric).collect());
		let encoded: u64 = ticks.iter().map(|tick| tick.encoded).sum();
		let elapsed: u64 = ticks.iter().map(|tick| tick.elapsed_ns).sum();
		Self {
			samples: ticks.len(),
			cpu_submit_ns: spread(|tick| tick.cpu_submit_ns),
			gpu_complete_ns: spread(|tick| tick.gpu_complete_ns),
			copies: spread(|tick| tick.copies).p50,
			scene_submits: spread(|tick| tick.scene_submits).p50,
			studio_submits: spread(|tick| tick.studio_submits).p50,
			exporter_submits: spread(|tick| tick.exporter_submits).p50,
			readback_submits: spread(|tick| tick.readback_submits).p50,
			total_submits: spread(Tick::total_submits).p50,
			encoder_load: encoded.saturating_mul(1_000_000_000).checked_div(elapsed).unwrap_or(0),
		}
	}
}

impl std::fmt::Display for Summary {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"samples={} cpu_submit_ns {} gpu_complete_ns {} gpu_copies={} scene_submits={} studio_submits={} \
			 exporter_submits={} readback_submits={} total_submits={} encoder_load={}",
			self.samples,
			self.cpu_submit_ns,
			self.gpu_complete_ns,
			self.copies,
			self.scene_submits,
			self.studio_submits,
			self.exporter_submits,
			self.readback_submits,
			self.total_submits,
			self.encoder_load,
		)
	}
}
