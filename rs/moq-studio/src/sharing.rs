//! How a destination takes the program, and which destinations share an
//! encoder because they take it alike.
//!
//! Hardware caps how many encoders run at once, and each one more costs GPU
//! time, so two destinations with the same [`Encode`] are sent the same
//! encoder's stream. [`Sharing`] finds it by those settings alone, whatever
//! else is encoding.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::Duration;

use moq_scene::Format;

/// How the program video is encoded. Destinations with the same picture and
/// settings share a video encoder even when they take different audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Encode {
	/// Which of the show's pictures it is: the program's, or the portrait one,
	/// which is the program's on a canvas taller than wide.
	pub format: Format,
	pub codec: Codec,
	/// The short side in pixels, as a broadcaster names a size: 1080 is
	/// 1920x1080, or 1080x1920 in portrait.
	pub lines: u32,
	/// Frames per second, at most: a canvas drawn slower sends its own rate.
	pub framerate: u32,
	/// Kilobits of video per second.
	pub bitrate: u32,
	/// How long from one keyframe to the next.
	#[serde(with = "humantime_serde")]
	pub keyframe: Duration,
	/// Hold the bitrate even while the picture is easy to code, rather than
	/// spend less.
	pub constant: bool,
}

/// What the video is compressed as.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
	/// Every destination takes it.
	#[default]
	H264,
	H265,
	Av1,
}

/// The longest keyframe interval a destination can ask for. A server serves a
/// new viewer from the last keyframe, so a longer one only makes them wait.
pub const MAX_KEYFRAME: Duration = Duration::from_secs(10);

impl Default for Encode {
	/// What the widest range of servers takes at full HD.
	fn default() -> Self {
		PRESETS[0].1
	}
}

const fn preset(lines: u32, framerate: u32, bitrate: u32) -> Encode {
	Encode {
		format: Format::Landscape,
		codec: Codec::H264,
		lines,
		framerate,
		bitrate,
		keyframe: Duration::from_secs(2),
		constant: true,
	}
}

/// What audio codec a destination takes. AAC is provided by the platform's
/// encoder on macOS and Windows. Opus is the default and is available on every
/// host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioCodec {
	#[default]
	Opus,
	Aac,
}

impl AudioCodec {
	pub const ALL: [Self; 2] = [Self::Opus, Self::Aac];

	pub fn name(self) -> &'static str {
		match self {
			Self::Opus => "Opus",
			Self::Aac => "AAC",
		}
	}

	/// The pinned moq-audio has only the native AAC backend on macOS and
	/// Windows. Elsewhere it would select software AAC, which Studio excludes.
	pub fn unavailable(self) -> Option<&'static str> {
		(self == Self::Aac && !cfg!(any(target_os = "macos", windows)))
			.then_some("AAC needs the system encoder on macOS or Windows. Choose Opus if your server accepts it")
	}

	pub fn is_opus(&self) -> bool {
		*self == Self::Opus
	}
}

impl From<AudioCodec> for moq_audio::encode::Codec {
	fn from(codec: AudioCodec) -> Self {
		match codec {
			AudioCodec::Opus => Self::Opus,
			AudioCodec::Aac => Self::Aac,
		}
	}
}

/// Settings that meet the limits servers commonly set, by name: a size, a
/// rate, a bitrate cap, a keyframe every two seconds, and a constant bitrate.
/// Every field can be changed from there.
pub const PRESETS: [(&str, Encode); 4] = [
	("1080p60", preset(1080, 60, 6000)),
	("1080p30", preset(1080, 30, 4500)),
	("720p60", preset(720, 60, 4500)),
	("720p30", preset(720, 30, 3000)),
];

impl Encode {
	/// These settings for a canvas drawn `framerate` times a second, which
	/// none sends faster than.
	pub fn at(self, framerate: u32) -> Self {
		Self {
			framerate: self.framerate.min(framerate),
			..self
		}
	}

	/// The picture's size: 16 by 9, or 9 by 16 in portrait.
	pub fn size(&self) -> moq_video::Size {
		// Even, since the encoder subsamples chroma.
		let long = (self.lines * 16 / 9).next_multiple_of(2);
		match self.format {
			Format::Landscape => moq_video::Size::new(long, self.lines),
			Format::Portrait => moq_video::Size::new(self.lines, long),
		}
	}

	/// The most video it sends.
	pub fn rate(&self) -> moq_net::bandwidth::Rate {
		moq_net::bandwidth::Rate::from_kbps(self.bitrate.into())
	}

	/// The preset these settings are, whichever picture they send, if any.
	pub fn preset(&self) -> Option<&'static str> {
		PRESETS
			.iter()
			.find(|(_, preset)| {
				*self
					== Self {
						format: self.format,
						..*preset
					}
			})
			.map(|(name, _)| *name)
	}

	/// Refuse settings no encoder opens with, or no server serves.
	pub fn validate(&self) -> anyhow::Result<()> {
		anyhow::ensure!(
			(144..=2160).contains(&self.lines) && self.lines.is_multiple_of(2),
			"the size is an even number of lines from 144 to 2160, not {}",
			self.lines
		);
		anyhow::ensure!(
			(1..=240).contains(&self.framerate),
			"the frame rate is from 1 to 240, not {}",
			self.framerate
		);
		anyhow::ensure!(
			(100..=100_000).contains(&self.bitrate),
			"the bitrate is from 100 to 100000 kb/s, not {}",
			self.bitrate
		);
		anyhow::ensure!(
			(Duration::from_secs(1)..=MAX_KEYFRAME).contains(&self.keyframe),
			"the keyframe interval is from 1 to {} seconds, not {:?}",
			MAX_KEYFRAME.as_secs(),
			self.keyframe
		);
		Ok(())
	}
}

impl Codec {
	pub const ALL: [Self; 3] = [Self::H264, Self::H265, Self::Av1];

	pub fn name(self) -> &'static str {
		match self {
			Self::H264 => "H.264",
			Self::H265 => "HEVC",
			Self::Av1 => "AV1",
		}
	}
}

impl From<Codec> for moq_video::encode::Codec {
	fn from(codec: Codec) -> Self {
		match codec {
			Codec::H264 => Self::H264,
			Codec::H265 => Self::H265,
			Codec::Av1 => Self::Av1,
		}
	}
}

/// The encoders open now, by the settings each has, with how many
/// destinations take each. One is found by its settings in constant time, and
/// no two have the same.
pub struct Sharing<K, E> {
	encoders: HashMap<K, Shared<E>>,
}

struct Shared<E> {
	encoder: E,
	/// How many destinations take it, at least one.
	users: usize,
}

impl<K, E> Default for Sharing<K, E> {
	fn default() -> Self {
		Self {
			encoders: HashMap::new(),
		}
	}
}

impl<K: Eq + Hash, E> Sharing<K, E> {
	/// The encoder with settings `key`, if one is open.
	pub fn get(&self, key: &K) -> Option<&E> {
		self.encoders.get(key).map(|shared| &shared.encoder)
	}

	/// Take the encoder with settings `key` for one more destination, or
	/// `None` if none is open, for the caller to [`open`](Self::open).
	pub fn join(&mut self, key: &K) -> Option<&E> {
		let shared = self.encoders.get_mut(key)?;
		shared.users += 1;
		Some(&shared.encoder)
	}

	/// Share `encoder`, opened with settings `key` for its first destination.
	///
	/// # Panics
	///
	/// If one with those settings is open, which its destination joins instead.
	pub fn open(&mut self, key: K, encoder: E) {
		let before = self.encoders.insert(key, Shared { encoder, users: 1 });
		assert!(before.is_none(), "two encoders with the same settings");
	}

	/// One destination leaves the encoder with settings `key`: the encoder
	/// back, for the caller to end, once none takes it.
	pub fn leave(&mut self, key: &K) -> Option<E> {
		let shared = self.encoders.get_mut(key)?;
		shared.users -= 1;
		match shared.users {
			0 => self.encoders.remove(key).map(|shared| shared.encoder),
			_ => None,
		}
	}

	/// Each encoder and its settings.
	pub fn iter_mut(&mut self) -> impl Iterator<Item = (&K, &mut E)> {
		self.encoders.iter_mut().map(|(key, shared)| (key, &mut shared.encoder))
	}

	/// Every encoder back, to end, whoever takes it.
	pub fn take(&mut self) -> Vec<E> {
		self.encoders.drain().map(|(_, shared)| shared.encoder).collect()
	}
}

// Named, so the benchmark that includes this file finds it too.
#[cfg(test)]
#[path = "sharing/test.rs"]
mod test;
