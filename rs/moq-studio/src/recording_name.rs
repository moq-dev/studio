//! Stable, filesystem-safe names for local recordings.

use std::borrow::Cow;

use kio::clock::Wall;

pub const MAX_NAME: usize = 255;
/// Kept only so old files and sidecars remain discoverable. New recordings do
/// not create or remove this sidecar.
pub const UNFINISHED: &str = ".unfinished";
const MP4: &str = ".mp4";
const STAMP: &str = "2026-11-03T12-00-00Z";
const SHOW_BYTES: usize = MAX_NAME - 1 - STAMP.len() - MP4.len() - 12;

/// UTC without colons, which Windows refuses in filenames.
pub fn stamp(at: Wall) -> String {
	humantime::format_rfc3339_seconds(at.into())
		.to_string()
		.replace(':', "-")
}

/// The sanitized show name used as a recording filename prefix.
pub struct Show<'a> {
	name: &'a str,
	prefix: Cow<'a, str>,
}

impl<'a> Show<'a> {
	pub fn new(name: &'a str) -> Self {
		let safe = |c: char| !c.is_control() && !r#"\/:*?"<>|[]~"#.contains(c);
		let readable: String = name.chars().map(|c| if safe(c) { c } else { '_' }).collect();
		let prefix = if readable.len() <= SHOW_BYTES {
			Cow::Owned(readable)
		} else {
			Cow::Owned(label(&readable, name, SHOW_BYTES))
		};
		Self { name, prefix }
	}

	/// The first recording is `<show>-<timestamp>.mp4`; later starts in the
	/// same second use `-2`, `-3`, and so on.
	pub fn file(&self, stamp: &str, number: u32) -> String {
		match number {
			1 => format!("{}-{stamp}{MP4}", self.prefix),
			number => format!("{}-{stamp}-{number}{MP4}", self.prefix),
		}
	}

	/// Whether `name` is a recording of this show. Old names are accepted so
	/// show discovery leaves existing files in place.
	pub fn parse(&self, name: &str) -> Option<File> {
		let stem = name.strip_suffix(MP4)?;
		if let Some(tail) = stem
			.strip_prefix(self.prefix.as_ref())
			.and_then(|tail| tail.strip_prefix('-'))
		{
			let (stamp, segment) = split_segment(tail)?;
			return valid_stamp(stamp).then(|| File::Recording {
				stamp: stamp.to_string(),
				segment,
			});
		}

		// Files written before the single-program naming scheme remain files of
		// this show. This branch is intentionally read-only compatibility.
		let tail = stem.strip_prefix(self.name)?.strip_prefix(' ')?;
		let (stamp, segment) = split_legacy_segment(tail)?;
		valid_stamp(stamp).then(|| File::Recording {
			stamp: stamp.to_string(),
			segment,
		})
	}
}

#[derive(Debug, PartialEq)]
pub enum File {
	Recording { stamp: String, segment: u32 },
}

fn split_segment(tail: &str) -> Option<(&str, u32)> {
	if let Some((stamp, number)) = tail.rsplit_once('-')
		&& let Some(number) = positive(number)
	{
		Some((stamp, number))
	} else {
		Some((tail, 1))
	}
}

fn split_legacy_segment(tail: &str) -> Option<(&str, u32)> {
	if let Some((stamp, number)) = tail.rsplit_once(" (")
		&& let Some(number) = number.strip_suffix(')').and_then(positive)
	{
		Some((stamp, number))
	} else {
		Some((tail, 1))
	}
}

fn positive(number: &str) -> Option<u32> {
	number.bytes().all(|byte| byte.is_ascii_digit()).then_some(())?;
	number.parse().ok().filter(|number| *number > 0)
}

fn valid_stamp(stamp: &str) -> bool {
	stamp.len() == STAMP.len()
		&& stamp.bytes().zip(STAMP.bytes()).all(|(byte, shape)| {
			if shape.is_ascii_digit() {
				byte.is_ascii_digit()
			} else {
				byte == shape
			}
		})
}

/// Keep the readable prefix while adding a stable digest of the full name.
fn label(safe: &str, original: &str, bytes: usize) -> String {
	let hash = original.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
		(hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
	});
	let suffix = format!("~{hash:016x}");
	let end = bytes.saturating_sub(suffix.len());
	format!("{}{}", &safe[..safe.floor_char_boundary(end)], suffix)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn names_are_safe_and_numbered() {
		let show = Show::new(r#"a/b:*?"<>|[]~"#);
		assert_eq!(show.file(STAMP, 1), "a_b__________-2026-11-03T12-00-00Z.mp4");
		assert_eq!(show.file(STAMP, 2), "a_b__________-2026-11-03T12-00-00Z-2.mp4");
		assert_eq!(
			show.parse(&show.file(STAMP, 2)),
			Some(File::Recording {
				stamp: STAMP.into(),
				segment: 2,
			})
		);
	}

	#[test]
	fn old_names_stay_discoverable() {
		assert!(Show::new("show").parse("show 2026-11-03T12-00-00Z.mp4").is_some());
		assert!(Show::new("show").parse("show 2026-11-03T12-00-00Z (2).mp4").is_some());
	}

	#[test]
	fn long_names_fit() {
		let name = "界".repeat(400);
		let show = Show::new(&name);
		assert!(show.file(STAMP, u32::MAX).len() <= MAX_NAME);
	}
}
