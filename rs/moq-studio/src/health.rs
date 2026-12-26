//! Local stream health. Every [`INTERVAL`] the studio grades outgoing tracks
//! and the serving relay connection with `hang::health`. It combines these
//! readings with relay states, encoder drops and source failures.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use hang::health::Verdict;
use hang::health::{self, Health, Input, Observer, Thresholds};
use kio::clock::Instant;
use moq_net::bandwidth::Rate;
use moq_scene::source::{Stall, Status};

/// How often the studio grades the stream.
pub const INTERVAL: Duration = Duration::from_secs(1);

/// What a stalled source has gone without, such as "no new picture for 3 s".
pub fn without(stall: Stall) -> String {
	let what = match stall {
		Stall::Picture(_) => "picture",
		Stall::Sound(_) => "sound",
	};
	format!("no new {what} for {:.0} s", stall.since().as_secs_f64())
}

/// What the Health panel draws, rebuilt every [`INTERVAL`].
#[derive(Debug, Default)]
pub struct Report {
	/// Each relay the broadcast goes to, the preferred first; empty when the
	/// studio publishes nothing.
	pub relays: Vec<Relay>,
	/// The connection every broadcast shares.
	pub uplink: Uplink,
	/// Each broadcast, the program's first; empty when the studio
	/// publishes nothing.
	pub broadcasts: Vec<Published>,
	/// Each source's own local track, by source name.
	pub sources: Vec<Track>,
	/// What is wrong, worst first, each naming its cause.
	pub problems: Vec<Problem>,
	/// How many cameras, displays, and windows a live broadcast shows went
	/// dark, which the health dot counts.
	pub dark: usize,
	/// How many cameras and broadcasts a live broadcast shows stopped
	/// sending pictures, which the health dot counts too.
	pub stalled: usize,
}

/// One broadcast and each of its local tracks.
#[derive(Debug, Default)]
pub struct Published {
	/// The published scene's name, or `None` for the program's.
	pub name: Option<String>,
	/// Each track it lists, in catalog order.
	pub tracks: Vec<Track>,
}

/// One relay connection.
#[derive(Debug, Clone, PartialEq)]
pub struct Relay {
	/// Its scheme, host, and port.
	pub endpoint: String,
	pub state: State,
	/// The protocol its session negotiated, while connected.
	pub version: Option<moq_net::Version>,
}

/// A relay connection's state.
#[derive(Debug, Clone, PartialEq)]
pub enum State {
	/// No session has connected yet.
	Connecting,
	Connected,
	/// The connection is redialing, with why the last session ended.
	Disconnected(String),
	/// The connection stopped for good, with why: a first dial that failed is
	/// never retried, so nothing reaches this relay until it is dialed anew.
	Failed(String),
}

/// The link to the first connected relay, which serves as the publisher's
/// transport for the stream.
#[derive(Debug, Default)]
pub struct Uplink {
	/// The relay it reaches, `None` while none is connected.
	pub relay: Option<String>,
	pub rtt: Option<Duration>,
	/// What the congestion controller estimates the connection can carry.
	pub capacity: Option<Rate>,
	/// Bits sent to this relay per second, including overhead and retransmissions.
	pub sent: Option<Rate>,
	/// Packets lost on this connection over the last interval.
	pub lost_packets: Option<u64>,
	/// The media every broadcast's tracks wrote over the last interval. Source
	/// tracks are left out: they stay in the studio, and never reach a relay.
	pub media: Option<Rate>,
	/// Fraction of bytes sent on the connection that were lost over the last interval.
	pub loss: Option<f64>,
	rtt_grade: Verdict,
	/// Unknown while the relay pulls no video.
	loss_grade: Verdict,
}

impl Uplink {
	/// Capacity is an estimate that can follow the send rate even on a healthy
	/// link. The first relay is probed only up to track demand, the others never.
	pub fn verdict(&self) -> Verdict {
		self.rtt_grade.max(self.loss_grade)
	}
}

/// One track of the broadcast, or a source's own local track.
#[derive(Debug)]
pub struct Track {
	/// The source whose own track it is, or `None` for the program's.
	pub source: Option<String>,
	/// Its catalog rendition ID.
	pub id: String,
	/// What it carries, such as `video H.264 1920x1080`.
	pub label: String,
	/// Its share of the connection's bandwidth, which a program track follows:
	/// `None` for a source's track, or while the connection has no estimate.
	pub granted: Option<Rate>,
	/// Whether the catalog advertises it as encoding: not a rendition the
	/// grant cannot fund.
	pub enabled: bool,
	/// The bitrate it wrote over the last interval.
	pub sent: Option<Rate>,
	/// Frames per second it wrote over the last interval.
	pub framerate: Option<f64>,
}

/// Something wrong with the stream, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
	/// Degraded or unhealthy.
	pub verdict: Verdict,
	pub cause: String,
}

/// What only the studio knows, read each interval: cumulative counters and
/// the state of its sources.
#[derive(Debug, Default, Clone)]
pub struct Local {
	/// Canvas frames drawn.
	pub rendered: u64,
	/// Each broadcast's video: the program's as `None`, then each
	/// published scene's by name.
	pub broadcasts: BTreeMap<Option<String>, Video>,
	/// The portrait picture's video, renditions in the program's broadcast,
	/// while the show goes out in both.
	pub portrait: Option<Video>,
	/// Each program track's share of the connection's bandwidth, by name: a
	/// published scene's prefixed with its name and a slash.
	pub grants: BTreeMap<String, Option<Rate>>,
	/// Sources whose stalled picture or sound a live broadcast carries, what
	/// stalled, and which broadcasts carry it.
	pub stalled: Vec<(String, Stall, Live)>,
	/// Cameras, displays, and windows a live broadcast shows that have been
	/// all dark this long, and which broadcasts show them.
	pub dark: Vec<(String, Duration, Live)>,
	/// Sources a live broadcast shows or plays that ended or failed, and
	/// where.
	pub stopped: Vec<(String, Status, Reach)>,
	/// Browser sources a live broadcast shows whose pages are uploaded from
	/// memory, why, and where they are shown.
	pub uploaded: Vec<(String, Arc<str>, Live)>,
}

impl Local {
	/// Whether anyone subscribes to any broadcast's video.
	fn watched(&self) -> bool {
		self.broadcasts
			.values()
			.chain(&self.portrait)
			.any(|video| video.watched)
	}
}

/// Where a source's picture and sound reach live broadcasts.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Reach {
	/// Where its picture is drawn.
	pub shown: Live,
	/// Where its sound is played.
	pub heard: Live,
}

impl Reach {
	/// Whether any live broadcast shows or plays it.
	pub fn any(&self) -> bool {
		self.shown.any() || self.heard.any()
	}
}

/// The live broadcasts something reaches.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Live {
	/// The program, the top layer and a stinger included.
	pub program: bool,
	/// Each published or recorded scene apart from program, by name.
	pub scenes: Vec<String>,
}

impl Live {
	/// Whether it reaches any.
	pub fn any(&self) -> bool {
		self.program || !self.scenes.is_empty()
	}

	/// The broadcasts as a sentence's subject, such as "the program and scene
	/// `tall`", and whether that is more than one.
	fn subject(&self) -> (String, bool) {
		let program = self.program.then(|| "the program".to_string());
		let scenes = self.scenes.iter().map(|name| format!("scene `{name}`"));
		let parts: Vec<String> = program.into_iter().chain(scenes).collect();
		let subject = match parts.split_last() {
			Some((last, [])) => last.clone(),
			Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
			None => String::new(),
		};
		(subject, parts.len() > 1)
	}
}

/// What only the studio knows about one broadcast's video.
#[derive(Debug, Default, Clone)]
pub struct Video {
	/// Program frames the encoder had no room for.
	pub dropped: u64,
	/// Program frames encoded.
	pub encoded: u64,
	/// Whether the full size should be encoding: always, or while watched
	/// when on demand, and while its grant funds it.
	pub encoding: bool,
	/// Whether anyone subscribes to the video.
	pub watched: bool,
	/// The encoder backend, once one opened.
	pub encoder: Option<String>,
	/// Why the output stopped, if it did.
	pub failed: Option<String>,
	/// Which video this is: a scene published again under its name counts
	/// afresh, as another.
	pub generation: u64,
}

/// What the studio publishes, for grading its delivery.
pub struct Publisher {
	/// The program's broadcast.
	pub main: Broadcast,
	/// Each published scene's, while it is published.
	pub scenes: Scenes,
	/// Each relay the broadcasts go to, the preferred first.
	pub relays: Vec<Link>,
	/// Where the sources keep their own tracks, for what those wrote.
	pub sources: moq_scene::publish::Publish,
}

/// A broadcast's local catalog and the instance publishing it.
#[derive(Clone)]
pub struct Broadcast {
	pub observer: Observer,
	pub catalog: moq_scene::publish::Catalog,
}

/// Published scene catalogs shared with the program clock.
#[derive(Clone, Default)]
pub struct Scenes {
	graded: Arc<Mutex<BTreeMap<String, Broadcast>>>,
}

impl Scenes {
	/// Grade this scene until its broadcast ends or another takes its place.
	pub fn follow(&self, name: &str, observer: Observer, catalog: moq_scene::publish::Catalog) -> Graded {
		let broadcast = Broadcast {
			observer: observer.clone(),
			catalog,
		};
		self.graded.lock().unwrap().insert(name.to_string(), broadcast);
		Graded {
			graded: self.graded.clone(),
			name: name.to_string(),
			observer,
		}
	}

	fn snapshot(&self) -> Vec<(String, Broadcast)> {
		let graded = self.graded.lock().unwrap();
		graded
			.iter()
			.map(|(name, broadcast)| (name.clone(), broadcast.clone()))
			.collect()
	}
}

/// A published scene's broadcast being graded, until dropped.
pub struct Graded {
	graded: Arc<Mutex<BTreeMap<String, Broadcast>>>,
	name: String,
	/// A scene can be published again before the previous instance ends.
	observer: Observer,
}

impl Drop for Graded {
	fn drop(&mut self) {
		let mut graded = self.graded.lock().unwrap();
		let ours = graded.get(&self.name);
		if ours.is_some_and(|broadcast| broadcast.observer == self.observer) {
			graded.remove(&self.name);
		}
	}
}

/// The connection to one relay.
#[derive(Clone)]
pub struct Link {
	/// Its scheme, host, and port.
	pub endpoint: String,
	pub monitor: moq_tokio::connection::Monitor,
}

/// Grades the stream every interval.
pub struct Sampler {
	publisher: Option<Publisher>,
	thresholds: Thresholds,
	previous: Option<Previous>,
}

/// The last interval's readings, which the next one is measured against.
struct Previous {
	at: Instant,
	local: Local,
	report: Option<health::Report<hang::stats::Snapshot>>,
	sources: Option<health::Report<hang::stats::Snapshot>>,
	/// Which relay's link the report's transport readings came from.
	serving: Option<usize>,
}

impl Sampler {
	/// Grade a studio publishing as `publisher`, or only its local work without one.
	pub fn new(publisher: Option<Publisher>) -> Self {
		Self {
			publisher,
			thresholds: Thresholds::default(),
			previous: None,
		}
	}

	/// Grade the interval ending `now`, given what the studio reads now.
	pub fn sample(&mut self, now: Instant, local: Local) -> Report {
		let previous = self.previous.take();
		let interval = previous
			.as_ref()
			.map(|previous| now.saturating_duration_since(previous.at));

		let mut report = Report::default();
		let (mut current, mut sources) = (None, None);
		let mut serving = None;
		if let Some(publisher) = &self.publisher {
			report.relays = publisher.relays.iter().map(relay).collect();
			serving = report.relays.iter().position(|relay| relay.state == State::Connected);
			let link = serving.map(|index| &publisher.relays[index]);
			let extras = publisher.scenes.snapshot().into_iter();
			let broadcasts: Vec<(Option<String>, Broadcast)> = std::iter::once((None, publisher.main.clone()))
				.chain(extras.map(|(name, broadcast)| (Some(name), broadcast)))
				.collect();
			// Every broadcast's tracks share the connection, so the uplink is graded
			// on all of them.
			let ours = health::Report::new(
				publisher.main.observer.clone(),
				snapshot(&broadcasts, link.map(|link| &link.monitor)),
			);
			// Another relay's link counted its transport from another start.
			let previous_ours = previous
				.as_ref()
				.filter(|previous| previous.serving == serving)
				.and_then(|previous| previous.report.as_ref());
			let graded_ours = self.grade(&ours, previous_ours.zip(interval));
			report.uplink = uplink(
				&ours.snapshot,
				previous_ours.and_then(|report| report.snapshot.transport.sent_bytes),
				&graded_ours,
				local.watched(),
			);
			report.uplink.relay = link.map(|link| link.endpoint.clone());
			// Graded apart from the program's, so their media stays out of the
			// uplink's; see [`Uplink::media`].
			let mut snapshot = hang::stats::Snapshot::default();
			snapshot.renditions = publisher.sources.stats();
			let theirs = health::Report::new(publisher.main.observer.clone(), snapshot);
			let previous_theirs = previous.as_ref().and_then(|previous| previous.sources.as_ref());
			let graded_theirs = self.grade(&theirs, previous_theirs.zip(interval));

			for (name, broadcast) in broadcasts {
				let listed = Listed {
					renditions: renditions(&broadcast.catalog.snapshot()).collect(),
					prefix: prefix(name.as_deref()),
					source: None,
					sent: &graded_ours,
					grants: &local.grants,
				};
				report.broadcasts.push(Published {
					tracks: tracks(&listed),
					name,
				});
			}
			let listed = publisher.sources.catalog();
			for (name, catalog) in &listed.ext.studio.sources {
				let listed = Listed {
					renditions: renditions(catalog).collect(),
					prefix: String::new(),
					source: Some(name),
					sent: &graded_theirs,
					grants: &local.grants,
				};
				report.sources.extend(tracks(&listed));
			}
			current = Some(ours);
			sources = Some(theirs);
		}

		let drawn = previous
			.as_ref()
			.map(|previous| local.rendered.saturating_sub(previous.local.rendered));
		// A video's frames since the last interval, unless it is another
		// video since.
		let since = |video: &Video, before: Option<&Video>| {
			let before = before.filter(|before| before.generation == video.generation)?;
			Some(Drops {
				drawn: drawn?,
				dropped: video.dropped.saturating_sub(before.dropped),
				encoded: video.encoded.saturating_sub(before.encoded),
			})
		};
		let earlier = previous.as_ref().map(|previous| &previous.local);
		let drops = local
			.broadcasts
			.iter()
			.filter_map(|(name, video)| {
				let before = earlier.and_then(|earlier| earlier.broadcasts.get(name));
				Some((name.clone(), since(video, before)?))
			})
			.collect();
		let portrait = local.portrait.as_ref().and_then(|video| {
			let before = earlier.and_then(|earlier| earlier.portrait.as_ref());
			since(video, before)
		});
		report.dark = local.dark.len();
		report.stalled = local
			.stalled
			.iter()
			.filter(|(_, stall, _)| matches!(stall, Stall::Picture(_)))
			.count();
		report.problems = problems(&Facts {
			relays: &report.relays,
			local: &local,
			drops,
			portrait,
			uplink: &report.uplink,
			thresholds: &self.thresholds,
		});

		self.previous = Some(Previous {
			at: now,
			local,
			report: current,
			sources,
			serving,
		});
		report
	}

	/// Grade what the studio wrote, against `previous` and the interval since.
	fn grade(
		&self,
		current: &health::Report<hang::stats::Snapshot>,
		previous: Option<(&health::Report<hang::stats::Snapshot>, Duration)>,
	) -> Health {
		let mut sample = health::Sample::new(current, Duration::ZERO);
		if let Some((previous, interval)) = previous {
			sample = sample.with_previous(previous, interval);
		}
		health::publisher(&sample, &self.thresholds)
	}
}

fn reason(failure: Option<moq_tokio::Error>) -> String {
	failure.map_or_else(|| "the connection closed".to_string(), |err| err.to_string())
}

/// Log, at error level, a first dial to `endpoint` that fails, which is
/// never retried. `what` names the session, such as "going live".
pub(crate) fn report_failed_dial(what: &'static str, endpoint: String, monitor: moq_tokio::connection::Monitor) {
	tokio::spawn(async move {
		if let Some(err) = failed_dial(&monitor).await {
			tracing::error!(relay = %endpoint, error = %err, "{what}: cannot reach the relay, and it is not dialed again");
		}
	});
}

/// The error the first dial `monitor` watches failed with, or `None` once a
/// session connects or the dial is stopped locally.
pub(crate) async fn failed_dial(monitor: &moq_tokio::connection::Monitor) -> Option<moq_tokio::Error> {
	use moq_tokio::connection::Phase;
	let mut seen = monitor.state();
	loop {
		match seen.phase {
			Phase::Connecting { .. } => {}
			Phase::Closed { failure } if seen.connects == 0 => return failure,
			_ => return None,
		}
		seen = match monitor.state_changed(seen.revision).await {
			Ok(next) => next,
			// Closed with no change since `seen`, which the next pass reads.
			Err(_) => monitor.state(),
		};
	}
}

/// How `link` is doing now.
pub(crate) fn relay(link: &Link) -> Relay {
	use moq_tokio::connection::Phase;
	let (state, version) = match link.monitor.state().phase {
		Phase::Connecting { .. } => (State::Connecting, None),
		Phase::Connected { version, .. } | Phase::Migrating { version, .. } => (State::Connected, Some(version)),
		Phase::Disconnected { failure } => (State::Disconnected(reason(failure)), None),
		Phase::Closed { failure } => (State::Failed(reason(failure)), None),
	};
	Relay {
		endpoint: link.endpoint.clone(),
		state,
		version,
	}
}

/// What a published scene's tracks are graded under, before each ID, since
/// two broadcasts can list the same one: its name and a slash, as its grants
/// are listed; nothing for the program's.
fn prefix(scene: Option<&str>) -> String {
	scene.map(|name| format!("{name}/")).unwrap_or_default()
}

/// What every broadcast's tracks have written, each graded under its
/// [`prefix`], and the transport of the link `monitor` watches.
fn snapshot(
	broadcasts: &[(Option<String>, Broadcast)],
	monitor: Option<&moq_tokio::connection::Monitor>,
) -> hang::stats::Snapshot {
	let mut snapshot = hang::stats::Snapshot::default();
	for (name, broadcast) in broadcasts {
		let prefix = prefix(name.as_deref());
		let renditions = broadcast.catalog.stats().into_iter();
		snapshot
			.renditions
			.extend(renditions.map(|(id, rendition)| (format!("{prefix}{id}"), rendition)));
	}
	if let Some(stats) = monitor.and_then(moq_tokio::connection::Monitor::stats) {
		snapshot.transport.rtt = stats.rtt;
		snapshot.transport.rate = stats.estimated_send_rate.map(Rate::as_bps);
		snapshot.transport.sent_bytes = stats.bytes_sent;
		snapshot.transport.lost_bytes = stats.bytes_lost;
		snapshot.transport.lost_packets = stats.packets_lost;
	}
	snapshot
}

/// The connection's readings and its RTT and loss grades.
fn uplink(snapshot: &hang::stats::Snapshot, previous_sent: Option<u64>, graded: &Health, watched: bool) -> Uplink {
	// The relay may pull only some of the media written. Use the same wire
	// bytes and interval as the loss grade, absent across a counter reset.
	let sent = graded
		.interval
		.filter(|interval| !interval.is_zero())
		.and_then(|interval| {
			let bytes = snapshot
				.transport
				.sent_bytes
				.filter(|bytes| *bytes > 0)?
				.checked_sub(previous_sent?)?;
			let bps = u128::from(bytes) * 8_000_000_000 / interval.as_nanos();
			Some(Rate::from_bps(bps.try_into().ok()?))
		});
	let evidence = |input| graded.transport.evidence.iter().find(|item| item.input == input);
	let rtt = evidence(Input::Rtt);
	let loss = evidence(Input::Loss);
	let media = graded.interval.map(|_| {
		graded
			.renditions
			.values()
			.filter_map(|rendition| rendition.bitrate)
			.sum()
	});
	Uplink {
		relay: None,
		rtt_grade: rtt.map_or(Verdict::Unknown, |item| item.verdict),
		loss_grade: loss.filter(|_| watched).map_or(Verdict::Unknown, |item| item.verdict),
		rtt: snapshot.transport.rtt,
		capacity: snapshot.transport.rate.map(Rate::from_bps),
		sent,
		lost_packets: graded.transport.lost_packets,
		media: media.map(Rate::from_bps),
		loss: loss.and_then(|item| item.value),
	}
}

/// What one catalog lists now, to grade each of its tracks.
struct Listed<'a> {
	/// Each video and audio rendition, as [`renditions`] reads them.
	renditions: Vec<Rendition>,
	/// What its tracks are graded and granted under, before each ID.
	prefix: String,
	/// The source whose own catalog it is, or `None` for a broadcast's.
	source: Option<&'a String>,
	/// What its tracks wrote, as graded.
	sent: &'a Health,
	/// Each program track's share of the connection, by name.
	grants: &'a BTreeMap<String, Option<Rate>>,
}

/// Each media track `listed` with what it sent. A source's stills carry no
/// media to grade, so they are left out.
fn tracks(listed: &Listed) -> Vec<Track> {
	listed
		.renditions
		.iter()
		.map(
			|Rendition {
			     id,
			     label,
			     enabled,
			     main,
			 }| {
				// One listed by reference to the program's broadcast, as a published
				// scene lists the audio, is graded and granted there.
				let graded = match main {
					Some(track) => track.clone(),
					None => format!("{}{id}", listed.prefix),
				};
				let ours = listed.sent.renditions.get(&graded);
				let interval = listed.sent.interval;
				// A source's track is in the local broadcast, whose names can repeat
				// the program's, and no relay viewer or grant reaches it.
				let program = listed.source.is_none();
				Track {
					source: listed.source.cloned(),
					id: id.clone(),
					label: label.clone(),
					granted: listed.grants.get(&graded).copied().flatten().filter(|_| program),
					enabled: *enabled,
					sent: ours.and_then(|rendition| rendition.bitrate).map(Rate::from_bps),
					framerate: ours
						.and_then(|rendition| rendition.frames)
						.zip(interval)
						.map(|(frames, interval)| frames as f64 / interval.as_secs_f64()),
				}
			},
		)
		.collect()
}

/// One video or audio rendition a catalog lists.
struct Rendition {
	id: String,
	/// What it carries, such as `video H.264 1920x1080`.
	label: String,
	enabled: bool,
	/// Its track in the main broadcast, when listed there by reference: the
	/// only broadcast the studio's catalogs refer to.
	main: Option<String>,
}

/// Each video and audio rendition `catalog` lists, by ID, with what it
/// carries and whether it is enabled.
fn renditions<E>(catalog: &hang::Catalog<E>) -> impl Iterator<Item = Rendition> {
	let main = |id: &String, broadcast: bool, track: &Option<String>| {
		broadcast.then(|| track.clone().unwrap_or_else(|| id.clone()))
	};
	let video = catalog.video.renditions.iter().map(move |(id, config)| {
		let size = match (config.coded_width, config.coded_height) {
			(Some(width), Some(height)) => format!(" {width}x{height}"),
			_ => String::new(),
		};
		Rendition {
			id: id.clone(),
			label: format!("video {}{size}", config.codec),
			enabled: config.enabled,
			main: main(id, config.broadcast.is_some(), &config.track),
		}
	});
	let audio = catalog.audio.renditions.iter().map(move |(id, config)| Rendition {
		id: id.clone(),
		label: format!("audio {} {} ch", config.codec, config.channel_count),
		enabled: config.enabled,
		main: main(id, config.broadcast.is_some(), &config.track),
	});
	video.chain(audio)
}

/// Program frames over one interval.
#[derive(Debug, Clone, Copy)]
struct Drops {
	drawn: u64,
	dropped: u64,
	encoded: u64,
}

/// Everything a problem can rest on.
struct Facts<'a> {
	relays: &'a [Relay],
	local: &'a Local,
	/// Each broadcast's frames over the last interval, once there was
	/// one.
	drops: BTreeMap<Option<String>, Drops>,
	/// The portrait picture's frames over the last interval, likewise.
	portrait: Option<Drops>,
	uplink: &'a Uplink,
	thresholds: &'a Thresholds,
}

/// `cause` said of the broadcast `scene` names: a published scene's names it.
fn on(scene: Option<&str>, cause: String) -> String {
	match scene {
		Some(name) => prefixed(&format!("On scene `{name}`"), cause),
		None => cause,
	}
}

/// `cause` after `prefix` and a comma, lowercased to follow it.
fn prefixed(prefix: &str, cause: String) -> String {
	let mut chars = cause.chars();
	let first = chars.next().map(|first| first.to_lowercase().to_string());
	format!("{prefix}, {}{}", first.unwrap_or_default(), chars.as_str())
}

/// `cause` said of the portrait picture.
fn in_portrait(cause: String) -> String {
	prefixed("In the portrait picture", cause)
}

/// What `video`'s frames over the last interval, `drops`, show wrong with
/// its encoder, said by `said`.
fn encoder_problem(
	video: &Video,
	drops: &Drops,
	limits: &health::Limits<f64>,
	said: impl Fn(String) -> String,
) -> Option<Problem> {
	if !video.encoding || video.failed.is_some() {
		return None;
	}
	let encoder = video.encoder.as_deref().unwrap_or("the encoder");
	if drops.drawn > 0 && drops.encoded == 0 && drops.dropped == 0 && video.encoder.is_some() {
		return Some(Problem {
			verdict: Verdict::Unhealthy,
			cause: said(format!(
				"The encoder is stuck: {encoder} produced nothing in the last second."
			)),
		});
	}
	let share = ratio(drops.dropped, drops.drawn)?;
	Some(Problem {
		verdict: grade_above(share, limits.degraded, limits.unhealthy),
		cause: said(format!(
			"The encoder is behind: {encoder} had no room for {} of {} program frames in the last second.",
			drops.dropped, drops.drawn
		)),
	})
}

/// Name each problem the facts show, worst first.
fn problems(facts: &Facts<'_>) -> Vec<Problem> {
	let mut problems = Vec::new();
	let mut add = |verdict: Verdict, cause: String| {
		if verdict >= Verdict::Degraded {
			problems.push(Problem { verdict, cause });
		}
	};
	let local = facts.local;

	// While another relay serves, one lost is a lost fallback rather than an
	// outage.
	let serving = facts.relays.iter().find(|relay| relay.state == State::Connected);
	for relay in facts.relays {
		let endpoint = &relay.endpoint;
		match (&relay.state, serving) {
			(State::Disconnected(reason), Some(serving)) => add(
				Verdict::Degraded,
				format!(
					"The relay {endpoint} is unreachable ({reason}), so the stream reaches viewers only through {}.",
					serving.endpoint
				),
			),
			(State::Disconnected(reason), None) => add(
				Verdict::Unhealthy,
				format!(
					"The relay {endpoint} is unreachable ({reason}), so nothing reaches viewers until a relay reconnects."
				),
			),
			// Never retried, so it says so loudly even while another serves.
			(State::Failed(reason), _) => add(
				Verdict::Unhealthy,
				format!(
					"The relay {endpoint} failed ({reason}) and is not dialed again: go off air and live again to retry it."
				),
			),
			(State::Connecting, _) => add(Verdict::Degraded, format!("Connecting to the relay {endpoint}.")),
			(State::Connected, _) => {}
		}
	}
	for (name, video) in &local.broadcasts {
		if let Some(failed) = &video.failed {
			add(
				Verdict::Unhealthy,
				on(name.as_deref(), format!("The output stopped: {failed}.")),
			);
		}
	}
	if let Some(failed) = local.portrait.as_ref().and_then(|video| video.failed.as_ref()) {
		add(
			Verdict::Unhealthy,
			in_portrait(format!("The output stopped: {failed}.")),
		);
	}

	// A clause saying what `live` does instead, as a verb that agrees with it.
	let clause = |live: &Live, one: &str, many: &str, rest: &str| {
		let (subject, plural) = live.subject();
		format!("{subject} {} {rest}", if plural { many } else { one })
	};
	for (name, stall, live) in &local.stalled {
		let instead = match stall {
			Stall::Picture(_) => clause(live, "repeats", "repeat", "its last one"),
			Stall::Sound(_) => clause(live, "plays", "play", "silence for it"),
		};
		add(
			Verdict::Unhealthy,
			format!("Source `{name}` stalled: {}, so {instead}.", without(*stall)),
		);
	}
	for (name, dark, live) in &local.dark {
		add(
			Verdict::Degraded,
			format!(
				"Source `{name}` has been all dark for {:.0} s, so {}.",
				dark.as_secs_f64(),
				clause(live, "shows", "show", "black where it was")
			),
		);
	}
	for (name, status, reach) in &local.stopped {
		match status {
			Status::Ended => {
				let Reach { shown, heard } = reach;
				let instead = if shown == heard {
					let (subject, many) = shown.subject();
					let (hold, play) = if many { ("hold", "play") } else { ("holds", "plays") };
					format!("{subject} {hold} its last picture and {play} no sound for it")
				} else {
					let hold = shown.any().then(|| clause(shown, "holds", "hold", "its last picture"));
					let silent = heard.any().then(|| clause(heard, "plays", "play", "no sound for it"));
					let parts: Vec<String> = hold.into_iter().chain(silent).collect();
					parts.join(" and ")
				};
				add(
					Verdict::Degraded,
					format!("Source `{name}` played to its end, so {instead}."),
				);
			}
			Status::Failed(reason) => add(Verdict::Unhealthy, format!("Source `{name}` failed: {reason}.")),
			_ => {}
		}
	}
	for (name, why, live) in &local.uploaded {
		let (subject, many) = live.subject();
		let show = if many { "show" } else { "shows" };
		add(
			Verdict::Degraded,
			format!(
				"Source `{name}`, which {subject} {show}, is uploaded from memory every frame rather than copied on the GPU: {why}."
			),
		);
	}

	let limits = &facts.thresholds.publisher.skipped;
	for (name, drops) in &facts.drops {
		let Some(video) = local.broadcasts.get(name) else {
			continue;
		};
		if let Some(problem) = encoder_problem(video, drops, limits, |cause| on(name.as_deref(), cause)) {
			add(problem.verdict, problem.cause);
		}
	}
	if let (Some(video), Some(drops)) = (&local.portrait, &facts.portrait)
		&& let Some(problem) = encoder_problem(video, drops, limits, in_portrait)
	{
		add(problem.verdict, problem.cause);
	}

	let uplink = facts.uplink;
	let relay = uplink
		.relay
		.as_ref()
		.map_or_else(String::new, |relay| format!(" {relay}"));
	if let Some(loss) = uplink.loss {
		add(
			uplink.loss_grade,
			format!(
				"The uplink to the relay{relay} lost {:.1}% of the bytes sent.",
				loss * 100.0
			),
		);
	}
	if let Some(rtt) = uplink.rtt {
		add(
			uplink.rtt_grade,
			format!(
				"The relay{relay} is far away: a round trip to it takes {} ms.",
				rtt.as_millis()
			),
		);
	}

	problems.sort_by_key(|problem| std::cmp::Reverse(problem.verdict));
	problems
}

fn ratio(numerator: u64, denominator: u64) -> Option<f64> {
	(denominator > 0).then(|| numerator as f64 / denominator as f64)
}

fn grade_above(value: f64, degraded: f64, unhealthy: f64) -> Verdict {
	if value >= unhealthy {
		Verdict::Unhealthy
	} else if value >= degraded {
		Verdict::Degraded
	} else {
		Verdict::Healthy
	}
}

/// A rate as people read it.
pub fn rate(rate: Rate) -> String {
	let bps = rate.as_bps() as f64;
	if bps >= 1e6 {
		format!("{:.1} Mb/s", bps / 1e6)
	} else {
		format!("{:.0} kb/s", bps / 1e3)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn facts<'a>(local: &'a Local, uplink: &'a Uplink) -> Facts<'a> {
		static THRESHOLDS: std::sync::LazyLock<Thresholds> = std::sync::LazyLock::new(Thresholds::default);
		Facts {
			relays: &[],
			local,
			drops: BTreeMap::new(),
			portrait: None,
			uplink,
			thresholds: &THRESHOLDS,
		}
	}

	/// A studio whose program video is `main`, and the published scene
	/// `tall`'s, if any, `tall`.
	fn local(main: Video, tall: Option<Video>) -> Local {
		let tall = tall.map(|video| (Some("tall".to_string()), video));
		Local {
			broadcasts: std::iter::once((None, main)).chain(tall).collect(),
			..Default::default()
		}
	}

	fn causes(problems: Vec<Problem>) -> Vec<String> {
		problems.into_iter().map(|problem| problem.cause).collect()
	}

	/// An estimate at the send rate does not establish congestion. Measured
	/// loss on the same link matters while the relay is pulling video.
	#[test]
	fn uplink_grades_wire_loss_even_when_media_and_send_rates_differ() {
		let observer = Observer::new(moq_net::Path::new("show").unwrap(), None);
		let report = |bytes, lost_bytes, lost_packets| {
			let mut snapshot = hang::stats::Snapshot::default();
			snapshot.transport.rate = Some(3_000_000);
			snapshot.transport.sent_bytes = Some(bytes);
			snapshot.transport.lost_bytes = Some(lost_bytes);
			snapshot.transport.lost_packets = Some(lost_packets);
			let mut rendition = hang::stats::Rendition::default();
			rendition.bytes = bytes * 2;
			snapshot.renditions.insert("video0".into(), rendition);
			health::Report::new(observer.clone(), snapshot)
		};
		// The relay pulls 375 kB of the 750 kB written in one second.
		let previous = report(375_000, 1_250, 1);
		let sample = |lost, packets, watched| {
			let current = report(750_000, lost, packets);
			let sample = health::Sample::new(&current, Duration::ZERO).with_previous(&previous, INTERVAL);
			let graded = health::publisher(&sample, &Thresholds::default());
			uplink(
				&current.snapshot,
				previous.snapshot.transport.sent_bytes,
				&graded,
				watched,
			)
		};
		let local = Local::default();
		let healthy = sample(1_250, 1, true);
		assert_eq!(healthy.sent, Some(Rate::from_mbps(3)));
		assert_eq!(healthy.media, Some(Rate::from_mbps(6)));
		assert_eq!(healthy.capacity, healthy.sent);
		assert_eq!(healthy.verdict(), Verdict::Healthy);
		assert!(problems(&facts(&local, &healthy)).is_empty());

		let mut lossy = sample(38_750, 31, true);
		lossy.relay = Some("https://a".into());
		assert_eq!(lossy.loss, Some(0.1));
		assert_eq!(lossy.lost_packets, Some(30));
		assert_eq!(lossy.verdict(), Verdict::Unhealthy);
		assert_eq!(
			causes(problems(&facts(&local, &lossy))),
			["The uplink to the relay https://a lost 10.0% of the bytes sent."]
		);
		let idle = sample(38_750, 31, false);
		assert_eq!(idle.verdict(), Verdict::Unknown);
		assert!(problems(&facts(&local, &idle)).is_empty());

		// WebSocket fallback exposes a zero placeholder when it has no wire counter.
		let previous = report(0, 0, 0);
		let current = report(0, 0, 0);
		let sample = health::Sample::new(&current, Duration::ZERO).with_previous(&previous, INTERVAL);
		let graded = health::publisher(&sample, &Thresholds::default());
		let websocket = uplink(&current.snapshot, previous.snapshot.transport.sent_bytes, &graded, true);
		assert!(websocket.sent.is_none());
		assert!(websocket.loss.is_none());
	}

	/// Program frames the encoder had no room for, and an encoder that
	/// produces nothing at all, both blame the encoder by name, on the broadcast
	/// it encodes; one that stopped says why, and one not encoding is not
	/// blamed.
	#[test]
	fn the_encoder_falling_behind_is_named() {
		let encoding = |encoder: &str| Video {
			encoding: true,
			encoder: Some(encoder.into()),
			..Default::default()
		};
		let local = local(encoding("nvenc"), Some(encoding("vaapi")));
		let uplink = Uplink::default();
		let mut facts = facts(&local, &uplink);
		let drops = |dropped, encoded| Drops {
			drawn: 30,
			dropped,
			encoded,
		};
		facts.drops = BTreeMap::from([(None, drops(3, 27)), (Some("tall".into()), drops(0, 0))]);
		let problems = problems(&facts);
		assert_eq!(problems[0].verdict, Verdict::Unhealthy);
		assert_eq!(
			causes(problems),
			[
				"The encoder is behind: nvenc had no room for 3 of 30 program frames in the last second.",
				"On scene `tall`, the encoder is stuck: vaapi produced nothing in the last second.",
			]
		);

		facts.drops = BTreeMap::from([(None, drops(0, 30)), (Some("tall".into()), drops(0, 30))]);
		assert!(super::problems(&facts).is_empty());

		let stopped = Video {
			failed: Some("video: the encoder failed".into()),
			..encoding("vaapi")
		};
		let local = super::tests::local(Video::default(), Some(stopped));
		let mut facts = super::tests::facts(&local, &uplink);
		facts.drops = BTreeMap::from([(None, drops(0, 0)), (Some("tall".into()), drops(0, 0))]);
		assert_eq!(
			causes(super::problems(&facts)),
			["On scene `tall`, the output stopped: video: the encoder failed."]
		);

		// The portrait picture's renditions, in the program's broadcast, are
		// graded as a video of their own.
		let mut local = super::tests::local(encoding("nvenc"), None);
		local.portrait = Some(encoding("nvenc"));
		let mut facts = super::tests::facts(&local, &uplink);
		facts.drops = BTreeMap::from([(None, drops(0, 30))]);
		facts.portrait = Some(drops(15, 15));
		assert_eq!(
			causes(super::problems(&facts)),
			[
				"In the portrait picture, the encoder is behind: nvenc had no room for 15 of 30 program frames in the last second."
			]
		);
		let mut stopped = local.clone();
		stopped.portrait = Some(Video {
			failed: Some("video: the encoder failed".into()),
			..encoding("nvenc")
		});
		let facts = super::tests::Facts {
			local: &stopped,
			..facts
		};
		assert_eq!(
			causes(super::problems(&facts)),
			["In the portrait picture, the output stopped: video: the encoder failed."]
		);
	}

	/// The dot counts the layers gone dark and those whose picture stalled,
	/// but not a stalled sound, which no layer shows.
	#[test]
	fn counts_the_layers_without_a_picture() {
		let program = Live {
			program: true,
			scenes: Vec::new(),
		};
		let secs = Duration::from_secs;
		let local = Local {
			stalled: vec![
				("camera".into(), Stall::Picture(secs(3)), program.clone()),
				("mic".into(), Stall::Sound(secs(2)), program.clone()),
			],
			dark: vec![("game".into(), secs(12), program.clone())],
			..Default::default()
		};
		let report = Sampler::new(None).sample(kio::clock::now(), local);
		assert_eq!((report.dark, report.stalled), (1, 1));
	}

	#[test]
	fn ending_a_scene_keeps_its_replacement_in_health() {
		let scenes = Scenes::default();
		let start = || {
			let mut broadcast = moq_net::broadcast::Info::new().produce();
			let config = moq_mux::catalog::Config::default().with_catalog(Default::default());
			let catalog = moq_scene::publish::Catalog::new(&mut broadcast, config).unwrap();
			let observer = Observer::new(
				moq_net::Path::new("show/tall").unwrap(),
				Some(moq_net::Identity::random()),
			);
			scenes.follow("tall", observer, catalog)
		};
		let previous = start();
		let current = start();
		drop(previous);
		assert_eq!(scenes.snapshot().len(), 1);
		drop(current);
		assert!(scenes.snapshot().is_empty());
	}

	/// A scene published again under its name counts its frames afresh,
	/// rather than from the counters of the one before.
	#[test]
	fn a_scene_published_again_counts_afresh() {
		let mut sampler = Sampler::new(None);
		let start = kio::clock::now();
		let mut sample = |seconds: u32, generation: u64| {
			let tall = Video {
				encoding: true,
				encoder: Some("vaapi".into()),
				encoded: if generation == 0 { 300 } else { 0 },
				generation,
				..Default::default()
			};
			let mut local = local(Video::default(), Some(tall));
			local.rendered = u64::from(seconds) * 30;
			causes(sampler.sample(start.saturating_add(INTERVAL * seconds), local).problems)
		};
		sample(10, 0);
		let republished = sample(11, 1);
		assert!(republished.is_empty(), "{republished:?}");
		assert_eq!(
			sample(12, 1),
			["On scene `tall`, the encoder is stuck: vaapi produced nothing in the last second."]
		);
	}

	/// What the studio wrote over one interval, graded: `bytes` and 30 frames
	/// for each rendition.
	fn wrote(renditions: &[(&str, u64)]) -> Health {
		let observer = Observer::new(moq_net::Path::new("show").unwrap(), None);
		let report = |scale: u64| {
			let mut snapshot = hang::stats::Snapshot::<()>::default();
			for (id, bytes) in renditions {
				let mut rendition = hang::stats::Rendition::default();
				rendition.bytes = bytes * scale;
				rendition.frames = 30 * scale;
				snapshot.renditions.insert(id.to_string(), rendition);
			}
			health::Report::new(observer.clone(), snapshot)
		};
		let (previous, current) = (report(0), report(1));
		let sample = health::Sample::new(&current, Duration::ZERO).with_previous(&previous, INTERVAL);
		health::publisher(&sample, &Thresholds::default())
	}

	/// Each broadcast has its own grants and counters, even for a repeated
	/// track name. Audio linked from the program is counted there. A local
	/// source has no grant, and a still has no media to grade.
	#[test]
	fn tracks_are_graded_by_broadcast_and_source() {
		let video = |width: u32, height: u32| {
			let codec: hang::catalog::VideoCodec = "avc3.42c01f".parse().unwrap();
			let mut config = hang::catalog::VideoConfig::new(codec);
			config.coded_width = Some(width);
			config.coded_height = Some(height);
			config
		};
		let mut main = hang::Catalog::<moq_scene::publish::Ext>::default();
		main.video.renditions.insert("0.avc3".into(), video(1920, 1080));
		let mut half = video(960, 540);
		half.enabled = false;
		main.video.renditions.insert("3.avc3".into(), half);
		let opus = hang::catalog::AudioConfig::new(hang::catalog::AudioCodec::Opus, 48_000, 2);
		main.audio.renditions.insert("audio".into(), opus.clone());
		let mut tall = hang::Catalog::<moq_scene::publish::Ext>::default();
		tall.video.renditions.insert("0.avc3".into(), video(1080, 1920));
		// The main broadcast's audio, listed by reference.
		let mut shared = opus;
		shared.broadcast = Some(moq_net::path::Relative::new("..").unwrap());
		shared.track = Some("audio".into());
		tall.audio.renditions.insert("audio".into(), shared);
		let mut camera = hang::Catalog::<()>::default();
		camera.video.renditions.insert("0.avc3".into(), video(1280, 720));
		let mut logo = hang::Catalog::<()>::default();
		let png = hang::catalog::BinaryConfig::new(hang::catalog::Mode::Snapshot);
		logo.binary.tracks.insert("1.png".into(), png);
		let grants = [
			("0.avc3".to_string(), Some(Rate::from_mbps(4))),
			("tall/0.avc3".to_string(), Some(Rate::from_mbps(2))),
		]
		.into();

		// 375 kB in a second is 3 Mb/s, 250 kB is 2 Mb/s, 125 kB is 1 Mb/s,
		// and 16 kB is 128 kb/s.
		let ours = wrote(&[("0.avc3", 375_000), ("tall/0.avc3", 250_000), ("audio", 16_000)]);
		let theirs = wrote(&[("0.avc3", 125_000)]);
		let broadcast = |catalog: &hang::Catalog<moq_scene::publish::Ext>, prefix: &str| {
			tracks(&Listed {
				renditions: renditions(catalog).collect(),
				prefix: prefix.into(),
				source: None,
				sent: &ours,
				grants: &grants,
			})
		};
		let main = broadcast(&main, "");
		let tall = broadcast(&tall, "tall/");
		let source = |name: &String, catalog: &hang::Catalog<()>| {
			tracks(&Listed {
				renditions: renditions(catalog).collect(),
				prefix: String::new(),
				source: Some(name),
				sent: &theirs,
				grants: &grants,
			})
		};
		let sources: Vec<Track> = [("camera".to_string(), camera), ("logo".to_string(), logo)]
			.iter()
			.flat_map(|(name, catalog)| source(name, catalog))
			.collect();

		let rows: Vec<_> = main
			.iter()
			.chain(&tall)
			.chain(&sources)
			.map(|track| {
				(
					track.source.as_deref(),
					track.id.as_str(),
					track.sent.map(rate),
					track.granted.map(rate),
					track.enabled,
				)
			})
			.collect();
		assert_eq!(
			rows,
			[
				(None, "0.avc3", Some("3.0 Mb/s".into()), Some("4.0 Mb/s".into()), true),
				(None, "3.avc3", None, None, false),
				(None, "audio", Some("128 kb/s".into()), None, true),
				(None, "0.avc3", Some("2.0 Mb/s".into()), Some("2.0 Mb/s".into()), true),
				(None, "audio", Some("128 kb/s".into()), None, true),
				(Some("camera"), "0.avc3", Some("1.0 Mb/s".into()), None, true),
			]
		);
		assert_eq!(sources[0].framerate, Some(30.0));
	}

	/// Problems list worst first: an unreachable relay and a frozen or silent
	/// source above a slow round trip. A frozen, silent, dark, ended, or uploaded
	/// source names the broadcasts that show or play it, including a published
	/// scene that alone plays it.
	#[test]
	fn problems_list_worst_first() {
		let program = Live {
			program: true,
			scenes: Vec::new(),
		};
		let tall = Live {
			program: false,
			scenes: vec!["tall".into()],
		};
		let both = Live {
			program: true,
			scenes: vec!["tall".into(), "wide".into()],
		};
		let reach = |shown: &Live, heard: &Live| Reach {
			shown: shown.clone(),
			heard: heard.clone(),
		};
		let local = Local {
			stalled: vec![
				("camera".into(), Stall::Picture(Duration::from_secs(3)), program.clone()),
				("logo".into(), Stall::Picture(Duration::from_secs(3)), tall.clone()),
				("mic".into(), Stall::Sound(Duration::from_secs(2)), tall.clone()),
			],
			dark: vec![
				("game".into(), Duration::from_secs(12), program.clone()),
				("screen".into(), Duration::from_secs(3), both.clone()),
			],
			stopped: vec![
				("intro".into(), Status::Ended, reach(&program, &program)),
				("outro".into(), Status::Ended, reach(&both, &both)),
				("clip".into(), Status::Ended, reach(&program, &tall)),
				("bed".into(), Status::Ended, reach(&Live::default(), &tall)),
				(
					"music".into(),
					Status::Failed("the file is gone".into()),
					Reach::default(),
				),
			],
			uploaded: vec![(
				"chat".into(),
				"there is no display to paint through".into(),
				tall.clone(),
			)],
			..Default::default()
		};
		let uplink = Uplink {
			rtt: Some(Duration::from_millis(400)),
			rtt_grade: Verdict::Degraded,
			..Default::default()
		};
		let relays = [relay("https://a", State::Disconnected("timed out".into()))];
		let mut facts = facts(&local, &uplink);
		facts.relays = &relays;
		assert_eq!(
			causes(problems(&facts)),
			[
				"The relay https://a is unreachable (timed out), so nothing reaches viewers until a relay reconnects.",
				"Source `camera` stalled: no new picture for 3 s, so the program repeats its last one.",
				"Source `logo` stalled: no new picture for 3 s, so scene `tall` repeats its last one.",
				"Source `mic` stalled: no new sound for 2 s, so scene `tall` plays silence for it.",
				"Source `music` failed: the file is gone.",
				"Source `game` has been all dark for 12 s, so the program shows black where it was.",
				"Source `screen` has been all dark for 3 s, so the program, scene `tall` and scene `wide` show black where it was.",
				"Source `intro` played to its end, so the program holds its last picture and plays no sound for it.",
				"Source `outro` played to its end, so the program, scene `tall` and scene `wide` hold its last picture and play no sound for it.",
				"Source `clip` played to its end, so the program holds its last picture and scene `tall` plays no sound for it.",
				"Source `bed` played to its end, so scene `tall` plays no sound for it.",
				"Source `chat`, which scene `tall` shows, is uploaded from memory every frame rather than copied on the GPU: there is no display to paint through.",
				"The relay is far away: a round trip to it takes 400 ms.",
			]
		);
	}

	fn relay(endpoint: &str, state: State) -> Relay {
		Relay {
			endpoint: endpoint.into(),
			state,
			version: None,
		}
	}

	/// While another relay serves, an unreachable one costs viewers their
	/// fallback rather than the stream, whichever of the two it is; with none
	/// serving, nothing reaches viewers.
	#[test]
	fn a_lost_relay_is_an_outage_only_without_another() {
		let local = Local::default();
		let uplink = Uplink::default();
		let lost = |relays: &[Relay]| {
			let mut facts = facts(&local, &uplink);
			facts.relays = relays;
			problems(&facts)
				.into_iter()
				.map(|problem| (problem.verdict, problem.cause))
				.collect::<Vec<_>>()
		};
		let down = || State::Disconnected("timed out".into());
		assert_eq!(
			lost(&[relay("https://a", down()), relay("https://b", State::Connected)]),
			[(
				Verdict::Degraded,
				"The relay https://a is unreachable (timed out), so the stream reaches viewers only through https://b."
					.to_string()
			)]
		);
		assert_eq!(
			lost(&[relay("https://a", State::Connected), relay("https://b", down())]),
			[(
				Verdict::Degraded,
				"The relay https://b is unreachable (timed out), so the stream reaches viewers only through https://a."
					.to_string()
			)]
		);
		// A failed relay is never dialed again, so it is unhealthy even
		// while another serves.
		assert_eq!(
			lost(&[
				relay("https://a", State::Connected),
				relay("https://b", State::Failed("refused".into()))
			]),
			[(
				Verdict::Unhealthy,
				"The relay https://b failed (refused) and is not dialed again: go off air and live again to retry it."
					.to_string()
			)]
		);
		let outage = lost(&[relay("https://a", down()), relay("https://b", State::Connecting)]);
		assert_eq!(
			outage.iter().map(|(verdict, _)| *verdict).collect::<Vec<_>>(),
			[Verdict::Unhealthy, Verdict::Degraded]
		);
	}
}
