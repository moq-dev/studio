use proptest::prelude::*;

use super::*;

fn upto(len: u64) -> Vec<u64> {
	(1..=len).collect()
}

#[test]
fn percentiles_take_the_nearest_rank() {
	for percent in [0, 50, 95, 99, 100] {
		assert_eq!(percentile(&[7], percent), 7);
	}
	// Floor indexing read the second slowest of 30 as p99.
	let thirty = upto(30);
	assert_eq!([50, 95, 99, 100].map(|p| percentile(&thirty, p)), [15, 29, 30, 30]);
	let hundred = upto(100);
	assert_eq!([50, 95, 99, 100].map(|p| percentile(&hundred, p)), [50, 95, 99, 100]);
}

proptest! {
	/// The definition, rather than the index it works out to.
	#[test]
	fn percentile_is_the_smallest_covering_value(
		mut values in prop::collection::vec(0u64..50, 1..200),
		percent in 1usize..=100,
	) {
		values.sort_unstable();
		let found = percentile(&values, percent);
		let covers = |value: u64| {
			let covered = values.iter().filter(|&&other| other <= value).count();
			covered * 100 >= percent * values.len()
		};
		let smallest = values.iter().copied().find(|&value| covers(value));
		prop_assert_eq!(Some(found), smallest);
	}
}

#[test]
fn p99_needs_a_hundred_samples() {
	assert_eq!(Spread::new(upto(99)).p99, None);
	assert_eq!(Spread::new(upto(100)).p99, Some(99));
	assert_eq!(Spread::new(upto(30)).to_string(), "p50=15 p95=29 max=30");
}

#[test]
fn warmup_ticks_are_discarded() {
	let mut ran = 0;
	let samples = sample(3, 4, || {
		ran += 1;
		Ok::<_, ()>(ran)
	});
	assert_eq!(samples, Ok(vec![4, 5, 6, 7]));
}

#[test]
fn a_failed_tick_fails_the_run() {
	for failing in [1, 3] {
		let mut ran = 0;
		let samples = sample(2, 2, || {
			ran += 1;
			if ran == failing { Err(ran) } else { Ok(ran) }
		});
		assert_eq!(samples, Err(failing));
	}
}

#[test]
fn summary_aggregates_each_metric_separately() {
	// Slowest first, and the two timings in opposite orders.
	let ticks: Vec<_> = (1..=30)
		.rev()
		.map(|index| Tick {
			cpu_submit_ns: index,
			gpu_complete_ns: 1000 - index,
			elapsed_ns: 20_000_000,
			copies: 5,
			scene_submits: 1,
			studio_submits: 2,
			exporter_submits: 3,
			readback_submits: 4,
			encoded: 2,
		})
		.collect();
	let summary = Summary::new(&ticks);
	assert_eq!(
		summary.to_string(),
		"samples=30 cpu_submit_ns p50=15 p95=29 max=30 gpu_complete_ns p50=984 p95=998 max=999 gpu_copies=5 \
		 scene_submits=1 studio_submits=2 exporter_submits=3 readback_submits=4 total_submits=10 encoder_load=100"
	);
}
