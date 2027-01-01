//! Complete search over two rendition names, discovery and a two-sample
//! stall window. A sample sees either no new frames or one, irrespective
//! of the absolute counter. Network delivery and lookup are inputs. Catalog
//! arrivals and lookup scheduling are inputs, while pending updates, completion, track
//! selection, progress sampling, and post-session classification call the
//! production helpers directly.
use super::*;
use hang::catalog::VideoConfig;
use kio::clock::Instant;
use moq_net::path::Relative;

#[derive(Clone, Debug)]
enum Event {
	Catalog(Option<&'static str>),
	CheckListing,
	Resolve,
	Publish(&'static str),
	Sample(bool),
	Rejected,
	Permanent,
	Closed,
	Lost,
	LookupFailed,
	TrackEnded,
	Drain,
	Hangup,
	Proven,
	End,
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
struct Lifecycle {
	machine: DriverState<Option<&'static str>>,
	// Retrying remains visible both in backoff and during the next session.
	active: bool,
	other_proven: bool,
	latest: Option<&'static str>,
	listed: Option<&'static str>,
	monitor: Option<&'static str>,
	looking_up: bool,
	moved: bool,
	unacked: bool,
	idle: Duration,
}

fn endpoint() -> Endpoint {
	Endpoint::rtmp("rtmp://example.org/live".parse().unwrap(), "private-key").unwrap()
}

impl Lifecycle {
	fn finish(&mut self, result: Result<(), Failure>) {
		let took = self.machine.state == State::Live;
		self.machine.finish(&endpoint(), result, took, self.other_proven);
		self.active = false;
		self.monitor = None;
		self.looking_up = false;
		self.moved = false;
		self.unacked = false;
		self.idle = Duration::ZERO;
	}
}

impl klaw::Machine for Lifecycle {
	type Event = Event;
	fn events(&self, out: &mut Vec<Event>) {
		use Event::*;
		if self.machine.state.is_final() {
			return;
		}
		out.push(End);
		if self.machine.draining {
			out.push(Hangup);
			return;
		}
		out.extend([Catalog(None), Catalog(Some("a")), Catalog(Some("b"))]);
		if !self.active {
			out.push(CheckListing);
			if matches!(self.machine.state, State::Retrying { .. }) && !self.machine.proven && !self.other_proven {
				out.push(Proven);
			}
			return;
		}
		if self.looking_up {
			out.extend([Resolve, LookupFailed]);
		}
		if self.monitor.is_some() {
			out.extend([Publish("a"), Publish("b")]);
			out.push(TrackEnded);
		}
		out.extend([Lost, Drain, Sample(false), Sample(true), Rejected, Permanent, Closed]);
	}

	fn step(&self, event: Event, cx: &mut klaw::Step<'_, Self>) -> Result<(), klaw::Disabled> {
		const STALL: Duration = SAMPLE.saturating_mul(2);
		let mut next = self.clone();
		match event {
			Event::Catalog(track) => {
				next.latest = track;
				if self.active {
					if self.listed != track {
						next.listed = track;
						next.looking_up = self.machine.state == State::Live;
					}
				} else {
					next.machine.pending = Some(track);
				}
			}
			Event::CheckListing => {
				let track = self.listed;
				let target = Target::new(endpoint())
					.with_renditions(select::Broadcast::default().video(Default::default()))
					.unwrap();
				let mut catalog = Catalog::default();
				if let Some(name) = track {
					let mut video = VideoConfig::new("avc3.42c01f".parse::<hang::catalog::VideoCodec>().unwrap());
					video.broadcast = Some(Relative::new("cam").unwrap());
					catalog.video.renditions.insert(name.into(), video);
				}
				target.renditions().retain(&mut catalog);
				let decision = next.machine.catalog(|| {
					cx.require(
						self.machine.pending.is_none(),
						"drain updates before checking completeness",
					);
					let complete = target.complete(&catalog);
					cx.require(complete == track.is_some(), "wait for selected kind");
					complete
				});
				cx.require(
					selected(&catalog).map(|(name, _)| name) == track,
					"monitor follows listing",
				);
				match decision {
					CatalogDecision::Apply(update) => {
						cx.require(update == self.latest, "drain newest snapshot");
						next.listed = update;
					}
					CatalogDecision::Dial => {
						cx.require(
							track.is_some() && track == self.latest,
							"only dial the current complete view",
						);
						next.active = true;
						if self.machine.state == State::Pending {
							next.machine.state = State::Connecting;
						}
					}
					CatalogDecision::Wait => cx.require(self.latest.is_none(), "wait only for missing media"),
					CatalogDecision::Ended => unreachable!(),
				}
			}
			Event::Resolve => {
				next.looking_up = false;
				if self.monitor != self.listed {
					next.monitor = self.listed;
					next.moved = false;
					next.unacked = false;
					next.idle = Duration::ZERO;
				}
			}
			Event::LookupFailed => {
				next.looking_up = false;
				next.monitor = None;
				next.moved = false;
				next.unacked = false;
				next.idle = Duration::ZERO;
			}
			Event::TrackEnded => {
				next.monitor = None;
				next.moved = false;
				next.unacked = false;
				next.idle = Duration::ZERO;
			}
			Event::Publish(name) => next.moved |= self.monitor == Some(name),
			Event::Sample(took) => {
				let frames = u64::from(self.machine.state == State::Live);
				let mut progress = Progress {
					frames,
					video_unacked_since: self.unacked.then_some(Instant::ZERO),
					audio_unacked_since: None,
				};
				let now = Instant::ZERO.saturating_add(self.idle + SAMPLE);
				let sampled = progress.sample(now, frames + u64::from(took), STALL, self.looking_up, || Motion {
					video: std::mem::take(&mut next.moved),
					..Default::default()
				});
				let stall = !took
					&& !self.looking_up
					&& self.monitor.is_some()
					&& (self.moved || self.unacked)
					&& self.idle + SAMPLE >= STALL;
				cx.require(
					sampled.is_err() == stall,
					"stall iff monitored track moves without delivery",
				);
				cx.require(
					matches!(sampled, Ok(Some(State::Live))) == took,
					"only delivery promotes live",
				);
				next.idle = progress
					.video_unacked_since
					.map_or(Duration::ZERO, |since| now.saturating_duration_since(since).min(STALL));
				next.unacked = progress.video_unacked_since.is_some() || progress.audio_unacked_since.is_some();
				match sampled {
					Ok(Some(state)) => {
						if state == State::Live {
							next.machine.live();
						} else {
							next.machine.state = state;
						}
						next.looking_up |= next.monitor.is_none();
					}
					Ok(None) => {
						next.looking_up |= next.machine.state == State::Live && next.monitor.is_none();
					}
					Err(failure) => {
						next.finish(Err(failure));
						cx.require(matches!(next.machine.state, State::Retrying { .. }), "stall retries");
					}
				}
			}
			Event::Rejected | Event::Closed | Event::Permanent => {
				let result = match event {
					Event::Rejected => Err(Failure::Rejected("private-key".into())),
					Event::Permanent => Err(Failure::Permanent {
						error: "private-key".into(),
						kind: FailureKind::Unsupported,
					}),
					_ => Ok(()),
				};
				next.finish(result);
				let terminal = matches!(event, Event::Permanent) || !(self.machine.proven || self.other_proven);
				cx.require(
					matches!(next.machine.state, State::Failed { .. }) == terminal,
					"retry only proven refusals",
				);
				cx.require(
					!format!("{:?}", next.machine.state).contains("private-key"),
					"failure redacted",
				);
			}
			Event::Lost => {
				next.finish(Err(Failure::Lost("connection lost".into())));
				cx.require(matches!(next.machine.state, State::Retrying { .. }), "loss retries");
				cx.require(
					next.machine.proven == (self.machine.proven || self.other_proven),
					"loss alone never proves an endpoint",
				);
			}
			Event::Drain => next.machine.drain(),
			Event::Hangup => {
				cx.require(
					next.machine.hangup(true) == Hangup::Await,
					"await WHIP DELETE after source end",
				);
				next.machine.end();
			}
			Event::Proven => {
				// A different destination at this endpoint just went live.
				let mut other = DriverState::<()>::default();
				other.live();
				let shared = Proven::default();
				shared.check(&endpoint(), other.proven);
				next.other_proven = shared.check(&endpoint(), false);
			}
			Event::End => {
				if !self.active {
					next.machine.drain();
					cx.require(
						next.machine.catalog(|| true) == CatalogDecision::Ended,
						"never redial an ended source",
					);
				}
				next.machine.end();
			}
		}
		cx.replace(next);
		Ok(())
	}

	fn quiet(&self) -> Result<(), &'static str> {
		if matches!(self.machine.state, State::Failed { .. } | State::Ended) {
			Ok(())
		} else {
			Err("nonterminal destination stopped")
		}
	}
}

#[test]
fn destination_lifecycle() {
	klaw::checker(Lifecycle::default())
		.audit()
		.cover_step("replacement stalls", |s, e, n| {
			s.monitor == Some("b")
				&& matches!(e, Event::Sample(false))
				&& matches!(n.machine.state, State::Retrying { .. })
		})
		.cover_step("mid-session change", |s, e, n| {
			s.monitor == Some("a") && matches!(e, Event::Resolve) && n.monitor == Some("b")
		})
		.cover_step("retry accepts media", |s, _, n| {
			matches!(s.machine.state, State::Retrying { .. }) && n.machine.state == State::Live
		})
		.cover_step("pre-live loss retries", |s, e, n| {
			s.machine.state == State::Connecting
				&& matches!(e, Event::Lost)
				&& matches!(n.machine.state, State::Retrying { .. })
		})
		.cover_step("failed lookup clears monitor", |s, e, n| {
			s.looking_up && matches!(e, Event::LookupFailed) && n.monitor.is_none()
		})
		.cover_step("ended track clears monitor", |s, e, n| {
			s.monitor.is_some() && matches!(e, Event::TrackEnded) && n.monitor.is_none()
		})
		.cover_step("removed while backing off", |s, e, n| {
			matches!(s.machine.state, State::Retrying { .. })
				&& s.listed.is_some()
				&& matches!(e, Event::CheckListing)
				&& n.listed.is_none()
				&& !n.active
		})
		.cover_step("replacement drained before redial", |s, e, n| {
			matches!(s.machine.state, State::Retrying { .. })
				&& s.listed == Some("a")
				&& matches!(e, Event::CheckListing)
				&& n.listed == Some("b")
				&& !n.active
		})
		.cover_step("catalog drain", |s, e, n| {
			s.machine.state == State::Live && matches!(e, Event::Drain) && n.machine.draining
		})
		.cover_step("hangup after drain", |s, e, n| {
			s.machine.draining && matches!(e, Event::Hangup) && n.machine.state == State::Ended
		})
		.cover_step("proven handoff", |s, e, n| {
			s.other_proven
				&& !s.machine.proven
				&& matches!(e, Event::Rejected)
				&& n.machine.proven
				&& matches!(n.machine.state, State::Retrying { .. })
		})
		.cover_quiet("failed", |s| matches!(s.machine.state, State::Failed { .. }))
		.cover_quiet("ended", |s| s.machine.state == State::Ended)
		.check()
		.unwrap();
}
