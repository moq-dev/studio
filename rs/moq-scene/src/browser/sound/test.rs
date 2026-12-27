use std::ops::Range;
use std::time::Duration;

use kio::clock::Instant;
use moq_audio::bus;

use super::*;
use crate::source::Mixer;

/// Milliseconds of sound in a packet, but where a test says otherwise.
const PACKET: u64 = 10;
/// Frames a millisecond.
const RATE: u64 = 48;
/// The bus frames mixed at once.
const BLOCK: u64 = 480;
/// How far off its moment a sound may settle, in frames: 5 ms, as the time
/// stretch converges.
const NEAR: i64 = 240;
/// A stamp far from zero, as CEF's are.
const EPOCH: i64 = 1_800_000_000_000;

/// One packet the page plays.
#[derive(Clone, Copy)]
struct Packet {
	/// The millisecond it arrives at the studio.
	arrives: u64,
	pts: i64,
}

/// What one mix heard of a page.
struct Heard {
	/// Every sample mixed, from bus position 0. Each says which of the page's
	/// it is by its level, and none of those is zero.
	samples: Vec<f32>,
	/// Frames the page played.
	total: u64,
}

/// The level of the page's first frame, and how far it rises by its last.
const RAMP: (f32, f32) = (0.2, 0.6);

/// Play `packets` of [`PACKET`], each on arrival, and mix along with the paused
/// clock until `until` ms.
async fn play(packets: &[Packet], until: u64) -> Heard {
	play_sized(packets, PACKET * RATE, until).await
}

/// The same, of packets of `frames` each.
async fn play_sized(packets: &[Packet], frames: u64, until: u64) -> Heard {
	let (bus, driver) = bus::Bus::new(Default::default()).unwrap();
	let config = bus.config().clone();
	assert_eq!(u64::from(config.sample_rate), RATE * 1_000);
	let strip = bus::Strip::default();
	let mut input = moq_audio::encode::Input::new(config.sample_rate, config.layout);
	input.format = moq_audio::Format::F32;
	let channel = bus.positioned(input, strip.clone(), STRETCH).unwrap();
	let mix = bus.mix();
	mix.route(&strip);
	let mut reader = mix.reader();
	let start = kio::clock::now();
	let (mut mixer, mixed) = Mixer::new(driver, start);
	let channels = config.layout.channels();
	let mut sound = Sound::new(Writer::new(channel, mixed, config.sample_rate, channels, STRETCH));

	let total = packets.len() as u64 * frames;
	let mut samples = Vec::new();
	let mut packets = packets.iter().enumerate().peekable();
	for now in 0..until {
		kio::clock::sleep_until(start.saturating_add(Duration::from_millis(now))).await;
		while let Some((index, packet)) = packets.next_if(|(_, packet)| packet.arrives <= now) {
			let first = index as u64 * frames;
			let data: Vec<f32> = (first..first + frames)
				.flat_map(|frame| [RAMP.0 + RAMP.1 * (frame as f64 / total as f64) as f32; 2])
				.collect();
			sound.play(packet.pts, &data).expect("the page plays on");
		}
		if (now + 1).is_multiple_of(BLOCK / RATE) {
			mixer.advance(BLOCK as usize);
			let std::task::Poll::Ready(Some(block)) = reader.poll_read(&kio::Waiter::noop()) else {
				panic!("an advance publishes a block");
			};
			samples.extend(block.data.chunks(2).map(|sample| sample[0]));
		}
	}
	Heard { samples, total }
}

impl Heard {
	/// How long after its place in the page's own sound what was mixed over
	/// `millis` sounded, in frames, but for silence.
	fn trails(&self, millis: Range<u64>) -> impl Iterator<Item = i64> {
		(millis.start * RATE..millis.end * RATE).filter_map(|position| {
			let level = self.samples[position as usize];
			let frame = f64::from(level - RAMP.0) / f64::from(RAMP.1) * self.total as f64;
			(level != 0.0).then(|| position as i64 - frame.round() as i64)
		})
	}

	/// Whether everything mixed over `millis` sounded a lead after its place
	/// in the page's own sound, with no silence.
	fn on_time(&self, millis: Range<u64>) -> bool {
		let lead = WRITE_LEAD.as_millis() as i64 * RATE as i64;
		let frames = (millis.end - millis.start) * RATE;
		let near = self.trails(millis).filter(|trail| (trail - lead).abs() <= NEAR).count() as u64;
		near == frames
	}

	/// The longest silence over `millis`, in milliseconds.
	fn silence(&self, millis: Range<u64>) -> u64 {
		let (mut run, mut longest) = (0, 0);
		for sample in &self.samples[(millis.start * RATE) as usize..(millis.end * RATE) as usize] {
			run = if *sample == 0.0 { run + 1 } else { 0 };
			longest = longest.max(run);
		}
		longest / RATE
	}
}

/// `millis` of a page's sound, stamped as it plays, each packet arriving as
/// `arrives` says of the millisecond it was played at.
fn steady(millis: u64, arrives: impl Fn(u64) -> u64) -> Vec<Packet> {
	(0..millis / PACKET)
		.map(|index| index * PACKET)
		.map(|played| Packet {
			arrives: arrives(played),
			pts: EPOCH + played as i64,
		})
		.collect()
}

/// Sound plays when its stamps say, not when it arrives: packets of the size
/// CEF sends, stamped to the millisecond below, all sound exactly where they
/// follow each other, however unevenly they arrive, while enough of the lead is
/// left that the channel never slows down to bridge to the next.
#[tokio::test(start_paused = true)]
async fn uneven_arrivals_move_nothing() {
	const FRAMES: u64 = 1_024;
	let mut random = Random(1);
	let mut last = 0;
	let packets: Vec<_> = (0..5_000 * RATE / FRAMES)
		.map(|index| {
			let played = index * FRAMES;
			// In second-long runs of early and late ones, which a glide onto
			// their arrivals would follow.
			let held = if index / 48 % 2 == 0 { 0 } else { 12 };
			last = last.max(played.div_ceil(RATE) + held + random.below(5));
			Packet {
				arrives: last,
				pts: EPOCH + (played / RATE) as i64,
			}
		})
		.collect();
	let heard = play_sized(&packets, FRAMES, 5_000).await;
	assert!(heard.on_time(100..5_000));
	let (least, most) = (heard.trails(100..5_000).min(), heard.trails(100..5_000).max());
	assert_eq!(least, most, "some of it moved");
}

/// A stall on the way from the page silences it only while it lasts: the
/// backlog that arrives after it is skipped or sped through, and the sound is
/// back on its timeline rather than trailing the pictures by the stall.
#[tokio::test(start_paused = true)]
async fn a_stall_leaves_no_lasting_offset() {
	let heard = play(
		&steady(6_000, |played| match played {
			1_000..1_500 => 1_500,
			_ => played,
		}),
		6_000,
	)
	.await;
	assert!(heard.on_time(100..1_000), "before the stall");
	let silence = heard.silence(1_000..6_000);
	assert!((400..=500).contains(&silence), "{silence} ms of silence for the stall");
	assert!(heard.on_time(4_500..6_000), "after the stall");
}

/// A first packet that arrives late does not place the timeline: the ones
/// that arrive on time do.
#[tokio::test(start_paused = true)]
async fn a_late_start_leaves_no_lasting_offset() {
	for late in [60, 150, 400, 1_500] {
		let heard = play(&steady(6_000, |played| played.max(late)), 6_000).await;
		assert!(heard.on_time(5_000..6_000), "{late} ms late");
	}
}

/// Sound whose arrivals fall behind for good, by any amount, plays on that
/// much later rather than falling silent.
#[tokio::test(start_paused = true)]
async fn sound_that_stays_late_plays_on() {
	for late in [30, 60, 150, 260, 5_000] {
		let heard = play(
			&steady(9_000, |played| played + if played < 1_000 { 0 } else { late }),
			14_000,
		)
		.await;
		let resumed = 1_000 + late;
		let silence = heard.silence(resumed..9_000 + late);
		// Dropped for as long as the channel could have trailed, then due a
		// lead after the timeline starts over.
		assert!(silence <= 250, "{silence} ms of silence once {late} ms late");
		let trail = heard.trails(8_000 + late..9_000 + late).max().unwrap();
		let most = (late + 50) as i64 * RATE as i64 + NEAR;
		assert!(trail <= most, "{trail} frames behind once {late} ms late");
	}
}

/// The timeline starts over at a stamp before the last, and at one further
/// ahead than any sound that just arrived can be due, whatever the stamps.
#[test]
fn the_timeline_starts_over_at_a_jump() {
	let at = |millis: u64| Instant::ZERO.saturating_add(Duration::from_millis(10_000 + millis));
	let mut timeline = Timeline::default();
	assert_eq!(timeline.due(EPOCH, at(0)), at(50));
	// 5 ms late, and due when it would have been.
	assert_eq!(timeline.due(EPOCH + 10, at(15)), at(60));
	// 3 ms early, which moves the timeline.
	assert_eq!(timeline.due(EPOCH + 20, at(17)), at(67));
	assert_eq!(timeline.due(EPOCH + 30, at(30)), at(77));
	// Back a little, and it starts over.
	assert_eq!(timeline.due(EPOCH + 25, at(40)), at(90));
	// Back far, on to the farthest, and to the nearest.
	assert_eq!(timeline.due(-5, at(45)), at(95));
	assert_eq!(timeline.due(5, at(50)), at(100));
	assert_eq!(timeline.due(i64::MAX, at(60)), at(110));
	assert_eq!(timeline.due(i64::MIN, at(70)), at(120));
	assert_eq!(timeline.due(i64::MAX, at(80)), at(130));
	// One stamp repeated is late once its moment passes, and starts over
	// after that has lasted as long as the stretch.
	assert_eq!(timeline.due(i64::MAX, at(130)), at(130));
	assert_eq!(timeline.due(i64::MAX, at(131)), at(130));
	assert_eq!(timeline.due(i64::MAX, at(330)), at(130));
	assert_eq!(timeline.due(i64::MAX, at(331)), at(381));
}

/// A generator, so each case replays from its seed.
struct Random(u64);

impl Random {
	fn below(&mut self, below: u64) -> u64 {
		self.0 = self
			.0
			.wrapping_mul(6364136223846793005)
			.wrapping_add(1442695040888963407);
		(self.0 >> 33) % below
	}
}

/// How many random cases each property is checked on.
const SEEDS: u64 = 32;

/// Hold `packets` up on their way for two seconds, now and then for up to
/// 900 ms and by a few milliseconds of jitter always, in order, then no more.
fn hold_up(packets: &mut [Packet], random: &mut Random) {
	let mut clear = 0;
	for packet in packets {
		let played = packet.arrives;
		if played < 2_000 {
			if random.below(20) == 0 {
				clear = clear.max(played + random.below(900));
			}
			clear = clear.max(played) + random.below(8);
		}
		packet.arrives = played.max(clear);
	}
}

/// Whatever stalls, bursts, and jitter the way from the page adds, its sound
/// is on its timeline once they are over: within the three seconds a glide
/// from the whole stretch takes at a tenth faster, slowing as it closes in.
#[tokio::test(start_paused = true)]
async fn random_stalls_leave_no_lasting_offset() {
	for seed in 0..SEEDS {
		let mut random = Random(seed);
		let mut packets = steady(6_500, |played| played);
		hold_up(&mut packets, &mut random);
		let heard = play(&packets, 6_500).await;
		assert!(heard.on_time(6_000..6_500), "seed {seed}");
	}
}

/// Six and a half seconds of a page's sound arriving as it plays, stamped at
/// random for the first two.
fn strayed(random: &mut Random) -> Vec<Packet> {
	let mut packets = steady(6_500, |played| played);
	let mut pts = 0i64;
	// How this page strays, so each way gets runs of its own.
	let ways = 1 + random.below(9);
	for packet in packets.iter_mut().filter(|packet| packet.arrives < 2_000) {
		pts = match random.below(ways) {
			// Repeated, slow, or fast.
			0 => pts,
			1 => pts.saturating_add(random.below(10) as i64),
			2 => pts.saturating_add(random.below(40) as i64),
			// A small or large jump, either way.
			3 => pts.saturating_add(random.below(600) as i64),
			4 => pts.saturating_sub(random.below(600) as i64),
			5 => pts.saturating_add(random.below(1 << 31) as i64),
			6 => pts.saturating_sub(random.below(1 << 31) as i64),
			// Anything at all.
			7 => (random.below(1 << 31) << 33 | random.below(1 << 31) << 2) as i64,
			_ => [i64::MIN, 0, i64::MAX][random.below(3) as usize],
		};
		packet.pts = pts;
	}
	packets
}

/// Whatever stamps a page gives its sound, it neither fails, falls silent
/// while packets arrive, nor plays what arrived long ago, and it is back on its
/// timeline once they make sense.
#[tokio::test(start_paused = true)]
async fn random_stamps_never_stick() {
	for seed in 0..SEEDS {
		let heard = play(&strayed(&mut Random(seed)), 6_500).await;
		assert!(heard.on_time(6_000..6_500), "seed {seed}");
		// A timeline starting over on a dry channel leaves it silent for the
		// lead, and the packet that was due.
		let silence = heard.silence(100..6_500);
		assert!(silence <= 50 + PACKET, "seed {seed}: {silence} ms of silence");
		// Trailing by the stretch at most, on top of the lead.
		let oldest = heard.trails(0..6_500).max().unwrap();
		assert!(oldest <= 250 * RATE as i64, "seed {seed}: played {oldest} frames late");
	}
}

/// Nor do stalls and bursts besides.
#[tokio::test(start_paused = true)]
async fn random_stamps_through_stalls_never_stick() {
	for seed in 0..SEEDS {
		let mut random = Random(seed);
		let mut packets = strayed(&mut random);
		hold_up(&mut packets, &mut random);
		let heard = play(&packets, 6_500).await;
		assert!(heard.on_time(6_000..6_500), "seed {seed}");
	}
}

/// A flood of packets, stamped alike or as if each followed the last, fills
/// the channel and no more, and what comes after it plays.
#[tokio::test(start_paused = true)]
async fn a_flood_is_dropped() {
	for step in [0, 1, PACKET as i64, 1_000, -1] {
		let mut packets: Vec<_> = (0..2_000)
			.map(|index| Packet {
				arrives: 100 + index / 1_000,
				pts: index as i64 * step,
			})
			.collect();
		packets.extend(steady(3_000, |played| 200 + played));
		let total = packets.len() as u64 * PACKET;
		let heard = play(&packets, 3_200).await;
		// The page's last sound arrives as the mix ends: `total` of it by then.
		let trail = heard.trails(3_000..3_200).max().unwrap();
		let ahead = (total - 3_200) as i64 * RATE as i64;
		let lead = 50 * RATE as i64;
		assert!((trail + ahead - lead).abs() <= NEAR, "{step} ms apart: {trail} behind");
	}
}
