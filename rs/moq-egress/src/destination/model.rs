//! Complete search over two rendition names, discovery and a two-sample
//! stall window. A sample sees either no new frames or one, irrespective
//! of the absolute counter. Network delivery and lookup are inputs. Catalog
//! state and lookup scheduling are mirrored here, while completion, track
//! selection, progress sampling, and post-session classification call the
//! production helpers directly.
use super::*;
use hang::catalog::VideoConfig;
use kio::clock::Instant;
use moq_net::path::Relative;

#[derive(Clone, Debug)]
enum Event {
	Catalog(Option<&'static str>),
	Resolve,
	Publish(&'static str),
	Sample(bool),
	Rejected,
	Permanent,
	Closed,
	End,
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
struct Lifecycle {
	state: State,
	listed: Option<&'static str>,
	monitor: Option<&'static str>,
	looking_up: bool,
	moved: bool,
	idle: Duration,
	proven: bool,
}

fn endpoint() -> Endpoint {
	Endpoint::rtmp("rtmp://example.org/live".parse().unwrap(), "private-key").unwrap()
}

impl Lifecycle {
	fn finish(&mut self, result: Result<(), Failure>) {
		let took = self.state == State::Live;
		self.state = State::after_session(&endpoint(), result, took, || self.proven);
		self.monitor = None;
		self.looking_up = false;
		self.moved = false;
		self.idle = Duration::ZERO;
	}
}

impl klaw::Machine for Lifecycle {
	type Event = Event;
	fn events(&self, out: &mut Vec<Event>) {
		use Event::*;
		if self.state.is_final() {
			return;
		}
		out.extend([End, Catalog(None), Catalog(Some("a")), Catalog(Some("b"))]);
		if self.looking_up {
			out.push(Resolve);
		}
		if self.monitor.is_some() {
			out.extend([Publish("a"), Publish("b")]);
		}
		if self.state == State::Live || self.listed.is_some() || self.state == State::Connecting {
			out.extend([Sample(false), Sample(true), Rejected, Permanent, Closed]);
		}
	}

	fn step(&self, event: Event, cx: &mut klaw::Step<'_, Self>) -> Result<(), klaw::Disabled> {
		const STALL: Duration = SAMPLE.saturating_mul(2);
		let mut next = self.clone();
		match event {
			Event::Catalog(track) => {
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
				cx.require(target.complete(&catalog) == track.is_some(), "wait for selected kind");
				cx.require(
					selected(&catalog).map(|(name, _)| name) == track,
					"monitor follows listing",
				);
				next.listed = track;
				if self.state == State::Pending && target.complete(&catalog) {
					next.state = State::Connecting;
				}
				next.looking_up = self.state == State::Live;
			}
			Event::Resolve => {
				next.looking_up = false;
				if self.monitor != self.listed {
					next.monitor = self.listed;
					next.moved = false;
					next.idle = Duration::ZERO;
				}
			}
			Event::Publish(name) => next.moved |= self.monitor == Some(name),
			Event::Sample(took) => {
				let frames = u64::from(self.state == State::Live);
				let mut progress = Progress {
					frames,
					since: Instant::ZERO,
				};
				let now = Instant::ZERO.saturating_add(self.idle + SAMPLE);
				let sampled = progress.sample(now, frames + u64::from(took), STALL, self.looking_up, || {
					std::mem::take(&mut next.moved)
				});
				let stall = !took && self.moved && !self.looking_up && self.idle + SAMPLE >= STALL;
				cx.require(
					sampled.is_err() == stall,
					"stall iff monitored track moves without delivery",
				);
				cx.require(
					matches!(sampled, Ok(Some(State::Live))) == took,
					"only delivery promotes live",
				);
				next.idle = now.saturating_duration_since(progress.since).min(STALL);
				match sampled {
					Ok(Some(state)) => {
						next.state = state;
						next.proven = true;
						next.looking_up |= next.monitor.is_none();
					}
					Ok(None) => {}
					Err(failure) => {
						next.finish(Err(failure));
						cx.require(matches!(next.state, State::Retrying { .. }), "stall retries");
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
				let terminal = matches!(event, Event::Permanent) || !self.proven;
				cx.require(
					matches!(next.state, State::Failed { .. }) == terminal,
					"retry only proven refusals",
				);
				cx.require(!format!("{:?}", next.state).contains("private-key"), "failure redacted");
			}
			Event::End => next.state = State::Ended,
		}
		cx.replace(next);
		Ok(())
	}

	fn quiet(&self) -> Result<(), &'static str> {
		if matches!(self.state, State::Failed { .. } | State::Ended) {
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
			s.monitor == Some("b") && matches!(e, Event::Sample(false)) && matches!(n.state, State::Retrying { .. })
		})
		.cover_step("mid-session change", |s, e, n| {
			s.monitor == Some("a") && matches!(e, Event::Resolve) && n.monitor == Some("b")
		})
		.cover_step("retry accepts media", |s, _, n| {
			matches!(s.state, State::Retrying { .. }) && n.state == State::Live
		})
		.cover_quiet("failed", |s| matches!(s.state, State::Failed { .. }))
		.cover_quiet("ended", |s| s.state == State::Ended)
		.check()
		.unwrap();
}
