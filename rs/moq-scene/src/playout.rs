//! When a broadcast source's audio sounds and its pictures show: on its
//! publisher's timestamps, against one [`sync`] clock per broadcast, as in
//! `moq play`.
//!
//! Each track folds its arrivals into the clock, which plays the largest
//! jitter target any track holds behind the earliest of them. In the steady
//! state, sound and pictures stamped alike are due together. A track that
//! stalls only arrives late, and never holds or moves the other: the picture
//! plays on through a sound stall, and the sound comes back on the clock, the
//! part of it more than [`STRETCH`] late skipped and the rest sped up onto
//! it. Without audio, video plays [`VIDEO_DELAY`] behind its arrivals.
//!
//! A [`Writer`] hands each sound to the bus [`WRITE_LEAD`] ahead of its
//! moment, at the bus position that moment maps to. A broadcast's sound glides
//! onto a moment that moves, as `moq play`'s does: a step of the jitter target
//! speeds it up or slows it down rather than skipping it or leaving a silence. A media source's sound goes
//! through a [`Writer`] too, placed exactly, so it sounds with the pictures it
//! shows.

use std::time::Duration;

use kio::clock::Instant;
use moq_audio::bus;
use moq_mux::sync;
use tokio::sync::watch;

use crate::source::Mixed;

/// How far a broadcast without audio plays behind its arrivals, as under
/// `moq play --delay auto`. With audio, video follows the audio's target.
pub(crate) const VIDEO_DELAY: Duration = Duration::from_millis(100);

/// The longest playout delay, the most lateness the jitter estimate can
/// represent, and so how long a stalled group is waited on before it is
/// skipped, as under `moq play --delay auto`. A shorter wait would cap the
/// estimate at it, since a skipped group is never measured.
pub const MAX_DELAY: Duration = Duration::from_secs(2);

/// How far ahead of its moment a sound is handed to the bus.
///
/// The bus mixes a block at a time, on a clock thread that may wake late, and
/// fails a write any part of which it has already mixed, so a sound is handed
/// over this long before its moment to be mixed whole.
pub(crate) const WRITE_LEAD: Duration = Duration::from_millis(50);

const _: () = assert!(
	WRITE_LEAD.as_nanos() < bus::REACH.as_nanos(),
	"a sound handed over the lead ahead is in the bus's reach"
);

/// How far a broadcast's sound may trail its moments before it skips onto
/// them, as `moq play --stretch` defaults to: within it, the sound speeds up
/// or slows down onto a moment that moved, rather than skipping or falling
/// silent.
pub(crate) const STRETCH: Duration = Duration::from_millis(200);

const _: () = assert!(
	STRETCH.as_nanos() <= bus::MAX_STRETCH.as_nanos(),
	"the bus stretches a channel this far"
);

/// How far apart two stamps may be and still meet: a millisecond-stamped
/// ingest rounds each one.
const CONTIGUOUS: Duration = Duration::from_millis(1);

/// One track's hold on its broadcast's clock: its arrivals, and for audio its
/// jitter target. Every move of the schedule is sent on `moved`, since a track
/// asleep on a deadline computed before it is due earlier or later now.
///
/// Dropping it releases its hold, which may move the schedule too.
pub(crate) struct Hold<'a> {
	track: sync::Track,
	moved: &'a watch::Sender<()>,
}

impl<'a> Hold<'a> {
	/// Hold `clock` for a track of `kind`, the only one of that kind on it.
	pub(crate) fn new(clock: &sync::Producer, kind: moq_mux::container::Kind, moved: &'a watch::Sender<()>) -> Self {
		Self {
			track: clock.track(kind),
			moved,
		}
	}

	/// Fold a frame stamped `timestamp` that arrived at `now` into the clock.
	pub(crate) fn received(&self, timestamp: moq_net::Timestamp, now: Instant) {
		if self.track.received(timestamp, now) {
			self.moved.send_replace(());
		}
	}

	/// Hold the audio's jitter `target`, plus the lead its writes need so a
	/// frame on time is handed to the bus whole, up to [`MAX_DELAY`].
	pub(crate) fn set_target(&self, target: Duration) {
		if self.track.set_delay(sync::Delay {
			network: target.min(MAX_DELAY - WRITE_LEAD),
			extra: WRITE_LEAD,
		}) {
			self.moved.send_replace(());
		}
	}

	/// End this track's timeline at lost media or an encoder restart: its
	/// arrivals hold the clock again from the next frame.
	pub(crate) fn reset(&self) {
		self.track.reset();
		self.moved.send_replace(());
	}
}

impl Drop for Hold<'_> {
	fn drop(&mut self) {
		self.moved.send_replace(());
	}
}

/// What to do with a sound at a moment.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Follow {
	/// Write it to sound at this moment.
	Write(Instant),
	/// Look again at this moment, its lead before it sounds.
	Wait(Instant),
	/// It has sounded through, or the clock has no moment for it.
	Drop,
}

/// What to do at `now` with a sound lasting `duration` that the clock says
/// sounds at `due`, in a channel placing it exactly. Read `due` from the clock
/// as it is now, not as it was when the sound arrived, so a move of the
/// schedule moves the sound. One already partly due is still written: the
/// [`Writer`] trims what the bus has mixed.
pub(crate) fn follow(due: Option<Instant>, duration: Duration, now: Instant) -> Follow {
	let Some(sounds) = due else {
		return Follow::Drop;
	};
	if gone(due, duration, now, Duration::ZERO) {
		return Follow::Drop;
	}
	let write = sounds.saturating_sub(WRITE_LEAD);
	if write > now {
		return Follow::Wait(write);
	}
	Follow::Write(sounds)
}

/// Whether, at `now`, a sound lasting `duration` that the clock says sounds at
/// `due` is past playing in a channel whose sound may trail by `stretch`: it
/// sounded through more than that ago, or the clock has no moment for it.
pub(crate) fn gone(due: Option<Instant>, duration: Duration, now: Instant, stretch: Duration) -> bool {
	due.is_none_or(|sounds| sounds.saturating_add(duration).saturating_add(stretch) <= now)
}

/// Writes placed frames into a positioned bus channel, each at the bus
/// position its moment maps to: exactly there, or, with a stretch, right after
/// the sound before it, for the channel to glide onto that position.
///
/// The bus's [`Mixer`](crate::source::Mixer) advances it sample-exact on the
/// clock from its start, so a moment `t` is bus position `(t - start) * rate`.
pub(crate) struct Writer {
	channel: bus::Positioned,
	/// Bytes per sample frame of the channel's `f32` input.
	stride: usize,
	rate: u32,
	mixed: Mixed,
	/// How far the channel's sound may trail its positions, which it was
	/// opened with; zero places each write exactly.
	stretch: Duration,
	/// The bus position the last write ended at, which the next follows.
	/// With a stretch, where the channel's sound runs to at least: the
	/// earlier of its written audio played at speed and the position the
	/// channel glides onto, so a channel that sped up is never thought fuller
	/// than it is.
	end: i128,
	/// The latest bus position the sound [offered](Self::offer) so far runs to.
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	tail: i128,
}

impl Writer {
	/// Write into `channel`, opened with `stretch`, on the bus `mixed` follows,
	/// taking interleaved `f32` at the bus `rate` in `channels`.
	pub(crate) fn new(channel: bus::Positioned, mixed: Mixed, rate: u32, channels: u32, stretch: Duration) -> Self {
		Self {
			channel,
			stride: channels as usize * size_of::<f32>(),
			rate,
			mixed,
			stretch,
			end: 0,
			#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
			tail: 0,
		}
	}

	/// What to do at `now` with a sound lasting `duration` that the clock says
	/// sounds at `due`, as [`follow`] decides for an exact channel.
	///
	/// With a stretch, a sound up to the stretch late is still written, for the
	/// channel to speed up onto, and one whose moment moved later is written as
	/// the sound before it runs out, so the channel slows down onto it rather
	/// than falling silent. Only as early as its position is in the bus's
	/// reach, though: one moved further runs the channel dry, then sounds
	/// exactly on its moment.
	pub(crate) fn follow(&self, due: Option<Instant>, duration: Duration, now: Instant) -> Follow {
		if self.stretch.is_zero() {
			return follow(due, duration, now);
		}
		let Some(sounds) = due else {
			return Follow::Drop;
		};
		if gone(due, duration, now, self.stretch) {
			return Follow::Drop;
		}
		let mut write = sounds.saturating_sub(WRITE_LEAD);
		// A dry channel places a write exactly, so one written early would
		// sound early: only a channel still sounding is fed ahead.
		if self.end > *self.mixed.position.borrow() as i128 {
			let fits = sounds.saturating_add(duration).saturating_sub(bus::REACH);
			write = write.min(self.moment(self.end).saturating_sub(WRITE_LEAD).max(fits));
		}
		if write > now {
			return Follow::Wait(write);
		}
		Follow::Write(sounds)
	}

	/// Write `data` to sound at `sounds`, handed over [`WRITE_LEAD`] ahead.
	///
	/// With a stretch, it follows the sound before it, whatever its position,
	/// and the channel speeds up or slows down onto that position, skipping
	/// onto it only past the stretch. The part past what the bus holds waits
	/// until the bus has mixed far enough to hold it. Without one, see
	/// [`write_exact`](Self::write_exact).
	pub(crate) async fn write(&mut self, sounds: Instant, data: &[u8]) -> Result<(), moq_audio::Error> {
		if self.stretch.is_zero() {
			return self.write_exact(sounds, data).await;
		}
		let position = self.position(sounds);
		let frames = (data.len() / self.stride) as i128;
		let reach = self.frames(bus::REACH) as i128;
		let mut written = 0;
		loop {
			let next = *self.mixed.position.borrow_and_update() as i128;
			let at = position + written;
			let take = (next + reach - at).min(frames - written);
			if take > 0 {
				let bytes = written as usize * self.stride..(written + take) as usize * self.stride;
				self.channel.write(at.max(0) as u64, &data[bytes])?;
				// The channel's sound runs on from its end as counted, unless
				// it sped up, and settles onto the end handed over, unless it
				// slows down: it runs at least to the earlier of the two.
				self.end = (self.end.max(next) + take).min(at + take);
				written += take;
			}
			if written >= frames || self.mixed.position.changed().await.is_err() {
				return Ok(());
			}
		}
	}

	/// Write as much of `data` to sound at `sounds` as fits now, dropping the
	/// rest, for a stretching channel fed by a caller that cannot wait.
	///
	/// Its sound follows and glides as [`write`](Self::write)'s does. What is
	/// past the bus's reach does not fit, nor what would leave more waiting
	/// than a channel trailing by its stretch holds, as a flood would.
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	pub(crate) fn offer(&mut self, sounds: Instant, data: &[u8]) -> Result<(), moq_audio::Error> {
		let position = self.position(sounds);
		let reach = self.frames(bus::REACH) as i128;
		// The bus cannot advance while its position is borrowed, so the room
		// counted here is still there for the write.
		let next = self.mixed.position.borrow();
		let mixed = *next as i128;
		let tail = self.tail.max(mixed).max(position);
		let held = self.frames(self.stretch) as i128 + reach;
		let room = (mixed + reach - position).min(mixed + held - tail);
		let take = room.min((data.len() / self.stride) as i128);
		if take > 0 {
			self.channel
				.write(position.max(0) as u64, &data[..take as usize * self.stride])?;
			self.tail = tail + take;
		}
		Ok(())
	}

	/// How long `data` sounds.
	#[cfg(all(feature = "cef", any(target_os = "linux", target_os = "macos", windows)))]
	pub(crate) fn duration(&self, data: &[u8]) -> Duration {
		let frames = (data.len() / self.stride) as u64;
		Duration::from_nanos(frames * 1_000_000_000 / u64::from(self.rate))
	}

	/// Write `data` to sound exactly at `sounds`, handed over [`WRITE_LEAD`] ahead.
	///
	/// A frame that starts within [`CONTIGUOUS`] of where the last one ended
	/// continues it. The part the bus has already mixed, or overlapping the
	/// last frame, is cut, so the rest still sounds on schedule. The part past
	/// what the bus holds waits until the bus has mixed far enough to hold it,
	/// however far behind the clock it runs. Once the bus's mixer is gone,
	/// nothing mixes, and what is left is dropped.
	async fn write_exact(&mut self, sounds: Instant, data: &[u8]) -> Result<(), moq_audio::Error> {
		let mut position = self.position(sounds);
		if position.abs_diff(self.end) <= self.frames(CONTIGUOUS) {
			position = self.end;
		}
		let end = position + (data.len() / self.stride) as i128;
		let reach = self.frames(bus::REACH) as i128;
		loop {
			// The bus cannot advance while its position is borrowed, so what
			// is written lands where it has not mixed.
			let until = {
				let next = self.mixed.position.borrow_and_update();
				let from = position.max(self.end).max(*next as i128);
				if from >= end {
					return Ok(());
				}
				let until = end.min(*next as i128 + reach);
				if from < until {
					let bytes = |at: i128| (at - position) as usize * self.stride;
					self.channel.write(from as u64, &data[bytes(from)..bytes(until)])?;
					self.end = until;
				}
				until
			};
			if until >= end || self.mixed.position.changed().await.is_err() {
				return Ok(());
			}
		}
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

	/// The moment the bus mixes `position`, which is not before its start.
	fn moment(&self, position: i128) -> Instant {
		let nanos = position.max(0) as u128 * 1_000_000_000 / u128::from(self.rate);
		self.mixed.start.saturating_add(Duration::from_nanos(nanos as u64))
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

	const FRAME: Duration = Duration::from_millis(20);
	const TARGET: Duration = Duration::from_millis(100);

	fn at(millis: u64) -> Instant {
		Instant::ZERO
			.saturating_add(Duration::from_secs(10))
			.saturating_add(Duration::from_millis(millis))
	}

	fn ms(millis: u64) -> Duration {
		Duration::from_millis(millis)
	}

	fn stamp(millis: u64) -> moq_net::Timestamp {
		moq_net::Timestamp::from_millis(millis).unwrap()
	}

	/// A sound is written its lead before its moment, and still once partly
	/// due, for the writer to trim; once it has sounded through, or before the
	/// clock has a moment for it, it is dropped.
	#[test]
	fn a_sound_is_written_its_lead_ahead() {
		assert_eq!(follow(Some(at(150)), FRAME, at(0)), Follow::Wait(at(100)));
		assert_eq!(follow(Some(at(150)), FRAME, at(100)), Follow::Write(at(150)));
		assert_eq!(follow(Some(at(150)), FRAME, at(160)), Follow::Write(at(150)));
		assert_eq!(follow(Some(at(150)), FRAME, at(170)), Follow::Drop);
		assert_eq!(follow(None, FRAME, at(0)), Follow::Drop);
	}

	/// Sound and pictures stamped alike are due together, the audio's target
	/// and the write lead behind the first arrival. A sound stall leaves the
	/// pictures on their moments, and the backlog that lands late is dropped
	/// up to what is still to sound, which plays on the clock.
	#[test]
	fn a_sound_stall_leaves_the_pictures_on_their_moments() {
		let clock = sync::Producer::new(VIDEO_DELAY);
		let (moved, mut seen) = watch::channel(());
		let video = Hold::new(&clock, moq_mux::container::Kind::Video, &moved);
		let audio = Hold::new(&clock, moq_mux::container::Kind::Audio, &moved);
		audio.received(stamp(1_000), at(0));
		audio.set_target(TARGET);
		video.received(stamp(1_000), at(0));
		assert!(seen.has_changed().unwrap(), "the first arrival anchors the clock");
		seen.mark_unchanged();
		assert_eq!(clock.due(stamp(1_000)), Some(at(150)));
		assert_eq!(clock.consume().delay(), TARGET + WRITE_LEAD);

		// The audio stalls; the pictures go on arriving, and showing, on time.
		for index in 1..25 {
			video.received(stamp(1_000 + index * 20), at(index * 20));
			assert_eq!(clock.due(stamp(1_000 + index * 20)), Some(at(150 + index * 20)));
		}
		// Its backlog lands half a second late, moving nothing: what sounded
		// through meanwhile is dropped, and the rest written on the clock.
		for index in 0..25 {
			audio.received(stamp(1_000 + index * 20), at(500));
		}
		assert!(!seen.has_changed().unwrap(), "a late track moved the schedule");
		assert_eq!(follow(clock.due(stamp(1_320)), FRAME, at(500)), Follow::Drop);
		assert_eq!(follow(clock.due(stamp(1_340)), FRAME, at(500)), Follow::Write(at(490)));
		assert_eq!(follow(clock.due(stamp(1_400)), FRAME, at(500)), Follow::Write(at(550)));
		assert_eq!(follow(clock.due(stamp(1_420)), FRAME, at(500)), Follow::Wait(at(520)));

		// A stopped audio track lets the pictures play on video's own delay.
		drop(audio);
		assert!(seen.has_changed().unwrap());
		assert_eq!(clock.consume().delay(), VIDEO_DELAY);
	}

	/// However deep the jitter target, playback stays within the longest delay.
	#[test]
	fn the_delay_never_passes_the_longest() {
		let clock = sync::Producer::new(VIDEO_DELAY);
		let (moved, _) = watch::channel(());
		let audio = Hold::new(&clock, moq_mux::container::Kind::Audio, &moved);
		audio.set_target(MAX_DELAY);
		assert_eq!(clock.consume().delay(), MAX_DELAY);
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
		/// Every sample the first channel mixed, from bus position 0.
		samples: Vec<f32>,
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
			self.samples.extend(read.data.chunks(2).map(|sample| sample[0]));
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
		let mut writer = Writer::new(
			channel,
			mixed,
			config.sample_rate,
			config.layout.channels(),
			Duration::ZERO,
		);
		let mut ear = Ear {
			mixer,
			next: 0,
			reader: mix.reader(),
			start,
			rate: u64::from(config.sample_rate),
			heard: Vec::new(),
			samples: Vec::new(),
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

	/// What a broadcast's sound did through a schedule that moves at 1 s and
	/// again at 3 s, as a jitter target steps.
	struct Stepped {
		/// Frames dropped as sounded through.
		dropped: usize,
		/// Samples of silence inside the sound.
		silent: usize,
		/// The bus position the sound ended at.
		ended: u64,
		/// Every sample mixed, from bus position 0.
		samples: Vec<f32>,
	}

	impl Stepped {
		/// How far the sound mixed over `millis` trails where the schedule
		/// puts it, moved by `moved` ms, in frames: the median over the span,
		/// read off the ramp each sample's level is.
		fn lag(&self, millis: std::ops::Range<u64>, moved: i64) -> i64 {
			let mut lags: Vec<i64> = (48 * millis.start..48 * millis.end)
				.map(|position| {
					let written = f64::from(self.samples[position as usize] - RAMP.0) / f64::from(RAMP.1)
						* (STEPPED * 960) as f64;
					position as i64 - 48 * (100 + moved) - written.round() as i64
				})
				.collect();
			lags.sort_unstable();
			lags[lags.len() / 2]
		}
	}

	/// The frames [`stepped`] plays.
	const STEPPED: u64 = 250;

	/// The level the sound starts at, and how far it rises by its end, so a
	/// sample's level says which written one it is.
	const RAMP: (f32, f32) = (0.2, 0.6);

	/// Play five seconds of a ramp in 20 ms frames, through a writer whose
	/// channel stretches by `stretch`, each frame when the writer says, as a
	/// broadcast source plays one, while the schedule is `moved.0` ms later
	/// from 1 s and `moved.1` ms later from 3 s.
	async fn stepped(stretch: Duration, moved: (i64, i64)) -> Stepped {
		let (bus, driver) = bus::Bus::new(Default::default()).unwrap();
		let config = bus.config().clone();
		let strip = bus::Strip::default();
		let mut input = moq_audio::encode::Input::new(config.sample_rate, config.layout);
		input.format = moq_audio::Format::F32;
		let channel = bus.positioned(input, strip.clone(), stretch).unwrap();
		let mix = bus.mix();
		mix.route(&strip);
		let start = kio::clock::now();
		let (mixer, mixed) = Mixer::new(driver, start);
		let mut writer = Writer::new(channel, mixed, config.sample_rate, config.layout.channels(), stretch);
		let mut ear = Ear {
			mixer,
			next: 0,
			reader: mix.reader(),
			start,
			rate: u64::from(config.sample_rate),
			heard: Vec::new(),
			samples: Vec::new(),
		};

		// Frame `index` sounds 100 ms in, plus 20 ms for each before it.
		let moment = |index: u64, now: Instant| {
			let moved = match now.saturating_duration_since(start).as_millis() {
				..1_000 => 0,
				1_000..3_000 => moved.0,
				_ => moved.1,
			};
			start.saturating_add(ms((100 + index as i64 * 20 + moved) as u64))
		};
		// Never zero, so silence shows.
		let ramp = |index: u64| {
			let data: Vec<f32> = (index * 960..(index + 1) * 960)
				.flat_map(|sample| [RAMP.0 + RAMP.1 * sample as f32 / (STEPPED * 960) as f32; 2])
				.collect();
			bytemuck::cast_slice::<f32, u8>(&data).to_vec()
		};

		let mut dropped = 0;
		let play = async {
			let mut index = 0;
			while index < STEPPED {
				let now = kio::clock::now();
				match writer.follow(Some(moment(index, now)), ms(20), now) {
					Follow::Write(sounds) => {
						writer.write(sounds, &ramp(index)).await.unwrap();
						index += 1;
					}
					// The schedule moves without telling anyone, as another
					// broadcast's clock does.
					Follow::Wait(at) => kio::clock::sleep_until(at).await,
					Follow::Drop => {
						dropped += 1;
						index += 1;
					}
				}
			}
		};
		tokio::join!(play, ear.until(start.saturating_add(ms(5_500))));

		let first = ear.samples.iter().position(|sample| *sample != 0.0).expect("the sound");
		let last = ear
			.samples
			.iter()
			.rposition(|sample| *sample != 0.0)
			.expect("the sound");
		Stepped {
			dropped,
			silent: ear.samples[first..=last]
				.iter()
				.filter(|sample| **sample == 0.0)
				.count(),
			ended: last as u64 + 1,
			samples: ear.samples,
		}
	}

	/// A broadcast's sound glides onto a schedule that steps earlier and back
	/// later: nothing is dropped, nothing falls silent, it is back on the
	/// schedule a second and a half after each step, a tenth faster or slower
	/// meanwhile, and it ends on its last moment. Placed exactly, the same
	/// steps drop frames and leave a silence.
	#[tokio::test(start_paused = true)]
	async fn a_stretched_sound_glides_onto_a_moved_schedule() {
		let glided = stepped(STRETCH, (-100, 0)).await;
		assert_eq!(glided.dropped, 0, "frames dropped");
		assert_eq!(glided.silent, 0, "samples of silence");
		// 5 ms, as a time stretch converges.
		const NEAR: i64 = 240;
		for (span, moved) in [(500..900, 0), (2_500..2_900, -100), (4_500..4_900, 0)] {
			let lag = glided.lag(span.clone(), moved);
			assert!(lag.abs() <= NEAR, "{lag} frames behind over {span:?} ms");
		}
		// Gliding, not skipping: half a second after the step, half of it.
		let lag = glided.lag(1_450..1_550, -100);
		assert!((1_920..=2_880).contains(&lag), "{lag} frames behind half a second in");
		// The last frame ends at 100 + 250 * 20 ms; the channel bridges the
		// last write before a gap by up to 20 ms.
		let end = 48 * 5_100;
		assert!(
			(end - NEAR as u64..=end + 48 * 20 + NEAR as u64).contains(&glided.ended),
			"ended at {}, not {end}",
			glided.ended
		);

		let exact = stepped(Duration::ZERO, (-100, 0)).await;
		assert!(exact.dropped > 0, "an exact channel drops a step down");
		assert!(exact.silent >= 48 * 80, "an exact channel falls silent on a step up");
	}

	/// A step later after one earlier glides too: the sound the channel sped
	/// through is not counted as still to play.
	#[tokio::test(start_paused = true)]
	async fn a_sound_glides_through_consecutive_steps() {
		let glided = stepped(STRETCH, (-150, -50)).await;
		assert_eq!(glided.dropped, 0, "frames dropped");
		assert_eq!(glided.silent, 0, "samples of silence");
		// 150 ms takes nearly 2 s, so it is within 10 ms by the next step.
		for (span, moved, near) in [(2_800..3_000, -150, 480), (4_400..4_900, -50, 240)] {
			let lag = glided.lag(span.clone(), moved);
			assert!(lag.abs() <= near, "{lag} frames behind over {span:?} ms");
		}
	}

	/// A step later than the bus holds cannot glide: the sound runs out, then
	/// comes back exactly on the moved schedule rather than early, and a step
	/// back past the stretch skips onto it.
	#[tokio::test(start_paused = true)]
	async fn a_step_past_the_reach_falls_silent_then_sounds_on_schedule() {
		let stepped = stepped(STRETCH, (500, 0)).await;
		// It falls silent for the step less what the stretch could have reached.
		let reach = 48 * (500 - STRETCH.as_millis() as usize);
		assert!(
			(reach..48 * 500).contains(&stepped.silent),
			"{} samples of silence",
			stepped.silent
		);
		for (span, moved) in [(500..900, 0), (1_600..2_900, 500), (4_500..4_900, 0)] {
			let lag = stepped.lag(span.clone(), moved);
			assert!(lag.abs() <= 240, "{lag} frames behind over {span:?} ms");
		}
		assert!(stepped.dropped > 0, "the step back skips");
	}
}
