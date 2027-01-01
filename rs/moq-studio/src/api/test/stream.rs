use super::*;
use crate::engine::{ExtensionCommand, tests::lifecycle_collection};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
	Edit,
	Route,
	Noop,
	Stale,
	Ops,
	State,
	DeliverOps,
	Tick,
}

struct Stream<'a> {
	runtime: &'a tokio::runtime::Runtime,
	state: ServerState,
	scene: SceneId,
}

#[derive(Default)]
struct Seen {
	pending: u64,
	ops: bool,
	routed: bool,
	skipped: bool,
}

impl klaw::History for Stream<'_> {
	type Event = Step;
	type Observation = Seen;

	fn events(&self, _: &[Step], seen: &Seen, out: &mut Vec<Step>) {
		out.extend([Step::Edit, Step::Noop, Step::Stale, Step::Ops, Step::Tick]);
		if !seen.routed {
			out.push(Step::Route);
		}
		if seen.pending > 0 {
			out.push(Step::State);
		}
		if seen.ops {
			out.push(Step::DeliverOps);
		}
	}

	fn replay(&self, history: &[Step], cx: &mut klaw::ReplayCx) -> Result<Seen, klaw::Disabled> {
		self.runtime.block_on(async {
			let engine = &self.state.engine;
			// Reuse the frozen actor. Start every trace with the caller off air
			// and compare relative revisions, independent of earlier replays.
			engine.cut(None).await.unwrap();
			let reset = br#"{"type":"cmd","id":"reset","op":"patch_audio","params":{"name":"caller","patch":{"heard":false,"muted":true}}}"#;
			assert!(ws_dispatch(&self.state, reset).await.ok);
			let initial = engine.snapshot();
			let mut revision = initial.show.revision;
			let mut ops = initial.ops.ops_revision;
			let mut stream = WsStream::new(engine);
			let mut seen = Seen::default();
			let mut delivered = None;
			// Drain after every prefix, even when no watch was read between commands.
			let steps = [Step::State].iter().chain(history).chain(&[Step::DeliverOps, Step::State]);
			for (seq, step) in steps.enumerate() {
				let id = seq.to_string();
				let command = |op, params| {
					WsEvent::Command(json!({"type":"cmd","id":id,"op":op,"params":params}).to_string().into())
				};
				let event = match step {
					Step::Ops => {
						engine.dispatch(Command::Extension(ExtensionCommand::StopRecording)).await.unwrap();
						ops += 1;
						seen.ops = true;
						continue;
					}
					Step::Edit => {
						revision += 1;
						seen.pending += 1;
						command("patch_scene",json!({"id":self.scene.as_u64(),"patch":{"name":format!("revision-{revision}")}}))
					}
					Step::Route => {
						revision += 1;
						seen.pending += 1;
						seen.routed = true;
						command("cut", json!({"id":self.scene.as_u64()}))
					}
					Step::Noop => command("patch_show", json!({})),
					Step::Stale => command("patch_show", json!({"expected_revision":revision-1,"framerate":24})),
					Step::State => WsEvent::State,
					Step::DeliverOps => WsEvent::Ops,
					Step::Tick => WsEvent::Tick,
				};
				if *step == Step::State && seq > 0 {
					cx.require(stream.durable.has_changed().unwrap() == (seen.pending > 0), "durable wake");
				}
				if *step == Step::DeliverOps {
					cx.require(stream.ops.has_changed().unwrap() == seen.ops, "operational wake");
				}
				let frame = stream.frame(&self.state, event).await.map(|text| serde_json::from_str::<Value>(&text.unwrap()).unwrap());
				match step {
					Step::State => {
						cx.require(frame.is_some() == (delivered != Some(revision)), "one state per new revision");
						if let Some(frame) = frame {
							cx.require(frame["type"] == "state" && frame["revision"] == revision && frame["ops_revision"] == ops, "current state");
							cx.require(frame["collection"]["audio"]["caller"]["heard"] == seen.routed, "effective route");
							delivered = Some(revision);
							seen.skipped |= seen.pending > 1;
							if seq <= history.len() { seen.pending = 0; }
						}
					}
					Step::DeliverOps => {
						cx.require(frame.is_some() == seen.ops, "ops notification");
						if let Some(frame) = frame {
							cx.require(frame["type"] == "ops" && frame["ops_revision"] == ops, "latest ops");
							if seq <= history.len() { seen.ops = false; }
						}
					}
					Step::Tick => {
						cx.require(frame.is_some() == (delivered == Some(revision)), "no tick ahead of state");
						if let Some(frame) = frame {
							cx.require(frame["type"] == "tick" && frame["revision"] == revision, "current tick");
						}
					}
					_ => {
						let ack = frame.expect("command did not settle");
						let ok = *step != Step::Stale;
						cx.require(ack["type"] == "ack" && ack["id"] == id && ack["ok"] == ok, "matching ack");
						cx.require(ack["revision"] == json!(ok.then_some(revision)) && ack["ops_revision"] == json!(ok.then_some(ops)), "exact ack revisions");
						cx.require(ok || ack["error"]["code"] == "conflict", "stale ack");
					}
				}
			}
			Ok(seen)
		})
	}
}

#[test]
fn websocket_delivery_and_settlement() {
	let runtime = tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()
		.unwrap();
	let (collection, _, scene) = lifecycle_collection();
	let (engine, _clock) = runtime.block_on(start_manual(Launch::new(Gpu::noop(), collection)));
	let state = ServerState::new(engine.clone(), ApiConfig::default());
	let model = Stream {
		runtime: &runtime,
		state,
		scene,
	};
	klaw::history(model)
		.up_to(3)
		.audit()
		.cover("slow reader across a route change", |_, s| s.skipped && s.routed)
		.check()
		.unwrap();
	runtime.block_on(engine.shutdown()).unwrap();
}
