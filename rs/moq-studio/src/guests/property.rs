//! Enumerate camera announcements (including late joins) around revocation.
//! Observe generations and track writes, never the random signed token bytes.
use super::*;
use moq_scene::{Audio, Rect};
use std::task::{Context, Poll, Waker};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Event {
	Invite,
	Camera(bool),
	Remove,
	Tick,
}

struct Guest {
	clock: kio::clock::Installed,
	key: moq_auth::Key,
}

#[derive(Default)]
struct Seen {
	generation: u64,
	removed: bool,
	online: bool,
	ticked: bool,
}

impl klaw::History for Guest {
	type Event = Event;
	type Observation = Seen;

	fn events(&self, _: &[Event], seen: &Seen, out: &mut Vec<Event>) {
		out.extend([Event::Camera(!seen.online), Event::Invite, Event::Tick]);
		if !seen.removed {
			out.push(Event::Remove);
		}
	}

	fn replay(&self, history: &[Event], cx: &mut klaw::ReplayCx) -> Result<Seen, klaw::Disabled> {
		let room = Arc::new(
			Room::new(
				&"https://relay.example/show".parse().unwrap(),
				"guests",
				self.key.clone(),
				JOIN_PAGE.parse().unwrap(),
				tests::EXPIRY,
			)
			.unwrap(),
		);
		let mut renewals = Renewals::new(room.clone(), moq_tokio::origin::spawn());
		let mut timer = Renewal::timer(&room);
		let mut context = Context::from_waker(Waker::noop());
		let camera = Path::new("alice/camera.hang").unwrap();
		let mut show = Collection::new();
		let mut setup = show.draft("saved guest");
		setup
			.set_source(
				"alice",
				Some(Source::Broadcast {
					path: "guests/alice/camera.hang".parse().unwrap(),
				}),
			)
			.unwrap();
		show.apply(&setup.finish().unwrap()).unwrap();
		room.invite("alice").unwrap();
		let mut seen = Seen::default();
		for event in history {
			seen.ticked = false;
			match *event {
				Event::Invite => {
					let invite = room.invite("alice").unwrap();
					seen.generation += u64::from(seen.removed);
					seen.removed = false;
					let fragment = url::form_urlencoded::parse(invite.link.fragment().unwrap().as_bytes());
					cx.require(
						fragment
							.into_iter()
							.any(|(k, v)| k == "generation" && v == seen.generation.to_string()),
						"link generation",
					);
				}
				Event::Camera(online) => {
					room.observe(&camera, online, &show, &History::new());
					seen.online = online;
				}
				Event::Remove => {
					room.stop_renewing("alice").unwrap();
					let mut draft = show.draft("remove");
					room.take_off(&mut draft, "alice").unwrap();
					show.apply(&draft.finish().unwrap()).unwrap();
					seen.removed = true;
				}
				Event::Tick => {
					let epsilon = Duration::from_nanos(1);
					self.clock.advance(room.expiry / 2 - epsilon).unwrap();
					cx.require(timer.poll_tick(&mut context).is_pending(), "early renewal");
					let due = self.clock.advance(epsilon).unwrap();
					cx.require(timer.poll_tick(&mut context) == Poll::Ready(due), "late renewal");
					let before = renewals.tracks.get("alice").map(|t| t.next);
					renewals.renew();
					cx.require(
						renewals.tracks.get("alice").map(|t| t.next) == before.map(|n| n + 1),
						"one write per tick",
					);
					seen.ticked = before.is_some();
				}
			}
			renewals.sync();
			let expected = (seen.online && !seen.removed).then_some(seen.generation);
			cx.require(
				renewals.tracks.get("alice").map(|t| t.generation) == expected,
				"only current generation",
			);
			cx.require(
				room.participants()["alice"].generation == seen.generation,
				"monotone generation",
			);
			cx.require(room.check_revoked(&show).is_ok(), "removal cleared placement and audio");
			// Try video and audio independently so one rejection cannot mask another.
			for video in [true, false] {
				let mut draft = show.draft("place");
				if video {
					draft
						.insert_item(&Layer::top(), 0, Item::new("alice", Rect::fill(&show.canvas())))
						.unwrap();
				} else {
					draft
						.set_audio("alice", Some(Audio::default().with_heard(true)))
						.unwrap();
				}
				let next = draft.collection().unwrap();
				cx.require(room.check_revoked(&next).is_err() == seen.removed, "revocation gate");
				if !seen.removed {
					show = next;
				}
			}
		}
		Ok(seen)
	}
}

#[tokio::test]
async fn guest_rejoins_and_renews_only_in_the_current_generation() {
	let guest = Guest {
		clock: kio::clock::Manual::new().install(&tokio::runtime::Handle::current()),
		key: tests::key("show/guests", &[""], &[""]),
	};
	// After the initial invitation: join, revoke, reinvite and renew.
	klaw::history(guest)
		.up_to(4)
		.audit()
		.cover("late join", |_, s| s.removed && s.online)
		.cover("renewed after reinvite", |_, s| s.generation == 1 && s.ticked)
		.cover("two revocations", |_, s| s.generation == 2)
		.check()
		.unwrap();
}
