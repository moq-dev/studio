use super::*;

/// Each pane as macOS names it, which opens System Settings nowhere useful if
/// misspelled.
#[test]
fn each_permission_opens_its_own_pane() {
	let pane = |name| format!("x-apple.systempreferences:com.apple.preference.security?Privacy_{name}");
	assert_eq!(Privacy::Screen.pane(), pane("ScreenCapture"));
	assert_eq!(Privacy::Camera.pane(), pane("Camera"));
	assert_eq!(Privacy::Microphone.pane(), pane("Microphone"));
}

/// Only Screen Recording is asked for from here, once; a refusal of any of
/// them is undone in System Settings, and Screen Recording's only takes
/// effect in a studio opened again.
#[test]
fn a_refusal_leads_to_system_settings() {
	assert_eq!(Privacy::Screen.remedy(false).0, "Allow Screen Recording");
	for privacy in [Privacy::Screen, Privacy::Camera, Privacy::Microphone] {
		let (button, why) = privacy.remedy(true);
		assert_eq!(button, "Open System Settings", "{privacy:?}");
		assert_eq!(why.contains("quit and reopen"), privacy == Privacy::Screen, "{why}");
	}
	assert_eq!(Privacy::Camera.remedy(false), Privacy::Camera.remedy(true));
}

/// Without Screen Recording, displays and windows fail without being listed,
/// which would have macOS ask for it.
#[cfg(all(target_os = "macos", feature = "capture"))]
#[tokio::test]
async fn a_withheld_screen_is_never_listed() {
	let (displays, windows) = screens(&[Privacy::Screen]).await;
	assert_eq!(displays.unwrap_err().message, "macOS has not allowed Screen Recording");
	assert_eq!(windows.unwrap_err().message, "macOS has not allowed Screen Recording");
}

#[cfg(not(feature = "capture"))]
#[tokio::test]
async fn missing_capture_explains_what_is_unavailable() {
	let listing = list().await;
	assert!(listing.system_audio.is_none());
	for picks in [listing.cameras, listing.displays, listing.windows, listing.microphones] {
		let err = picks.unwrap_err();
		assert!(!err.retryable);
		assert!(
			err.message.contains("capture") && !err.message.contains("feature"),
			"{err:?}"
		);
	}
	let why = crate::mix::speakers().await.unwrap_err();
	assert!(!why.contains("feature"), "{why}");
}

/// System audio is offered wherever the build can capture it, and on Linux
/// only with PipeWire, which `pipewire` turns on nowhere else.
#[test]
fn system_audio_is_offered_where_it_can_be_captured() {
	for pipewire in [false, true] {
		assert!(system_audio("macos", pipewire));
		assert!(system_audio("windows", pipewire));
		assert_eq!(system_audio("linux", pipewire), pipewire);
		assert!(!system_audio("freebsd", pipewire));
	}
}

#[test]
fn a_microphone_failure_keeps_the_retry_and_system_audio() {
	let mut listing = Listing {
		cameras: Ok(vec![]),
		displays: Ok(vec![]),
		windows: Ok(vec![]),
		microphones: Err(Error::retryable("microphones unavailable")),
		system_audio: Some(system_pick()),
		blocked: vec![],
	};
	assert!(listing.audio().map(|pick| &pick.source).eq([&Source::SystemAudio]));
	let error = listing.microphones.as_ref().unwrap_err();
	assert_eq!(error.message, "microphones unavailable");
	assert!(error.retryable);
	listing.system_audio = None;
	assert_eq!(listing.audio().count(), 0);
}

/// The studio hears another program and never its own speakers: it listens to
/// what it captures, on the session's silent sink, and falls quiet once the
/// other program stops, where hearing itself would ring on for good.
#[cfg(all(target_os = "linux", feature = "pipewire"))]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a PipeWire session and a Vulkan device; run by just render-sw"]
async fn system_audio_hears_other_programs_but_not_the_monitor() {
	use std::time::Duration;

	use moq_audio::capture;

	use crate::autosave::Autosave;
	use crate::engine::{Engine, Gpu, Launch};
	use crate::mix;

	const TIMEOUT: Duration = Duration::from_secs(30);

	/// A program playing a tone, killed on drop.
	struct Player(rustix::process::Pid);

	impl Player {
		/// Play `tone`, unlinked to any sink, from a shell that has exited, so
		/// the player is no descendant of ours, whose sound is left out.
		fn start(tone: &std::path::Path) -> Self {
			const PLAY: &str = "pw-cat --playback --raw --format f32 --rate 48000 --channels 2 --target 0 \"$1\" \
			                    >/dev/null 2>&1 & echo $!";
			let shell = std::process::Command::new("sh")
				.args(["-c", PLAY, "sh"])
				.arg(tone)
				.output()
				.expect("a shell");
			let pid = String::from_utf8(shell.stdout).unwrap().trim().parse().expect("a pid");
			Self(rustix::process::Pid::from_raw(pid).expect("a pid"))
		}
	}

	impl Drop for Player {
		fn drop(&mut self) {
			let _ = rustix::process::kill_process(self.0, rustix::process::Signal::KILL);
		}
	}

	fn peak(samples: &[f32]) -> f32 {
		samples.iter().fold(0.0, |peak, sample| peak.max(sample.abs()))
	}

	let listing = list().await;
	assert!(listing.audio().any(|pick| pick.source == Source::SystemAudio));

	let dir = tempfile::tempdir().unwrap();
	let tone = dir.path().join("tone.raw");
	// Longer than a test may run.
	let samples = (0..48_000 * 60).flat_map(|frame| {
		let sample = (std::f32::consts::TAU * 440.0 * frame as f32 / 48_000.0).sin() * 0.25;
		[sample, sample]
	});
	std::fs::write(&tone, samples.flat_map(f32::to_le_bytes).collect::<Vec<_>>()).unwrap();
	let player = Player::start(&tone);

	let mut collection = moq_scene::Collection::new();
	collection.sources.insert("music".into(), Source::SystemAudio);
	collection.audio_scenes[0].sounds.insert("music".into());
	let scene = collection.audio_scenes[0].name.clone();
	let launch = Launch {
		gpu: Gpu::new(Gpu::BACKENDS).await.expect("a GPU"),
		recordings: dir.path().to_path_buf(),
		sessions: Default::default(),
		windowed: false,
	};
	let (autosave, _) = Autosave::open(dir.path().join("show.toml")).unwrap();
	let engine = Engine::start(launch, autosave, collection)
		.await
		.expect("the studio starts");

	let speakers = mix::speakers().await.expect("audio outputs");
	let speaker = speakers
		.iter()
		.find(|speaker| speaker.name.starts_with("Silent test sink"))
		.unwrap_or_else(|| panic!("the session has no silent sink: {speakers:?}"));
	let mut heard = {
		let mut state = engine.state.lock().unwrap();
		let listen = mix::Listen {
			scene: &scene,
			speaker: Some(&speaker.id),
		};
		engine
			.listen(&mut state, &tokio::runtime::Handle::current(), Some(listen))
			.expect("the monitor starts");
		state.sources.mix(&scene).expect("the mix").reader()
	};
	let mut next = async || {
		kio::wait(|waiter| heard.poll_read(waiter))
			.await
			.expect("the mix ended")
	};
	kio::clock::timeout(TIMEOUT, async { while peak(&next().await.data) < 0.1 {} })
		.await
		.expect("the studio hears the other program");

	// What this process itself plays, so what follows is not for want of it.
	let mut own = capture::Config::default();
	let exe = std::env::current_exe().unwrap();
	own.source = capture::Source::App(exe.to_str().unwrap().into());
	kio::clock::timeout(TIMEOUT, async {
		let own = capture::Producer::open(own).await.expect("our own sound");
		let mut played = own.consume();
		tokio::select! {
			result = own.run() => panic!("our own sound stopped: {result:?}"),
			() = async { while peak(&played.read().await.expect("our own sound").data) < 0.1 {} } => {}
		}
	})
	.await
	.expect("the monitor plays what the studio hears");

	drop(player);
	kio::clock::timeout(TIMEOUT, async {
		// Half a second, longer than sound takes from the speakers back in.
		let mut quiet = 0;
		while quiet < 50 {
			quiet = if peak(&next().await.data) < 0.01 { quiet + 1 } else { 0 };
		}
	})
	.await
	.expect("the studio hears itself once the other program stops");
	let status = engine.state.lock().unwrap().sources.get("music").unwrap().status();
	assert_eq!(status, moq_scene::source::Status::Live, "still listening");
	assert_eq!(engine.listening(), Some((scene, None)), "still playing");
	crate::engine::tests::shutdown_engine(engine).await;
}

#[cfg(all(target_os = "macos", feature = "capture"))]
#[test]
fn blocked_includes_restrictions_but_not_an_unanswered_prompt() {
	use objc2_av_foundation::AVAuthorizationStatus as Status;
	assert!(withheld(Status::Restricted));
	assert!(withheld(Status::Denied));
	assert!(!withheld(Status::NotDetermined));
	assert!(!withheld(Status::Authorized));
}
