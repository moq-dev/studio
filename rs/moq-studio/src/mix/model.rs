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

// Keep the driver running after the Pick drops. A pending switch still
// owns its reader, and a reader with no pick has nothing left to wait for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
	Program,
	Minus,
	Tick,
	Drop,
}

struct Switch;
impl klaw::History for Switch {
	type Event = Action;
	type Observation = ();
	fn events(&self, h: &[Action], _: &(), out: &mut Vec<Action>) {
		if !h.contains(&Action::Drop) {
			out.extend([Action::Program, Action::Minus, Action::Drop]);
		}
		out.push(Action::Tick);
	}
	fn replay(&self, h: &[Action], cx: &mut klaw::ReplayCx) -> Result<(), klaw::Disabled> {
		let mut config = Config::default();
		config.sample_rate = 1000;
		let (bus, mut driver) = Bus::new(config).unwrap();
		let guest = moq_audio::bus::Strip::default();
		let program = bus.mix();
		program.route(&guest);
		let mut input = moq_audio::encode::Input::new(1000, moq_audio::Layout::Stereo);
		input.format = moq_audio::Format::F32;
		let mut mic = bus.positioned(input, guest.clone(), Duration::ZERO).unwrap();
		let mut pick = Some(Pick::default());
		let mut reader = pick.as_ref().unwrap().follow();
		let poll = |reader: &mut Follow| reader.poll_read(&kio::Waiter::noop());
		let mut sample = None;
		let mut position = 0;
		cx.require(poll(&mut reader).is_pending(), "wait for first pick");
		for event in h {
			match event {
				Action::Program => {
					pick.as_ref().unwrap().set(program.clone());
					sample = Some(0.5);
				}
				Action::Minus => {
					pick.as_ref().unwrap().set(program.minus([&guest]));
					sample = Some(0.);
				}
				Action::Drop => drop(pick.take()),
				Action::Tick => {
					mic.write(position, &[0.5f32.to_le_bytes(); 2].concat()).unwrap();
					driver.advance(1);
					if let Some(value) = sample {
						cx.require(
							matches!(poll(&mut reader), Poll::Ready(Some(b))
								if b.position == position && b.data.as_ref() == [value, value]),
							"exact program or minus samples",
						);
					}
					position += 1;
				}
			}
			if sample.is_none() && pick.is_none() {
				cx.require(
					matches!(poll(&mut reader), Poll::Ready(None)),
					"closed before first pick",
				);
			} else {
				cx.require(poll(&mut reader).is_pending(), "pending until bus advance");
			}
		}
		drop(driver);
		drop(pick);
		cx.require(matches!(poll(&mut reader), Poll::Ready(None)), "shutdown drains");
		Ok(())
	}
}

#[test]
fn pending_mix_minus() {
	// Pre-pick tick, pick and advance, switch, drop while pending, advance.
	klaw::history(Switch).up_to(6).audit().check().unwrap();
}
