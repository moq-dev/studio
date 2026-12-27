use super::*;
use moq_scene::Source;

/// Before the executor gets its first poll, every non-inline source must
/// be queued on this exact runtime. No source can win a scheduling race
/// and disappear before the count. Edits can arrive outside a runtime.
#[test]
fn a_large_show_shares_one_source_runtime() {
	let runtime = tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()
		.unwrap();
	let dir = tempfile::tempdir().unwrap();
	std::fs::write(
		dir.path().join("bed.webm"),
		include_bytes!("../../../../moq-scene/src/test_data/tone.webm"),
	)
	.unwrap();
	std::fs::write(
		dir.path().join("logo.jpg"),
		include_bytes!("../../../../moq-scene/src/test_data/person.jpg"),
	)
	.unwrap();
	let mut show = Collection::new();
	const SETS: usize = 12;
	for n in 0..SETS {
		show.sources.insert(
			format!("color{n}"),
			Source::Color {
				color: moq_scene::Rgba([0, 0, 0, 255]),
			},
		);
		show.sources.insert(
			format!("image{n}"),
			Source::Image {
				path: "logo.jpg".into(),
			},
		);
		show.sources.insert(
			format!("media{n}"),
			Source::Media {
				path: "bed.webm".into(),
				looping: true,
				restart: false,
			},
		);
		show.sources.insert(
			format!("guest{n}"),
			Source::Broadcast {
				path: format!("room/{n}"),
			},
		);
	}
	let (origin, _driver) = moq_net::origin::Producer::new(Default::default());
	let (bus, driver) = moq_audio::bus::Bus::new(Default::default()).unwrap();
	let (_mixer, mixed) = source::Mixer::new(driver, Instant::now());
	let mut sources = Sources::new(source::Context {
		bus,
		mixed,
		origin: origin.consume(),
		dir: dir.path().into(),
		output: moq_video::Output::Cpu,
		browser: None,
		publish: None,
		grants: None,
	});
	let mut running = BTreeMap::new();
	for driver in sources.sync(&show) {
		running.insert(driver.name().to_owned(), spawn(runtime.handle(), driver));
	}
	assert_eq!(sources.iter().count(), SETS * 4);
	assert_eq!(running.len(), SETS * 3, "colors already delivered");
	assert_eq!(runtime.metrics().num_alive_tasks(), running.len());
	runtime.block_on(async {
		for n in 0..SETS {
			let name = format!("image{n}");
			running.remove(&name).unwrap().await.expect_err("image loader exited");
			assert_eq!(sources.get(&name).unwrap().status(), Status::Live);
		}
		while sources.iter().any(|(_, feed)| feed.status() == Status::Starting) {
			tokio::task::yield_now().await;
		}
		for (_, feed) in sources.iter() {
			let expected = if matches!(feed.source(), Source::Broadcast { .. }) {
				Status::Offline
			} else {
				Status::Live
			};
			assert_eq!(feed.status(), expected);
		}
		assert_eq!(
			runtime.metrics().num_alive_tasks(),
			SETS * 2,
			"only media and broadcasts remain"
		);
		sources.stop();
		for ended in running.into_values() {
			ended.await.expect_err("driver exited");
		}
	});
	assert_eq!(runtime.metrics().num_alive_tasks(), 0);
}
