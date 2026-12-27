//! What finding the encoder a destination shares costs, as distinct encoder
//! settings (1, 16, 256) and destinations per setting (1, 4, 16) grow.
//!
//! `one_more` is a destination switched on and off again beside those already
//! sending, which costs the same however many there are. `go_live` gives every
//! destination its encoder from none, which grows with the destinations alone,
//! and fails if two with the same settings ever open two.
//!
//! Run with `cargo bench -p moq-studio`, or `swole bench` for timings.

#[path = "../src/sharing.rs"]
#[allow(
	dead_code,
	unused_imports,
	reason = "the studio is a binary, so its module is included, tests and all, and this uses part of it"
)]
mod sharing;

use std::fmt;
use std::hint::black_box;

use sharing::{Encode, Sharing};

#[derive(Clone, Copy)]
struct Case {
	settings: usize,
	destinations: usize,
}

impl fmt::Display for Case {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{}settings-{}destinations", self.settings, self.destinations)
	}
}

fn cases() -> impl Iterator<Item = Case> {
	[1, 16, 256]
		.into_iter()
		.flat_map(|settings| [1, 4, 16].map(|destinations| Case { settings, destinations }))
}

/// How each destination takes the program: every setting once, then again, so
/// those that share one are never side by side.
fn asks(case: Case) -> Vec<Encode> {
	let settings = (0..case.settings).map(|index| Encode {
		bitrate: 1000 + index as u32,
		..Encode::default()
	});
	settings.cycle().take(case.settings * case.destinations).collect()
}

/// An encoder for each of `asks`, opening only what none has, and how many it
/// opened.
fn send(sharing: &mut Sharing<Encode, u32>, asks: &[Encode]) -> u32 {
	let mut opened = 0;
	for ask in asks {
		if sharing.join(ask).is_none() {
			sharing.open(*ask, opened);
			opened += 1;
		}
	}
	opened
}

struct Sending {
	sharing: Sharing<Encode, u32>,
	/// Another that takes what the last one does.
	more: Encode,
}

fn sending(case: Case) -> Sending {
	let asks = asks(case);
	let mut sharing = Sharing::default();
	send(&mut sharing, &asks);
	Sending {
		sharing,
		more: *asks.last().expect("a destination"),
	}
}

#[swole::bench(args = cases(), setup = sending)]
fn one_more(sending: &mut Sending) {
	let more = black_box(sending.more);
	let shared = sending.sharing.join(&more).copied();
	assert!(black_box(shared).is_some(), "it is open already");
	assert!(sending.sharing.leave(&more).is_none(), "others still take it");
}

#[swole::bench(args = cases(), setup = |case: Case| (case.settings, asks(case)))]
fn go_live((settings, asks): &mut (usize, Vec<Encode>)) {
	let mut sharing = Sharing::default();
	let opened = send(&mut sharing, black_box(asks));
	assert_eq!(opened as usize, *settings, "one for each setting");
	black_box(&sharing);
}

fn main() {
	swole::main();
}
