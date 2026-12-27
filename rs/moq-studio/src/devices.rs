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

/// Why a device listing failed, and whether asking the host again can fix it.
#[derive(Debug)]
pub struct Error {
	pub message: String,
	pub retryable: bool,
}

impl Error {
	pub fn retryable(message: impl Into<String>) -> Self {
		Self {
			message: message.into(),
			retryable: true,
		}
	}
}

pub type Picks = Result<Vec<Pick>, Error>;

/// A permission macOS asks the user for before it lets an app capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Privacy {
	/// Screen Recording, which displays, windows, and system audio need.
	Screen,
	Camera,
	Microphone,
}

impl Privacy {
	/// Its pane in System Settings, as `open` takes it.
	pub fn pane(self) -> String {
		let pane = match self {
			Self::Screen => "ScreenCapture",
			Self::Camera => "Camera",
			Self::Microphone => "Microphone",
		};
		format!("x-apple.systempreferences:com.apple.preference.security?Privacy_{pane}")
	}

	/// The button that gets it back while macOS withholds it, and why it is
	/// needed. macOS never says whether Screen Recording was refused or never
	/// asked for, so System Settings is offered once it was `asked` for here.
	pub fn remedy(self, asked: bool) -> (&'static str, &'static str) {
		const SETTINGS: &str = "Open System Settings";
		match self {
			Self::Screen if !asked => (
				"Allow Screen Recording",
				"macOS asks for Screen Recording before Studio can show a screen or a window, or hear system audio.",
			),
			Self::Screen => (
				SETTINGS,
				"Allow kixel.live Studio under Screen & System Audio Recording in System Settings, then quit and \
				 reopen it.",
			),
			Self::Camera => (
				SETTINGS,
				"macOS is blocking the camera. Allow kixel.live Studio under Camera in System Settings.",
			),
			Self::Microphone => (
				SETTINGS,
				"macOS is blocking the microphone. Allow kixel.live Studio under Microphone in System Settings.",
			),
		}
	}
}

/// One listing of every kind of device, each of which can fail on its own.
pub struct Listing {
	pub cameras: Picks,
	pub displays: Picks,
	pub windows: Picks,
	/// Microphones and other inputs, plus system audio where it can be captured.
	pub audio: Picks,
	/// What macOS withholds: a camera or microphone the user refused, listed
	/// all the same, and Screen Recording until it is allowed, without which
	/// displays and windows are not listed.
	pub blocked: Vec<Privacy>,
}

/// List every kind of device, logging what each listing found.
pub async fn list() -> Listing {
	fn found(devices: &Picks) -> Result<usize, &str> {
		devices.as_ref().map(Vec::len).map_err(|error| error.message.as_str())
	}

	let listing = find().await;
	tracing::info!(
		cameras = ?found(&listing.cameras),
		displays = ?found(&listing.displays),
		windows = ?found(&listing.windows),
		audio = ?found(&listing.audio),
		blocked = ?listing.blocked,
		"listed devices"
	);
	listing
}

/// Have macOS ask for Screen Recording, which it does only the first time,
/// and only when the user asked to capture a screen.
pub fn ask_for_screen() {
	#[cfg(all(target_os = "macos", feature = "capture"))]
	objc2_core_graphics::CGRequestScreenCaptureAccess();
}

/// What macOS withholds, read without having it ask.
#[cfg(all(target_os = "macos", feature = "capture"))]
pub fn blocked() -> Vec<Privacy> {
	use objc2_av_foundation::{AVCaptureDevice, AVMediaType, AVMediaTypeAudio, AVMediaTypeVideo};

	let refused = |media: Option<&AVMediaType>| {
		// SAFETY: the two media types this method takes are all it is given.
		media.is_some_and(|media| unsafe { withheld(AVCaptureDevice::authorizationStatusForMediaType(media)) })
	};
	// SAFETY: constants of the framework, set before any code runs.
	let (video, audio) = unsafe { (AVMediaTypeVideo, AVMediaTypeAudio) };
	let mut blocked = Vec::new();
	if !objc2_core_graphics::CGPreflightScreenCaptureAccess() {
		blocked.push(Privacy::Screen);
	}
	if refused(video) {
		blocked.push(Privacy::Camera);
	}
	if refused(audio) {
		blocked.push(Privacy::Microphone);
	}
	blocked
}

#[cfg(all(target_os = "macos", feature = "capture"))]
fn withheld(status: objc2_av_foundation::AVAuthorizationStatus) -> bool {
	use objc2_av_foundation::AVAuthorizationStatus;
	matches!(
		status,
		AVAuthorizationStatus::Denied | AVAuthorizationStatus::Restricted
	)
}

/// Elsewhere nothing is withheld that a listing can tell.
#[cfg(not(all(target_os = "macos", feature = "capture")))]
pub fn blocked() -> Vec<Privacy> {
	Vec::new()
}

#[cfg(feature = "capture")]
fn picks<T>(result: Result<Vec<T>, impl std::fmt::Display>, pick: impl Fn(T) -> Pick) -> Picks {
	result
		.map(|devices| devices.into_iter().map(pick).collect())
		.map_err(|err| Error::retryable(err.to_string()))
}

/// The displays, then the windows, unless `blocked` withholds them.
#[cfg(feature = "capture")]
async fn screens(blocked: &[Privacy]) -> (Picks, Picks) {
	// Where the system's picker is the only way, it is the only choice, never
	// beside a list this desktop cannot capture.
	if system_picker() {
		return (
			Ok(vec![picker(Source::PickedDisplay)]),
			Ok(vec![picker(Source::PickedWindow)]),
		);
	}
	// Listing them would itself have macOS ask, out of nowhere.
	if blocked.contains(&Privacy::Screen) {
		let blocked = || Err(Error::retryable("macOS has not allowed Screen Recording"));
		return (blocked(), blocked());
	}
	(
		picks(moq_video::capture::displays().await, |display| Pick {
			name: display.name,
			source: Source::Display { id: Some(display.id) },
			size: Some([display.width, display.height]),
		}),
		picks(moq_video::capture::windows().await, |window| Pick {
			name: format!("{} ({})", window.title, window.app),
			source: Source::Window { id: window.id },
			size: Some([window.width, window.height]),
		}),
	)
}

#[cfg(feature = "capture")]
async fn find() -> Listing {
	let blocked = blocked();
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
	let (displays, windows) = screens(&blocked).await;
	let microphones = picks(moq_audio::capture::devices().await, |device| Pick {
		name: format!("{} ({})", device.name, device.host),
		source: Source::Microphone { id: Some(device.id) },
		size: None,
	});
	let audio = with_system_audio(
		microphones,
		system_audio(std::env::consts::OS, cfg!(feature = "pipewire")),
	);

	Listing {
		cameras,
		displays,
		windows,
		audio,
		blocked,
	}
}

/// Include system audio even when microphone enumeration failed. The
/// backends are independent, so one unavailable input must not hide the other.
#[cfg(any(test, feature = "capture"))]
fn with_system_audio(mut audio: Picks, offered: bool) -> Picks {
	if !offered {
		return audio;
	}
	let system = Pick {
		name: "System audio".into(),
		source: Source::SystemAudio,
		size: None,
	};
	match &mut audio {
		Ok(audio) => audio.push(system),
		Err(error) => {
			tracing::warn!(error = %error.message, "microphone enumeration failed");
			audio = Ok(vec![system]);
		}
	}
	audio
}

/// Whether a build for `os` can capture the system's sound: on Linux only
/// with `pipewire`. Decided from the build alone, so a Linux desktop that does
/// not run PipeWire is offered it too, and the source says what is missing.
#[cfg(any(test, feature = "capture"))]
fn system_audio(os: &str, pipewire: bool) -> bool {
	match os {
		"macos" | "windows" => true,
		"linux" => pipewire,
		_ => false,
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
	let unsupported = || {
		Err(Error {
			message: "This installation cannot capture cameras, screens, windows, or microphones.".into(),
			retryable: false,
		})
	};
	Listing {
		cameras: unsupported(),
		displays: unsupported(),
		windows: unsupported(),
		audio: unsupported(),
		blocked: blocked(),
	}
}

#[cfg(test)]
mod test;
