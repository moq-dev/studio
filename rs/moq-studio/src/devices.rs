//! The capture devices this machine has, for Add, the palette, and the quick start.

use moq_scene::Source;

/// A device the user can add as a source.
#[derive(Clone, Debug)]
pub struct Pick {
	pub name: String,
	pub source: Source,
	/// Its picture's size, where the listing knows it, as it does a
	/// display's or a window's, so Add places it at its shape.
	pub size: Option<[u32; 2]>,
}

/// One listing of every kind of device, each of which can fail on its own.
pub struct Listing {
	pub cameras: Result<Vec<Pick>, String>,
	pub displays: Result<Vec<Pick>, String>,
	pub windows: Result<Vec<Pick>, String>,
	/// Microphones and other inputs, plus system audio where it can be captured.
	pub audio: Result<Vec<Pick>, String>,
}

/// List every kind of device, logging what each listing found.
pub async fn list() -> Listing {
	fn found(devices: &Result<Vec<Pick>, String>) -> Result<usize, &str> {
		devices.as_ref().map(Vec::len).map_err(String::as_str)
	}

	let listing = find().await;
	tracing::info!(
		cameras = ?found(&listing.cameras),
		displays = ?found(&listing.displays),
		windows = ?found(&listing.windows),
		audio = ?found(&listing.audio),
		"listed devices"
	);
	listing
}

#[cfg(feature = "capture")]
async fn find() -> Listing {
	fn picks<T>(result: Result<Vec<T>, impl std::fmt::Display>, pick: impl Fn(T) -> Pick) -> Result<Vec<Pick>, String> {
		result
			.map(|devices| devices.into_iter().map(pick).collect())
			.map_err(|err| err.to_string())
	}

	let cameras = moq_video::capture::cameras().await;
	// Never the program's virtual camera, which the camera extension lists
	// even while it is off, and which Add or the quick start would feed what it shows
	// back into. Every other one of the studio's is listed only while on,
	// when Add leaves it out.
	#[cfg(target_os = "macos")]
	let cameras = cameras.map(|cameras| {
		cameras
			.into_iter()
			.filter(|camera| camera.id != moq_studio_camera::PROGRAM)
			.collect::<Vec<_>>()
	});
	let cameras = picks(cameras, |camera| Pick {
		name: camera.name,
		source: Source::Camera { id: Some(camera.id) },
		size: None,
	});
	// Where the system's picker is the only way, it is the only choice, never
	// beside a list this desktop cannot capture.
	let (displays, windows) = match system_picker() {
		true => (
			Ok(vec![picker(Source::PickedDisplay)]),
			Ok(vec![picker(Source::PickedWindow)]),
		),
		false => match moq_video::capture::desktop().await {
			Ok(desktop) => {
				let apps = &desktop.apps;
				let displays = desktop.displays.iter().map(|display| Pick {
					name: display.name.clone(),
					source: Source::Display {
						id: Some(display.id.clone()),
					},
					size: Some([display.width, display.height]),
				});
				// A minimized window has no picture to capture until it is restored.
				let windows = desktop.windows.iter().filter(|window| !window.minimized).map(|window| {
					let app = apps
						.iter()
						.find(|app| app.id == window.app)
						.map_or(window.app.as_str(), |app| app.name.as_str());
					Pick {
						name: format!("{} ({app})", window.title),
						source: Source::Window { id: window.id.clone() },
						size: Some([window.width, window.height]),
					}
				});
				(Ok(displays.collect()), Ok(windows.collect()))
			}
			// One listing serves both, so both report why it failed.
			Err(err) => (Err(err.to_string()), Err(err.to_string())),
		},
	};
	let mut audio = picks(moq_audio::capture::devices().await, |device| Pick {
		name: format!("{} ({})", device.name, device.host),
		source: Source::Microphone { id: Some(device.id) },
		size: None,
	});
	if cfg!(target_os = "macos")
		&& let Ok(audio) = &mut audio
	{
		audio.push(Pick {
			name: "System audio".into(),
			source: Source::SystemAudio,
			size: None,
		});
	}

	Listing {
		cameras,
		displays,
		windows,
		audio,
	}
}

/// Whether screens and windows are captured only through the system's
/// picker here: on a Wayland desktop, whose screens X11 cannot capture.
/// Decided from what the desktop offers, never by trying one.
pub fn system_picker() -> bool {
	cfg!(all(target_os = "linux", feature = "pipewire")) && std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// The system's picker for `source`, [`Source::PickedDisplay`] or
/// [`Source::PickedWindow`], named for what it shows.
pub fn picker(source: Source) -> Pick {
	let name = match source {
		Source::PickedWindow => "Window",
		_ => "Screen",
	};
	Pick {
		name: name.into(),
		source,
		size: None,
	}
}

#[cfg(not(feature = "capture"))]
async fn find() -> Listing {
	let unsupported = || Err("this build cannot capture; rebuild with `--features capture`".to_string());
	Listing {
		cameras: unsupported(),
		displays: unsupported(),
		windows: unsupported(),
		audio: unsupported(),
	}
}
