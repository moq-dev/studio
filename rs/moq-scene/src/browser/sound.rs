//! When a page's sound plays: on the timeline its timestamps give, a lead
//! behind the earliest it arrived on it, so a stall on the way from the page
//! never leaves it trailing the page's pictures.

use std::time::Duration;

use kio::clock::Instant;
use moq_audio::playout::DEFAULT_STRETCH as STRETCH;

use crate::playout::{WRITE_LEAD, Writer};

#[cfg(test)]
mod test;

/// A page's sound on its way into the bus.
///
/// The timestamps come from the page's processes, so they choose only which
/// moment within the bus's reach a sound plays at, or that it is dropped. They
/// never make the reader wait or hold more than the channel does.
pub(crate) struct Sound {
	writer: Writer,
	timeline: Timeline,
}

impl Sound {
	/// Play into `writer`, opened with [`STRETCH`].
	pub(crate) fn new(writer: Writer) -> Self {
		Self {
			writer,
			timeline: Timeline::default(),
		}
	}

	/// Play interleaved `samples`, just arrived, whose first frame the page
	/// presents at `pts` milliseconds.
	///
	/// Never waits: what comes too late, or has no room, is dropped.
	pub(crate) fn play(&mut self, pts: i64, samples: &[f32]) -> Result<(), moq_audio::Error> {
		let now = kio::clock::now();
		let due = self.timeline.due(pts, now);
		let data = bytemuck::cast_slice(samples);
		if due.saturating_add(self.writer.duration(data)).saturating_add(STRETCH) <= now {
			return Ok(());
		}
		self.writer.offer(due, data)
	}
}

/// Maps a page's timestamps to moments on the clock.
#[derive(Default)]
struct Timeline {
	/// The last sound's timestamp, and the moment it was due.
	last: Option<(i64, Instant)>,
	/// When the sounds still arriving after their moments began to.
	late: Option<Instant>,
}

impl Timeline {
	/// The moment a sound stamped `pts` milliseconds, arriving at `now`, is due.
	///
	/// It keeps its distance from the last one, never more than the lead ahead
	/// of its arrival. So the earliest arrival places the timeline, and a sound
	/// a stall held up is due when it would have been. The timeline starts over
	/// from a sound stamped before the last, and from one that arrives after
	/// its moment once they have for [`STRETCH`]: as long as the channel can
	/// trail, so arrivals that fall behind steadily are caught before any is
	/// dropped, and a stall's backlog has that long to drain.
	fn due(&mut self, pts: i64, now: Instant) -> Instant {
		let soonest = now.saturating_add(WRITE_LEAD);
		let mut due = match self.last {
			Some((last, due)) if pts >= last => due
				.saturating_add(Duration::from_millis(pts.abs_diff(last)))
				.min(soonest),
			_ => soonest,
		};
		if due >= now {
			self.late = None;
		} else if now.saturating_duration_since(*self.late.get_or_insert(now)) >= STRETCH {
			self.late = None;
			due = soonest;
		}
		self.last = Some((pts, due));
		due
	}
}
