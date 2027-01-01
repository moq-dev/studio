//! The program and recording read the same mix. A guest's return feed
//! reads that mix with the guest's own microphone removed.
//!
//! Each output follows a [`Pick`], which the program clock sets from the
//! collection, and reads the picked mix on its own thread or task. A mix's
//! reader never holds the bus up, so an output that falls behind loses only
//! its own audio.

use std::task::{Poll, ready};
use std::time::Duration;

use bytes::BytesMut;
use kio::clock::Instant;

use crate::engine::ProgramClock;

use moq_audio::bus::{Block, Minus, Mix, Reader};

/// What an output reads from the program bus.
#[derive(Clone)]
pub enum Mixed {
	/// The full program mix.
	Mix(Mix),
	/// The program without a guest's camera strips.
	Minus(Minus),
}

impl Mixed {
	fn reader(&self) -> Reader {
		match self {
			Self::Mix(mix) => mix.reader(),
			Self::Minus(minus) => minus.reader(),
		}
	}
}

impl From<Mix> for Mixed {
	fn from(mix: Mix) -> Self {
		Self::Mix(mix)
	}
}

impl From<Minus> for Mixed {
	fn from(minus: Minus) -> Self {
		Self::Minus(minus)
	}
}

/// Which mix an output reads, as last picked.
#[derive(Clone, Default)]
pub struct Pick(kio::Producer<Picked>);

#[derive(Default)]
struct Picked {
	/// How many times a mix was picked, so a reader sees each pick once.
	generation: u64,
	/// The mix, and a reader starting at the first block after the pick.
	mix: Option<(Mixed, Reader)>,
}

impl Pick {
	/// Read `mix` from its next block on. Picking the mix already read
	/// changes nothing a reader hears.
	pub fn set(&self, mix: impl Into<Mixed>) {
		let mix = mix.into();
		let reader = mix.reader();
		// Fails only once every handle is gone, when nothing reads it.
		if let Ok(mut picked) = self.0.write() {
			picked.generation += 1;
			picked.mix = Some((mix, reader));
		}
	}

	/// A reader of whichever mix is picked, starting with the next pick or
	/// the current one.
	pub fn follow(&self) -> Follow {
		Follow {
			pick: self.0.consume(),
			seen: 0,
			end: 0,
			current: None,
			next: None,
		}
	}
}

/// Reads the blocks of the [`Pick`]ed mix, switching between mixes on a block
/// boundary, so a new pick neither drops nor repeats a block.
pub struct Follow {
	pick: kio::Consumer<Picked>,
	/// The generation of the pick read last.
	seen: u64,
	/// Where the block after the last one read starts, which a new pick
	/// starts at or after.
	end: u64,
	/// The mix being read, held so it outlives a pick that drops it from the
	/// collection until the next one takes over.
	current: Option<(Mixed, Reader)>,
	/// The mix picked since, with its first block once read, until the
	/// current one has caught up to it.
	next: Option<(Mixed, Reader, Option<Block>)>,
}

impl Follow {
	/// The next block of the picked mix, or `None` once the bus has stopped and
	/// every block kept for this reader has been read. Waits for a first pick.
	pub fn poll_read(&mut self, waiter: &kio::Waiter) -> Poll<Option<Block>> {
		let block = ready!(self.poll_next(waiter));
		if let Some(block) = &block {
			// Zero before the first block, which starts wherever the bus is.
			if self.end != 0 && block.position > self.end {
				let frames = block.position - self.end;
				tracing::warn!(frames, "an output skipped audio: it or the audio clock stalled");
			}
			self.end = block.position + block.frames() as u64;
		}
		Poll::Ready(block)
	}

	fn poll_next(&mut self, waiter: &kio::Waiter) -> Poll<Option<Block>> {
		let seen = self.seen;
		let picked = self.pick.poll(waiter, |picked| match &picked.mix {
			Some(mix) if picked.generation != seen => Poll::Ready((picked.generation, mix.clone())),
			_ => Poll::Pending,
		});
		let picked = picked.map(Result::ok);
		// Closed once the bus stops, leaving no pick to wait for.
		let mut ended = matches!(picked, Poll::Ready(None));
		if let Poll::Ready(Some((generation, (mix, reader)))) = picked {
			self.seen = generation;
			self.next = Some((mix, reader, None));
		}

		while let Some((_, reader, first @ None)) = &mut self.next {
			match reader.poll_read(waiter) {
				// Already read from the current mix, which the bus advanced
				// since this mix was picked.
				Poll::Ready(Some(block)) if block.position < self.end => {}
				Poll::Ready(Some(block)) => *first = Some(block),
				// The bus stopped, so the current mix ends too.
				Poll::Ready(None) => {
					self.next = None;
					ended = true;
				}
				Poll::Pending => break,
			}
		}
		let first = match &self.next {
			Some((_, _, Some(first))) => Some(first.position),
			_ => None,
		};

		let block = match &mut self.current {
			Some((_, reader)) => ready!(reader.poll_read(waiter)),
			// Nothing read yet, so the next mix starts at its first block.
			None if first.is_some() => return Poll::Ready(self.switch()),
			None if ended && self.next.is_none() => return Poll::Ready(None),
			None => return Poll::Pending,
		};
		match (block, first) {
			// Every mix advances on the one clock, so the current mix reaches
			// the next one's first block, which takes over from there.
			(Some(block), Some(first)) if block.position < first => Poll::Ready(Some(block)),
			(_, Some(_)) => Poll::Ready(self.switch()),
			(block, None) => Poll::Ready(block),
		}
	}

	/// Read the next mix from now on, starting with its first block.
	fn switch(&mut self) -> Option<Block> {
		let (mix, reader, first) = self.next.take()?;
		self.current = Some((mix, reader));
		first
	}

	/// The next block of the picked mix, or `None` once the bus has stopped.
	pub async fn read(&mut self) -> Option<Block> {
		kio::wait(|waiter| self.poll_read(waiter)).await
	}
}

/// Convert bus positions and samples to the input shared by the program and
/// guest encoders. Each output keeps its own cursor and recycles its PCM buffer.
pub struct Frames {
	clock: ProgramClock,
	start: Instant,
	rate: u32,
	next: Option<(u64, u128)>,
	scratch: BytesMut,
}

impl Frames {
	pub fn new(clock: ProgramClock, start: Instant, rate: u32) -> Self {
		Self {
			clock,
			start,
			rate,
			next: None,
			scratch: BytesMut::new(),
		}
	}

	/// The next demanded block anchors a fresh codec timeline.
	pub fn idle(&mut self) {
		self.next = None;
	}

	pub fn frame(&mut self, block: &Block) -> anyhow::Result<(moq_audio::Frame, bool)> {
		let timestamp = self.clock.capture_audio_block(self.start, block.position, self.rate)?;
		let micros = timestamp.as_micros()?;
		// A skipped block or a suspend can break continuity independently.
		// Match moq_audio::encode::Clock::Host's 100 ms steering limit.
		let reanchor = self.next.is_none_or(|(position, expected)| {
			position != block.position || micros > expected + Duration::from_millis(100).as_micros()
		});
		let duration = block.frames() as u128 * 1_000_000 / u128::from(self.rate);
		self.next = Some((block.position.saturating_add(block.frames() as u64), micros + duration));

		// The previous frame is dropped after the synchronous writes. Reserve
		// the whole block at once so BytesMut can reclaim that allocation.
		self.scratch.reserve(size_of_val(&*block.data));
		for sample in block.data.iter() {
			self.scratch.extend_from_slice(&sample.to_le_bytes());
		}
		Ok((
			moq_audio::Frame::new(timestamp, self.scratch.split().freeze()),
			reanchor,
		))
	}
}

#[cfg(test)]
mod tests {
	use moq_audio::bus::{Bus, Driver, Live, Strip};

	use super::*;

	/// The default bus's 10 ms block.
	const BLOCK: usize = 480;

	/// A stereo source the test feeds `value` one block per advance.
	fn source(bus: &Bus) -> (Live, Strip) {
		let strip = Strip::default();
		let mut input = moq_audio::encode::Input::new(48_000, moq_audio::Layout::Stereo);
		input.format = moq_audio::Format::F32;
		(bus.live(input, strip.clone()).unwrap(), strip)
	}

	fn feed(channel: &mut Live, value: f32) {
		let data: Vec<u8> = std::iter::repeat_n(value, BLOCK * 2)
			.flat_map(f32::to_le_bytes)
			.collect();
		channel.write(&data).unwrap();
	}

	/// The block `follow` already has waiting.
	fn ready(follow: &mut Follow) -> Option<Block> {
		match follow.poll_read(&kio::Waiter::noop()) {
			Poll::Ready(block) => block,
			Poll::Pending => panic!("no block waiting"),
		}
	}

	/// Two mixes of one source each, `a` playing 0.25 and `b` 0.5, run past
	/// the bus's latency so each mix carries its source.
	fn mixes() -> (Driver, Mix, Mix, [Live; 2]) {
		let (bus, mut driver) = Bus::new(Default::default()).unwrap();
		let (mut quiet, quiet_strip) = source(&bus);
		let (mut loud, loud_strip) = source(&bus);
		let a = bus.mix();
		a.route(&quiet_strip);
		let b = bus.mix();
		b.route(&loud_strip);
		driver.advance(BLOCK);
		for _ in 0..20 {
			feed(&mut quiet, 0.25);
			feed(&mut loud, 0.5);
			driver.advance(BLOCK);
		}
		(driver, a, b, [quiet, loud])
	}

	/// Switching mixes, even while the output lags, plays every position once.
	#[test]
	fn a_new_pick_neither_drops_nor_repeats_a_block() {
		let (mut driver, a, b, [mut quiet, mut loud]) = mixes();
		let pick = Pick::default();
		let mut follow = pick.follow();
		assert!(
			follow.poll_read(&kio::Waiter::noop()).is_pending(),
			"nothing picked yet"
		);

		pick.set(a.clone());
		let mut step = |driver: &mut Driver| {
			feed(&mut quiet, 0.25);
			feed(&mut loud, 0.5);
			driver.advance(BLOCK);
		};
		step(&mut driver);
		let first = ready(&mut follow).unwrap();
		assert_eq!(first.data[0], 0.25);

		// Two blocks behind when the pick changes: both still come from `a`.
		step(&mut driver);
		step(&mut driver);
		pick.set(b.clone());
		step(&mut driver);
		let mut heard = Vec::new();
		while let Poll::Ready(Some(block)) = follow.poll_read(&kio::Waiter::noop()) {
			heard.push((block.position, block.data[0]));
		}
		let at = |n: u64| first.position + n * BLOCK as u64;
		assert_eq!(heard, [(at(1), 0.25), (at(2), 0.25), (at(3), 0.5)]);

		// Picking the mix already read changes nothing.
		pick.set(b.clone());
		step(&mut driver);
		assert_eq!(
			ready(&mut follow).map(|block| (block.position, block.data[0])),
			Some((at(4), 0.5))
		);

		drop(driver);
		assert!(ready(&mut follow).is_none(), "the bus stopped");
	}

	/// A pick whose reader starts at a block the follower already read, as one
	/// made while the bus advances can, starts after it instead.
	#[test]
	fn a_pick_never_replays_a_block() {
		let (mut driver, a, b, [mut quiet, mut loud]) = mixes();
		let pick = Pick::default();
		let mut follow = pick.follow();
		let mut step = |driver: &mut Driver| {
			feed(&mut quiet, 0.25);
			feed(&mut loud, 0.5);
			driver.advance(BLOCK);
		};
		pick.set(a.clone());
		step(&mut driver);
		ready(&mut follow).unwrap();
		let late = b.reader();
		step(&mut driver);
		let read = ready(&mut follow).unwrap();
		{
			let mut picked = pick.0.write().ok().unwrap();
			picked.generation += 1;
			picked.mix = Some((b.clone().into(), late));
		}
		step(&mut driver);
		let next = ready(&mut follow).unwrap();
		assert_eq!(next.position, read.position + BLOCK as u64, "read once");
		assert_eq!(next.data[0], 0.5);
	}

	/// A follower that stops reading holds up neither the bus nor another reader.
	#[test]
	fn a_stalled_output_loses_only_its_own_audio() {
		let (mut driver, a, _b, [mut quiet, _loud]) = mixes();
		let pick = Pick::default();
		pick.set(a.clone());
		let mut stalled = pick.follow();
		let mut live = pick.follow();
		feed(&mut quiet, 0.25);
		driver.advance(BLOCK);
		let start = ready(&mut stalled).unwrap().position;
		assert_eq!(ready(&mut live).unwrap().position, start);

		// A second's worth, read by `live` only.
		for index in 1..=100u64 {
			feed(&mut quiet, 0.25);
			driver.advance(BLOCK);
			let block = ready(&mut live).unwrap();
			assert_eq!(block.position, start + index * BLOCK as u64, "never held up");
		}
		let resumed = ready(&mut stalled).unwrap();
		assert!(
			resumed.position > start + BLOCK as u64,
			"the stalled output skipped ahead"
		);
	}
}

#[cfg(test)]
mod model;
