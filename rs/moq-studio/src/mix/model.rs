//! Replay on a fresh bus. At 10 Hz the bus's 200 ms retention is just
//! two one-frame blocks, so a third unread advance forces a real eviction.
use super::*;
use moq_audio::bus::{Bus, Config};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Event {
	Pick(usize),
	Advance,
	Read,
	Stop,
}

struct Mixing;

#[derive(Default)]
struct Heard {
	produced: u64,
	next: u64,
	skipped: bool,
	stopped: bool,
}

impl klaw::History for Mixing {
	type Event = Event;
	type Observation = Heard;

	fn events(&self, history: &[Event], heard: &Heard, out: &mut Vec<Event>) {
		if !heard.stopped {
			out.extend([Event::Stop, Event::Advance, Event::Read]);
			// Back-to-back writes before a read or advance replace the same pick.
			if !matches!(history.last(), Some(Event::Pick(_))) {
				out.extend([Event::Pick(0), Event::Pick(1)]);
			}
		}
	}

	fn replay(&self, history: &[Event], cx: &mut klaw::ReplayCx) -> Result<Heard, klaw::Disabled> {
		let mut config = Config::default();
		config.sample_rate = 10;
		let (bus, mut driver) = Bus::new(config).unwrap();
		let mixes = [bus.mix(), bus.mix()];
		let pick = Pick::default();
		let (mut live, mut lagging) = (pick.follow(), pick.follow());
		pick.set(mixes[0].clone());
		let mut heard = Heard {
			produced: 1,
			next: 1,
			..Heard::default()
		};
		let read = |follow: &mut Follow| follow.poll_read(&kio::Waiter::noop()).map(|b| b.map(|b| b.position));
		// Establish both cursors. Before the first read, a follower can
		// legitimately start at the latest pick.
		driver.advance(1);
		for reader in [&mut live, &mut lagging] {
			cx.require(read(reader) == Poll::Ready(Some(0)), "first block");
		}
		for event in history {
			match *event {
				Event::Pick(index) => pick.set(mixes[index].clone()),
				Event::Advance => {
					driver.advance(1);
					cx.require(
						read(&mut live) == Poll::Ready(Some(heard.produced)),
						"unstalled continuous",
					);
					heard.produced += 1;
					cx.require(read(&mut live).is_pending(), "no duplicate");
				}
				Event::Read => heard.read(read(&mut lagging), cx),
				Event::Stop => {
					drop(driver);
					cx.require(read(&mut live) == Poll::Ready(None), "live stopped");
					for _ in heard.next..heard.produced {
						if heard.next == heard.produced {
							break;
						}
						heard.read(read(&mut lagging), cx);
					}
					cx.require(read(&mut lagging) == Poll::Ready(None), "lagging drained");
					heard.stopped = true;
					break;
				}
			}
		}
		Ok(heard)
	}

	fn quiet(&self, heard: &Heard) -> Result<(), &'static str> {
		if heard.stopped && heard.next == heard.produced {
			Ok(())
		} else {
			Err("undrained")
		}
	}
}

impl Heard {
	fn read(&mut self, actual: Poll<Option<u64>>, cx: &mut klaw::ReplayCx) {
		if self.next == self.produced {
			cx.require(actual.is_pending(), "no replay");
			return;
		}
		let oldest = self.produced.saturating_sub(2);
		// A pending switch may already hold a block evicted from the bus.
		// Nothing before the cursor or past the oldest retained block is due.
		let Poll::Ready(Some(position)) = actual else {
			cx.require(false, "missing retained block");
			return;
		};
		cx.require(
			(self.next..=self.next.max(oldest)).contains(&position),
			"replayed or skipped retained audio",
		);
		self.skipped |= position > self.next;
		self.next = position + 1;
	}
}

#[test]
fn picks_lag_and_shutdown() {
	// Three advances, two switches, a lagged read and shutdown.
	klaw::history(Mixing)
		.up_to(7)
		.audit()
		.cover_quiet("evicted and drained", |_, h| h.skipped)
		.check()
		.unwrap();
}
