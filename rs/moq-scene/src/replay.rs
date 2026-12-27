//! Instant replay: the recent past of a broadcast, held so it can be played
//! back at any speed or saved.
//!
//! The groups are already on hand. A track keeps its recent groups as far back
//! as its `max_age`, whoever watches, so a [`Take`] copies those covering a span
//! into a broadcast of its own. Nothing ages a take's groups, so a slow-motion
//! replay that ends long after its span left the track's window still has all
//! of it, and its tracks end where the span does, so an export of it finishes.
//! Copying shares each frame's payload rather than duplicating it.

use std::collections::BTreeMap;
use std::task::Poll;
use std::time::Duration;

use hang::catalog::{AudioConfig, Reference, VideoConfig};

use crate::Error;

/// The longest span a take holds: as far back as a media track keeps its groups.
///
/// Further back, a track holds nothing to copy, and a relay asked for it would
/// fetch it from an archive, so bounding the span bounds what a take can make
/// the studio hold to that many seconds of the broadcast.
pub const MAX_LENGTH: Duration = hang::container::MAX_AGE;

/// The slowest a take plays, as a fraction of real time.
///
/// A replay holds its take until it ends, so this bounds that to
/// [`MAX_LENGTH`] / `MIN_SPEED`, and keeps when each moment plays well within
/// the clock's range.
pub const MIN_SPEED: f32 = 0.01;

/// What a take copies: a broadcast's video and audio renditions, and the
/// moment its span ends, on that broadcast's timeline.
#[derive(Clone)]
pub struct Target {
	/// The broadcast whose tracks are copied.
	pub broadcast: moq_net::broadcast::Consumer,
	/// The video rendition, by catalog name.
	pub video: Option<(String, VideoConfig)>,
	/// The audio rendition, by catalog name.
	pub audio: Option<(String, AudioConfig)>,
	/// The newest moment the span covers.
	pub end: moq_net::Timestamp,
}

/// A span of a broadcast, copied into a broadcast of its own.
///
/// It holds the groups covering the span, from the one in progress at its start
/// through the one in progress at its end, so the span decodes from its first
/// picture. Dropping it releases them.
///
/// Frames are in decode order, so with B-frames a picture shown inside the span
/// can refer to one shown after its end. A take to play ([`Take::new`]) keeps
/// such references, since playing stops showing at the end anyway. A clip
/// ([`Take::clip`]) stops before the first frame shown after the end, since an
/// export shows everything it holds. It loses every frame decoded after that
/// one too, so it can end early by as much as the span that frame's group
/// reorders, back to the group's keyframe at worst.
pub struct Take {
	broadcast: moq_net::broadcast::Producer,
	/// Keep the copies and their listing readable.
	_tracks: Vec<moq_net::track::Finished>,
	_listing: moq_mux::catalog::Producer,
	/// The video rendition, under its catalog name.
	pub video: Option<(String, VideoConfig)>,
	/// The audio rendition, under its catalog name.
	pub audio: Option<(String, AudioConfig)>,
	/// How much of the span the video's pictures cover: less where the
	/// rendition was not encoding, gaps inside the span included, but not for
	/// pictures it dropped in between.
	pub covered: Duration,
	/// Where the span starts on the copied broadcast's timeline.
	pub start: moq_net::Timestamp,
	/// Where it ends.
	pub end: moq_net::Timestamp,
}

impl Take {
	/// Hold the `length` of `target` that ends at its end, at most [`MAX_LENGTH`],
	/// as far as its tracks hold it now.
	///
	/// Copies only what is readable at once, so it never waits on a publisher:
	/// a rendition its publisher has not described yet, or a frame or group
	/// still to be written or still in transit, is left out, and a span ending
	/// at the live edge may stop a frame or two short.
	///
	/// Refuses a target with neither rendition, one served from another
	/// broadcast, a length of zero or over [`MAX_LENGTH`], a broadcast that holds
	/// nothing of the span, such as one that has described neither rendition
	/// yet or encoded nothing then, and, over a wire that cannot address a
	/// received track by time, a broadcast from a relay.
	pub fn new(target: &Target, length: Duration) -> Result<Self, Error> {
		Self::cut(target, length, Cut::Decodable)
	}

	/// Hold the `length` of `target` that ends at its end to save, as
	/// [`Take::new`] does, but with nothing shown after the end.
	pub fn clip(target: &Target, length: Duration) -> Result<Self, Error> {
		Self::cut(target, length, Cut::Shown)
	}

	fn cut(target: &Target, length: Duration, cut: Cut) -> Result<Self, Error> {
		if length.is_zero() || length > MAX_LENGTH {
			return Err(Error::Invalid(format!(
				"a replay is above 0 and at most {} s long, not {length:?}",
				MAX_LENGTH.as_secs()
			)));
		}
		if target.video.is_none() && target.audio.is_none() {
			return Err(Error::Unsupported(
				"the broadcast has no video or audio to replay".into(),
			));
		}
		let end = target.end;
		let start = Duration::try_from(end)
			.map(|end| end.saturating_sub(length))
			.and_then(moq_net::Timestamp::try_from)
			.and_then(|start| start.convert(end.scale().ok_or(moq_net::TimeOverflow)?))
			.map_err(|err| Error::Invalid(format!("replay start: {err}")))?;

		let mut broadcast = moq_net::broadcast::Info::new().produce();
		let mut tracks = Vec::new();
		let mut video = None;
		let mut covered = Duration::ZERO;
		if let Some((name, config)) = &target.video {
			reference(config)?;
			let container = moq_mux::catalog::hang::Wire::try_from(config)?;
			let track = Reference::track(config, name);
			if let Some((track, held)) = copy(target, &broadcast, track, start, cut, &container)? {
				tracks.push(track);
				covered = held;
				// What the take holds plays, even from a rendition the
				// publisher has since stopped encoding.
				let mut config = config.clone();
				config.enabled = true;
				video = Some((name.clone(), config));
			}
		}
		let mut audio = None;
		if let Some((name, config)) = &target.audio {
			reference(config)?;
			let container = moq_mux::catalog::hang::Wire::try_from(config)?;
			let track = Reference::track(config, name);
			if let Some((track, _)) = copy(target, &broadcast, track, start, cut, &container)? {
				tracks.push(track);
				let mut config = config.clone();
				config.enabled = true;
				audio = Some((name.clone(), config));
			}
		}
		if tracks.is_empty() {
			return Err(Error::Unsupported(format!(
				"nothing of the last {} s is held: the broadcast encoded nothing then, or has not described its \
				 tracks yet",
				length.as_secs_f32()
			)));
		}
		// Listed so an export of the take finds its renditions.
		let mut listing = moq_mux::catalog::Producer::new(&mut broadcast, Default::default())?;
		listing.mutate(
			|listed| {
				listed.video.renditions = video.clone().into_iter().collect();
				listed.audio.renditions = audio.clone().into_iter().collect();
			},
			None,
		)?;
		listing.finish()?;

		Ok(Self {
			broadcast,
			_tracks: tracks,
			_listing: listing,
			video,
			audio,
			covered,
			start,
			end,
		})
	}

	/// The take's broadcast, to decode or export.
	pub fn consume(&self) -> moq_net::broadcast::Consumer {
		self.broadcast.consume()
	}
}

/// Refuse a rendition served from another broadcast, which the take does not
/// subscribe to.
fn reference(config: &impl Reference) -> Result<(), Error> {
	match config.broadcast() {
		Some(_) => Err(Error::Unsupported(
			"a rendition served from another broadcast cannot be replayed".into(),
		)),
		None => Ok(()),
	}
}

/// Where a take's groups stop in decode order, at the end of its span.
#[derive(Clone, Copy)]
enum Cut {
	/// Through the last frame shown inside the span, with every reference it
	/// needs, even one shown after the end.
	Decodable,
	/// Before the first frame shown after the end.
	Shown,
}

/// Copy the span of `name` in `target`, as far as it is readable now, into a
/// track of `broadcast`, and end that track, with how much of the span its
/// media covers. `None` when it holds no media of the span, only the markers
/// of a publisher's gaps if anything, or while its publisher has not
/// described the track. `container` reads its frames.
fn copy(
	target: &Target,
	broadcast: &moq_net::broadcast::Producer,
	name: &str,
	start: moq_net::Timestamp,
	cut: Cut,
	container: &impl moq_mux::container::Container,
) -> Result<Option<(moq_net::track::Finished, Duration)>, Error> {
	// The anchors are group starts, in the timescale of hang's media tracks.
	let key = |at: moq_net::Timestamp| {
		at.convert(hang::container::TIMESCALE)
			.map(moq_net::Timestamp::value)
			.map_err(|err| Error::Invalid(format!("replay span: {err}")))
	};
	// A history range, whose groups never go stale, so none of the span is
	// skipped. It starts at the oldest group, and `copy_held` finds the one
	// containing the start: a time start where a lost group leaves that
	// unclear waits on the track's request handler, which this never waits for.
	// Groups before that one are only held, not decoded.
	let range = moq_net::track::Range::from(moq_net::track::Start::Oldest)
		.with_end(key(target.end)?)
		.with_order(moq_net::track::Order::Ascending);
	let subscription = moq_net::track::Subscription::default().with_ranges([range]);
	let subscribing = target.broadcast.track(name)?.subscribe(subscription);
	// Never woken, like the reads below: a publisher that never describes the
	// track cannot hold the take up.
	let mut source = match subscribing.poll_ok(&kio::Waiter::noop()) {
		Poll::Ready(source) => source?,
		Poll::Pending => return Ok(None),
	};
	// The range was keyed before the track described itself.
	if source.info().timescale != Some(hang::container::TIMESCALE) {
		return Err(Error::Unsupported(format!(
			"replaying {name}, which is not on hang's media timescale"
		)));
	}
	// Never stale: the take keeps its groups for as long as it lives.
	let info = source.info().clone().with_max_age(None);
	let mut track = broadcast.create_track(name, info).ok_or(moq_net::Error::Duplicate)?;
	let Some(covered) = copy_held(&mut source, &mut track, key(start)?, start..=target.end, cut, container)? else {
		return Ok(None);
	};
	Ok(Some((track.finish()?, covered)))
}

/// When `frame` is shown, as `container` reads it, or `None` for only the
/// marker a publisher writes at a gap: one media frame with nothing in it.
///
/// A hang frame rides at the newest time of its group so far, so a B-frame
/// carries its own in its payload. A frame `container` cannot read counts as
/// media at its transport time, since only the publisher's marker is known to
/// be empty.
fn shown(frame: &moq_net::frame::Frame, container: &impl moq_mux::container::Container) -> Option<moq_net::Timestamp> {
	match container.decode(frame.clone()) {
		Ok(frames) if !frames.is_empty() && frames.iter().all(|frame| frame.payload.is_empty()) => None,
		Ok(frames) => Some(
			frames
				.iter()
				.map(|frame| frame.timestamp)
				.reduce(|earliest, at| if at < earliest { at } else { earliest })
				.unwrap_or(frame.timestamp),
		),
		Err(_) => Some(frame.timestamp),
	}
}

/// A group's frames as far as they were readable, each with when it is
/// [`shown`], and how reading it ended.
struct Held {
	frames: Vec<(moq_net::frame::Frame, Option<moq_net::Timestamp>)>,
	read: Result<(), moq_net::Error>,
	/// Where the source ended the group, for one held whole.
	end: Option<u64>,
}

/// Copy every group and frame `source` has ready, from the group containing
/// `from`, the span's start as a group key, up to `end` as `cut` says, into
/// `track`, returning how much of `span` its media covers, or `None` without
/// media anywhere.
fn copy_held(
	source: &mut moq_net::track::Subscriber,
	track: &mut moq_net::track::Producer,
	from: u64,
	span: std::ops::RangeInclusive<moq_net::Timestamp>,
	cut: Cut,
	container: &impl moq_mux::container::Container,
) -> Result<Option<Duration>, Error> {
	let end = *span.end();
	// Never woken: anything not ready now is left out.
	let now = kio::Waiter::noop();
	// Groups come in the order they reached the studio, which over a session
	// need not be their own. Each is read as far as it arrived, by start,
	// with how reading it ended and where its source ended it.
	let mut read = BTreeMap::new();
	loop {
		let mut group = match source.poll_recv_group(&now) {
			Poll::Ready(group) => match group? {
				Some(group) => group,
				None => break,
			},
			Poll::Pending => break,
		};
		let mut frames = Vec::new();
		let ended = loop {
			match group.poll_read_frame(&now) {
				Poll::Ready(Ok(Some(frame))) => frames.push(frame),
				// A group still arriving is copied as far as it arrived.
				Poll::Ready(Ok(None)) | Poll::Pending => break Ok(()),
				Poll::Ready(Err(err)) => break Err(err),
			}
		};
		// One the publisher gave up, or that aged out before any of it was
		// read, replays as the gap it is.
		if !frames.is_empty() {
			read.insert(group.start, (frames, ended, group.end()));
		}
	}

	// A frame without a time cannot be past the end, and a gap's marker is at
	// its transport time.
	let inside = |(frame, at): &(moq_net::frame::Frame, Option<moq_net::Timestamp>)| {
		let at = at.unwrap_or(frame.timestamp);
		at.scale().is_none() || at <= end
	};
	// A group's frames decoded and cut at the end, or `None` for a group
	// wholly past it.
	let hold = |frames: &[moq_net::frame::Frame], read: &Result<(), moq_net::Error>, group_end: Option<u64>| {
		let mut frames: Vec<_> = frames
			.iter()
			.map(|frame| (frame.clone(), shown(frame, container)))
			.collect();
		let kept = match cut {
			Cut::Decodable => frames.iter().rposition(inside).map_or(0, |last| last + 1),
			Cut::Shown => frames.iter().position(|frame| !inside(frame)).unwrap_or(frames.len()),
		};
		if kept == 0 {
			return None;
		}
		// A group cut short ends where its pictures do, which only a reader can
		// tell.
		let whole = kept == frames.len();
		frames.truncate(kept);
		let end = group_end.filter(|_| whole);
		Some(Held {
			frames,
			read: read.clone(),
			end,
		})
	};

	// The span starts in the newest group starting at or before it that holds
	// anything up to the end, unless that one ended whole by then: groups are
	// keyed by decode time, so on a track that reorders, a later one can show
	// only past the end while an earlier one shows the span. Only from there
	// are frames decoded.
	let mut held = BTreeMap::new();
	let mut first = None;
	for (&start, (frames, read, group_end)) in read.range(..=from).rev() {
		if group_end.is_some_and(|group_end| group_end <= from) {
			first = Some(start + 1);
			break;
		}
		if let Some(group) = hold(frames, read, *group_end) {
			held.insert(start, group);
			first = Some(start);
			break;
		}
	}
	let after = match first {
		Some(first) => read.split_off(&first),
		None => read,
	};
	for (start, (frames, read, group_end)) in after {
		if held.contains_key(&start) {
			continue;
		}
		if let Some(group) = hold(&frames, &read, group_end) {
			held.insert(start, group);
		}
	}

	// A replay creates its groups out of the live order, through the track's
	// request handle, and settles every start between them itself.
	let requests = track.requests();
	for held in held.values() {
		let mut frames = held.frames.iter().map(|(frame, _)| frame.clone());
		let first = frames.next().expect("a held group keeps a frame");
		let mut into = requests.create_group(first)?;
		for frame in frames {
			into.write_frame(frame)?;
		}
		// An unfinished writer drops the group with the read failure.
		if held.read.is_ok() {
			finish_copy(into, held.end)?;
		}
	}

	// The time inside the span the media covers, from each picture to the
	// next. A gap's marker or a missing group breaks it, so the time a
	// rendition was not encoding counts for nothing, while a rendition that
	// dropped pictures still covers the time between those it kept. Its media
	// may all be from before the span, as a clip cut back to its keyframe is.
	let mut media = false;
	let mut covered = Duration::ZERO;
	let mut last: Option<(u64, Duration)> = None;
	for (&start, held) in &held {
		// Groups follow on only when the publisher said nothing lies between them.
		last = last.filter(|(previous, _)| source.is_skipped(previous + 1..start));
		for (_, at) in &held.frames {
			let Some(at) = at else {
				last = None;
				continue;
			};
			media = true;
			let Some(at) = Some(*at)
				.filter(|at| span.contains(at))
				.and_then(|at| Duration::try_from(at).ok())
			else {
				continue;
			};
			// Decode order can show a picture before the one decoded ahead of
			// it, so only time past the newest shown counts.
			last = match last {
				Some((_, newest)) if at <= newest => Some((start, newest)),
				Some((_, newest)) => {
					covered += at - newest;
					Some((start, at))
				}
				None => Some((start, at)),
			};
		}
	}

	// Carry over only the starts the source declared skipped, before its
	// first group too, which marks the encoder's first. A group lost on the way
	// is dropped, which readers pass as the gap it is: a skip would tell them
	// the media runs on across it.
	let copied: Vec<u64> = held.into_keys().collect();
	let mut below = 0;
	for &start in &copied {
		if below < start {
			match source.is_skipped(below..start) {
				true => requests.skip_groups(below..start),
				false => requests.drop_groups(below..start)?,
			}
		}
		below = start + 1;
	}
	Ok(media.then_some(covered))
}

/// A copied group inherits its source's end only when copied whole. A frame's
/// timestamp alone cannot tell how long its last picture was shown.
fn finish_copy(group: moq_net::group::Producer, end: Option<u64>) -> moq_net::Result<()> {
	match end {
		Some(end) => drop(group.finish_at(end)?),
		#[expect(deprecated, reason = "do not invent a GROUP_END for a partial or unbounded group")]
		None => drop(group.finish()?),
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	fn ts(millis: u64) -> moq_net::Timestamp {
		moq_net::Timestamp::from_micros(millis * 1000).unwrap()
	}

	/// Write group `sequence` with a frame at each of `at`, in milliseconds
	/// and decode order, the frame at `at[i]` named `{sequence}.{i}`, through
	/// `requests`. The group starts at its first frame, in microseconds as
	/// hang's tracks count, and says nothing of the groups around it while
	/// `requests` lives.
	fn write(requests: &moq_net::track::Requests, sequence: u64, at: &[u64]) {
		let mut frames = named(sequence, at);
		let first = frames.next().expect("a group holds a frame");
		fill(requests.create_group(first).unwrap(), frames);
	}

	/// [`write`] as a publisher appends, saying nothing lies between this group
	/// and the one before.
	fn append(track: &moq_net::track::Producer, sequence: u64, at: &[u64]) {
		let mut frames = named(sequence, at);
		let first = frames.next().expect("a group holds a frame");
		fill(track.append_group(first).unwrap(), frames);
	}

	/// The frames [`write`] puts in group `sequence`, as hang's wire carries
	/// them: each shown at its own time, in its payload, and riding at the
	/// newest time of the group so far.
	fn named(sequence: u64, at: &[u64]) -> std::vec::IntoIter<moq_net::frame::Frame> {
		let mut newest = 0;
		at.iter()
			.enumerate()
			.map(|(index, at)| {
				newest = newest.max(*at);
				let frame = hang::container::Frame {
					timestamp: ts(*at),
					payload: format!("{sequence}.{index}").into(),
				};
				let mut payload = Vec::new();
				frame.encode(&mut payload).unwrap();
				moq_net::frame::Frame::new(ts(newest), payload)
			})
			.collect::<Vec<_>>()
			.into_iter()
	}

	fn fill(mut group: moq_net::group::Producer, frames: impl Iterator<Item = moq_net::frame::Frame>) {
		for frame in frames {
			group.write_frame(frame).unwrap();
		}
		finish_copy(group, None).unwrap();
	}

	/// A group's second, from its start in microseconds.
	fn second_of(start: u64) -> u64 {
		start / 1_000_000
	}

	/// The frames of group `sequence` of [`broadcast`], three a third of a
	/// second apart from its second.
	fn second(sequence: u64) -> [u64; 3] {
		[0, 333, 666].map(|at| sequence * 1000 + at)
	}

	/// A video track with a group a second, from `0` up to but excluding
	/// `groups` seconds, but for the group lost on the way at `lost`. The
	/// publisher appends each group, saying nothing lies between them, up to the
	/// loss; past it, nothing says what lies before a group, as a copy that lost
	/// one knows.
	///
	/// Its request handle keeps what the publisher never said owed, as a copy's
	/// does.
	fn broadcast(
		groups: u64,
		lost: Option<u64>,
	) -> (
		moq_net::broadcast::Producer,
		moq_net::track::Producer,
		moq_net::track::Requests,
	) {
		let broadcast = moq_net::broadcast::Info::new().produce();
		let track = broadcast
			.create_track("video", hang::container::track_info(hang::catalog::PRIORITY.video))
			.unwrap();
		let requests = track.requests();
		for sequence in 0..groups {
			match lost {
				Some(lost) if sequence == lost => {}
				Some(lost) if sequence > lost => write(&requests, sequence, &second(sequence)),
				_ => append(&track, sequence, &second(sequence)),
			}
		}
		(broadcast, track, requests)
	}

	/// Whether the take's track declares every group start in `starts`, in
	/// microseconds, skipped.
	async fn skipped(take: &Take, starts: std::ops::Range<u64>) -> bool {
		let track = take.consume().track("video").unwrap().subscribe(None).await.unwrap();
		track.is_skipped(starts)
	}

	fn target(broadcast: &moq_net::broadcast::Producer, end: moq_net::Timestamp) -> Target {
		let config = hang::catalog::VideoConfig::new(hang::catalog::H264 {
			in_band: true,
			profile: 0x42,
			constraints: 0,
			level: 0x1f,
		});
		Target {
			broadcast: broadcast.consume(),
			video: Some(("video".into(), config)),
			audio: None,
			end,
		}
	}

	/// Every frame of every group the take's track holds, by group.
	async fn read(take: &Take) -> Vec<(u64, Vec<String>)> {
		let mut track = take
			.consume()
			.track("video")
			.unwrap()
			.subscribe(moq_net::track::Subscription::default().with_ranges([
				moq_net::track::Range::from(moq_net::track::Start::Oldest).with_order(moq_net::track::Order::Ascending),
			]))
			.await
			.unwrap();
		let mut groups = Vec::new();
		while let Some(mut group) = track.recv_group().await.unwrap() {
			let mut frames = Vec::new();
			while let Some(frame) = group.read_frame().await.unwrap() {
				let frame = hang::container::Frame::decode(frame.payload).unwrap();
				frames.push(String::from_utf8(frame.payload.to_vec()).unwrap());
			}
			groups.push((second_of(group.start), frames));
		}
		groups
	}

	fn frames(group: u64, count: u64) -> Vec<String> {
		(0..count).map(|frame| format!("{group}.{frame}")).collect()
	}

	/// A take holds the group in progress at its start through the frames up to
	/// its end, and ends there.
	#[tokio::test(start_paused = true)]
	async fn a_take_holds_its_span() {
		let (broadcast, _track, _requests) = broadcast(10, None);
		let mut target = target(&broadcast, ts(7_500));
		// Disabled since, such as for lack of bandwidth, which leaves what it
		// held playable.
		target.video.as_mut().unwrap().1.enabled = false;
		let take = Take::new(&target, Duration::from_secs(3)).unwrap();
		assert!(take.video.as_ref().unwrap().1.enabled);
		assert_eq!(take.start, ts(4_500));
		assert_eq!(
			read(&take).await,
			[
				(4, frames(4, 3)),
				(5, frames(5, 3)),
				(6, frames(6, 3)),
				(7, frames(7, 2))
			]
		);
	}

	/// A group missing from the span stays missing, rather than one its readers
	/// wait for, and a gap rather than a span the media runs on across.
	#[tokio::test(start_paused = true)]
	async fn a_take_keeps_a_gap() {
		let (broadcast, _track, _requests) = broadcast(10, Some(5));
		let take = Take::new(&target(&broadcast, ts(7_500)), Duration::from_secs(3)).unwrap();
		assert_eq!(
			read(&take).await,
			[(4, frames(4, 3)), (6, frames(6, 3)), (7, frames(7, 2))]
		);
		assert!(!skipped(&take, 4_000_001..6_000_000).await, "the lost group is a gap");
	}

	/// A group held whole ends where its source ended it, and one cut at the
	/// span's end only closes.
	#[tokio::test(start_paused = true)]
	async fn a_take_keeps_where_its_whole_groups_end() {
		let (broadcast, track, _requests) = broadcast(0, None);
		for sequence in 0..3 {
			let mut frames = named(sequence, &second(sequence));
			let mut group = track.append_group(frames.next().unwrap()).unwrap();
			for frame in frames {
				group.write_frame(frame).unwrap();
			}
			drop(group.finish_at((sequence + 1) * 1_000_000).unwrap());
		}
		let take = Take::new(&target(&broadcast, ts(2_500)), Duration::from_secs(2)).unwrap();
		let mut copied = take
			.consume()
			.track("video")
			.unwrap()
			.subscribe(moq_net::track::Subscription::default().with_ranges([
				moq_net::track::Range::from(moq_net::track::Start::Oldest).with_order(moq_net::track::Order::Ascending),
			]))
			.await
			.unwrap();
		let mut ends = Vec::new();
		while let Some(mut group) = copied.recv_group().await.unwrap() {
			while group.read_frame().await.unwrap().is_some() {}
			ends.push((second_of(group.start), group.end()));
		}
		assert_eq!(ends, [(0, Some(1_000_000)), (1, Some(2_000_000)), (2, None)]);
	}

	/// A take says what the source said of the starts it skipped: between its
	/// groups, and before the source's first group, which marks the encoder's
	/// first, but not before a take that starts later.
	#[tokio::test(start_paused = true)]
	async fn a_take_keeps_the_skips_it_was_given() {
		let (broadcast, track, requests) = broadcast(0, None);
		requests.skip_groups(0..1_000_000);
		for sequence in 1..10 {
			append(&track, sequence, &second(sequence));
		}
		let from_first = Take::new(&target(&broadcast, ts(3_500)), Duration::from_secs(3)).unwrap();
		assert_eq!(read(&from_first).await[0].0, 1);
		assert!(skipped(&from_first, 0..1_000_000).await, "the encoder's first group");
		assert!(skipped(&from_first, 1_000_001..2_000_000).await);

		let later = Take::new(&target(&broadcast, ts(7_500)), Duration::from_secs(3)).unwrap();
		assert_eq!(read(&later).await[0].0, 4);
		assert!(!skipped(&later, 0..4_000_000).await, "past the encoder's first");
		assert!(skipped(&later, 4_000_001..5_000_000).await);
	}

	/// Groups that reached the studio out of order are held in their own order,
	/// the first of them included.
	#[tokio::test(start_paused = true)]
	async fn a_take_orders_its_groups() {
		let (broadcast, _track, requests) = broadcast(5, None);
		write(&requests, 6, &second(6));
		write(&requests, 5, &second(5));
		let take = Take::new(&target(&broadcast, ts(6_500)), Duration::from_secs(3)).unwrap();
		assert_eq!(
			read(&take).await,
			[
				(3, frames(3, 3)),
				(4, frames(4, 3)),
				(5, frames(5, 3)),
				(6, frames(6, 2))
			]
		);
	}

	/// A picture presented past the end is kept to play when one decoded after
	/// it, and shown inside the span, may refer to it, and left out of a clip,
	/// with the pictures that refer to it.
	#[tokio::test(start_paused = true)]
	async fn a_take_keeps_the_references_of_its_last_pictures() {
		let (broadcast, _track, requests) = broadcast(4, None);
		write(&requests, 4, &[4_000, 4_400, 4_133, 4_266]);
		let target = target(&broadcast, ts(4_200));
		let take = Take::new(&target, Duration::from_secs(1)).unwrap();
		assert_eq!(read(&take).await, [(3, frames(3, 3)), (4, frames(4, 3))]);
		let clip = Take::clip(&target, Duration::from_secs(1)).unwrap();
		assert_eq!(read(&clip).await, [(3, frames(3, 3)), (4, frames(4, 1))]);
	}

	/// On a track keyed by decode time, the group starting nearest before the
	/// span can show only past its end while an earlier one shows the span,
	/// which the take holds.
	#[tokio::test(start_paused = true)]
	async fn a_take_starts_with_the_group_that_shows_its_span() {
		let (broadcast, _track, requests) = broadcast(0, None);
		// Each frame at its decode time, showing at its presentation time.
		let group = |name: &str, frames: &[(u64, u64)]| {
			let mut frames = frames.iter().enumerate().map(|(index, (decode, shown))| {
				let frame = hang::container::Frame {
					timestamp: ts(*shown),
					payload: format!("{name}.{index}").into(),
				};
				let mut payload = Vec::new();
				frame.encode(&mut payload).unwrap();
				moq_net::frame::Frame::new(ts(*decode), payload)
			});
			fill(requests.create_group(frames.next().unwrap()).unwrap(), frames);
		};
		group("a", &[(70, 100), (80, 110)]);
		group("b", &[(90, 130)]);
		let take = Take::new(&target(&broadcast, ts(120)), Duration::from_millis(25)).unwrap();
		assert_eq!(read(&take).await, [(0, vec!["a.0".to_string(), "a.1".to_string()])]);
	}

	/// A clip of a slow source that reorders deeply can end seconds early: at
	/// one picture a second, decoded I0 P8 B1 ... B7, a clip to 7.5 s keeps
	/// only the keyframe, since every picture after it refers to P8.
	#[tokio::test(start_paused = true)]
	async fn a_clip_can_end_back_at_its_keyframe() {
		let (broadcast, _track, requests) = broadcast(0, None);
		write(
			&requests,
			0,
			&[0, 8_000, 1_000, 2_000, 3_000, 4_000, 5_000, 6_000, 7_000],
		);
		let target = target(&broadcast, ts(7_500));
		let clip = Take::clip(&target, Duration::from_secs(5)).unwrap();
		assert_eq!(read(&clip).await, [(0, frames(0, 1))]);
		let take = Take::new(&target, Duration::from_secs(5)).unwrap();
		assert_eq!(read(&take).await, [(0, frames(0, 9))]);
	}

	/// A take at the live edge holds what was written when it was taken, and
	/// ends without waiting for more: a source may never write again, such as a
	/// screen that stopped changing.
	#[tokio::test(start_paused = true)]
	async fn a_take_at_the_live_edge_holds_what_was_written() {
		let (broadcast, track, _requests) = broadcast(7, None);
		let mut live = named(7, &[7_000, 7_333]);
		let mut group = track.append_group(live.next().unwrap()).unwrap();
		let take = Take::new(&target(&broadcast, ts(7_500)), Duration::from_secs(3)).unwrap();
		group.write_frame(live.next().unwrap()).unwrap();
		assert_eq!(
			read(&take).await,
			[
				(4, frames(4, 3)),
				(5, frames(5, 3)),
				(6, frames(6, 3)),
				(7, frames(7, 1))
			]
		);
	}

	/// A rendition its publisher has not described yet is left out rather than
	/// waited for, and a take of nothing but such renditions is refused.
	/// Outside any runtime, too, as the UI thread takes one.
	#[test]
	fn a_take_leaves_out_what_is_not_described() {
		let (broadcast, _track, _requests) = broadcast(10, None);
		// Answers no request, as a publisher that never replies.
		let _requests = broadcast.requests();
		let mut target = target(&broadcast, ts(7_500));
		target.audio = Some((
			"audio".into(),
			hang::catalog::AudioConfig::new(hang::catalog::AudioCodec::Opus, 48_000, 2),
		));
		let take = Take::new(&target, Duration::from_secs(1)).unwrap();
		assert!(take.video.is_some());
		assert!(take.audio.is_none());

		target.video = None;
		let result = Take::new(&target, Duration::from_secs(1));
		assert!(matches!(result, Err(Error::Unsupported(_))));
	}

	/// A take says how much of its span holds pictures, and one whose span
	/// holds only the marker of a gap, such as a rendition the grant disabled,
	/// is refused as holding nothing.
	#[test]
	fn a_take_of_a_gap_holds_no_pictures() {
		use moq_mux::container::Container;

		let (broadcast, track, _requests) = broadcast(3, None);
		let take = Take::new(&target(&broadcast, ts(2_900)), Duration::from_secs(2)).unwrap();
		// The span starts at 0.900, past group 0's pictures.
		assert_eq!(take.covered, Duration::from_millis(1_666), "from 1.000 to 2.666");

		// The marker a publisher writes as it stops encoding.
		let config = target(&broadcast, ts(0)).video.unwrap().1;
		let container = moq_mux::catalog::hang::Wire::try_from(&config).unwrap();
		let mut group = None;
		let gap = moq_mux::container::Frame::new(ts(3_500), bytes::Bytes::new());
		container
			.write(&mut moq_mux::container::Writer::new(&track, &mut group), &[gap])
			.unwrap();
		finish_copy(group.unwrap(), None).unwrap();
		let result = Take::new(&target(&broadcast, ts(3_900)), Duration::from_millis(300));
		assert!(matches!(result, Err(Error::Unsupported(_))), "{:?}", result.err());
	}

	/// Coverage is time, not pictures: a rendition at half the frame rate
	/// throughout covers more than one at the full rate that stopped partway,
	/// and a missing group breaks it.
	#[test]
	fn coverage_counts_time_not_pictures() {
		let take = |seconds: std::ops::Range<u64>, per_second: u64| {
			let broadcast = moq_net::broadcast::Info::new().produce();
			let track = broadcast
				.create_track("video", hang::container::track_info(hang::catalog::PRIORITY.video))
				.unwrap();
			for second in seconds {
				let at: Vec<u64> = (0..per_second)
					.map(|index| second * 1000 + index * 1000 / per_second)
					.collect();
				append(&track, second, &at);
			}
			let take = Take::new(&target(&broadcast, ts(9_999)), Duration::from_secs(10)).unwrap();
			(take.covered, broadcast, track)
		};
		let (slow, ..) = take(0..10, 15);
		let (stopped, ..) = take(4..10, 30);
		assert!(slow > stopped, "{slow:?} over {stopped:?}");
		assert_eq!(stopped, Duration::from_millis(5_966), "from 4.000 to 9.966");

		// A group missing from the middle covers nothing.
		let broadcast = moq_net::broadcast::Info::new().produce();
		let track = broadcast
			.create_track("video", hang::container::track_info(hang::catalog::PRIORITY.video))
			.unwrap();
		let requests = track.requests();
		write(&requests, 0, &second(0));
		write(&requests, 2, &second(2));
		let take = Take::new(&target(&broadcast, ts(2_999)), Duration::from_secs(3)).unwrap();
		assert_eq!(take.covered, Duration::from_millis(666 + 666));
	}

	/// A take of a track that wrote nothing in its span, such as a source that
	/// was not encoding, is refused rather than played as nothing.
	#[test]
	fn a_take_of_nothing_is_refused() {
		let (broadcast, _track, _requests) = broadcast(0, None);
		let result = Take::new(&target(&broadcast, ts(7_500)), Duration::from_secs(3));
		assert!(matches!(result, Err(Error::Unsupported(_))), "{:?}", result.err());
	}

	#[test]
	fn refuses_a_span_it_cannot_hold() {
		let (broadcast, _track, _requests) = broadcast(1, None);
		for length in [Duration::ZERO, MAX_LENGTH + Duration::from_millis(1)] {
			let result = Take::new(&target(&broadcast, ts(500)), length);
			assert!(matches!(result, Err(Error::Invalid(_))), "{length:?}");
		}
	}
}
