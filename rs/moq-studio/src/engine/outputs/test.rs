use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Event {
	Stop,
	Retry,
	Edit(usize),
}

struct Retention(PathBuf);

impl klaw::History for Retention {
	type Event = Event;
	type Observation = ();

	fn events(&self, _: &[Event], _: &(), out: &mut Vec<Event>) {
		out.extend([Event::Stop, Event::Retry, Event::Edit(0), Event::Edit(1)]);
	}

	fn replay(&self, history: &[Event], cx: &mut klaw::ReplayCx) -> Result<(), klaw::Disabled> {
		let mut outputs = Outputs::new(self.0.clone(), DialPolicy::public()).unwrap();
		outputs.error = Some("setup failed".into());
		outputs.stop();
		let mut failed = [true; 2];
		for event in history {
			match *event {
				Event::Stop => outputs.stop(),
				Event::Retry => {
					outputs.clear_errors();
					failed.fill(false);
				}
				Event::Edit(i) => {
					let id = outputs.store.settings().nth(i).unwrap().id.as_str().to_owned();
					outputs.replace_store(outputs.store.clone(), Some(id));
					failed[i] = false;
				}
			}
			cx.require(!outputs.sending() && !outputs.live(), "no active output");
			let statuses = outputs.snapshot();
			cx.require(statuses.len() == failed.len(), "destinations retained");
			for (status, failed) in statuses.iter().zip(failed) {
				cx.require(status.state == if failed { "failed" } else { "off" }, "failed status");
				cx.require(
					status.error.as_deref() == failed.then_some("setup failed"),
					"failure retained",
				);
			}
		}
		Ok(())
	}
}

#[test]
fn stopping_retains_terminal_errors_until_retry() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("outputs.toml");
	let mut store = destinations::Store::load(path.clone()).unwrap();
	for name in ["first", "second"] {
		let add = serde_json::from_value(serde_json::json!({
			"name":name, "kind":"rtmp", "url":"rtmp://example.org/live", "stream_key":name
		}))
		.unwrap();
		store = store.changed(destinations::Change::Add(add)).unwrap();
	}
	// An edit on each destination with another stop in between.
	klaw::history(Retention(path)).up_to(3).audit().check().unwrap();
}

/// Let the audio worker encode one more bus period, then report back.
async fn tick(clock: &kio::clock::Installed, pts: &mut watch::Receiver<Option<moq_net::Timestamp>>) {
	pts.borrow_and_update();
	clock.advance(Duration::from_millis(10)).unwrap();
	pts.changed().await.unwrap();
}

async fn decoder(
	broadcast: &moq_net::broadcast::Producer,
	catalog: &moq_mux::catalog::Producer,
) -> moq_audio::decode::Consumer {
	let config = catalog.snapshot().audio.renditions["aac"].clone();
	moq_audio::decode::Consumer::new(&broadcast.consume(), &config, "aac", Default::default())
		.await
		.unwrap()
}

/// Run the program until `audio` decodes PCM, and return its timestamp.
async fn pcm(
	audio: &mut moq_audio::decode::Consumer,
	clock: &kio::clock::Installed,
	pts: &mut watch::Receiver<Option<moq_net::Timestamp>>,
) -> moq_net::Timestamp {
	let mut read = std::pin::pin!(async {
		loop {
			if let moq_audio::decode::Read::Frame(frame) = audio.read().await.unwrap().expect("decoded PCM") {
				assert!(!frame.data.is_empty());
				return frame.timestamp;
			}
		}
	});
	for _ in 0..100 {
		tokio::select! {
			biased;
			timestamp = &mut read => return timestamp,
			() = tick(clock, pts) => {}
		}
	}
	panic!("no PCM in a second of program audio");
}

/// Whether the push named `id` was replaced since this was last asked: a fresh
/// [`Destination`] reports its state once, and these ones never change state.
fn replaced(live: &mut Live, id: &destinations::Id) -> bool {
	let push = live.pushes.get_mut(id).unwrap();
	push.destination.poll_next(&kio::Waiter::noop()).is_ready()
}

#[tokio::test]
async fn aac_failure_is_reported_and_retried_while_another_destination_sends() {
	let clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	moq_tokio::crypto::install_default();
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("outputs.toml");
	let mut store = destinations::Store::load(path.clone()).unwrap();
	for audio in ["opus", "aac"] {
		let add = serde_json::from_value(serde_json::json!({
			"name":audio, "kind":"rtmp", "url":"rtmp://example.org/live", "stream_key":audio, "audio":audio
		}))
		.unwrap();
		store = store.changed(destinations::Change::Add(add)).unwrap();
	}
	let saved: Vec<_> = store.settings().cloned().collect();
	let [opus_id, aac_id] = [&saved[0].id, &saved[1].id];

	let mut program = program(path);
	let mut pts = program.handles.audio.pts.clone();

	// Hold the shared video encode with one that never lists a track. No hardware
	// encoder is probed, and both pushes keep waiting for video rather than dial.
	let mut live = Live::new(
		&program.handles._local_origin,
		&program.handles._catalog,
		DialPolicy::public(),
		program.handles.audio.aac.clone(),
	)
	.unwrap();
	live.video.open(
		saved[0].encode.at(program.doc.collection.canvas().framerate_value()),
		Video {
			track: "video".into(),
			opening: None,
			output: None,
			error: None,
			phase: 0,
		},
	);
	let (broadcast, catalog) = (live.route.broadcast().clone(), live.catalog.clone());
	program.handles.outputs.live = Some(live);

	program.start_live().unwrap();
	let mut audio = decoder(&broadcast, &catalog).await;
	let mut last = pcm(&mut audio, &clock, &mut pts).await;

	// A producer edits the failed destination, or presses Go Live again.
	for edit in [true, false] {
		let outputs = &mut program.handles.outputs;
		let live = outputs.live.as_mut().unwrap();
		assert!(replaced(live, aac_id));
		assert_eq!(
			replaced(live, opus_id),
			edit,
			"only the first pass sees a new Opus push"
		);
		assert!(!replaced(live, aac_id) && !replaced(live, opus_id));

		// Fail the worker's next write: its stereo blocks do not divide into the 6.1
		// frames this encoder takes. It publishes to a broadcast of its own, leaving the
		// name free for the retry, and needs a subscriber or the worker skips it.
		let mut doomed = moq_net::broadcast::Info::new().produce();
		let doomed_catalog = moq_mux::catalog::Producer::new(&mut doomed, Default::default()).unwrap();
		let bus = program.render.sources.context().audio.config();
		let mut options = moq_audio::encode::Options::default();
		options.track = Some("aac".into());
		options.config = moq_audio::encode::Config::from_input(
			moq_audio::encode::Codec::Aac,
			&moq_audio::encode::Input::new(bus.sample_rate, bus.layout),
		);
		let input = moq_audio::encode::Input::new(bus.sample_rate, moq_audio::Layout::SixPointOne);
		let producer = moq_audio::encode::Producer::new(&doomed, doomed_catalog.clone(), input, &options).unwrap();
		live.aac.set(Ok(producer));
		let _subscriber = decoder(&doomed, &doomed_catalog).await;
		assert!(live.aac.available());
		for _ in 0..100 {
			if live.aac.error().is_some() {
				break;
			}
			tick(&clock, &mut pts).await;
		}

		let statuses = outputs.snapshot();
		assert_eq!((statuses[0].state, &statuses[0].error), ("connecting", &None));
		assert_eq!(statuses[1].state, "failed");
		outputs.prune_failed();
		assert!(
			!outputs.live.as_ref().unwrap().pushes.contains_key(aac_id),
			"failed destination push must release its destination handle"
		);
		let error = statuses[1].error.as_deref().unwrap();
		assert!(error.starts_with("AAC encoder: "), "{error}");
		// The Opus push alone keeps the session up.
		assert!(outputs.sending());
		let opus = outputs.live.as_mut().unwrap().pushes.remove(opus_id).unwrap();
		assert!(!outputs.sending() && !outputs.live());
		outputs.live.as_mut().unwrap().pushes.insert(opus_id.clone(), opus);
		program.observe_demand();
		assert_eq!(program.live_controller.state(), LiveState::Starting);
		assert_eq!(program.handles.outputs.snapshot(), statuses, "only a retry clears it");

		if edit {
			let (reply, _reply) = oneshot::channel();
			program.handle_event(ProgramEvent::SavedDestinations {
				result: Ok(program.handles.outputs.store.clone()),
				reply,
				affected: Some(aac_id.as_str().to_owned()),
			});
		} else {
			program.start_live().unwrap();
		}
		for status in program.handles.outputs.snapshot() {
			assert_eq!((status.state, status.error), ("connecting", None));
		}
		audio = decoder(&broadcast, &catalog).await;
		let resumed = pcm(&mut audio, &clock, &mut pts).await;
		assert!(resumed > last, "{resumed:?} replays audio from before {last:?}");
		last = resumed;
	}
	let live = program.handles.outputs.live.as_mut().unwrap();
	assert!(replaced(live, aac_id) && !replaced(live, opus_id));
}

fn program(path: PathBuf) -> Program {
	let mut launch = Launch::new(Gpu::noop(), Collection::new());
	launch.destinations = Some(path);
	let show = Arc::new(initial_show(Collection::new()));
	let ops = Arc::new(initial_ops());
	Program::new(
		launch,
		super::program::Publishers {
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

mod model;
