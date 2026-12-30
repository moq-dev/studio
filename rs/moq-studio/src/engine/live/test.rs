use std::collections::{HashSet, VecDeque};

use super::{Action::*, Input::*, *};

fn outputs(configured: bool, viable: bool, live: bool) -> Input {
	OutputsState {
		configured,
		viable,
		live,
	}
}

/// SyncOutputs always reports the resulting set of direct pushes inline.
fn start(relay: bool, direct: bool) -> LiveController {
	let mut live = LiveController::new(relay);
	let actions = live.transition(GoLive);
	if relay {
		assert_eq!(actions, [DialRelay, SyncOutputs]);
	} else {
		assert_eq!(actions, [SyncOutputs]);
	}
	let actions = live.transition(outputs(direct, direct, direct));
	if !relay && !direct {
		assert_eq!(actions, [OpenVideo]);
	} else {
		assert!(actions.is_empty());
	}
	assert_eq!(live.state(), if direct { LiveState::Live } else { LiveState::Starting });
	live
}

#[test]
fn connecting_destination_does_not_promote_live_state() {
	let mut live = LiveController::new(false);
	assert_eq!(live.transition(GoLive), [SyncOutputs]);
	assert!(
		live.transition(OutputsState {
			configured: true,
			viable: true,
			live: false,
		})
		.is_empty()
	);
	assert_eq!(live.state(), LiveState::Starting);
	assert!(
		live.transition(OutputsState {
			configured: true,
			viable: true,
			live: true,
		})
		.is_empty()
	);
	assert_eq!(live.state(), LiveState::Live);
}

#[test]
fn a_live_destination_stays_live_while_it_reconnects() {
	let mut live = start(false, true);
	assert_eq!(live.state(), LiveState::Live);
	assert!(live.transition(outputs(true, true, false)).is_empty());
	assert_eq!(live.state(), LiveState::Live);
	assert_eq!(live.transition(outputs(true, false, false)), [StopOutputs]);
	assert_eq!(live.state(), LiveState::Off);
}

#[test]
fn a_local_preview_does_not_promote_a_connecting_destination() {
	let mut live = LiveController::new(false);
	assert_eq!(live.transition(GoLive), [SyncOutputs]);
	assert!(live.transition(outputs(true, true, false)).is_empty());
	assert_eq!(live.transition(DemandChanged(true)), [OpenVideo]);
	assert_eq!(live.transition(VideoOpened), []);
	assert_eq!(live.state(), LiveState::Starting);
}

#[test]
fn local_session_stops_after_configured_destinations_all_fail() {
	let mut live = LiveController::new(false);
	assert_eq!(live.transition(GoLive), [SyncOutputs]);
	assert!(
		live.transition(OutputsState {
			configured: true,
			viable: true,
			live: false,
		})
		.is_empty()
	);
	assert_eq!(
		live.transition(OutputsState {
			configured: true,
			viable: false,
			live: false,
		}),
		[StopOutputs]
	);
	assert_eq!(live.state(), LiveState::Off);
}

#[test]
fn a_failed_dial_retries_only_while_direct_destinations_send() {
	for direct in [false, true] {
		let mut live = start(true, direct);
		let actions = live.transition(RelayFailed("refused".into()));
		assert_eq!(live.render_error(), Some("program relay: refused"));
		if direct {
			assert_eq!(actions, [ResetAllocator, RetryRelay]);
			assert_eq!(live.state(), LiveState::Live);
		} else {
			assert_eq!(actions, [ResetAllocator, StopOutputs]);
			assert_eq!(live.state(), LiveState::Off);
			assert_eq!(live.transition(GoLive), [DialRelay, SyncOutputs]);
			assert!(live.transition(outputs(false, false, false)).is_empty());
		}
		assert_eq!(live.transition(RelayConnected), [OpenVideo]);
		assert_eq!(live.render_error(), None);
		assert!(live.transition(VideoOpened).is_empty());
		assert_eq!(live.state(), LiveState::Live);
	}
}

#[test]
fn terminal_direct_output_stops_relay_retry_after_the_relay_closes() {
	let mut live = start(true, true);
	assert_eq!(live.transition(RelayConnected), [OpenVideo]);
	assert!(live.transition(VideoOpened).is_empty());
	assert_eq!(live.transition(RelayClosed), [ResetAllocator, RetryRelay]);
	assert_eq!(
		live.transition(outputs(false, false, false)),
		[StopOutputs, CancelRelayDial, StopVideo]
	);
	assert_eq!(live.state(), LiveState::Off);
}

#[test]
fn disconnected_is_recoverable_even_while_opening() {
	for direct in [false, true] {
		let mut live = start(true, direct);
		assert_eq!(live.transition(RelayConnected), [OpenVideo]);
		assert!(live.transition(RelayDisconnected).is_empty());
		assert!(live.transition(VideoOpened).is_empty());
		assert_eq!(live.state(), if direct { LiveState::Live } else { LiveState::Starting });
		assert_eq!(live.render_error(), Some("program relay is disconnected"));
		assert!(live.transition(RelayConnected).is_empty());
		assert_eq!(live.state(), LiveState::Live);
		assert_eq!(live.render_error(), None);
	}
}

#[test]
fn a_closed_relay_during_open_reuses_or_discards_the_pending_encoder() {
	let mut live = start(true, true);
	assert_eq!(live.transition(RelayConnected), [OpenVideo]);
	assert_eq!(live.transition(RelayClosed), [ResetAllocator, RetryRelay]);
	for order in [[VideoOpened, RelayConnected], [RelayConnected, VideoOpened]] {
		let mut retry = live.clone();
		for input in order {
			assert!(retry.transition(input).is_empty());
			assert_eq!(retry.state(), LiveState::Live);
		}
		assert_eq!(retry.render_error(), None);
	}

	let mut live = start(true, false);
	assert_eq!(live.transition(RelayConnected), [OpenVideo]);
	assert_eq!(live.transition(RelayClosed), [ResetAllocator, StopOutputs]);
	assert_eq!(live.state(), LiveState::Off);
	assert_eq!(live.transition(VideoOpened), [StopVideo]);
}

#[test]
fn video_failure_spares_direct_outputs_and_stops_the_recording() {
	for opened in [false, true] {
		let mut live = start(true, true);
		assert_eq!(live.transition(RelayConnected), [OpenVideo]);
		assert!(live.transition(StartRecording).is_empty());
		let mut expected = vec![StopRecorder, AbortRelay, ResetAllocator];
		if opened {
			assert!(live.transition(VideoOpened).is_empty());
			expected.push(StopVideo);
		}
		assert_eq!(live.transition(VideoFailed("gone".into())), expected);
		assert_eq!(live.render_error(), Some("program video encoder: gone"));
		assert_eq!(live.state(), LiveState::Live);
		assert!(live.transition(RecordingFinished).is_empty());
		assert_eq!(live.transition(DestinationsEdited), [SyncOutputs]);
		assert_eq!(live.transition(outputs(false, false, false)), [StopOutputs]);
		assert_eq!(live.state(), LiveState::Off);
	}
}

#[test]
fn audio_failure_stops_all_outputs_until_audio_is_reopened() {
	let mut live = start(true, true);
	assert_eq!(live.transition(RelayConnected), [OpenVideo]);
	assert!(live.transition(VideoOpened).is_empty());
	assert!(live.transition(StartRecording).is_empty());
	assert_eq!(
		live.transition(AudioFailed("gone".into())),
		[
			StopRecorder,
			AbortRelay,
			ResetAllocator,
			StopVideo,
			StopOutputs,
			DropAudio
		]
	);
	assert_eq!(live.state(), LiveState::Off);
	assert_eq!(live.render_error(), Some("program audio encoder: gone"));
	assert!(live.transition(DemandChanged(true)).is_empty());
	assert!(live.transition(StartRecording).is_empty());
	assert!(live.transition(DestinationsEdited).is_empty());
	assert_eq!(live.transition(GoLive), [DialRelay, SyncOutputs]);
	assert_eq!(live.render_error(), None);
	assert_eq!(live.transition(outputs(false, false, false)), [OpenVideo]);
}

#[test]
fn audio_failure_cancels_a_dial_and_discards_a_pending_open() {
	let mut live = start(true, true);
	assert_eq!(live.transition(StartRecording), [OpenVideo]);
	assert_eq!(
		live.transition(AudioFailed("gone".into())),
		[StopRecorder, CancelRelayDial, StopOutputs, DropAudio]
	);
	assert!(live.transition(RelayConnected).is_empty());
	assert_eq!(live.transition(VideoOpened), [StopVideo]);
	assert_eq!(live.state(), LiveState::Off);
}

#[test]
fn end_stream_cancels_the_dial_and_ignores_late_events() {
	let mut live = start(true, true);
	assert_eq!(live.transition(EndStream), [StopOutputs, CancelRelayDial]);
	assert_eq!(live.state(), LiveState::Ending);
	assert!(live.transition(Ended).is_empty());
	assert!(live.transition(RelayConnected).is_empty());
	assert!(live.transition(RelayFailed("late".into())).is_empty());
	assert_eq!(live.render_error(), None);
	assert_eq!(live.state(), LiveState::Off);
}

#[test]
fn go_live_during_end_stream_is_queued_until_drained() {
	let mut live = start(false, false);
	assert_eq!(live.transition(EndStream), [StopOutputs]);
	assert_eq!(live.transition(GoLive), []);
	assert_eq!(live.transition(Ended), []);
	assert_eq!(live.transition(GoLive), [SyncOutputs]);
}

#[test]
fn reopening_audio_allows_recording_after_audio_failure() {
	let mut live = start(false, false);
	assert_eq!(live.transition(AudioFailed("gone".into())), [StopOutputs, DropAudio]);
	assert!(live.transition(StartRecording).is_empty());
	assert!(live.transition(AudioOpened).is_empty());
	assert!(live.transition(StartRecording).is_empty());
}

#[test]
fn end_stream_during_open_preserves_only_independent_demand() {
	let mut live = start(false, false);
	assert_eq!(live.transition(EndStream), [StopOutputs]);
	assert!(live.transition(Ended).is_empty());
	assert!(!live.can_resize());
	let mut viewer = live.clone();
	assert!(viewer.transition(DemandChanged(true)).is_empty());
	assert!(viewer.transition(VideoOpened).is_empty());
	assert_eq!(viewer.transition(DemandChanged(false)), [StopVideo]);
	let mut failed = live.clone();
	assert!(failed.transition(VideoFailed("late".into())).is_empty());
	assert_eq!(failed.render_error(), None);
	assert_eq!(live.transition(VideoOpened), [StopVideo]);
	assert_eq!(live.state(), LiveState::Off);
	assert!(live.can_resize());
}

#[test]
fn shutdown_cancels_dials_and_never_restarts_an_opener() {
	let mut live = start(true, false);
	assert_eq!(live.transition(StartRecording), [OpenVideo]);
	assert_eq!(live.transition(Shutdown), [StopOutputs, CloseRecorder, CancelRelayDial]);
	assert_eq!(live.state(), LiveState::Ending);
	assert!(live.transition(RelayConnected).is_empty());
	assert!(live.transition(VideoOpened).is_empty());
	assert!(live.transition(Shutdown).is_empty());
	assert!(live.transition(Drained).is_empty());
	assert_eq!(live.state(), LiveState::Off);
	assert!(live.transition(GoLive).is_empty());
}

#[test]
fn shutdown_closes_the_recorder_before_finishing_tracks() {
	let mut live = start(true, true);
	assert_eq!(live.transition(RelayConnected), [OpenVideo]);
	assert!(live.transition(VideoOpened).is_empty());
	assert!(live.transition(StartRecording).is_empty());
	assert_eq!(
		live.transition(Shutdown),
		[StopOutputs, CloseRecorder, CloseRelay, ResetAllocator, StopVideo]
	);
	assert_eq!(live.state(), LiveState::Ending);
	assert!(live.transition(Drained).is_empty());
	assert_eq!(live.state(), LiveState::Off);
}

#[test]
fn recording_survives_live_and_rolls_off_air_until_the_writer_finishes() {
	let mut live = LiveController::new(true);
	assert_eq!(live.transition(StartRecording), [OpenVideo]);
	assert_eq!(live.state(), LiveState::Off);
	assert!(!live.can_resize());
	assert!(live.transition(VideoOpened).is_empty());
	assert_eq!(live.transition(GoLive), [DialRelay, SyncOutputs]);
	assert!(live.transition(outputs(false, false, false)).is_empty());
	assert!(live.transition(RelayConnected).is_empty());
	assert_eq!(live.state(), LiveState::Live);
	assert!(!live.can_resize());
	assert_eq!(
		live.transition(EndStream),
		[StopOutputs, FlushVideo, CloseRelay, ResetAllocator]
	);
	assert!(live.transition(Ended).is_empty());
	assert!(live.can_resize());
	assert_eq!(live.transition(CanvasChanged), [StopVideo, OpenVideo]);
	assert!(!live.can_resize());
	assert!(live.transition(VideoOpened).is_empty());
	assert_eq!(live.transition(StopRecording), [StopRecorder]);
	assert_eq!(live.transition(RecordingFinished), [StopVideo]);
	assert_eq!(live.state(), LiveState::Off);
}

#[test]
fn direct_pushes_and_local_viewers_do_not_share_the_program_encoder() {
	let mut live = start(false, true);
	assert_eq!(live.transition(DemandChanged(true)), [OpenVideo]);
	assert!(live.transition(VideoFailed("gone".into())).is_empty());
	assert!(live.transition(DemandChanged(true)).is_empty());
	assert!(live.transition(DemandChanged(false)).is_empty());
	assert_eq!(live.transition(DemandChanged(true)), [OpenVideo]);
	assert!(live.transition(VideoOpened).is_empty());
	assert_eq!(live.render_error(), None);
	assert_eq!(live.transition(DemandChanged(false)), [StopVideo]);
	assert_eq!(live.state(), LiveState::Live);
}

#[test]
fn canvas_change_restarts_a_preview_encoder_while_opening() {
	let mut live = LiveController::new(false);
	assert_eq!(live.transition(DemandChanged(true)), [OpenVideo]);
	assert!(live.can_resize());
	assert_eq!(live.transition(CanvasChanged), [OpenVideo]);
	assert!(live.can_resize());
	assert!(live.transition(VideoOpened).is_empty());
}

/// Explore the finite controller graph to a fixed point. Error text does not
/// affect transitions, so a single representative string per failure suffices.
#[test]
fn every_reachable_transition_respects_resource_ownership() {
	let mut queue = VecDeque::from([LiveController::new(false), LiveController::new(true)]);
	let mut seen = HashSet::new();
	while let Some(before) = queue.pop_front() {
		if !seen.insert(before.clone()) {
			continue;
		}
		for input in [
			GoLive,
			EndStream,
			Ended,
			StartRecording,
			StopRecording,
			RecordingFinished,
			RelayConnected,
			RelayDisconnected,
			RelayClosed,
			RelayFailed("dial".into()),
			VideoOpened,
			VideoFailed("video".into()),
			AudioFailed("audio".into()),
			DemandChanged(false),
			DemandChanged(true),
			DestinationsEdited,
			outputs(false, false, false),
			outputs(true, true, true),
			CanvasChanged,
			Shutdown,
			Drained,
		] {
			let mut after = before.clone();
			let actions = after.transition(input.clone());
			if before.shutting_down() {
				assert!(actions.is_empty());
				assert!(after.shutting_down());
			}
			if actions.contains(&OpenVideo) {
				assert!(
					actions.contains(&StopVideo)
						|| !matches!(before.video, Video::Open | Video::Opening)
						|| matches!(input, CanvasChanged)
				);
				assert_eq!(after.video, Video::Opening);
				assert!(after.audio_error.is_none());
			}
			if actions.contains(&StopVideo) {
				assert!(
					before.video == Video::Open || (before.video == Video::Opening && matches!(input, VideoOpened))
				);
			}
			if actions.contains(&AbortRelay) || actions.contains(&CloseRelay) {
				assert!(matches!(before.session, Session::Connected | Session::Disconnected));
				assert!(actions.contains(&ResetAllocator));
			}
			if actions.contains(&CancelRelayDial) {
				assert_eq!(before.session, Session::Dialing);
			}
			if actions.contains(&RetryRelay) {
				assert!(before.sending && before.relay_configured);
			}
			if after.state() == LiveState::Live {
				assert!(after.sending || after.video == Video::Open);
			}
			if after.audio_error.is_some() {
				assert!(!after.recording && !after.sending && after.video != Video::Open);
			}
			queue.push_back(after);
		}
	}
}
