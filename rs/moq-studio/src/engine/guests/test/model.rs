//! Exercise the actor synchronously between announcements. The clock tests
//! in feed and guests verify when Wake arrives after each injected failure.
use super::*;
use crate::guests::{Config, test::Relay};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum Step {
	Invite,
	Camera(bool),
	Screen(bool),
	Take,
	Cut,
	Remove,
	DeleteSource,
	RenewTick,
	FeedExit,
	PublishError,
	Restart,
}

struct Lifecycle {
	gpu: Gpu,
	relay: Relay,
}

#[derive(Clone, Default)]
struct Seen {
	camera: bool,
	screen: bool,
	removed: bool,
	generation: u64,
	reconciled: bool,
	restarted: bool,
	heard: bool,
}

impl Lifecycle {
	fn start(&self, config: &Config, collection: Collection) -> Program {
		let runtime = tokio::runtime::Handle::current();
		let mut launch = Launch::new(self.gpu.clone(), collection.clone());
		launch.origin = Some(moq_tokio::origin::spawn().consume());
		launch.guests = Joining::connect(
			config,
			Some(&self.relay.connect),
			&self.relay.settings,
			Default::default(),
		)
		.unwrap();
		let show = Arc::new(initial_show(collection));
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
			runtime,
			Default::default(),
		)
		.unwrap()
	}
}

fn announce(actor: &mut Program, kind: &str, online: bool) {
	use futures_util::FutureExt;
	let origin = moq_tokio::origin::spawn();
	let mut events = origin.consume().announced();
	let route = origin.route(format!("alice/{kind}.hang"), Default::default()).unwrap();
	route.announce().unwrap();
	let event = events.next().now_or_never().unwrap().unwrap();
	let event = if online {
		event
	} else {
		drop(route);
		events.next().now_or_never().unwrap().unwrap()
	};
	actor.guest_event(Event::Broadcast(event)).unwrap();
}

impl klaw::History for Lifecycle {
	type Event = Step;
	type Observation = Seen;

	fn events(&self, history: &[Step], s: &Seen, out: &mut Vec<Step>) {
		out.extend([
			Step::Camera(!s.camera),
			Step::Screen(!s.screen),
			Step::Invite,
			Step::Restart,
			Step::RenewTick,
		]);
		if !s.removed {
			out.extend([Step::Take, Step::Cut, Step::Remove]);
			if s.camera {
				out.extend([Step::FeedExit, Step::PublishError]);
			}
		}
		if !history.contains(&Step::DeleteSource) {
			out.push(Step::DeleteSource);
		}
	}

	fn replay(&self, history: &[Step], cx: &mut klaw::ReplayCx) -> Result<Seen, klaw::Disabled> {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("room.jwk");
		self.relay.key.to_file(&path).unwrap();
		let config = Config {
			room: Some("guests".into()),
			room_key: Some(path),
			..Default::default()
		};
		let mut show = Collection::new();
		let mut draft = show.draft("saved guest");
		draft
			.set_source(
				"alice",
				Some(Source::Broadcast {
					path: "guests/alice/camera.hang".parse().unwrap(),
				}),
			)
			.unwrap();
		draft.set_audio("alice", Some(Audio::default())).unwrap();
		let mut scene = moq_scene::Scene::new("Guest");
		scene
			.items
			.push(Item::new("alice", moq_scene::Rect::fill(&show.canvas())));
		let guest = scene.id();
		draft.insert_scene(1, scene).unwrap();
		show.apply(&draft.finish().unwrap()).unwrap();
		let mut actor = self.start(&config, show.clone());
		let mut s = Seen::default();
		// Only the second scene contains Alice. Rediscovery after deletion
		// can restore the source, but cannot restore its scene placement.
		let mut placed = true;
		let mut on_air = false;
		// Exhaust all pairs from an on-air camera. Reinvite after removal
		// (including late shares), then check the first renewal after recovery.
		let reinvite =
			(history.contains(&Step::Remove) || history == [Step::Cut, Step::Camera(false)]).then_some(Step::Invite);
		let setup = [Step::Invite, Step::Camera(true), Step::Take];
		let mut prefix = None;
		for (n, step) in setup
			.into_iter()
			.chain(history.iter().copied())
			.chain(reinvite)
			.chain([Step::RenewTick])
			.enumerate()
		{
			if n == setup.len() + history.len() {
				prefix = Some(s.clone());
			}
			let before = actor.snapshot();
			let routes = actor.doc.live_heard.clone();
			let history = actor.doc.history.clone();
			let was_removed = s.removed;
			match step {
				Step::Invite => {
					actor.apply(Command::Guest(Action::Invite("alice".into()))).unwrap();
					s.generation += u64::from(s.removed);
					s.reconciled |= s.removed && s.screen;
					s.removed = false;
					if !(s.camera || on_air && placed) {
						s.heard = false;
					}
				}
				Step::Camera(online) => {
					announce(&mut actor, "camera", online);
					s.camera = online;
				}
				Step::Screen(online) => {
					announce(&mut actor, "screen", online);
					s.screen = online;
				}
				Step::Take => {
					actor.apply(Command::Take(guest)).unwrap();
					on_air = true;
					s.heard |= placed;
				}
				Step::Cut => {
					actor.apply(Command::Cut(None)).unwrap();
					on_air = false;
				}
				Step::Remove => {
					actor.apply(Command::Guest(Action::Remove("alice".into()))).unwrap();
					s.removed = true;
					placed = false;
					s.heard = false;
				}
				Step::DeleteSource => {
					placed = false;
					actor
						.apply(Command::Edit {
							mutation: edit::Mutation::DeleteSource("alice".into()),
							expected_revision: None,
						})
						.unwrap();
					s.heard = false;
				}
				Step::RenewTick => {
					let old = actor.guests.as_ref().unwrap().renewal.token_cursor("alice");
					actor.guest_event(Event::Renew).unwrap();
					cx.require(
						actor.guests.as_ref().unwrap().renewal.token_cursor("alice") == old.map(|(g, n)| (g, n + 1)),
						"one token per tick",
					);
				}
				Step::FeedExit => {
					actor.guests.as_mut().unwrap().feeds.exit_worker("alice");
					actor.guest_event(Event::Wake).unwrap();
				}
				Step::PublishError => {
					actor.guests.as_ref().unwrap().renewal.finish_track("alice");
					actor.guest_event(Event::Renew).unwrap();
					cx.require(
						actor.guests.as_ref().unwrap().renewal.token_cursor("alice").is_none(),
						"write failed",
					);
					actor.guest_event(Event::Wake).unwrap();
				}
				Step::Restart => {
					// A stale autosave can predate a durable removal.
					let saved = if s.removed {
						show.clone()
					} else {
						(*actor.doc.collection).clone()
					};
					actor = self.start(&config, saved);
					on_air = false;
					s.camera = false;
					s.screen = false;
					s.heard = false;
					s.restarted |= s.removed;
				}
			}
			let after = actor.snapshot();
			let guests = actor.guests.as_ref().unwrap();
			let participant = &guests.room.participants()["alice"];
			cx.require(
				(participant.removed, participant.generation) == (s.removed, s.generation),
				"persistent revocation",
			);
			cx.require(
				(participant.camera, participant.screen) == (s.camera, s.screen),
				"online shares",
			);
			let expected = (s.camera && !s.removed).then_some(s.generation);
			cx.require(guests.feeds.generation("alice") == expected, "current return worker");
			cx.require(
				guests.renewal.token_cursor("alice").map(|p| p.0) == expected,
				"current renewal",
			);
			cx.require(actor.doc.live_heard.contains("alice") == s.heard, "automatic route");
			cx.require(
				after.sources.get("alice").is_some_and(|source| source.heard) == s.heard,
				"published audio",
			);
			cx.require(
				guests.room.check_revoked(&actor.doc.collection).is_ok(),
				"no revoked injection",
			);
			if s.removed {
				cx.require(
					actor.doc.live_heard.is_empty() && actor.visible_sources().is_empty(),
					"removed guest off air",
				);
				if matches!(step, Step::Camera(_) | Step::Screen(_)) {
					cx.require(
						before.show.collection == actor.doc.collection,
						"revoked announcement ignored",
					);
				}
			}
			if was_removed && step == Step::Invite {
				for (kind, online) in [("camera", s.camera), ("screen", s.screen)] {
					let expected = Source::Broadcast {
						path: format!("guests/alice/{kind}.hang").parse().unwrap(),
					};
					cx.require(
						!online
							|| actor
								.doc
								.collection
								.sources()
								.values()
								.any(|source| *source == expected),
						"online share reconciled",
					);
				}
			}
			if step != Step::Restart {
				let changed = matches!(step, Step::Take | Step::Cut)
					|| before.show.collection != actor.doc.collection
					|| routes != actor.doc.live_heard
					|| history.position() != actor.doc.history.position()
					|| history.entries().ne(actor.doc.history.entries());
				cx.require(
					after.show.revision == before.show.revision + u64::from(changed),
					"exact durable revision",
				);
				cx.require(after.show.collection == actor.doc.collection, "published collection");
			}
		}
		let mut prefix = prefix.unwrap();
		prefix.reconciled = s.reconciled;
		Ok(prefix)
	}
}

#[tokio::test]
async fn guest_program_lifecycle() {
	let relay = Relay::start().await;
	klaw::history(Lifecycle {
		gpu: Gpu::noop(),
		relay,
	})
	.up_to(2)
	.cover("guest heard", |_, s| s.heard)
	.cover("late screen restored", |_, s| s.reconciled)
	.cover("revoked across restart", |_, s| s.restarted)
	.check()
	.unwrap();
}
