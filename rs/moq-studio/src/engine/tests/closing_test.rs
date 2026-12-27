//! A show closing: what it refuses, and what it waits for.

use std::cell::Cell;

use super::*;
use crate::controls::{Action, Controls};
use crate::hotkeys::{self, Hotkeys, Keyboard};
use crate::probe;
use crate::task::Task;

/// Once the show is closing, every action is refused, from a button as from
/// the hotkeys' own thread, and changes nothing the closing save would miss.
/// A close that left the show open gives them all back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GPU device; run by just render-sw"]
async fn closing_refuses_every_action_until_given_back() {
	let dir = tempfile::tempdir().unwrap();
	let mut collection = red_canvas();
	collection.scenes.push(moq_scene::Scene::new("Guest"));
	collection.scenes[1].safe = true;
	let [main, guest] = [0, 1].map(|index| collection.scenes[index].id);
	let host = moq_scene::Source::Broadcast { path: "host".into() };
	collection.sources.insert("host".into(), host);
	let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
	let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
	let recordings = dir.path().join("recordings");
	let engine = start(gpu, Vec::new(), &recordings, autosave, collection)
		.await
		.expect("the studio starts");
	let stream = crate::stream::Stream::load(
		&dir.path().join("show.toml"),
		Default::default(),
		Default::default(),
		Default::default(),
		crate::stream::Credentials::memory(),
	)
	.unwrap();
	let runtime = tokio::runtime::Handle::current();
	let controls = Arc::new(Controls::new(engine.clone(), stream, runtime.clone()));

	let actions = [
		Action::Scene("Guest".into()),
		Action::Mute("host".into()),
		Action::Panic,
		Action::Record,
		Action::GoLive,
		Action::EndStream,
	];
	let codes = [
		winit::keyboard::KeyCode::F1,
		winit::keyboard::KeyCode::F2,
		winit::keyboard::KeyCode::F3,
		winit::keyboard::KeyCode::F4,
		winit::keyboard::KeyCode::F5,
		winit::keyboard::KeyCode::F6,
	];
	let key = |code| hotkeys::tests::key(code, "");
	let bindings: hotkeys::Bindings = actions.iter().cloned().zip(codes.map(key)).collect();
	let press = |code| {
		let keyboard = Keyboard::default();
		// The hotkeys' thread asks for a frame once it has acted on a key, which
		// a window that never drew one passes on at once.
		let ctx = egui::Context::default();
		let (act, acted) = mpsc::channel();
		ctx.set_request_repaint_callback(move |_| {
			let _ = act.send(());
		});
		let window = hotkeys::Window {
			frame: &eframe::Frame::_new_kittest(),
			ctx: &ctx,
			keyboard: keyboard.clone(),
		};
		let hotkeys = Hotkeys::new(window, controls.clone(), &runtime, bindings.clone());
		hotkeys.focused(false);
		let pressed = key(code);
		assert!(!keyboard.pressed(pressed.key, pressed.name, false), "the key is bound");
		acted.recv_timeout(TIMEOUT).expect("the key is acted on");
		controls.fired().expect("how it went is reported")
	};
	let shown = || {
		let state = engine.state.lock().unwrap();
		let program = state.compositor.program_scene().unwrap();
		(program, state.collection().clone())
	};

	let before = shown();
	assert_eq!(before.0, main);
	controls.reserve_close().expect("a close is admitted off air");
	engine.save().expect("the show saves");
	for (action, code) in actions.iter().zip(codes) {
		let refused = controls.fire(action).expect_err("the show is closing");
		assert_eq!(refused.to_string(), "the show is closing", "{action:?}");
		let refused = press(code).expect_err("the show is closing");
		assert_eq!(refused, format!("{action}: the show is closing"));
		let refused = controls.refused(&engine.state.lock().unwrap(), action);
		assert_eq!(refused.as_deref(), Some("the show is closing"), "{action:?}");
	}
	assert!(shown() == before, "a refused action changed the show");
	assert!(engine.recorder.status().is_none(), "a refused key recorded");
	assert!(!recordings.exists(), "a refused key made a file");

	// Given back, such as when the show cannot be saved, the same keys act.
	controls.release_close();
	assert_eq!(press(codes[0]).unwrap(), "took `Guest`");
	assert_eq!(shown().0, guest);
	assert_eq!(controls.fire(&Action::Mute("host".into())).unwrap(), "muted `host`");

	drop(controls);
	shutdown_engine(engine).await;
}

/// Quitting partway through an encoder check cuts it short, and waits until it
/// lets go of the GPU, rather than let the process exit under it. One that
/// nobody waits for any more is cut short too, with the engine still running.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GPU device and an H.264 encoder; run by just render-sw"]
async fn quitting_waits_for_the_encoder_check_it_cuts_short() {
	const GIVEN_UP: &str = "the encoder check was given up";
	/// Asked before the encoder opens and before each frame, so the second
	/// frame of the burst, the first timed.
	const MIDWAY: u32 = 3;

	let dir = tempfile::tempdir().unwrap();
	let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
	let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
	let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
		.await
		.expect("the studio starts");
	let canvases = [red_canvas().canvas];

	let asked = Cell::new(0);
	let refused = probe::check(engine.clone(), &canvases, || {
		asked.set(asked.get() + 1);
		asked.get() == MIDWAY
	})
	.await
	.expect_err("nobody waits for it");
	assert_eq!((refused.as_str(), asked.get()), (GIVEN_UP, MIDWAY));

	// This one stands still midway until told to go on.
	let (reached, midway) = tokio::sync::oneshot::channel();
	let (go_on, told) = mpsc::channel::<()>();
	let running = Arc::new(());
	let held = Arc::downgrade(&running);
	let checked = engine.clone();
	let mut check = Task::spawn(&tokio::runtime::Handle::current(), move || async move {
		let asked = Cell::new(0);
		let reached = Cell::new(Some(reached));
		let result = probe::check(checked, &canvases, {
			let asked = &asked;
			move || {
				let _running = &running;
				asked.set(asked.get() + 1);
				if asked.get() == MIDWAY {
					reached.take().expect("midway once").send(()).unwrap();
					told.recv().unwrap();
				}
				false
			}
		})
		.await;
		(result, asked.get())
	})
	.unwrap();
	kio::clock::timeout(TIMEOUT, midway)
		.await
		.expect("the check runs")
		.expect("the check gets midway");
	engine.stop();
	kio::clock::timeout(TIMEOUT, engine.close())
		.await
		.expect("the studio closes");
	engine.autosave.close();
	{
		let mut released = std::pin::pin!(engine.release());
		tokio::select! {
			biased;
			_ = &mut released => panic!("released with the check still running"),
			() = std::future::ready(()) => {}
		}
		go_on.send(()).unwrap();
		released.await.expect("nothing holds the engine");
	}
	assert_eq!(held.strong_count(), 0, "the check outlived the engine");
	assert_eq!(check.wait(), &(Err(GIVEN_UP.to_string()), MIDWAY), "it went on");
}

/// An engine something still holds fails its release rather than hang or pass,
/// and releases once that lets go.
#[tokio::test]
#[ignore = "needs a GPU device; run by just render-sw"]
async fn a_retained_engine_fails_its_release() {
	let dir = tempfile::tempdir().unwrap();
	let gpu = Gpu::new(Gpu::BACKENDS).await.expect("a GPU");
	let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
	let engine = start(gpu, Vec::new(), dir.path(), autosave, red_canvas())
		.await
		.expect("the studio starts");
	let stopping = engine.clone();
	tokio::task::spawn_blocking(move || stopping.stop()).await.unwrap();
	engine.close().await;

	let retained = engine.clone();
	// Nothing else runs, so the clock jumps to the release's bound.
	tokio::time::pause();
	let err = engine.release().await.expect_err("the engine is still held");
	tokio::time::resume();
	assert!(format!("{err:#}").contains("still held"), "{err:#}");

	shutdown_engine(retained).await;
}
