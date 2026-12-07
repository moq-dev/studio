//! Filenames shared by recordings, repairs, replay clips, and REVIEW.

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};

use kio::clock::Wall;

pub const MAX_NAME: usize = 255;
pub const UNFINISHED: &str = ".unfinished";
const MP4: &str = ".mp4";
pub(crate) const MARKERS: &str = ".markers.toml";
const REPAIRED: &str = ".repaired";
const STAMP: &str = "2026-11-03T12-00-00Z";
const RUN_BYTES: usize = 32;
const SEGMENT_BYTES: usize = " (4294967295)".len();
const REPAIR_BYTES: usize = " (copy 4294967295)".len() + REPAIRED.len();
const SOURCE_BYTES: usize = 64;
// Allow the longest source, segment and repair names on a 255-byte filesystem.
const SHOW_BYTES: usize =
	MAX_NAME - (1 + STAMP.len() + 3 + RUN_BYTES + 3 + SOURCE_BYTES + SEGMENT_BYTES + REPAIR_BYTES + MP4.len());

/// UTC without colons, which Windows refuses in filenames.
pub fn stamp(at: Wall) -> String {
	humantime::format_rfc3339_seconds(at.into())
		.to_string()
		.replace(':', "-")
}

/// A token for a run that must survive splits, repairs, and same-second starts.
pub fn token() -> u128 {
	static NEXT: AtomicU64 = AtomicU64::new(0);
	// The process's random seed also keeps a deleted first segment from
	// releasing the recording's name for a new process to use.
	(u128::from(kio::clock::seed()) << 64) | u128::from(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The original show name and the filename prefix it writes today.
pub struct Show<'a> {
	name: &'a str,
	prefix: Cow<'a, str>,
}

impl<'a> Show<'a> {
	pub fn new(name: &'a str) -> Self {
		let safe = |c: char| !c.is_control() && !r#"\/:*?"<>|[]~"#.contains(c);
		let prefix = if name.len() <= SHOW_BYTES && name.chars().all(safe) {
			Cow::Borrowed(name)
		} else {
			let readable: String = name.chars().map(|c| if safe(c) { c } else { '_' }).collect();
			Cow::Owned(label(&readable, name, SHOW_BYTES))
		};
		Self { name, prefix }
	}

	/// The identity shared by all the files of one recording.
	pub fn recording(&self, stamp: String, token: u128) -> Id {
		Id {
			show: self.name.to_string(),
			stamp,
			token: Some(token),
		}
	}

	/// The stem shared by the program and sources of one recording.
	pub fn program(&self, stamp: &str, token: u128) -> String {
		format!("{} {stamp} [{token:032x}]", self.prefix)
	}

	/// The file of one studio session's markers, beside the recordings. The
	/// show prefix is cut to fit [`MAX_NAME`] with the stamp and session.
	pub fn markers(&self, stamp: &str, session: u64) -> String {
		format!("{} {stamp}-{session:016x}{MARKERS}", self.prefix)
	}

	/// The final name of this show's numbered replay clip.
	pub fn clip(&self, number: u32) -> String {
		format!("{}-clip-{number}{MP4}", self.prefix)
	}

	/// The recording or clip this show's filename names, including old names.
	pub fn parse(&self, name: &str) -> Option<File> {
		let stem = name.strip_suffix(MP4)?;
		for show in [self.prefix.as_ref(), self.name] {
			if let Some(number) = stem.strip_prefix(show).and_then(|tail| tail.strip_prefix("-clip-"))
				&& let Some(number) = positive(number)
			{
				return Some(File::Clip(number));
			}
		}
		let (original, repaired) = match stem.strip_suffix(REPAIRED) {
			Some(original) => (strip_number(original, " (copy ").0, true),
			None => (stem, false),
		};
		if let Some(file) = structured(original) {
			if file.show != self.prefix {
				return None;
			}
			return Some(File::Recording {
				id: self.recording(file.stamp.to_string(), file.token),
				source: file.source.map(str::to_string),
				segment: file.segment,
				repaired,
			});
		}
		self.legacy(stem)
	}

	fn legacy(&self, stem: &str) -> Option<File> {
		let tail = stem.strip_prefix(self.name)?.strip_prefix(' ')?;
		let (stamp, tail) = tail.split_at_checked(STAMP.len())?;
		if !valid_stamp(stamp) {
			return None;
		}
		// On old repairs a collision number went after ".repaired", while
		// the segment number (if any) was part of the original stem.
		let (unnumbered, _) = strip_number(tail, " (");
		let (tail, repaired) = match unnumbered.strip_suffix(REPAIRED) {
			Some(original) => (original, true),
			None => (tail, false),
		};
		let (source, segment) = strip_number(tail, " (");
		let source = if source.is_empty() {
			None
		} else {
			Some(source.strip_prefix(' ')?.to_string())
		};
		Some(File::Recording {
			id: Id {
				show: self.name.to_string(),
				stamp: stamp.to_string(),
				token: None,
			},
			source,
			segment,
			repaired,
		})
	}
}

/// A recording as REVIEW identifies it, independent of the file opened.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Id {
	show: String,
	stamp: String,
	// Legacy recordings have only a show name and timestamp on disk.
	token: Option<u128>,
}

/// What a filename identifies for a show.
#[derive(Debug, PartialEq)]
pub enum File {
	Recording {
		id: Id,
		source: Option<String>,
		segment: u32,
		repaired: bool,
	},
	Clip(u32),
}

/// The stem of a source's files, with a distinct key even after sanitizing
/// or shortening the source's label.
pub fn source(program: &str, name: &str) -> String {
	let safe: String = name
		.chars()
		.map(|c| {
			if c.is_alphanumeric() || " -_.()".contains(c) {
				c
			} else {
				'_'
			}
		})
		.collect();
	format!("{program} [{}]", label(&safe, name, SOURCE_BYTES))
}

/// The first file has no segment suffix. Later files are numbered.
pub fn segment(stem: &str, number: u32) -> String {
	match number {
		1 => format!("{stem}{MP4}"),
		_ => format!("{stem} ({number}){MP4}"),
	}
}

/// A repair's copy number goes before ".repaired" for structured names.
pub fn repair(stem: &str, number: u32) -> String {
	match number {
		1 => format!("{stem}{REPAIRED}{MP4}"),
		_ if structured(stem).is_some() => format!("{stem} (copy {number}){REPAIRED}{MP4}"),
		_ => segment(&format!("{stem}{REPAIRED}"), number),
	}
}

/// A readable UTF-8 prefix followed by FNV-1a over the original bytes. The
/// defined hash keeps both readers and writers stable across builds.
fn label(safe: &str, original: &str, bytes: usize) -> String {
	let prefix = &safe[..safe.floor_char_boundary(bytes - "~0000000000000000".len())];
	let hash = original.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
		(hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
	});
	format!("{prefix}~{hash:016x}")
}

struct Structured<'a> {
	show: &'a str,
	stamp: &'a str,
	token: u128,
	source: Option<&'a str>,
	segment: u32,
}

/// The show prefix, UTC stamp, and token precede any source or segment.
fn structured(stem: &str) -> Option<Structured<'_>> {
	let (prefix, tail) = stem.split_once(" [")?;
	let (show, stamp) = prefix.rsplit_once(' ')?;
	let (token, tail) = tail.split_once(']')?;
	if !valid_stamp(stamp) || token.len() != RUN_BYTES || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
		return None;
	}
	let (source, segment) = strip_number(tail, " (");
	let source = if source.is_empty() {
		None
	} else {
		let source = source.strip_prefix(" [")?.strip_suffix(']')?;
		if source.contains(['[', ']']) {
			return None;
		}
		Some(source)
	};
	Some(Structured {
		show,
		stamp,
		token: u128::from_str_radix(token, 16).ok()?,
		source,
		segment,
	})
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

fn positive(number: &str) -> Option<u32> {
	if !number.bytes().all(|byte| byte.is_ascii_digit()) {
		return None;
	}
	number.parse().ok().filter(|&number| number > 0)
}

fn strip_number<'a>(text: &'a str, open: &str) -> (&'a str, u32) {
	let parsed = || {
		let (prefix, number) = text.rsplit_once(open)?;
		Some((prefix, positive(number.strip_suffix(')')?)?))
	};
	parsed().unwrap_or((text, 1))
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Every name the recorder, a repair, and a clip give is read back as the
	/// recording or clip it belongs to, and another show's, or a stranger's,
	/// is not.
	#[test]
	fn names_read_back() {
		let stamp = "2026-11-03T12-00-00Z";
		let id = Id {
			show: "show".into(),
			stamp: stamp.into(),
			token: None,
		};
		let program = |segment, repaired| File::Recording {
			id: id.clone(),
			segment,
			source: None,
			repaired,
		};
		let source = |name: &str, segment, repaired| File::Recording {
			id: id.clone(),
			segment,
			source: Some(name.into()),
			repaired,
		};
		let cases = [
			(format!("show {stamp}.mp4"), Some(program(1, false))),
			(format!("show {stamp} (2).mp4"), Some(program(2, false))),
			(format!("show {stamp}.repaired.mp4"), Some(program(1, true))),
			(format!("show {stamp}.repaired (3).mp4"), Some(program(1, true))),
			(format!("show {stamp} (2).repaired.mp4"), Some(program(2, true))),
			(format!("show {stamp} mic.mp4"), Some(source("mic", 1, false))),
			(
				format!("show {stamp} desk mic (2).mp4"),
				Some(source("desk mic", 2, false)),
			),
			(format!("show {stamp} mic.repaired.mp4"), Some(source("mic", 1, true))),
			("show-clip-3.mp4".into(), Some(File::Clip(3))),
			("show-clip-0.mp4".into(), None),
			("show-clip-x.mp4".into(), None),
			(format!("show 2 {stamp}.mp4"), None),
			(format!("showtime {stamp}.mp4"), None),
			(format!("show {stamp}.mp4.unfinished"), None),
			("show notes.mp4".into(), None),
		];
		for (name, file) in cases {
			assert_eq!(Show::new("show").parse(&name), file, "{name}");
		}
	}

	#[test]
	fn a_numbered_repair_keeps_its_source_and_segment() {
		let show = Show::new("show");
		let original = source(&show.program(STAMP, 42), "cam.repaired (2)");
		let file = segment(&original, 12);
		let repaired = repair(file.strip_suffix(MP4).unwrap(), 3);
		assert!(repaired.ends_with(" (12) (copy 3).repaired.mp4"), "{repaired}");
		let Some(File::Recording {
			id,
			source,
			segment,
			repaired,
		}) = show.parse(&repaired)
		else {
			panic!("unrecognized repair");
		};
		assert_eq!(id, show.recording(STAMP.into(), 42));
		assert!(source.unwrap().starts_with("cam.repaired (2)~"));
		assert_eq!(segment, 12);
		assert!(repaired);
	}

	#[test]
	fn long_show_names_with_a_shared_prefix_stay_distinct() {
		let prefix = "界".repeat(55);
		let one = format!("{prefix} first");
		let two = format!("{prefix} second");
		let first = Show::new(&one);
		let second = Show::new(&two);
		for (show, other) in [(&first, &second), (&second, &first)] {
			let clip = show.clip(1);
			assert_eq!(show.parse(&clip), Some(File::Clip(1)));
			assert_eq!(other.parse(&clip), None);
			let program = segment(&show.program(STAMP, 1), 1);
			assert!(show.parse(&program).is_some());
			assert_eq!(other.parse(&program), None);
		}
		assert_eq!(first.parse(&format!("{one}-clip-3.mp4")), Some(File::Clip(3)));
		assert!(first.parse(&format!("{one} {STAMP}.mp4")).is_some());
	}

	#[test]
	fn a_legacy_show_name_can_look_like_a_recording_stem() {
		let earlier = format!("show {STAMP} [{:032x}]", 42);
		let legacy = format!("{earlier} {STAMP}.mp4");
		assert!(Show::new(&earlier).parse(&legacy).is_some());
	}
}
