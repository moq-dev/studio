//! The program's simulcast ladder: the canvas, and half of it for a viewer on
//! a slow link or showing the program small.
//!
//! Two sizes, not more, since every rendition that encodes holds an encode
//! session, which consumer GPUs cap. The half size encodes only while someone
//! watches it.
//!
//! Each rendition follows its own share of the connection's bandwidth: a
//! [`Gate`] reserves its ceiling on the connection's
//! [`Allocator`](moq_net::bandwidth::Allocator), follows the grant through
//! [`moq_mux::rate`], and decides frame by frame whether it encodes and how
//! fast. The canvas size disables when its grant cannot fund it over the half
//! size, so viewers move down to the half size, and resumes once it can.

use moq_mux::rate;
use moq_net::bandwidth::{self, Rate};
use moq_net::track::Demand;
use std::sync::{
	Arc,
	atomic::{AtomicBool, Ordering},
};

/// The shortest side the half size may have: below it a picture is too small
/// to be worth a rendition, or for every hardware encoder to take.
const MIN_SIDE: u32 = 180;

/// Bits per pixel per second each rendition reserves at most, the default
/// moq's encoders and the JS publisher use: about 4.4 Mb/s for 1080p30.
const BITS_PER_PIXEL: f64 = 0.07;

/// The [`track::Refresh::ratio`](moq_net::track::Refresh::ratio) each
/// rendition advertises, as moq's own capture does: a viewer joining once a
/// group's pictures outweigh twice its keyframe asks for a keyframe, so later
/// viewers start near one.
pub const REFRESH: u32 = 2;

/// The size an encoder takes for a picture of `size`: even, since the encoder
/// subsamples chroma.
fn encodable(size: moq_video::Size) -> moq_video::Size {
	moq_video::Size::new((size.width & !1).max(2), (size.height & !1).max(2))
}

/// The sizes a canvas of `size` is encoded at, largest first: its own, and
/// half of it unless that is shorter than [`MIN_SIDE`].
pub fn sizes(size: moq_video::Size) -> Vec<moq_video::Size> {
	let half = encodable(moq_video::Size::new(size.width / 2, size.height / 2));
	let mut sizes = vec![encodable(size)];
	if half.width.min(half.height) >= MIN_SIDE {
		sizes.push(half);
	}
	sizes
}

/// The most a rendition of `size` at `framerate` sends, which it reserves and
/// encodes at while its grant allows.
pub fn ceiling(size: moq_video::Size, framerate: moq_video::FrameRate) -> Rate {
	Rate::from_bps((size.pixels() as f64 * framerate.as_f64() * BITS_PER_PIXEL) as u64)
}

/// The track priority of rendition `index` of `count`, largest first: the
/// smallest ranks at the video's, and the canvas size one below it, so the
/// allocator funds the half size first and a viewer on a slow link always has
/// a rendition.
pub fn priority(index: usize, count: usize) -> i8 {
	hang::catalog::PRIORITY.video.saturating_sub((count - 1 - index) as i8)
}

/// What a rendition does with the next frame, as its [`Gate`] decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
	/// Encode it at this bitrate.
	Encode(Rate),
	/// Skip it: nobody watches. The rendition stays advertised.
	Idle,
	/// Skip it: the grant cannot fund this rendition, so it is advertised
	/// disabled and viewers pick the smaller one.
	Disabled,
}

/// Decides whether one rendition encodes, and how fast, from its share of the
/// connection's bandwidth and whether anyone watches it.
///
/// Reads only cheap, synchronous state, so it runs every frame on the program
/// clock, even while the rendition encodes nothing.
pub struct Gate {
	demand: Demand,
	/// Held for as long as the rendition publishes: dropping it hands the
	/// room back.
	_reservation: bandwidth::Reservation,
	grant: bandwidth::Consumer,
	control: rate::Control,
	ceiling: Rate,
	always: bool,
	forced: Arc<AtomicBool>,
}

impl Gate {
	/// Gate the rendition publishing to `demand`'s track, reserving `ceiling`
	/// on `allocator`. `lower` is the next rendition down's ceiling, below which
	/// this one disables; `None` for the smallest, which never does. An
	/// `always` rendition encodes while nobody watches.
	pub fn new(
		allocator: &bandwidth::Allocator,
		demand: Demand,
		ceiling: Rate,
		lower: Option<Rate>,
		always: bool,
	) -> Self {
		Self::with_force(
			allocator,
			demand,
			ceiling,
			lower,
			always,
			Arc::new(AtomicBool::new(false)),
		)
	}

	/// Gate a rendition with an additional demand held by another output that
	/// shares its encoder. This keeps a local recording encoder running while a
	/// live relay temporarily has the only subscriber.
	pub fn with_force(
		allocator: &bandwidth::Allocator,
		demand: Demand,
		ceiling: Rate,
		lower: Option<Rate>,
		always: bool,
		forced: Arc<AtomicBool>,
	) -> Self {
		let reservation = allocator.reserve(&demand, ceiling);
		let mut policy = rate::Policy::new(ceiling);
		policy.lower = lower;
		Self {
			grant: reservation.consume(),
			_reservation: reservation,
			control: rate::Control::new(policy),
			ceiling,
			demand,
			always,
			forced,
		}
	}

	/// What the rendition does with the next frame.
	pub fn step(&mut self) -> Step {
		// A pure policy fed the current grant on every frame, rather than a
		// follower woken by changes: the frames already tick this often, and a
		// rendition that encodes nothing still steps, so it resumes.
		self.control.set_probed(self.grant.probed());
		self.control.update(self.grant.peek(), kio::clock::now());
		match self.control.target() {
			rate::Target::Disabled => Step::Disabled,
			rate::Target::Enabled(rate) if self.always || self.watched() => Step::Encode(rate),
			rate::Target::Enabled(_) => Step::Idle,
		}
	}

	/// Whether anyone subscribes to the rendition's track.
	pub fn watched(&self) -> bool {
		self.demand.wanted() || self.forced.load(Ordering::Relaxed)
	}

	/// Whether a consumer is watching this track, without a local encoder
	/// force keeping it alive for another output.
	pub fn reader_wanted(&self) -> bool {
		self.demand.wanted()
	}

	#[cfg(test)]
	fn wanted(&self) -> bool {
		self.control.target() != rate::Target::Disabled && (self.always || self.watched())
	}

	/// The rendition's share of the connection, as the allocator grants it.
	pub fn grant(&self) -> bandwidth::Consumer {
		self.grant.clone()
	}

	/// Stop disabling below another rendition, since it is now the only one.
	/// Starts following the grant afresh.
	pub fn alone(&mut self) {
		self.set_lower(None);
	}

	/// Change the next rendition's ceiling used as this gate's disable boundary.
	/// Starts following the grant afresh after the ladder changes.
	pub fn set_lower(&mut self, lower: Option<Rate>) {
		let mut policy = rate::Policy::new(self.ceiling);
		policy.lower = lower;
		self.control = rate::Control::new(policy);
	}

	/// What the rendition does on a probed link that grants it only `rate`.
	#[cfg(test)]
	pub fn granted(&mut self, rate: Rate) -> rate::Target {
		// As a session that probed the link would report.
		self.control.set_probed(true);
		self.control.update(Some(rate), kio::clock::now());
		self.control.target()
	}
}

/// When a viewer joining a track asks for a keyframe: past the newest group,
/// as the track's [`REFRESH`] ratio decides.
pub struct Joins {
	track: moq_net::track::Producer,
	demand: Demand,
	/// The newest group when the last cut was made: an ask still standing
	/// then waits on that cut's keyframe, not another.
	cut: Option<Option<u64>>,
}

impl Joins {
	/// Follow the joins of `track`.
	pub fn new(track: moq_net::track::Producer) -> Self {
		let demand = track.demand();
		Self {
			track,
			demand,
			cut: None,
		}
	}

	/// Whether the next picture should open a group, as a keyframe, for a
	/// viewer that joined. True once per ask, however many pictures the
	/// encoder holds before writing the group that answers it.
	pub fn due(&mut self) -> bool {
		let asked = matches!(
			self.demand.poll_refresh(&kio::Waiter::noop()),
			std::task::Poll::Ready(Ok(()))
		);
		if !asked {
			return false;
		}
		let largest = self.track.largest().map(|largest| largest.group);
		if self.cut == Some(largest) {
			return false;
		}
		self.cut = Some(largest);
		true
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_half_size_keeps_the_shape_down_to_a_floor() {
		let size = |width, height| moq_video::Size::new(width, height);
		assert_eq!(sizes(size(1920, 1080)), [size(1920, 1080), size(960, 540)]);
		assert_eq!(sizes(size(1080, 1920)), [size(1080, 1920), size(540, 960)], "portrait");
		assert_eq!(sizes(size(642, 362)), [size(642, 362), size(320, 180)]);
		assert_eq!(sizes(size(641, 359)), [size(640, 358)], "too small to halve");
	}

	#[test]
	fn the_half_size_ranks_first() {
		let base = hang::catalog::PRIORITY.video;
		assert_eq!([priority(0, 2), priority(1, 2)], [base - 1, base]);
		assert_eq!(priority(0, 1), base);
	}

	/// The canvas can resume before anyone switches back up to it. Only the
	/// relay serving the half size should limit its grant while it is unread.
	#[test]
	fn an_idle_failover_does_not_disable_the_unread_canvas() {
		let broadcast = moq_net::broadcast::Info::new().produce();
		let info = |rank| moq_net::track::Info::default().with_priority(priority(rank, 2));
		let canvas = broadcast.create_track("canvas", info(0)).unwrap();
		let half = broadcast.create_track("half", info(1)).unwrap();
		let fast = bandwidth::Producer::new();
		let slow = bandwidth::Producer::new();
		fast.set(Some(Rate::from_mbps(5))).unwrap();
		slow.set(Some(Rate::from_kbps(500))).unwrap();
		let primary = bandwidth::Allocator::new(fast.consume());
		let backup = bandwidth::Allocator::new(slow.consume());
		let _primary_probe = moq_net::fuzz::ProbeTarget::new(&primary);
		let _backup_probe = moq_net::fuzz::ProbeTarget::new(&backup);
		let allocator = bandwidth::Allocator::lowest([primary.clone(), backup.clone()]);
		let lower = Rate::from_mbps(1);
		let full = Rate::from_mbps(4);
		let _half = Gate::new(&allocator, half.demand(), lower, None, false);
		let mut gate = Gate::new(&allocator, canvas.demand(), full, Some(lower), false);

		let _primary_viewer = moq_net::fuzz::watch(&half, &primary);
		let backup_viewer = moq_net::fuzz::watch(&half, &backup);
		assert_eq!(gate.step(), Step::Disabled, "both relays serve the half size");
		drop(backup_viewer);
		assert_eq!(gate.step(), Step::Idle, "the canvas is available again");
		assert_eq!(gate.grant().peek(), Some(full));
	}

	/// A gate follows its share of the estimate down at once and back up over
	/// the ramp, and one that is not `always` encodes only while watched.
	#[tokio::test(start_paused = true)]
	async fn a_gate_follows_its_grant_and_its_viewers() {
		let broadcast = moq_net::broadcast::Info::new().produce();
		let consumer = broadcast.consume();
		let track = broadcast.create_track("video", None).unwrap();
		let estimate = bandwidth::Producer::new();
		estimate.set(Some(Rate::from_mbps(3))).unwrap();
		let allocator = bandwidth::Allocator::new(estimate.consume());
		let ceiling = Rate::from_mbps(2);

		let mut always = Gate::new(&allocator, track.demand(), ceiling, None, true);
		assert_eq!(always.step(), Step::Encode(ceiling));
		estimate.set(Some(Rate::from_mbps(1))).unwrap();
		assert_eq!(
			always.step(),
			Step::Encode(Rate::from_mbps(1)),
			"a drop applies at once"
		);
		assert_eq!(always.grant().peek(), Some(Rate::from_mbps(1)));
		estimate.set(Some(Rate::from_mbps(3))).unwrap();
		match always.step() {
			Step::Encode(rate) => assert!(rate < ceiling, "a raise climbs: {rate:?}"),
			step => panic!("{step:?}"),
		}
		tokio::time::advance(std::time::Duration::from_secs(5)).await;
		assert_eq!(always.step(), Step::Encode(ceiling), "and reaches the ceiling");
		drop(always);

		let mut watched = Gate::new(&allocator, track.demand(), ceiling, None, false);
		assert_eq!(watched.step(), Step::Idle, "nobody watches");
		let subscription = consumer.track("video").unwrap().subscribe(None).await.unwrap();
		assert_eq!(watched.step(), Step::Encode(ceiling));
		drop(subscription);
		tokio::task::yield_now().await;
		assert_eq!(watched.step(), Step::Idle, "the viewer left");

		let forced = Arc::new(AtomicBool::new(false));
		let mut shared = Gate::with_force(&allocator, track.demand(), ceiling, None, false, forced.clone());
		assert_eq!(shared.step(), Step::Idle, "an unattached output is idle");
		forced.store(true, Ordering::Relaxed);
		assert_eq!(
			shared.step(),
			Step::Encode(ceiling),
			"an attached output holds the encoder open"
		);
		forced.store(false, Ordering::Relaxed);
		assert_eq!(shared.step(), Step::Idle, "detaching the output releases the encoder");
	}

	/// A rendition disabled wants no frame, and one left alone stops disabling
	/// below the smaller one it had.
	#[tokio::test(start_paused = true)]
	async fn a_gate_left_alone_never_disables() {
		let broadcast = moq_net::broadcast::Info::new().produce();
		let track = broadcast.create_track("video", None).unwrap();
		let allocator = bandwidth::Allocator::unlimited();
		let ceiling = Rate::from_mbps(4);
		let mut gate = Gate::new(&allocator, track.demand(), ceiling, Some(Rate::from_mbps(1)), true);
		let low = Rate::from_kbps(500);
		assert_eq!(gate.granted(low), rate::Target::Disabled);
		assert!(!gate.wanted(), "though it encodes always");
		gate.alone();
		assert_eq!(gate.granted(low), rate::Target::Enabled(low));
		assert!(gate.wanted());
		gate.set_lower(Some(Rate::from_mbps(1)));
		assert_eq!(gate.granted(low), rate::Target::Disabled);
	}

	/// A join past the newest group asks for one cut, however many pictures
	/// pass before its keyframe lands, and a group that lands answers it.
	#[tokio::test]
	async fn a_join_cuts_once() {
		let broadcast = moq_net::broadcast::Info::new().produce();
		let consumer = broadcast.consume();
		let info = moq_net::track::Info::default().with_refresh(moq_net::track::Refresh::default().with_ratio(REFRESH));
		let track = broadcast.create_track("video", info).unwrap();
		let mut joins = Joins::new(track.clone());
		let write = |sequence: u64, bytes: usize| {
			track
				.append_group(moq_net::frame::Frame::new(
					moq_net::Timestamp::unscaled(sequence),
					vec![0u8; bytes],
				))
				.unwrap()
		};
		assert!(!joins.due(), "nobody watches");
		let _first = consumer.track("video").unwrap().subscribe(None).await.unwrap();
		// A first viewer of an empty track asks for its first group, which a
		// fresh encoder opens with anyway.
		assert!(joins.due());
		let mut group = write(0, 100);
		assert!(!joins.due(), "the group landed");
		// Deltas outweighing twice the keyframe make the next join ask.
		group
			.write_frame(moq_net::frame::Frame::new(
				moq_net::Timestamp::unscaled(0),
				vec![0u8; 300],
			))
			.unwrap();
		let _second = consumer.track("video").unwrap().subscribe(None).await.unwrap();
		assert!(joins.due(), "a join past the newest group");
		assert!(!joins.due(), "the keyframe is still in the encoder");
		group.finish_at(1).unwrap();
		let _group = write(1, 100);
		assert!(!joins.due(), "group 1 answered it");
	}
}
