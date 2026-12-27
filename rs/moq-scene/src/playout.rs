//! Place local media and browser audio on the program bus. Broadcasts use
//! [`moq_audio::playout`] on their own shared audio and video clock.

use std::time::Duration;

use kio::clock::Instant;
use moq_audio::bus;

use crate::source::Mixed;

/// How far ahead of its moment a sound is handed to the bus.
///
/// The bus mixes a block at a time, on a clock thread that may wake late, and
/// fails a write any part of which it has already mixed, so a sound is handed
/// over at least this long before its moment to be mixed whole.
pub(crate) const WRITE_LEAD: Duration = Duration::from_millis(50);

const _: () = assert!(
	WRITE_LEAD.as_nanos() < bus::REACH.as_nanos(),
	"a sound handed over the lead ahead is in the bus's reach"
);

/// How far apart two stamps may be and still meet: a millisecond-stamped
/// ingest rounds each one.
const CONTIGUOUS: Duration = Duration::from_millis(1);

/// A positioned bus channel for a file or a browser page. The mixer advances
/// sample-exactly from its start, so a moment `t` is position `(t - start) * rate`.
pub(crate) struct Writer {
	channel: bus::Positioned,
	/// Bytes per sample frame of the channel's `f32` input.
	stride: usize,
	rate: u32,
	mixed: Mixed,
	/// Where the last file write ended, or a page's queued audio runs to.
	end: i128,
}

impl Writer {
	pub(crate) fn new(channel: bus::Positioned, mixed: Mixed, rate: u32, channels: u32) -> Self {
		Self {
			channel,
			stride: channels as usize * size_of::<f32>(),
			rate,
			mixed,
			end: 0,
		}
	}

	/// Write as much of `data` to sound at `sounds` as fits now, dropping the
	/// rest, for a stretching channel fed by a caller that cannot wait.
	///
	/// Keep both the target position and the queued audio within the room
	/// a page's stretching channel holds, even if the page floods it.
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	pub(crate) fn offer(&mut self, sounds: Instant, data: &[u8]) -> Result<(), moq_audio::Error> {
		let position = self.position(sounds);
		let reach = self.frames(bus::REACH) as i128;
		// The bus cannot advance while its position is borrowed, so the room
		// counted here is still there for the write.
		let next = self.mixed.position.borrow();
		let mixed = *next as i128;
		let tail = self.end.max(mixed).max(position);
		let held = self.frames(moq_audio::playout::DEFAULT_STRETCH) as i128 + reach;
		let room = (mixed + reach - position).min(mixed + held - tail);
		let take = room.min((data.len() / self.stride) as i128);
		if take > 0 {
			self.channel
				.write(position.max(0) as u64, &data[..take as usize * self.stride])?;
			self.end = tail + take;
		}
		Ok(())
	}

	/// How long `data` sounds.
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	pub(crate) fn duration(&self, data: &[u8]) -> Duration {
		let frames = (data.len() / self.stride) as u64;
		Duration::from_nanos(frames * 1_000_000_000 / u64::from(self.rate))
	}

	/// Choose when a play begins and queue its first sound, `after` that, with
	/// the bus held still between the two, so however long the caller stalls
	/// before or after, the sound is heard at the moment chosen. Returns that
	/// moment and how many bytes of `data` were queued, the rest to
	/// [`write`](Self::write) on from there.
	///
	/// `soonest` is the soonest it may begin, as of when it is called. While the
	/// bus lags the clock too far to hold [`WRITE_LEAD`] of the play, it waits
	/// for the bus to catch up, which may skip what it lagged by.
	pub(crate) async fn begin(
		&mut self,
		soonest: impl Fn() -> Instant,
		after: Duration,
		data: &[u8],
	) -> Result<(Instant, usize), moq_audio::Error> {
		let mut mixed = self.mixed.position.clone();
		loop {
			{
				// The bus cannot advance while its position is borrowed.
				let next = mixed.borrow_and_update();
				let begin = soonest();
				if self.position(begin.saturating_add(WRITE_LEAD)) <= self.reach(*next) {
					let position = self.position(begin.saturating_add(after));
					let until = self.fill(*next, position, data)?;
					return Ok((begin, (until - position).max(0) as usize * self.stride));
				}
			}
			// The mixer is gone, so nothing will sound.
			if mixed.changed().await.is_err() {
				return Ok((soonest(), 0));
			}
		}
	}

	/// Write `data` to sound exactly at `sounds`, handed over ahead of it.
	///
	/// A frame that starts within [`CONTIGUOUS`] of where the last one ended
	/// continues it. The part the bus has already mixed, or overlapping the
	/// last frame, is cut, so the rest still sounds on schedule. The part past
	/// what the bus holds waits until the bus has mixed far enough to hold it,
	/// however far behind the clock it runs. Once the bus's mixer is gone,
	/// nothing mixes, and what is left is dropped.
	pub(crate) async fn write(&mut self, sounds: Instant, data: &[u8]) -> Result<(), moq_audio::Error> {
		let mut position = self.position(sounds);
		if position.abs_diff(self.end) <= self.frames(CONTIGUOUS) {
			position = self.end;
		}
		let end = position + (data.len() / self.stride) as i128;
		let mut mixed = self.mixed.position.clone();
		loop {
			// The bus cannot advance while its position is borrowed, so what
			// is written lands where it has not mixed.
			let until = self.fill(*mixed.borrow_and_update(), position, data)?;
			if until >= end || mixed.changed().await.is_err() {
				return Ok(());
			}
		}
	}

	/// Queue what of `data`, sounding from `position`, the bus still holds with
	/// `next` the next frame it mixes, returning where that ends. The caller
	/// keeps the bus there meanwhile.
	fn fill(&mut self, next: u64, position: i128, data: &[u8]) -> Result<i128, moq_audio::Error> {
		let end = position + (data.len() / self.stride) as i128;
		let until = end.min(self.reach(next));
		let wanted = position.max(self.end);
		let from = wanted.max(i128::from(next));
		if from > wanted && wanted < end {
			tracing::debug!(frames = from.min(end) - wanted, "cut sound handed over late");
		}
		if from < until {
			let bytes = |at: i128| (at - position) as usize * self.stride;
			self.channel.write(from as u64, &data[bytes(from)..bytes(until)])?;
			self.end = until;
		}
		Ok(until)
	}

	/// The end of what the bus holds with `next` the next frame it mixes.
	fn reach(&self, next: u64) -> i128 {
		i128::from(next) + self.frames(bus::REACH) as i128
	}

	/// The bus position sounding at `at`, to the nearest frame.
	fn position(&self, at: Instant) -> i128 {
		let start = self.mixed.start;
		let nanos = match at.checked_duration_since(start) {
			Some(after) => after.as_nanos() as i128,
			None => -(start.duration_since(at).as_nanos() as i128),
		};
		(nanos * i128::from(self.rate) + 500_000_000).div_euclid(1_000_000_000)
	}

	/// The whole frames `duration` spans.
	fn frames(&self, duration: Duration) -> u128 {
		duration.as_nanos() * u128::from(self.rate) / 1_000_000_000
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::source::Mixer;

	fn ms(millis: u64) -> Duration {
		Duration::from_millis(millis)
	}

	/// The bus mixed a block at a time along with a paused clock, as the
	/// program's audio clock mixes it, noting each change in what one mix heard.
	struct Ear {
		mixer: Mixer,
		reader: bus::Reader,
		/// The bus position of the next frame mixed.
		next: u64,
		start: Instant,
		rate: u64,
		/// Each bus position the first channel changed at, and what to.
		heard: Vec<(u64, f32)>,
	}

	impl Ear {
		const BLOCK: u64 = 480;

		/// Mix every block the clock passes up to `until`, as it passes each.
		async fn until(&mut self, until: Instant) {
			loop {
				let next = self.next + Self::BLOCK;
				let due = self
					.start
					.saturating_add(Duration::from_nanos(next * 1_000_000_000 / self.rate));
				if due > until {
					return;
				}
				kio::clock::sleep_until(due).await;
				self.block();
			}
		}

		/// Mix the next block now, whatever the clock says.
		fn block(&mut self) {
			self.mixer.advance(Self::BLOCK as usize);
			self.next += Self::BLOCK;
			let std::task::Poll::Ready(Some(read)) = self.reader.poll_read(&kio::Waiter::noop()) else {
				panic!("an advance publishes a block");
			};
			let mut last = self.heard.last().map_or(0.0, |(_, value)| *value);
			for (index, sample) in read.data.chunks(2).enumerate() {
				if sample[0] != last {
					last = sample[0];
					self.heard.push((read.position + index as u64, last));
				}
			}
		}
	}

	/// A frame sounds at the bus position its moment maps to, sample-exact:
	/// handed over ahead, continuing the last across a stamp's rounding,
	/// overlapping it, late, wholly late, while the bus lags the clock a little
	/// and far past what it holds, and longer than the bus holds. Whatever
	/// cannot sound when it says is cut.
	#[tokio::test(start_paused = true)]
	async fn a_write_sounds_at_its_position() {
		let (bus, driver) = bus::Bus::new(Default::default()).unwrap();
		let config = bus.config().clone();
		let strip = bus::Strip::default();
		let mut input = moq_audio::encode::Input::new(config.sample_rate, config.layout);
		input.format = moq_audio::Format::F32;
		let channel = bus.positioned(input, strip.clone(), Duration::ZERO).unwrap();
		let mix = bus.mix();
		mix.route(&strip);
		let start = kio::clock::now();
		let (mixer, mixed) = Mixer::new(driver, start);
		let mut writer = Writer::new(channel, mixed, config.sample_rate, config.layout.channels());
		let mut ear = Ear {
			mixer,
			next: 0,
			reader: mix.reader(),
			start,
			rate: u64::from(config.sample_rate),
			heard: Vec::new(),
		};
		let at = |millis: u64| start.saturating_add(ms(millis));
		// `millis` of a frame of `value`, at 48 frames a millisecond.
		let frame = |value: f32, millis: usize| bytemuck::cast_slice::<f32, u8>(&vec![value; 2 * 48 * millis]).to_vec();

		ear.until(at(10)).await;
		writer.write(at(60), &frame(1.0, 20)).await.unwrap();
		ear.until(at(30)).await;
		// Stamped half a millisecond after the last ended.
		writer
			.write(at(80).saturating_add(Duration::from_micros(500)), &frame(2.0, 20))
			.await
			.unwrap();
		// Overlapping the last by 5 ms.
		writer.write(at(95), &frame(3.0, 20)).await.unwrap();

		ear.until(at(1_000)).await;
		writer.write(at(990), &frame(4.0, 20)).await.unwrap();
		ear.until(at(2_000)).await;
		writer.write(at(1_980), &frame(5.0, 20)).await.unwrap();

		// The bus stalls 30 ms behind the clock, then catches up.
		ear.until(at(2_970)).await;
		kio::clock::sleep_until(at(3_000)).await;
		writer.write(at(3_050), &frame(6.0, 20)).await.unwrap();
		ear.until(at(3_200)).await;

		// Longer than the bus holds, handed over as the bus mixes.
		ear.until(at(4_000)).await;
		let long = frame(7.0, 300);
		let (written, ()) = tokio::join!(writer.write(at(4_050), &long), ear.until(at(4_500)));
		written.unwrap();

		// The bus stalls half a second behind the clock: the write waits for
		// it to catch up, rather than landing past what it holds.
		kio::clock::sleep_until(at(5_000)).await;
		let short = frame(8.0, 20);
		let (written, ()) = tokio::join!(writer.write(at(5_050), &short), ear.until(at(5_200)));
		written.unwrap();

		// The bus mixes the block the clock reaches just as a late frame is
		// handed over: its tail lands after that block.
		ear.until(at(5_990)).await;
		kio::clock::sleep_until(at(5_995)).await;
		ear.block();
		writer.write(at(5_990), &frame(9.0, 20)).await.unwrap();
		ear.until(at(6_100)).await;

		assert_eq!(
			ear.heard,
			[
				(48 * 60, 1.0),
				(48 * 80, 2.0),
				(48 * 100, 3.0),
				(48 * 115, 0.0),
				(48 * 1_000, 4.0),
				(48 * 1_010, 0.0),
				(48 * 3_050, 6.0),
				(48 * 3_070, 0.0),
				(48 * 4_050, 7.0),
				(48 * 4_350, 0.0),
				(48 * 5_050, 8.0),
				(48 * 5_070, 0.0),
				(48 * 6_000, 9.0),
				(48 * 6_010, 0.0),
			]
		);
	}

	/// A play begins the lead after the clock while the bus keeps up with it,
	/// and once the bus catches up otherwise, its first sound heard whole there:
	/// after the play begins, or longer than the bus holds, written on from
	/// what was queued.
	#[tokio::test(start_paused = true)]
	async fn a_play_begins_where_the_bus_sounds_it() {
		for (lag, after, millis) in [
			(0, 0, 20),
			(90, 0, 20),
			(0, 30, 20),
			(0, 500, 20),
			(0, 0, 300),
			(400, 0, 300),
		] {
			let (bus, driver) = bus::Bus::new(Default::default()).unwrap();
			let config = bus.config().clone();
			let strip = bus::Strip::default();
			let mut input = moq_audio::encode::Input::new(config.sample_rate, config.layout);
			input.format = moq_audio::Format::F32;
			let channel = bus.positioned(input, strip.clone(), Duration::ZERO).unwrap();
			let mix = bus.mix();
			mix.route(&strip);
			let start = kio::clock::now();
			let (mixer, mixed) = Mixer::new(driver, start);
			let mut writer = Writer::new(channel, mixed, config.sample_rate, config.layout.channels());
			let mut ear = Ear {
				mixer,
				next: 0,
				reader: mix.reader(),
				start,
				rate: u64::from(config.sample_rate),
				heard: Vec::new(),
			};
			let data = bytemuck::cast_slice::<f32, u8>(&vec![1.0; 2 * 48 * millis as usize]).to_vec();
			kio::clock::sleep_until(start.saturating_add(ms(lag))).await;

			let soonest = || kio::clock::now().saturating_add(WRITE_LEAD);
			let play = async {
				let (begin, queued) = writer.begin(soonest, ms(after), &data).await.unwrap();
				let sounded = (queued / writer.stride) as u64;
				let rest = begin
					.saturating_add(ms(after))
					.saturating_add(Duration::from_nanos(sounded * 1_000_000_000 / u64::from(writer.rate)));
				writer.write(rest, &data[queued..]).await.unwrap();
				begin
			};
			let begin = tokio::join!(play, async {
				// The bus resumes once the play had its chance to begin.
				tokio::task::yield_now().await;
				ear.until(start.saturating_add(ms(1_500))).await;
			})
			.0;
			let sounds = (begin - start + ms(after)).as_millis() as u64;
			assert!(sounds >= lag + 50 + after, "no sooner than the lead");
			assert_eq!(
				ear.heard,
				[(48 * sounds, 1.0), (48 * (sounds + millis), 0.0)],
				"{lag} ms behind, {millis} ms sounding {after} ms in"
			);
		}
	}
}
