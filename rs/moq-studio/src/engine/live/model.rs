//! Model the actor around the real policy. SyncOutputs completes inline,
//! a recorder owns its track until finished, and only the current opener
//! generation reports back. Error text has one representative per failure.
use super::{Action::*, Input::*, *};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Writer {
	Idle,
	Running,
	Stopping,
	Closing,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Actor {
	live: LiveController,
	sync: bool,
	writer: Writer,
	opener: bool,
	encoder: bool,
	flushing: bool,
	outputs: bool,
	failed: bool,
}

impl Actor {
	fn apply(&mut self, input: Input) {
		let before = &self.live;
		let mut next = before.clone();
		let actions = next.transition(input.clone());
		if before.shutting_down() {
			assert!(actions.is_empty() && next.shutting_down());
			if !matches!(input, Drained) {
				assert_eq!(before, &next, "late event during shutdown");
				return;
			}
		}
		if before.session == Session::Ending && !matches!(input, Ended | Shutdown) {
			assert_eq!(
				next.session,
				Session::Ending,
				"the drain still owns the session after {input:?}"
			);
			if !matches!(input, GoLive | EndStream) {
				assert_eq!(next.pending_go_live, before.pending_go_live);
			}
		}
		match input {
			GoLive | EndStream => {
				self.failed = false;
				if before.session == Session::Ending {
					assert!(actions.is_empty());
					assert_eq!(next.pending_go_live, matches!(input, GoLive));
				}
			}
			StartRecording => self.writer = Writer::Running,
			RecordingFinished => self.writer = Writer::Idle,
			VideoOpened if self.opener => {
				self.encoder = next.video == Video::Open;
				self.opener = false;
				self.flushing = false;
			}
			VideoOpened if next.video == Video::Open => {
				self.encoder = true;
				self.flushing = false;
			}
			VideoFailed(_) | VideoCancelled => {
				self.opener = false;
				self.encoder = false;
				self.flushing = false;
			}
			AudioFailed(_) if next.video == Video::Closed => {
				self.opener = false;
				self.encoder = false;
				self.flushing = false;
			}
			CanvasChanged if before.can_resize() => {}
			OutputsState {
				configured,
				viable,
				live,
			} if before.active() => {
				self.sync = false;
				self.outputs = viable;
				self.failed = configured && !viable;
				if before.session == Session::Local && self.failed {
					assert!(actions.contains(&StopOutputs));
					assert_eq!(next.session, Session::Off);
					if !before.recording && !before.demand {
						assert!(!actions.contains(&OpenVideo));
					}
				}
				if viable && !live && !before.output_live && before.session != Session::Connected {
					assert_eq!(next.state(), LiveState::Starting, "first connection has not delivered");
				}
			}
			Drained => {
				assert_eq!(self.writer, Writer::Closing);
				self.writer = Writer::Idle;
				self.opener = false;
				self.flushing = false;
			}
			VideoTransferred => {
				self.encoder = false;
				self.flushing = false;
			}
			Ended => {
				// Ended restores an encoder only when the flush retained the
				// worker. A transferred worker was cleared above.
				self.encoder = (self.encoder || self.flushing) && next.video == Video::Open;
				self.flushing = false;
			}
			_ => {}
		}
		for action in &actions {
			match action {
				OpenVideo => {
					if !self.opener {
						assert!(!self.encoder && !self.flushing && next.audio_error.is_none());
						self.opener = true;
					}
				}
				StopVideo => {
					self.encoder = false;
					self.flushing = false;
				}
				CancelRelayDial => assert_eq!(before.session, Session::Dialing),
				CloseRelay | AbortRelay => {
					assert!(matches!(before.session, Session::Connected | Session::Disconnected));
					assert!(actions.contains(&ResetAllocator));
				}
				RetryRelay => assert!(before.sending && before.relay_configured),
				SyncOutputs => self.sync = true,
				StopOutputs => self.outputs = false,
				StopRecorder => {
					assert_ne!(self.writer, Writer::Idle);
					self.writer = Writer::Stopping;
				}
				CloseRecorder => self.writer = Writer::Closing,
				FlushVideo => {
					assert!(self.encoder || self.opener);
					self.encoder = false;
					self.flushing = true;
				}
				DialRelay | DropAudio | ResetAllocator => {}
			}
		}
		self.live = next;
	}
}

impl klaw::Machine for Actor {
	type Event = Input;
	fn events(&self, out: &mut Vec<Input>) {
		match self.live.session {
			Session::Stopped => return,
			Session::ShuttingDown => out.push(Drained),
			_ => {}
		}
		if self.live.active() {
			for (configured, viable, live) in [
				(false, false, false),
				(true, false, false),
				(true, true, false),
				(true, true, true),
			] {
				out.push(OutputsState {
					configured,
					viable,
					live,
				});
			}
		}
		if self.sync {
			return;
		}
		out.extend([
			GoLive,
			EndStream,
			StopRecording,
			RelayConnected,
			RelayDisconnected,
			RelayClosed,
			RelayFailed("dial".into()),
			VideoOpened,
			VideoFailed("video".into()),
			AudioFailed("audio".into()),
			AudioOpened,
			DemandChanged(false),
			DemandChanged(true),
			DestinationsEdited,
			CanvasChanged,
			Shutdown,
		]);
		if self.live.session == Session::Ending {
			if self.live.video != Video::Closed {
				out.push(VideoTransferred);
			}
			out.push(Ended);
		}
		if self.live.session == Session::Ending && !self.live.recording && !self.live.demand {
			out.push(VideoCancelled);
		}
		if self.writer == Writer::Idle && self.live.audio_error.is_none() {
			out.push(StartRecording);
		} else if self.writer != Writer::Idle {
			out.push(RecordingFinished);
		}
	}

	fn step(&self, event: Input, cx: &mut klaw::Step<'_, Self>) -> Result<(), klaw::Disabled> {
		let next = cx.mutate();
		let ended = matches!(event, Ended);
		next.apply(event);
		if ended {
			let restart = next.live.take_pending_go_live();
			assert_eq!(restart, self.live.pending_go_live);
			if restart {
				next.apply(GoLive);
				assert!(next.sync);
			}
		}
		Ok(())
	}

	fn invariant(&self) -> Result<(), &'static str> {
		let live = &self.live;
		if live.pending_go_live && live.session != Session::Ending {
			return Err("orphaned restart");
		}
		if !self.opener && live.video == Video::Opening {
			return Err("orphaned opener");
		}
		if self.encoder != (live.video == Video::Open) {
			return Err("orphaned encoder");
		}
		if self.flushing != (live.video == Video::Flushing) {
			return Err("orphaned flush");
		}
		if self.outputs != live.sending {
			return Err("orphaned outputs");
		}
		if live.recording && !matches!(self.writer, Writer::Running | Writer::Stopping)
			|| !live.recording && self.writer == Writer::Running
		{
			return Err("recorder ownership");
		}
		if live.state() == LiveState::Live && !(live.output_live && self.outputs || live.video == Video::Open) {
			return Err("phantom live");
		}
		if live.audio_error.is_some() && (live.recording || live.sending || live.video == Video::Open) {
			return Err("audio failure leaked resources");
		}
		if !self.sync && live.session != Session::Ending && live.video == Video::Open && !live.needs_video() {
			return Err("unused encoder");
		}
		Ok(())
	}

	fn quiet(&self) -> Result<(), &'static str> {
		if self.live.session == Session::Stopped
			&& !self.live.pending_go_live
			&& !self.outputs
			&& !self.opener
			&& !self.flushing
			&& self.writer == Writer::Idle
			&& self.live.video == Video::Closed
		{
			Ok(())
		} else {
			Err("not drained")
		}
	}
}

#[test]
fn every_reachable_transition_respects_resource_ownership() {
	for relay in [false, true] {
		klaw::checker(Actor {
			live: LiveController::new(relay),
			sync: false,
			writer: Writer::Idle,
			opener: false,
			encoder: false,
			flushing: false,
			outputs: false,
			failed: false,
		})
		.audit()
		.cover_step("queued restart", |a, e, b| {
			a.live.pending_go_live && matches!(e, Ended) && b.sync
		})
		.cover_step("audio failure during drain", |a, e, b| {
			a.live.pending_go_live && matches!(e, AudioFailed(_)) && b.live.session == Session::Ending
		})
		.cover("terminal error retained", |a| {
			a.failed && a.live.session == Session::Off
		})
		.cover("recorder draining off air", |a| {
			a.writer == Writer::Stopping && a.live.session == Session::Off
		})
		.cover_step("shutdown during open", |a, e, _| a.opener && matches!(e, Shutdown))
		.cover_quiet("drained", |a| a.live.state() == LiveState::Off)
		.check()
		.unwrap();
	}
}
