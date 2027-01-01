//! Real destination handles and AAC worker. A canvas too wide to encode
//! stops every opener at the size check, before probing hardware or
//! publishing a track. The actor sees a result only when it polls frame.
use super::*;

struct Fanout {
	program: std::cell::RefCell<Program>,
	opus: destinations::Store,
	both: destinations::Store,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum Action {
	VideoFailure,
	AudioFailure,
	Remove,
	Add,
	EditOpus,
	EditAac,
	Retry,
	Sync,
	Prune,
}

impl Fanout {
	// A recording-free worker with no subscribers sends Idle on a due
	// frame. Re-arm it after each delivery to observe the cadence without
	// performing GPU copies. Check every prefix of two complete periods.
	fn pace_and_fail(program: &mut Program, cx: &mut klaw::ReplayCx) {
		let outputs = &mut program.handles.outputs;
		let live = outputs.live.as_mut().unwrap();
		let video = live.video.iter_mut().next().unwrap().1;
		let (send, recv) = std_mpsc::sync_channel(1);
		let failed = Arc::new(Mutex::new(None));
		video.opening = None;
		video.output = Some(VideoOutput {
			idle: false,
			frames: Some(send),
			thread: None,
			encoded: Default::default(),
			copies: Default::default(),
			failed: failed.clone(),
			demands: Vec::new(),
		});
		let mut tick = export::Tick {
			pool: &mut Default::default(),
			gpu: &program.render.gpu,
			compositor: &program.render.compositor,
			copies: &mut 0,
			timestamp: moq_net::Timestamp::ZERO,
			current: None,
			off_air: None,
			capacity: 1,
		};
		let mut delivered = 0;
		for n in 0..6 {
			outputs.frame(&mut tick, 90);
			if let Ok(message) = recv.try_recv() {
				assert!(matches!(message, render::VideoWorkerInput::Idle));
				delivered += 1;
			}
			cx.require(delivered == 1 + n * 60 / 90, "paced from first tick");
			let video = outputs.live.as_mut().unwrap().video.iter_mut().next().unwrap().1;
			video.output.as_mut().unwrap().idle = false;
		}
		*failed.lock().unwrap() = Some("worker failed".into());
		outputs.frame(&mut tick, 90);
		cx.require(outputs.worker_count() == 0, "terminal worker detached");
	}
}

impl klaw::History for Fanout {
	type Event = Action;
	type Observation = ();
	fn events(&self, h: &[Action], _: &(), out: &mut Vec<Action>) {
		use Action::*;
		match h {
			[] => out.extend([VideoFailure, AudioFailure, Remove]),
			[Remove] => out.extend([Add, VideoFailure]),
			[Remove, VideoFailure] => out.push(Add),
			[VideoFailure | AudioFailure] => out.extend([EditOpus, EditAac, Retry, Sync, Prune, Remove]),
			[_, Prune] => out.extend([Sync, Retry, EditOpus, EditAac]),
			_ => {}
		}
	}
	fn quiet(&self, _: &()) -> Result<(), &'static str> {
		Ok(())
	}
	fn replay(&self, h: &[Action], cx: &mut klaw::ReplayCx) -> Result<(), klaw::Disabled> {
		use Action::*;
		let program = &mut *self.program.borrow_mut();
		let outputs = &mut program.handles.outputs;
		outputs.store = self.both.clone();
		outputs.clear_errors();
		program.sync_outputs();
		let outputs = &mut program.handles.outputs;
		let ids: Vec<_> = self.both.settings().map(|s| s.id.clone()).collect();
		let key = Encode::default();
		let live = outputs.live.as_mut().unwrap();
		let first = live.video.get(&key).unwrap().track.clone();
		for id in &ids {
			assert!(replaced(live, id));
		}
		let mut active = [true, true];
		let mut failed_video = false;
		let mut failed_audio = false;
		let mut expect_new = false;
		for &action in h {
			let outputs = &mut program.handles.outputs;
			match action {
				VideoFailure => {
					Self::pace_and_fail(program, cx);
					failed_video = true;
					cx.require(!program.handles.outputs.sending(), "shared failure stops everyone");
				}
				AudioFailure => {
					let live = outputs.live.as_mut().unwrap();
					live.aac.clear();
					live.aac.set(Err("audio failed".into()));
					failed_audio = true;
					cx.require(outputs.sending(), "opus stays up");
				}
				Prune => {
					outputs.prune_failed();
					active = [!failed_video, false];
				}
				_ => {
					let prior = active;
					match action {
						Retry => {
							outputs.clear_errors();
							active = [true, true];
						}
						EditOpus | EditAac => {
							let i = usize::from(action == EditAac);
							outputs.replace_store(outputs.store.clone(), Some(ids[i].as_str().to_owned()));
							active[i] = true;
						}
						Remove => {
							outputs.replace_store(self.opus.clone(), None);
							active[1] = false;
						}
						Add => {
							outputs.replace_store(self.both.clone(), None);
							active[1] = true;
						}
						Sync => {}
						_ => unreachable!(),
					}
					program.sync_outputs();
					let outputs = &mut program.handles.outputs;
					expect_new = failed_video && matches!(action, Retry | EditOpus | EditAac | Add);
					let retry_audio = failed_audio && matches!(action, Retry | EditAac);
					let live = outputs.live.as_mut().unwrap();
					for (i, id) in ids.iter().enumerate() {
						if active[i] {
							let fresh = !prior[i] || expect_new || (i == 1 && retry_audio);
							cx.require(replaced(live, id) == fresh, "only affected pushes replaced");
						}
					}
					if active[1] {
						cx.require(
							live.aac.available() == (!failed_audio || retry_audio),
							"AAC retries only on request",
						);
					}
				}
			}
			let outputs = &program.handles.outputs;
			cx.require(
				!outputs.retry_all && outputs.retry_ids.is_empty(),
				"sync consumes retries",
			);
			let live = outputs.live.as_ref().unwrap();
			for (id, on) in ids.iter().zip(active) {
				cx.require(
					live.pushes.contains_key(id) == on,
					"failed pushes stay pruned until retried",
				);
			}
			let video = live.video.get(&key);
			cx.require(video.is_some() == active.contains(&true), "last user releases encoder");
			if let Some(video) = video {
				cx.require(
					(video.track != first) == expect_new,
					"replace failed shared encoder once",
				);
				cx.require(video.error.is_some() == (failed_video && !expect_new), "failure state");
			}
		}
		// Every prefix is replayed. Drain its real references one by one.
		let outputs = &mut program.handles.outputs;
		let live = outputs.live.as_mut().unwrap();
		let count = live.pushes.len();
		for (i, push) in live.pushes.values().enumerate() {
			cx.require(
				live.video.leave(&push.encode).is_some() == (i + 1 == count),
				"exact video references",
			);
		}
		cx.require(live.video.take().is_empty(), "no leaked encoders");
		outputs.stop();
		Ok(())
	}
}

#[tokio::test]
async fn output_histories() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	moq_tokio::crypto::install_default();
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("outputs.toml");
	let mut store = destinations::Store::load(path.clone()).unwrap();
	let add = |audio| {
		destinations::Change::Add(
			serde_json::from_value(serde_json::json!({
				"name":audio,"kind":"rtmp","url":"rtmp://example.org/live","stream_key":audio,"audio":audio
			}))
			.unwrap(),
		)
	};
	store = store.changed(add("opus")).unwrap();
	let opus = store.clone();
	let both = store.changed(add("aac")).unwrap();
	let mut program = program(path);
	let mut draft = program.doc.collection.draft("oversized video");
	draft.set_canvas(moq_scene::Canvas::new(4096, 2, 90).unwrap()).unwrap();
	program.doc.collection = Arc::new(draft.into_parts().unwrap().0);
	let model = Fanout {
		program: std::cell::RefCell::new(program),
		opus,
		both,
	};
	klaw::history(model).max_depth(3).audit().check().unwrap();
}
