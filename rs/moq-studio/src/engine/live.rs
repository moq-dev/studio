//! Output policy. The actor serializes events and runs each action list before
//! accepting another command. No handles, clocks or I/O live here.

use super::LiveState;

#[cfg(test)]
mod model;
#[cfg(test)]
mod test;

#[derive(Clone, Debug)]
pub(super) enum Input {
	GoLive,
	EndStream,
	Ended,
	VideoTransferred,
	StartRecording,
	StopRecording,
	RecordingFinished,
	RelayConnected,
	RelayDisconnected,
	RelayClosed,
	RelayFailed(String),
	VideoOpened,
	VideoFailed(String),
	AudioFailed(String),
	AudioOpened,
	DemandChanged(bool),
	DestinationsEdited,
	OutputsState { configured: bool, viable: bool, live: bool },
	VideoCancelled,
	CanvasChanged,
	Shutdown,
	Drained,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Action {
	SyncOutputs,
	StopOutputs,
	DialRelay,
	RetryRelay,
	CancelRelayDial,
	AbortRelay,
	CloseRelay,
	ResetAllocator,
	OpenVideo,
	FlushVideo,
	StopVideo,
	StopRecorder,
	CloseRecorder,
	DropAudio,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Session {
	Off,
	/// No relay configured. Open the program ladder only if it is the output.
	Local,
	Dialing,
	Connected,
	Disconnected,
	/// A failed program encoder left only the independent destinations.
	Direct,
	Ending,
	ShuttingDown,
	Stopped,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Video {
	Closed,
	Opening,
	Open,
	Flushing,
	Failed(String),
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct LiveController {
	relay_configured: bool,
	pending_go_live: bool,
	session: Session,
	video: Video,
	recording: bool,
	demand: bool,
	sending: bool,
	relay_error: Option<String>,
	audio_error: Option<String>,
	/// At least one destination is currently live. `sending` also includes
	/// destinations that are connecting or retrying.
	output_live: bool,
}

impl LiveController {
	pub fn new(relay_configured: bool) -> Self {
		Self {
			relay_configured,
			pending_go_live: false,
			session: Session::Off,
			video: Video::Closed,
			recording: false,
			demand: false,
			sending: false,
			relay_error: None,
			audio_error: None,
			output_live: false,
		}
	}

	/// The actor rechecks audio before starting the queued session.
	pub fn take_pending_go_live(&mut self) -> bool {
		std::mem::take(&mut self.pending_go_live)
	}

	pub fn state(&self) -> LiveState {
		match self.session {
			Session::Off | Session::Stopped => LiveState::Off,
			Session::Ending | Session::ShuttingDown => LiveState::Ending,
			_ if self.output_live => LiveState::Live,
			// A relay-free session with an enabled destination is only live once
			// that destination has accepted media. A local preview with no
			// destinations can still become live when its program ladder opens.
			Session::Local if self.video == Video::Open && !self.sending => LiveState::Live,
			Session::Connected if self.video == Video::Open => LiveState::Live,
			_ => LiveState::Starting,
		}
	}

	pub fn render_error(&self) -> Option<&str> {
		if let Video::Failed(message) = &self.video {
			return Some(message);
		}
		self.audio_error.as_deref().or(self.relay_error.as_deref())
	}

	pub fn shutting_down(&self) -> bool {
		matches!(self.session, Session::ShuttingDown | Session::Stopped)
	}

	pub fn can_resize(&self) -> bool {
		self.session == Session::Off
			&& (self.video != Video::Opening || (self.demand && !self.recording))
			&& (self.video != Video::Open || self.recording || self.demand)
	}

	fn active(&self) -> bool {
		matches!(
			self.session,
			Session::Local | Session::Dialing | Session::Connected | Session::Disconnected | Session::Direct
		)
	}

	fn needs_video(&self) -> bool {
		self.audio_error.is_none()
			&& (self.recording
				|| self.demand
				|| match self.session {
					Session::Local => !self.sending,
					Session::Connected | Session::Disconnected => true,
					// Keep an existing ladder through a retry, but don't open one just to dial.
					Session::Dialing => matches!(self.video, Video::Open | Video::Opening),
					_ => false,
				})
	}

	/// An opener owns its catalog entries until it reports back. Never run a
	/// second opener in parallel. Discard a late result if nobody needs it.
	fn reconcile_video(&mut self, actions: &mut Vec<Action>) {
		match (&self.video, self.needs_video()) {
			(Video::Closed, true) => {
				self.video = Video::Opening;
				actions.push(Action::OpenVideo);
			}
			(Video::Open, false) if self.session != Session::Ending => {
				self.video = Video::Closed;
				actions.push(Action::StopVideo);
			}
			_ => {}
		}
	}

	fn retry_video(&mut self) {
		if matches!(self.video, Video::Failed(_)) {
			self.video = Video::Closed;
		}
	}

	fn release_relay(&mut self, actions: &mut Vec<Action>, connected: Action) {
		match self.session {
			Session::Dialing => actions.push(Action::CancelRelayDial),
			Session::Connected | Session::Disconnected => actions.extend([connected, Action::ResetAllocator]),
			_ => {}
		}
		self.relay_error = None;
	}

	pub fn transition(&mut self, input: Input) -> Vec<Action> {
		use Action::*;
		use Input::*;

		let mut actions = Vec::new();
		if self.shutting_down() {
			if matches!(input, Drained) {
				self.session = Session::Stopped;
				self.video = Video::Closed;
			}
			return actions;
		}

		match input {
			GoLive | EndStream if self.session == Session::Ending => {
				self.pending_go_live = matches!(input, GoLive);
				return actions;
			}
			GoLive => {
				// The actor has successfully (re)opened audio before committing Go Live.
				self.audio_error = None;
				self.retry_video();
				if matches!(self.session, Session::Off | Session::Direct) {
					let was_off = self.session == Session::Off;
					if was_off {
						self.output_live = false;
					}
					self.relay_error = None;
					self.session = if self.relay_configured {
						actions.push(DialRelay);
						Session::Dialing
					} else {
						Session::Local
					};
				}
				// Wait for the actual set of pushes before deciding on a local ladder.
				actions.push(SyncOutputs);
				return actions;
			}
			DestinationsEdited if self.active() => actions.push(SyncOutputs),
			Ended if self.session == Session::Ending => {
				// A retained worker flushes in place. A transferred worker was
				// explicitly marked Closed before its ending task took ownership.
				let retain_video =
					matches!(self.video, Video::Open | Video::Flushing) && (self.recording || self.demand);
				let pending_opener = self.video == Video::Opening;
				self.session = Session::Off;
				self.sending = false;
				self.output_live = false;
				self.video = if retain_video {
					Video::Open
				} else if pending_opener {
					Video::Opening
				} else {
					Video::Closed
				};
			}
			VideoTransferred if self.session == Session::Ending => self.video = Video::Closed,
			RecordingFinished => self.recording = false,
			OutputsState {
				configured,
				viable,
				live,
			} if self.active() => {
				self.sending = viable;
				// Once an output has gone live, a transient reconnect should not
				// withdraw the guest program or regress the producer state. A
				// terminal failure still clears the latch through `viable`.
				self.output_live = viable && (live || self.output_live);
				if self.session == Session::Local && configured && !viable {
					// A relay-free show with configured destinations is a
					// destination session, not a local preview session. Once all
					// destinations reach a terminal state, stop cleanly.
					actions.push(StopOutputs);
					self.session = Session::Off;
				} else if self.session == Session::Direct && !viable {
					// Drop terminal pushes and their encoders before the next Go Live
					// or canvas change. Connecting and retrying pushes report true.
					actions.push(StopOutputs);
					self.session = Session::Off;
				} else if self.session == Session::Dialing && !viable && self.relay_error.is_some() {
					// A retry was only justified by the direct output that has now
					// reached a terminal state. Do not keep redialing a relay for it.
					actions.push(StopOutputs);
					actions.push(CancelRelayDial);
					self.session = Session::Off;
				}
			}
			EndStream | Shutdown => {
				self.pending_go_live = false;
				self.sending = false;
				self.output_live = false;
				actions.push(StopOutputs);
				if matches!(input, Shutdown) {
					self.recording = false;
					self.demand = false;
					// Let the recorder consume encoder tails before closing the relay.
					actions.push(CloseRecorder);
				} else if self.video == Video::Open {
					actions.push(FlushVideo);
					self.video = Video::Flushing;
				}
				self.release_relay(&mut actions, CloseRelay);
				self.session = if matches!(input, Shutdown) {
					Session::ShuttingDown
				} else {
					Session::Ending
				};
			}
			StartRecording if self.audio_error.is_none() => {
				self.recording = true;
				self.retry_video();
			}
			// Keep the recording's track until the writer is actually done.
			StopRecording if self.recording => actions.push(StopRecorder),
			RelayConnected if matches!(self.session, Session::Dialing | Session::Disconnected) => {
				self.session = Session::Connected;
				self.relay_error = None;
			}
			RelayDisconnected if self.session == Session::Connected => {
				self.session = Session::Disconnected;
				self.relay_error = Some("program relay is disconnected".into());
			}
			RelayClosed | RelayFailed(_)
				if matches!(
					self.session,
					Session::Connected | Session::Disconnected | Session::Dialing
				) =>
			{
				self.relay_error = Some(match input {
					RelayFailed(error) => format!("program relay: {error}"),
					_ => "program relay is disconnected".into(),
				});
				actions.push(ResetAllocator);
				self.session = if self.sending {
					actions.push(RetryRelay);
					Session::Dialing
				} else {
					actions.push(StopOutputs);
					Session::Off
				};
			}
			AudioOpened => self.audio_error = None,
			VideoCancelled if matches!(self.video, Video::Opening | Video::Flushing) => self.video = Video::Closed,
			VideoCancelled if self.video == Video::Open && self.session == Session::Ending => {
				self.video = Video::Closed
			}
			VideoCancelled if self.video == Video::Closed => {}
			VideoOpened if self.audio_error.is_some() && matches!(self.video, Video::Opening | Video::Flushing) => {
				actions.push(StopVideo);
				self.video = Video::Closed;
			}
			VideoOpened if matches!(self.video, Video::Opening | Video::Flushing) => self.video = Video::Open,
			VideoOpened if self.video == Video::Closed && self.needs_video() => self.video = Video::Open,
			VideoFailed(_) if self.video == Video::Opening && !self.needs_video() => self.video = Video::Closed,
			VideoFailed(_) if !matches!(self.video, Video::Open | Video::Opening | Video::Flushing) => {}
			VideoFailed(_) | AudioFailed(_) => {
				if self.recording {
					self.recording = false;
					actions.push(StopRecorder);
				}
				self.release_relay(&mut actions, AbortRelay);
				if matches!(self.video, Video::Open | Video::Flushing) {
					actions.push(StopVideo);
					self.video = Video::Closed;
				}
				match input {
					AudioFailed(error) => {
						self.audio_error = Some(format!("program audio encoder: {error}"));
						self.retry_video();
						self.sending = false;
						self.output_live = false;
						actions.extend([StopOutputs, DropAudio]);
					}
					VideoFailed(error) => {
						self.video = Video::Failed(format!("program video encoder: {error}"));
						if !self.sending {
							actions.push(StopOutputs);
						}
					}
					_ => unreachable!(),
				}
				// Encoder errors do not complete the actor's drain. A restart
				// must still wait for Ended to release the previous session.
				if self.session != Session::Ending {
					self.session = if self.sending { Session::Direct } else { Session::Off };
				}
			}
			DemandChanged(wanted) => {
				if wanted && !self.demand {
					self.retry_video();
				}
				self.demand = wanted;
			}
			CanvasChanged if self.can_resize() && self.video == Video::Open => {
				self.video = Video::Closed;
				actions.push(StopVideo);
			}
			CanvasChanged if self.can_resize() && self.video == Video::Opening => {
				// The actor invalidates the opener generation. Its replacement is
				// serialized by the program opener guard.
				self.video = Video::Closed;
			}
			_ => {}
		}
		self.reconcile_video(&mut actions);
		debug_assert!(!self.output_live || self.state() == LiveState::Live);
		debug_assert!(self.video != Video::Open || self.needs_video() || self.session == Session::Ending);
		actions
	}
}
