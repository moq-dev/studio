use super::*;
#[cfg(feature = "openh264")]
use moq_mux::catalog::Stream;
use moq_scene::{Canvas, Rect, Scene, Transition};

/// Freeze both runtimes before either reads the clock. The program runs
/// on its own thread, so pausing just the caller would leave it ticking.
pub(crate) async fn start_manual(mut launch: Launch) -> (Engine, kio::clock::Installed) {
	kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	let (send, clock) = oneshot::channel();
	launch.manual_clock = Some(send);
	let engine = Engine::start(launch).await.unwrap();
	(engine, clock.await.unwrap())
}

pub(crate) fn lifecycle_collection() -> (Collection, SceneId, SceneId) {
	let mut collection = Collection::new();
	let mut draft = collection.draft("Set up test");
	let canvas = Canvas::new(64, 64, collection.canvas().framerate_value()).unwrap();
	draft.set_canvas(canvas).unwrap();
	draft
		.set_transition(Transition::fade(Duration::from_secs(10)).unwrap())
		.unwrap();
	draft
		.set_source(
			"guest",
			Some(Source::Broadcast {
				path: "guest/camera.hang".parse().unwrap(),
			}),
		)
		.unwrap();
	draft
		.set_source(
			"caller",
			Some(Source::Broadcast {
				path: "caller/camera.hang".parse().unwrap(),
			}),
		)
		.unwrap();
	draft.set_audio("guest", Some(Audio::default())).unwrap();
	draft.set_audio("caller", Some(Audio::default())).unwrap();
	let fill = Rect::fill(&canvas);
	let mut first = Scene::new("A");
	first.items = vec![Item::new("guest", fill)];
	let mut second = Scene::new("B");
	second.items = vec![Item::new("caller", fill)];
	let first_id = first.id();
	let second_id = second.id();
	draft.remove_scene(0).unwrap();
	draft.insert_scene(0, first).unwrap();
	draft.insert_scene(1, second).unwrap();
	draft.insert_item(&Layer::top(), 0, Item::new("guest", fill)).unwrap();
	collection.apply(&draft.finish().unwrap()).unwrap();
	(collection, first_id, second_id)
}

#[tokio::test(start_paused = true)]
async fn video_timestamps_are_monotone_when_capture_is_same_tick() {
	let now = kio::clock::now();
	let mut clock = ProgramClock::new();
	let first = clock.capture_video(now).unwrap();
	let second = clock.capture_video(now).unwrap();
	assert!(second.as_micros().unwrap() > first.as_micros().unwrap());
}

#[test]
fn program_audio_uses_host_clock() {
	let bus = moq_audio::bus::Config::default();
	let input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
	assert_eq!(
		program_audio_options(&input).clock,
		Some(moq_audio::encode::Clock::Host)
	);
}

#[tokio::test]
async fn panic_during_fade_mutes_inputs_hides_top_and_cuts_blank() {
	let (collection, _first, second) = lifecycle_collection();
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), collection)).await;
	engine.take(second).await.unwrap();
	let snapshot = engine.panic().await.unwrap();
	assert_eq!(snapshot.show.program_scene, None);
	assert!(!snapshot.show.collection.top()[0].visible);
	let guest = &snapshot.sources["guest"];
	assert!(!guest.heard);
	assert!(guest.muted);
	let caller = &snapshot.sources["caller"];
	assert!(!caller.heard);
	assert!(caller.muted);
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn hear_off_source_is_heard_again_when_retaken() {
	let (mut collection, first, second) = lifecycle_collection();
	let mut draft = collection.draft("Clear overlay and caller audio");
	draft.remove_item(&Layer::top(), 0).unwrap();
	draft.set_audio("caller", None).unwrap();
	collection.apply(&draft.finish().unwrap()).unwrap();
	let (engine, clock) = start_manual(Launch::new(Gpu::noop(), collection)).await;
	engine
		.dispatch(Command::Edit {
			mutation: edit::Mutation::PatchAudio(
				"guest".into(),
				edit::AudioPatch {
					heard: Some(false),
					muted: Some(true),
					..Default::default()
				},
			),
			expected_revision: None,
		})
		.await
		.unwrap();
	let patch = |heard, gain| Command::Edit {
		mutation: edit::Mutation::PatchAudio(
			"caller".into(),
			edit::AudioPatch {
				heard,
				gain,
				..Default::default()
			},
		),
		expected_revision: None,
	};
	engine.dispatch(patch(Some(true), None)).await.unwrap();
	assert!(engine.snapshot().sources["caller"].heard);
	let (_, undone) = engine.undo().await.unwrap();
	assert!(!undone.sources["caller"].heard);
	engine.dispatch(patch(None, Some(0.5))).await.unwrap();
	let snapshot = engine.cut(Some(second)).await.unwrap();
	assert!(!snapshot.sources["guest"].heard);
	assert!(snapshot.sources["caller"].heard);
	assert!(!snapshot.show.collection.audio()["caller"].heard());
	let (_, undone) = engine.undo().await.unwrap();
	assert!(undone.sources["caller"].heard);
	assert!(!undone.show.collection.audio().contains_key("caller"));
	let (_, redone) = engine.redo().await.unwrap();
	assert!(redone.sources["caller"].heard);
	assert_eq!(redone.show.collection.audio()["caller"].gain(), 0.5);
	assert!(engine.dispatch(patch(Some(false), None)).await.is_err());
	let mut samples = engine.subscribe();
	clock.advance(TELEMETRY_PERIOD).unwrap();
	samples.changed().await.unwrap();
	assert!(samples.borrow().sources["caller"].heard);
	assert_eq!(samples.borrow().show.revision, redone.show.revision);
	// The caller is already live via Cut. Undoing a later explicit Hear
	// must leave that independent route in place.
	engine.dispatch(patch(Some(true), None)).await.unwrap();
	let (_, undone) = engine.undo().await.unwrap();
	assert!(undone.sources["caller"].heard, "undo must preserve the Cut route");
	let snapshot = engine.take(first).await.unwrap();
	assert!(snapshot.sources["guest"].heard);
	assert!(snapshot.sources["guest"].muted);
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn take_replace_silence_and_undo_preserve_live_audio() {
	let (mut collection, first, second) = lifecycle_collection();
	let fill = Rect::fill(&collection.canvas());
	let mut draft = collection.draft("Clear overlay and caller");
	draft.remove_item(&Layer::top(), 0).unwrap();
	draft.remove_item(&Layer::scene("B"), 0).unwrap();
	collection.apply(&draft.finish().unwrap()).unwrap();
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), collection)).await;

	let taken = engine.take(second).await.unwrap();
	assert!(!taken.sources["caller"].heard);

	engine
		.dispatch(Command::Edit {
			mutation: edit::Mutation::AddItem(LayerId::Scene(second), Item::new("caller", fill), None, None),
			expected_revision: None,
		})
		.await
		.unwrap();
	assert!(engine.snapshot().sources["caller"].heard);
	engine.cut(Some(first)).await.unwrap();
	engine.cut(Some(second)).await.unwrap();
	let (_, undone) = engine.undo().await.unwrap();
	assert!(!undone.sources["caller"].heard);
	assert!(undone.sources["guest"].heard, "unrelated cut route was lost");
	let (_, redone) = engine.redo().await.unwrap();
	assert!(redone.sources["caller"].heard);

	engine
		.dispatch(Command::Edit {
			mutation: edit::Mutation::PutSource(
				"caller".into(),
				Source::Broadcast {
					path: "caller/replaced.hang".parse().unwrap(),
				},
				None,
			),
			expected_revision: None,
		})
		.await
		.unwrap();
	assert!(engine.snapshot().sources["caller"].heard);

	engine
		.dispatch(Command::Edit {
			mutation: edit::Mutation::PatchAudio(
				"caller".into(),
				edit::AudioPatch {
					heard: Some(false),
					muted: Some(true),
					..Default::default()
				},
			),
			expected_revision: None,
		})
		.await
		.unwrap();
	assert!(!engine.snapshot().sources["caller"].heard);

	let (_, undone) = engine.undo().await.unwrap();
	assert!(undone.sources["caller"].heard);
	assert!(!undone.sources["caller"].muted);
	let (_, redone) = engine.redo().await.unwrap();
	assert!(!redone.sources["caller"].heard);
	assert!(redone.sources["caller"].muted);
	engine.undo().await.unwrap();
	engine.panic().await.unwrap();
	let (_, undone) = engine.undo().await.unwrap();
	assert!(undone.sources["caller"].heard);
	assert!(undone.sources["guest"].heard);
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn undo_placement_preserves_route_in_another_program_scene() {
	let (collection, first, second) = lifecycle_collection();
	let fill = Rect::fill(&collection.canvas());
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), collection)).await;

	engine.take(first).await.unwrap();
	engine
		.dispatch(Command::Edit {
			mutation: edit::Mutation::AddItem(LayerId::Scene(first), Item::new("caller", fill), None, None),
			expected_revision: None,
		})
		.await
		.unwrap();
	assert!(engine.snapshot().sources["caller"].heard);

	engine.take(second).await.unwrap();
	let (_, undone) = engine.undo().await.unwrap();
	assert!(
		undone.sources["caller"].heard,
		"the route from scene B must survive undoing scene A"
	);
	assert!(
		!undone.show.collection.scenes()[0]
			.items
			.iter()
			.any(|item| item.source == "caller")
	);
	engine.shutdown().await.unwrap();
}

#[kio::test]
async fn program_clock_keeps_audio_and_video_together_across_drift_and_suspend() {
	kio::clock::sim::set_drift(100);
	let start = kio::clock::now();
	let mut clock = ProgramClock::new();
	let first_video = clock.capture_video(start).unwrap();
	kio::clock::sleep(Duration::from_secs(2 * 60 * 60)).await;
	kio::clock::sim::suspend(Duration::from_secs(10));
	let now = kio::clock::now();
	let video = clock.capture_video(now).unwrap();
	let position = now.saturating_duration_since(start).as_nanos() * 48_000 / 1_000_000_000;
	let audio = clock.capture_audio_block(start, position as u64, 48_000).unwrap();
	assert!(
		video.as_micros().unwrap().abs_diff(audio.as_micros().unwrap()) < 20_000,
		"video and audio PTS diverged across suspend"
	);
	if clock.clock().wall().is_some() {
		let zero = clock.clock().wall_clock(moq_net::Timestamp::ZERO).unwrap();
		let at_video = clock.clock().wall_clock(video).unwrap();
		assert!(at_video >= zero);
	}
	assert!(video.as_micros().unwrap() > first_video.as_micros().unwrap());
	kio::clock::sim::set_drift(0);
}

#[cfg(feature = "openh264")]
#[tokio::test]
#[ignore = "requires software Vulkan and the OpenH264 encoder; run by just render-sw"]
async fn software_go_live_opens_the_program_encoder() {
	let gpu = Gpu::new().await.unwrap();
	let engine = Engine::start(Launch::new(gpu, Collection::new())).await.unwrap();
	engine.dispatch(Command::GoLive).await.unwrap();
	let mut snapshots = engine.subscribe();
	kio::clock::timeout(Duration::from_secs(30), async {
		loop {
			if snapshots.borrow().live == LiveState::Live {
				break;
			}
			snapshots.changed().await.unwrap();
		}
	})
	.await
	.unwrap();
	engine.shutdown().await.unwrap();
}

#[cfg(feature = "openh264")]
#[tokio::test]
#[ignore = "requires software Vulkan and the OpenH264 encoder; run by just render-sw"]
async fn software_program_decodes_and_flushes_tail_on_shutdown() {
	let gpu = Gpu::new().await.unwrap();
	let engine = Engine::start(Launch::new(gpu, Collection::new())).await.unwrap();
	let broadcast = engine
		.program()
		.follow("program", None)
		.unwrap()
		.available()
		.await
		.unwrap()
		.expect("the local program publication");
	engine.dispatch(Command::GoLive).await.unwrap();
	let mut listings = moq_mux::catalog::Consumer::<()>::new(&broadcast, moq_mux::catalog::CatalogFormat::Hang)
		.await
		.unwrap();
	let catalog = kio::clock::timeout(Duration::from_secs(30), async {
		loop {
			let Some(listed) = listings.next().await? else {
				anyhow::bail!("program catalog ended before video opened")
			};
			if !listed.value.video.renditions.is_empty() {
				return anyhow::Ok(listed.value);
			}
		}
	})
	.await
	.unwrap()
	.unwrap();
	let (name, config) = catalog.video.renditions.iter().next().unwrap();
	let mut options = moq_video::decode::Options::new();
	options.start = moq_video::decode::Start::Latest;
	let mut decoder = moq_video::decode::Consumer::new(&broadcast, config, name.clone(), options)
		.await
		.unwrap();
	let mut snapshots = engine.subscribe();
	kio::clock::timeout(Duration::from_secs(30), async {
		loop {
			if snapshots.borrow().health.gpu_copies > 0 {
				break;
			}
			snapshots.changed().await.unwrap();
		}
	})
	.await
	.unwrap();
	engine.shutdown().await.unwrap();
	let mut frames = 0;
	while let Some(read) = kio::clock::timeout(Duration::from_secs(30), decoder.read())
		.await
		.unwrap()
		.unwrap()
	{
		if matches!(read, moq_video::decode::Read::Frame(_)) {
			frames += 1;
		}
	}
	assert!(frames > 0, "the program decoder saw no tail frames");
}

#[test]
fn read_cache_hits_refresh_interest_and_invalidate_revisions() {
	let thumbnail = Thumbnail::Source("camera".into());
	let key = JpegKey::Thumbnail(thumbnail.clone());
	let mut cache = ReadCache::default();
	cache.set_revision(key.clone(), Some(7));
	cache.insert(
		key.clone(),
		JpegEntry {
			revision: 7,
			size: moq_video::Size::new(16, 9),
			jpeg: bytes::Bytes::from_static(b"jpeg"),
		},
	);
	assert_eq!(cache.thumbnail(&thumbnail), Some(bytes::Bytes::from_static(b"jpeg")));
	let asked = *cache.asked.get(&thumbnail).unwrap();
	assert_eq!(
		cache
			.shown(asked.saturating_add(thumbnails::LINGER - Duration::from_millis(1)))
			.len(),
		1
	);
	cache.set_revision(key.clone(), Some(8));
	assert!(cache.get(&key).is_none());
	let preview = JpegKey::Preview(PreviewStage::Program);
	cache.set_revision(preview.clone(), Some(3));
	cache.insert(
		preview.clone(),
		JpegEntry {
			revision: 3,
			size: moq_video::Size::new(16, 9),
			jpeg: bytes::Bytes::from_static(b"preview"),
		},
	);
	cache.set_revision(preview.clone(), Some(4));
	assert!(
		cache.get(&preview).is_none(),
		"PreviewFrame must invalidate an obsolete revision"
	);
	assert!(cache.shown(asked.saturating_add(thumbnails::LINGER)).is_empty());
}

#[tokio::test]
async fn engine_shutdown_is_idempotent_after_stopped() {
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	engine.shutdown().await.unwrap();
	assert!(engine.stopped());
	engine.shutdown().await.unwrap();
	assert!(engine.stopped());
}

#[tokio::test]
async fn engine_shutdown_joins_when_stopped_is_already_true() {
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	let (release, blocked) = std_mpsc::channel();
	let thread = std::thread::spawn(move || blocked.recv().unwrap());
	let (_stopped_tx, stopped) = watch::channel(true);
	let (done, done_rx) = watch::channel(false);
	let stopped_engine = Engine {
		commands: engine.commands.clone(),
		show: engine.show.clone(),
		ops: engine.ops.clone(),
		telemetry: engine.telemetry.clone(),
		stopped,
		program: engine.program.clone(),
		preview: engine.preview.clone(),
		join: Arc::new(ShutdownGuard {
			commands: engine.commands.clone(),
			stop_flag: engine.join.stop_flag.clone(),
			thread: Mutex::new(Some(thread)),
			done,
		}),
		done: done_rx,
	};
	let mut shutdown = Box::pin(stopped_engine.shutdown());
	tokio::select! {
		biased;
		result = &mut shutdown => panic!("shutdown returned before joining the stopped thread: {result:?}"),
		() = tokio::task::yield_now() => {}
	}
	release.send(()).unwrap();
	shutdown.await.unwrap();
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn frame_invalidates_preview_waiters_before_answering_cache() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	let show = Arc::new(initial_show(Collection::new()));
	let ops = Arc::new(initial_ops());
	let (stopped, _) = watch::channel(false);
	let mut program = Program::new(
		Launch::new(Gpu::noop(), Collection::new()),
		Publishers {
			show: watch::Sender::new(show.clone()),
			ops: watch::Sender::new(ops.clone()),
			telemetry: watch::Sender::new(Arc::new(initial_telemetry(show, ops))),
		},
		stopped,
		Arc::new(AtomicBool::new(false)),
		tokio::runtime::Handle::current(),
		Default::default(),
	)
	.unwrap();
	program.doc.collection = Arc::new(Collection::new());
	let key = JpegKey::Preview(PreviewStage::Program);
	program
		.render
		.read_cache
		.lock()
		.unwrap()
		.set_revision(key.clone(), Some(0));
	program.render.read_cache.lock().unwrap().insert(
		key,
		JpegEntry {
			revision: 0,
			size: moq_video::Size::new(16, 9),
			jpeg: bytes::Bytes::from_static(b"old-preview"),
		},
	);
	let (reply, mut result) = oneshot::channel();
	program.preview_waiting.push(reply);
	program.frame(kio::clock::now());
	assert!(matches!(result.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
}

mod persistence;
