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
