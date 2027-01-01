use super::*;

fn fake_video(work: impl FnOnce() + Send + 'static) -> VideoOutput {
	let thread = std::thread::spawn(move || {
		work();
		Vec::new()
	});
	VideoOutput {
		idle: false,
		frames: None,
		thread: Some(thread),
		encoded: Arc::new(AtomicU64::new(0)),
		copies: Arc::new(AtomicU64::new(0)),
		failed: Arc::new(Mutex::new(None)),
		demands: Vec::new(),
	}
}

/// A video worker that stays busy until the returned sender releases it.
fn blocked_video() -> (VideoOutput, std_mpsc::Sender<()>) {
	let (release, released) = std_mpsc::channel();
	let video = fake_video(move || released.recv().unwrap());
	(video, release)
}

/// Let `run` settle: every round trips through both the runtime and its
/// blocking pool, so work that is ready to finish does.
async fn settle(run: &mut std::pin::Pin<&mut impl Future<Output = ()>>) {
	for _ in 0..64 {
		tokio::select! {
			biased;
			() = run.as_mut() => panic!("shutdown finished before its video workers stopped"),
			probe = tokio::task::spawn_blocking(|| ()) => probe.unwrap(),
		}
	}
}

#[tokio::test]
async fn shutdown_waits_for_retired_and_late_video_workers() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	moq_tokio::crypto::install_default();
	// Each worker takes a turn as the only one left, so none hides behind another.
	for last in 0..4 {
		shutdown_waits_for_worker(last).await;
	}
}

async fn shutdown_waits_for_worker(last: usize) {
	let show = Arc::new(initial_show(Collection::new()));
	let ops = Arc::new(initial_ops());
	let (stopped, is_stopped) = watch::channel(false);
	let mut program = Program::new(
		Launch::new(Gpu::noop(), Collection::new()),
		Publishers {
			show: watch::Sender::new(show.clone()),
			ops: watch::Sender::new(ops.clone()),
			telemetry: watch::Sender::new(Arc::new(initial_telemetry(show, ops))),
		},
		stopped,
		// Shut down as soon as the actor runs.
		Arc::new(AtomicBool::new(true)),
		tokio::runtime::Handle::current(),
		Default::default(),
	)
	.unwrap();

	// One worker for each way the actor retires a video without the live stream.
	let (off_air, release_off_air) = blocked_video();
	program.handles.off_air_video = Some(off_air);
	program.stop_off_air_video();
	let (late_off_air, release_late_off_air) = blocked_video();
	program.handle_event(ProgramEvent::OffAirVideoReady {
		generation: program.handles.off_air_video_generation.wrapping_sub(1),
		result: Ok(late_off_air),
	});
	let (late_program, release_late_program) = blocked_video();
	program.handle_event(ProgramEvent::VideoReady {
		generation: program.handles.video_generation.wrapping_sub(1),
		result: Ok(late_program),
	});
	let (current, release_current) = blocked_video();
	program.handles.off_air_video = Some(current);

	// Shutdown closes the audio encoder right after it drains the workers.
	let audio = program.handles.audio.opus.clone();
	let (_commands, receiver) = mpsc::channel(1);
	let mut run = std::pin::pin!(program.run(receiver));
	let mut releases = vec![
		release_off_air,
		release_late_off_air,
		release_late_program,
		release_current,
	];
	let release_last = releases.remove(last);
	for release in releases {
		release.send(()).unwrap();
	}
	settle(&mut run).await;
	assert!(audio.available(), "shutdown passed video worker {last} while it ran");
	assert!(!*is_stopped.borrow());
	release_last.send(()).unwrap();
	run.await;
	assert!(!audio.available());
	assert!(*is_stopped.borrow());
}

#[tokio::test]
async fn end_live_waits_for_transferred_video_before_reporting_ended() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	moq_tokio::crypto::install_default();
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
	program.live_controller.transition(live::Input::GoLive);
	program.live_controller.transition(live::Input::DemandChanged(true));
	program.live_controller.transition(live::Input::VideoOpened);
	let (video, release) = blocked_video();
	program.handles.video = Some(video);
	assert!(!program.handles.recorder.active());
	assert!(!program.handles.publication_demand.wanted());
	program.end_live().unwrap();
	assert!(program.handles.video.is_none(), "end_live retained video unexpectedly");
	for _ in 0..8 {
		let _ = tokio::task::spawn_blocking(|| ()).await;
		if let Ok(ProgramEvent::Ended { .. }) = program.events.try_recv() {
			panic!("ending video reported completion before its worker was released");
		}
	}
	release.send(()).unwrap();
	for _ in 0..64 {
		let _ = tokio::task::spawn_blocking(|| ()).await;
		if matches!(program.events.try_recv(), Ok(ProgramEvent::Ended { .. })) {
			return;
		}
	}
	panic!("ending video reported no completion after its worker was released");
}

#[tokio::test]
async fn stale_thumbnail_completion_answers_its_waiter() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	moq_tokio::crypto::install_default();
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
	let thumbnail = Thumbnail::Source("stale".into());
	let key = JpegKey::Thumbnail(thumbnail.clone());
	let (reply, mut result) = oneshot::channel();
	program.handle_event(ProgramEvent::JpegReady {
		key,
		revision: 1,
		generation: 0,
		size: moq_video::Size::new(16, 9),
		result: Ok(bytes::Bytes::from_static(b"old")),
		replies: vec![reply],
	});
	assert!(matches!(
		result.try_recv(),
		Ok(Ok(CommandResult::Thumbnail(Some(jpeg)))) if jpeg == bytes::Bytes::from_static(b"old")
	));
	assert_eq!(program.render.thumbnails.waiting_len(), 0);
}

fn program_for_scene(scene: &Path) -> Program {
	moq_tokio::crypto::install_default();
	let mut launch = Launch::new(Gpu::noop(), Collection::new());
	launch.scene_path = Some(scene.to_owned());
	let show = Arc::new(initial_show(launch.collection.clone()));
	let ops = Arc::new(initial_ops());
	Program::new(
		launch,
		Publishers {
			show: watch::Sender::new(show.clone()),
			ops: watch::Sender::new(ops.clone()),
			telemetry: watch::Sender::new(Arc::new(initial_telemetry(show, ops))),
		},
		watch::Sender::new(false),
		Arc::new(AtomicBool::new(false)),
		tokio::runtime::Handle::current(),
		Default::default(),
	)
	.unwrap()
}

#[tokio::test]
async fn default_destination_store_is_private_even_when_created_after_launch() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	let dir = tempfile::tempdir().unwrap();
	let program = program_for_scene(&dir.path().join("concert.toml"));
	let media = program.render.sources.context().media_root.as_ref().unwrap();
	for name in ["logo.png", "concert.destinations.toml"] {
		std::fs::write(dir.path().join(name), b"content").unwrap();
	}
	assert!(media.resolve(&"logo.png".parse().unwrap()).is_ok());
	assert!(media.resolve(&"concert.destinations.toml".parse().unwrap()).is_err());
}

#[tokio::test]
async fn panic_during_shutdown_preserves_external_edits() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("show.toml");
	let mut program = program_for_scene(&path);
	program.doc.dirty = true;
	program.shutdown_lifecycle();
	assert_eq!(
		std::fs::read_to_string(&path).unwrap(),
		program.doc.collection.to_toml().unwrap()
	);
	std::fs::write(&path, "external edit").unwrap();

	// Unwind while the program is still draining, before it signals stopped.
	let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
		let _program = program;
		panic!("drain failed");
	}));
	assert!(result.is_err());
	assert_eq!(std::fs::read_to_string(path).unwrap(), "external edit");
}

#[tokio::test]
async fn shutdown_retries_an_undo_after_an_in_flight_save_and_io_failure() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("show.toml");
	let expected = Collection::new().to_toml().unwrap();
	std::fs::write(&path, &expected).unwrap();
	let mut program = program_for_scene(&path);

	// Drive the worker synchronously until shutdown. Hold a rename in
	// flight while the producer undoes it and changes the program again.
	let (requests, receiver) = std_mpsc::channel();
	let worker = program.doc.autosave.as_mut().unwrap();
	let background = worker.requests.replace(requests);
	assert_eq!(worker.last_saved.lock().unwrap().as_deref(), Some(expected.as_bytes()));
	let original = program.doc.collection.clone();
	let mut draft = original.draft("Rename");
	draft.rename_scene(0, "Intermediate").unwrap();
	Arc::make_mut(&mut program.doc.collection)
		.apply(&draft.finish().unwrap())
		.unwrap();
	program.doc.dirty = true;
	program.doc.flush_autosave();
	let rename = receiver.try_recv().unwrap();
	program.doc.collection = original;
	program.doc.dirty = true;
	program.doc.flush_autosave();
	program.doc.flush_autosave();

	let worker = program.doc.autosave.as_mut().unwrap();
	worker.requests = background;
	assert!(matches!(
		autosave_once(&rename, &worker.last_saved),
		AutosaveOutcome::Saved
	));
	// A directory forces both attempts to fail even as root. Restore the
	// intermediate file before shutdown, so only a fresh retry can save the undo.
	let backup = dir.path().join("held");
	std::fs::rename(&path, &backup).unwrap();
	std::fs::create_dir(&path).unwrap();
	autosave_worker(receiver, worker.last_saved.clone());
	std::fs::remove_dir(&path).unwrap();
	std::fs::rename(backup, &path).unwrap();
	assert_ne!(std::fs::read_to_string(&path).unwrap(), expected);

	program.shutdown_lifecycle();
	assert_eq!(std::fs::read_to_string(path).unwrap(), expected);
}
