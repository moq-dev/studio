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
