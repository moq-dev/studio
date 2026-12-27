use super::*;
use crate::ladder::{self, Gate, Step};
use moq_net::bandwidth::{Allocator, Producer};

fn video(width: u32, height: u32, ceiling: Rate) -> hang::catalog::VideoConfig {
	let mut config = hang::catalog::VideoConfig::new("avc3.42c01f".parse::<hang::catalog::VideoCodec>().unwrap());
	config.coded_width = Some(width);
	config.coded_height = Some(height);
	config.bitrate = Some(ceiling.as_bps());
	config
}

fn sample(
	warnings: &mut GrantWarnings,
	now: Instant,
	local: &Local,
	catalog: &hang::Catalog<()>,
	connected: bool,
) -> Vec<Problem> {
	let mut report = Report::default();
	if connected {
		report.relays.push(Relay {
			endpoint: "https://relay".into(),
			state: State::Connected,
			version: None,
		});
	}
	report.uplink.capacity = Some(Rate::from_mbps(4));
	report.uplink.sent = report.uplink.capacity;
	report.program = tracks(&Listed {
		renditions: renditions(catalog).collect(),
		source: None,
		sent: &tests::wrote(&[]),
		grants: &local.grants,
	});
	warnings.update(now, local, &mut report, &catalog.video);
	report.problems
}

#[test]
fn only_a_persistent_shortfall_of_the_watched_picture_degrades_health() {
	let mut catalog = hang::Catalog::<()>::default();
	let mut tall = video(1080, 1920, Rate::from_mbps(4));
	tall.preference = -1;
	catalog.video.renditions.insert("tall".into(), tall);
	catalog
		.video
		.renditions
		.insert("wide".into(), video(1920, 1080, Rate::from_mbps(4)));
	catalog.audio.renditions.insert(
		"audio".into(),
		hang::catalog::AudioConfig::new(hang::catalog::AudioCodec::Opus, 48_000, 2),
	);
	let mut local = Local {
		portrait: Some(Video::default()),
		..Default::default()
	};
	local.program.watched = true;
	local.grants.insert("wide".into(), Some(Rate::from_mbps(4)));
	local.grants.insert("audio".into(), Some(Rate::ZERO));
	let mut warnings = GrantWarnings::default();
	let mut now = kio::clock::now();
	let mut read = |watched, connected, kbps: Option<u64>| {
		local.portrait.as_mut().unwrap().watched = watched;
		local.grants.insert("tall".into(), kbps.map(Rate::from_kbps));
		now = now.saturating_add(INTERVAL);
		sample(&mut warnings, now, &local, &catalog, connected)
	};
	for _ in 0..2 {
		assert!(read(false, true, Some(100)).is_empty());
	}
	for grant in [None, Some(100), Some(200), Some(300), Some(400), Some(399), Some(400)] {
		assert!(read(true, true, grant).is_empty(), "{grant:?}");
	}
	assert!(read(true, true, Some(200)).is_empty());
	let problems = read(true, true, Some(200));
	assert_eq!(problems.len(), 1);
	assert_eq!(problems[0].verdict, Verdict::Degraded);
	assert!(problems[0].cause.contains("1080x1920"));
	assert!(problems[0].cause.contains("portrait"));
	assert!(problems[0].cause.contains("200 kb/s"));
	assert!(problems[0].cause.contains("400 kb/s"));
	assert_eq!(read(true, true, Some(300)).len(), 1, "still below the floor");
	assert!(read(true, true, Some(400)).is_empty());
	assert!(read(true, true, Some(399)).is_empty());
	assert_eq!(read(true, true, Some(399)).len(), 1);
	assert!(read(true, false, Some(399)).is_empty());
	assert!(read(true, true, Some(399)).is_empty());
	assert!(read(true, true, None).is_empty());
	assert!(read(true, true, Some(399)).is_empty());
	assert!(read(false, true, Some(399)).is_empty());
	assert!(read(true, true, Some(399)).is_empty());
}

#[test]
fn a_disabled_canvas_follows_the_relays_serving_the_half_size() {
	let broadcast = moq_net::broadcast::Info::new().produce();
	let track = |id: &str, rank| {
		broadcast
			.create_track(
				id,
				moq_net::track::Info::default().with_priority(ladder::priority(rank, 2)),
			)
			.unwrap()
	};
	let full = track("full", 0);
	let half = track("half", 1);
	let fast = Producer::new();
	let slow = Producer::new();
	fast.set(Some(Rate::from_mbps(5))).unwrap();
	slow.set(Some(Rate::from_kbps(1500))).unwrap();
	let primary = Allocator::new(fast.consume());
	let backup = Allocator::new(slow.consume());
	// Sessions assign each allocator its own audience when connecting.
	// The test helper does so on first use. Until then a bare allocator
	// counts every subscriber, even another connection's.
	for relay in [&primary, &backup] {
		drop(moq_net::fuzz::watch(&half, relay));
	}
	let _a = moq_net::fuzz::ProbeTarget::new(&primary);
	let _b = moq_net::fuzz::ProbeTarget::new(&backup);
	let allocator = Allocator::lowest([primary.clone(), backup.clone()]);
	let ceiling = Rate::from_mbps(4);
	let lower = Rate::from_mbps(1);
	let mut canvas = Gate::new(&allocator, full.demand(), ceiling, Some(lower), false);
	let grant = canvas.grant();
	let small = Gate::new(&allocator, half.demand(), lower, None, false);
	let mut catalog = hang::Catalog::<()>::default();
	catalog
		.video
		.renditions
		.insert("full".into(), video(1920, 1080, ceiling));
	catalog.video.renditions.insert("half".into(), video(960, 540, lower));
	let mut warnings = GrantWarnings::default();
	let mut now = kio::clock::now();
	let mut read = || {
		let mut local = Local::default();
		local.program.watched = small.watched();
		catalog.video.renditions.get_mut("full").unwrap().enabled = canvas.step() != Step::Disabled;
		local.grants.insert("full".into(), canvas.grant().peek());
		local.grants.insert("half".into(), small.grant().peek());
		now = now.saturating_add(INTERVAL);
		sample(&mut warnings, now, &local, &catalog, true)
	};
	assert!(read().is_empty());
	assert!(read().is_empty());
	let viewer = moq_net::fuzz::watch(&half, &primary);
	assert_eq!(grant.peek(), Some(ceiling), "the idle backup has no say");
	assert!(read().is_empty());
	assert!(read().is_empty());
	let other = moq_net::fuzz::watch(&half, &backup);
	assert_eq!(grant.peek(), Some(Rate::from_kbps(500)));
	assert!(read().is_empty());
	let problems = read();
	assert_eq!(problems.len(), 1);
	assert_eq!(problems[0].verdict, Verdict::Degraded);
	assert!(problems[0].cause.contains("1920x1080"));
	assert!(problems[0].cause.contains("500 kb/s"));
	assert!(problems[0].cause.contains("off"));
	drop(other);
	assert_eq!(grant.peek(), Some(ceiling));
	assert!(read().is_empty());
	drop(viewer);
	assert!(read().is_empty());
}
