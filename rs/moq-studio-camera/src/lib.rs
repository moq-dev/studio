//! What the studio and its macOS camera extension agree on.
//!
//! The extension (this crate's binary) is a CoreMediaIO Camera Extension the
//! app bundle carries. Its program camera has a source stream for apps and
//! a sink stream that only the studio may feed.
//! The extension passes each picture the studio puts on the sink to the source.
//!
//! The studio talks to the extension through two custom properties on a
//! camera, the only channel CoreMediaIO offers a sandboxed extension:
//! [`CONFIG`] sets the picture size and frame rate. [`READING`] says whether an
//! app reads the camera, so the studio copies pictures only then.

use std::fmt;
use std::str::FromStr;

/// The app's bundle identifier, the only client allowed to feed a camera.
pub const APP: &str = "live.kixel.studio";

/// The team that signs the app and the extension, which names the extension's
/// Mach service and app group (`packaging/macos/Camera.plist` and
/// `camera.entitlements.plist`).
pub const TEAM: &str = "D7D5SDDB5Z";

/// The extension's bundle identifier, which the app asks the system to
/// activate.
pub const EXTENSION: &str = "live.kixel.studio.camera";

/// The name apps list for the program camera.
pub const NAME: &str = "kixel.live Studio";

/// The program camera's device id, fixed so apps remember it across launches
/// and updates.
pub const PROGRAM: &str = "6B1D0F4E-3C52-4E8B-9A57-2D0C1F6E8A10";

/// The custom property holding a camera's [`Config`] as text.
pub const CONFIG: Property = Property(*b"kcfg");

/// The custom property saying whether an app reads the camera: `1` or `0`.
pub const READING: Property = Property(*b"krdg");

/// A custom CoreMediaIO property, named by its four-character selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Property(pub [u8; 4]);

impl Property {
	/// The selector the studio addresses it by through the CoreMediaIO
	/// hardware API.
	pub fn selector(self) -> u32 {
		u32::from_be_bytes(self.0)
	}

	/// The name the extension declares it by: a global property of the
	/// object it is on, as CoreMediaIO spells custom properties.
	pub fn name(self) -> String {
		format!("4cc_{}_glob_0000", String::from_utf8_lossy(&self.0))
	}
}

/// The largest picture a camera shows on either side: 8K.
const MAX_SIZE: u32 = 8192;

/// The highest frame rate a camera shows.
const MAX_FRAMERATE: u32 = 240;

/// The program's picture size and frame rate, written as `1920x1080@30`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
	pub width: u32,
	pub height: u32,
	pub framerate: u32,
}

impl Config {
	/// The program at 1080p30, what its camera shows before the studio asks
	/// for anything else.
	pub fn program() -> Self {
		Self {
			width: 1920,
			height: 1080,
			framerate: 30,
		}
	}
}

impl fmt::Display for Config {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{}x{}@{}", self.width, self.height, self.framerate)
	}
}

/// Why a [`Config`]'s text was refused.
#[derive(Debug, PartialEq, Eq)]
pub struct Invalid(String);

impl fmt::Display for Invalid {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "invalid camera config {:?}", self.0)
	}
}

impl std::error::Error for Invalid {}

impl FromStr for Config {
	type Err = Invalid;

	/// Parses what [`Display`](fmt::Display) writes. Any app can write the
	/// property, so this refuses anything the studio would not ask for.
	fn from_str(text: &str) -> Result<Self, Self::Err> {
		let invalid = || Invalid(text.chars().take(64).collect());
		let (size, framerate) = text.split_once('@').ok_or_else(invalid)?;
		let (width, height) = size.split_once('x').ok_or_else(invalid)?;
		let number = |text: &str, max: u32| {
			// `parse` takes a leading `+`, which `Display` never writes.
			text.bytes()
				.all(|byte| byte.is_ascii_digit())
				.then(|| text.parse::<u32>().ok())
				.flatten()
				.filter(|&value| (1..=max).contains(&value))
				.ok_or_else(invalid)
		};
		Ok(Self {
			width: number(width, MAX_SIZE)?,
			height: number(height, MAX_SIZE)?,
			framerate: number(framerate, MAX_FRAMERATE)?,
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn configs_round_trip() {
		for text in ["1920x1080@30", "1280x720@60", "1x1@1"] {
			let config: Config = text.parse().unwrap();
			assert_eq!(config.to_string(), text);
		}
		let config: Config = "640x480@25".parse().unwrap();
		assert_eq!(
			config,
			Config {
				width: 640,
				height: 480,
				framerate: 25,
			}
		);
	}

	#[test]
	fn refuses_what_the_studio_never_asks_for() {
		for text in [
			"",
			"1920x1080",
			"1920@30",
			"0x1080@30",
			"1920x0@30",
			"1920x1080@0",
			"8193x1080@30",
			"1920x1080@241",
			"+1920x1080@30",
			"1920x1080@30 ",
			"1920x1080@30 Main",
			"99999999999999999999x1080@30",
		] {
			assert!(text.parse::<Config>().is_err(), "{text:?}");
		}
	}

	#[test]
	fn the_bundle_names_the_same_team() {
		let service = format!("<string>{TEAM}.{EXTENSION}</string>");
		for file in ["Camera.plist", "camera.entitlements.plist"] {
			let path = format!("{}/../../packaging/macos/{file}", env!("CARGO_MANIFEST_DIR"));
			let plist = std::fs::read_to_string(&path).unwrap();
			assert!(plist.contains(&service), "{file} does not name {service}");
		}
	}

	#[test]
	fn names_properties_as_coremediaio_does() {
		assert_eq!(CONFIG.name(), "4cc_kcfg_glob_0000");
		assert_eq!(CONFIG.selector(), 0x6b636667);
		assert_eq!(READING.name(), "4cc_krdg_glob_0000");
	}
}
