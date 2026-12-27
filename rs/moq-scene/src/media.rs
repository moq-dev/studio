//! Media files, such as an intro clip or a music bed, demuxed by moq-mux into a
//! broadcast of their own for a media source to decode.
//!
//! The whole file is imported when the source opens, still compressed, so each
//! play decodes from its first frame at once, and a loop
//! never reads the disk again. The source holds the file's size in memory for
//! as long as it runs.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use bytes::Bytes;
use hang::catalog::{AudioConfig, PRIORITY, VideoConfig};
use moq_mux::catalog::hang::Wire;
use moq_mux::container::{Frame, mp4};
use moq_mux::import::ContainerFormat;

use crate::Error;

/// A media file's video and audio, held in a broadcast of their own.
pub(crate) struct Clip {
	broadcast: moq_net::broadcast::Producer,
	/// Keeps the imported tracks readable.
	_import: Import,
	_catalog: moq_mux::catalog::Producer,
	/// The video rendition, by catalog name.
	pub video: Option<(String, VideoConfig)>,
	/// The audio rendition, by catalog name.
	pub audio: Option<(String, AudioConfig)>,
}

/// The imported tracks, held so they stay readable.
#[expect(dead_code, reason = "held only to be dropped")]
enum Import {
	Demuxed(moq_mux::import::container::Finished),
	Mp4 {
		video: Vec<moq_mux::container::Finished<Wire, VideoConfig>>,
		audio: Vec<moq_mux::container::Finished<Wire, AudioConfig>>,
	},
}

impl Clip {
	/// Read and demux the file at `path`. Refuses a container moq-mux does not
	/// read, saying which it does, and a file with neither video nor audio in
	/// it that moq-mux reads.
	pub fn open(path: &Path) -> Result<Self, Error> {
		let failed = |err: String| Error::Media(format!("{}: {err}", path.display()));
		let bytes = Bytes::from(std::fs::read(path).map_err(|err| failed(err.to_string()))?);
		let format = container(&mut bytes.as_ref()).map_err(failed)?;

		let mut broadcast = moq_net::broadcast::Info::new().produce();
		// The file is written whole before anything reads it, so nothing in it
		// may go stale behind the newest frame.
		let config = moq_mux::catalog::Config::default().with_max_age(None);
		let catalog = moq_mux::catalog::Producer::new(&mut broadcast, config)?;
		let import = match format {
			ContainerFormat::Mp4 => import_mp4(&broadcast, &catalog, bytes).map_err(failed)?,
			format => {
				let init = moq_mux::import::ContainerInit::new(format, bytes);
				let import = moq_mux::import::Demuxer::new(broadcast.clone(), catalog.reserve(), &init)
					.map_err(|err| failed(err.to_string()))?;
				Import::Demuxed(import.finish().map_err(|err| failed(err.to_string()))?)
			}
		};

		let listed = catalog.snapshot();
		let video = crate::source::pick(listed.video.enabled())?;
		let audio = crate::source::pick(listed.audio.enabled())?;
		if video.is_none() && audio.is_none() {
			return Err(failed("it holds no video or audio the studio plays".into()));
		}
		Ok(Self {
			broadcast,
			_import: import,
			_catalog: catalog,
			video,
			audio,
		})
	}

	/// The clip's broadcast, to decode from its start.
	pub fn consume(&self) -> moq_net::broadcast::Consumer {
		self.broadcast.consume()
	}
}

/// How long a group of sound spans, as moq-mux's own MP4 import groups it.
const AUDIO_GROUP: Duration = Duration::from_secs(1);

/// Publish the MP4 in `bytes`, regular or fragmented, into `broadcast`.
///
/// moq-mux's streaming import holds little of a file whose index comes last,
/// so a whole one is read through its seekable index instead. Refuses a file
/// with video or sound the studio would leave out, rather than playing the
/// rest without a word.
fn import_mp4(
	broadcast: &moq_net::broadcast::Producer,
	catalog: &moq_mux::catalog::Producer,
	bytes: Bytes,
) -> Result<Import, String> {
	let failed = |err: moq_mux::Error| err.to_string();
	let mut reader = mp4::Reader::new(std::io::Cursor::new(bytes.clone())).map_err(failed)?;
	let tracks = reader.tracks().to_vec();

	// A camera's extra thumbnail track may be skipped, but not its only video.
	let video = tracks.iter().any(|track| matches!(track.config, mp4::Config::Video(_)));
	let audio = tracks.iter().any(|track| matches!(track.config, mp4::Config::Audio(_)));
	for (handler, kind, played) in [(b"vide", "video", video), (b"soun", "sound", audio)] {
		if !played && let Some(skipped) = reader.skipped().iter().find(|skipped| skipped.handler == *handler) {
			return Err(format!("its {kind} is not read: {}", skipped.error));
		}
	}
	// Samples may overlap, so a small file could otherwise list far more than
	// it holds, and each is copied.
	let listed: u64 = tracks
		.iter()
		.flat_map(|track| &track.samples)
		.map(|sample| u64::from(sample.size))
		.sum();
	if listed > bytes.len() as u64 {
		return Err("its samples overlap".into());
	}

	let (mut videos, mut audios) = (Vec::new(), Vec::new());
	for track in &tracks {
		match &track.config {
			mp4::Config::Video(config) => {
				let output = broadcast.unique_track(".mp4-v", catalog.track_info(PRIORITY.video));
				let wire = Wire::try_from(config).map_err(failed)?;
				let mut output = catalog.video(output, wire, config.clone()).map_err(failed)?;
				for sample in &track.samples {
					let frame = frame(&mut reader, track, sample).map_err(failed)?;
					output.write(frame.with_keyframe(sample.keyframe)).map_err(failed)?;
				}
				videos.push(output.finish().map_err(failed)?);
			}
			mp4::Config::Audio(config) => {
				let output = broadcast.unique_track(".mp4-a", catalog.track_info(PRIORITY.audio));
				let wire = Wire::try_from(config).map_err(failed)?;
				let mut output = catalog.audio(output, wire, config.clone()).map_err(failed)?;
				let span = AUDIO_GROUP.as_secs() * track.timescale.as_u64();
				let mut group = None;
				for sample in &track.samples {
					let opens = group.is_none_or(|start| sample.pts.saturating_sub(start) >= span);
					if opens {
						group = Some(sample.pts);
					}
					let frame = frame(&mut reader, track, sample).map_err(failed)?;
					output.write(frame.with_keyframe(opens)).map_err(failed)?;
				}
				audios.push(output.finish().map_err(failed)?);
			}
			_ => return Err("it holds a track the studio does not know".into()),
		}
	}
	Ok(Import::Mp4 {
		video: videos,
		audio: audios,
	})
}

/// The frame `sample` of `track` holds.
fn frame(
	reader: &mut mp4::Reader<std::io::Cursor<Bytes>>,
	track: &mp4::Track,
	sample: &mp4::Sample,
) -> Result<Frame, moq_mux::Error> {
	let mut frame = Frame::new(sample.timestamp(track.timescale)?, reader.read(sample)?);
	if sample.duration > 0 {
		frame.duration = Some(moq_net::Timestamp::new(sample.duration.into(), track.timescale)?);
	}
	Ok(frame)
}

/// The containers a media file may be in, as moq-mux reads them.
pub(crate) const READ: &str = "MP4, MKV or WebM, MPEG-TS, or FLV";

/// Which container `file` is in, by its first bytes, reading nothing else.
pub(crate) fn container(file: &mut impl Read) -> Result<ContainerFormat, String> {
	const TS_PACKET: usize = 188;
	let mut head = [0; TS_PACKET + 1];
	let read = fill(file, &mut head).map_err(|err| err.to_string())?;
	let bytes = &head[..read];
	if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
		return Ok(ContainerFormat::Mkv);
	}
	if bytes.starts_with(b"FLV") {
		return Ok(ContainerFormat::Flv);
	}
	if bytes.first() == Some(&0x47) && bytes.get(TS_PACKET).is_none_or(|sync| *sync == 0x47) {
		return Ok(ContainerFormat::Ts);
	}
	if bytes.get(4..8) == Some(b"ftyp") {
		// Regular or fragmented, or both at once, as one whose `moov` lists its
		// first samples is.
		return Ok(ContainerFormat::Mp4);
	}
	Err(format!("not a container the studio reads; it reads {READ}"))
}

/// Read into `buf` until it is full or the file ends; how much was read.
pub(crate) fn fill(file: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
	let mut read = 0;
	while read < buf.len() {
		match file.read(&mut buf[read..]) {
			Ok(0) => break,
			Ok(more) => read += more,
			Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
			Err(err) => return Err(err),
		}
	}
	Ok(read)
}

#[cfg(test)]
pub(crate) mod tests {
	use super::*;

	/// One second of 64x64 H.264 at 10 fps with a keyframe every half second,
	/// and stereo Opus, in MKV:
	///
	/// ```sh
	/// ffmpeg -f lavfi -i testsrc2=size=64x64:rate=10:duration=1 \
	///   -f lavfi -i sine=frequency=440:sample_rate=48000:duration=1 \
	///   -c:v libx264 -profile:v baseline -g 5 -bf 0 -c:a libopus -b:a 24k -ac 2 clip.mkv
	/// ```
	pub(crate) const CLIP: &[u8] = include_bytes!("test_data/clip.mkv");

	/// The same second, remuxed with `-c copy -movflags frag_keyframe+empty_moov`.
	const FRAGMENTED: &[u8] = include_bytes!("test_data/clip.mp4");

	/// [`CLIP`]'s command, writing a regular MP4 instead: its samples are
	/// indexed at its end, as most recorders leave them.
	pub(crate) const REGULAR: &[u8] = include_bytes!("test_data/regular.mp4");

	/// [`REGULAR`], remuxed with `-c copy -movflags +faststart`: its samples are
	/// indexed at its start.
	pub(crate) const FASTSTART: &[u8] = include_bytes!("test_data/faststart.mp4");

	/// Half a second of stereo Opus alone, in WebM.
	pub(crate) const TONE: &[u8] = include_bytes!("test_data/tone.webm");

	/// The first half second of [`CLIP`]'s pictures alone.
	pub(crate) const SILENT: &[u8] = include_bytes!("test_data/silent.mkv");

	/// [`CLIP`]'s second of pictures with [`TONE`]'s half second of sound.
	pub(crate) const UNEVEN: &[u8] = include_bytes!("test_data/uneven.mkv");

	fn container(mut bytes: &[u8]) -> Result<ContainerFormat, String> {
		super::container(&mut bytes)
	}

	#[test]
	fn reads_by_the_first_bytes() {
		assert_eq!(container(CLIP), Ok(ContainerFormat::Mkv));
		for mp4 in [FRAGMENTED, REGULAR, FASTSTART] {
			assert_eq!(container(mp4), Ok(ContainerFormat::Mp4));
		}
		assert_eq!(container(b"FLV\x01"), Ok(ContainerFormat::Flv));
		let mut ts = vec![0; 2 * 188];
		(ts[0], ts[188]) = (0x47, 0x47);
		assert_eq!(container(&ts), Ok(ContainerFormat::Ts));
		ts[188] = 0;
		assert!(container(&ts).is_err(), "one sync byte is not a stream");
		assert!(container(b"\x89PNG\r\n\x1a\n").unwrap_err().contains(READ));
	}

	#[test]
	fn opens_both_renditions() {
		let dir = tempfile::tempdir().unwrap();
		for (name, bytes) in [
			("clip.mkv", CLIP),
			("fragmented.mp4", FRAGMENTED),
			("regular.mp4", REGULAR),
			("faststart.mp4", FASTSTART),
		] {
			let path = dir.path().join(name);
			std::fs::write(&path, bytes).unwrap();
			let clip = Clip::open(&path).unwrap();
			assert!(clip.video.is_some(), "{name} has no video");
			assert!(clip.audio.is_some(), "{name} has no audio");
		}

		let missing = dir.path().join("missing.mkv");
		let err = Clip::open(&missing).err().unwrap().to_string();
		assert!(err.contains("missing.mkv"), "{err}");
	}

	/// `mp4`, [`REGULAR`] or an edit of it, with `edit` made at the body of
	/// each box of `kind`, which it has one of for each track, the video's first.
	fn edited(mp4: &[u8], kind: &[u8; 4], mut edit: impl FnMut(usize, &mut [u8])) -> Vec<u8> {
		let mut mp4 = mp4.to_vec();
		let boxes: Vec<_> = (0..mp4.len() - 4).filter(|at| &mp4[*at..at + 4] == kind).collect();
		assert_eq!(boxes.len(), 2);
		for (track, at) in boxes.into_iter().enumerate() {
			edit(track, &mut mp4[at + 4..]);
		}
		mp4
	}

	fn open(bytes: &[u8]) -> Result<Clip, String> {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("intro.mp4");
		std::fs::write(&path, bytes).unwrap();
		Clip::open(&path).map_err(|err| err.to_string())
	}

	/// An MP4 that lies about its samples, or is cut short, is refused rather
	/// than played in part.
	#[test]
	fn a_broken_mp4_is_refused() {
		let refused = |bytes: &[u8]| open(bytes).err().expect("refused");
		// Without its last byte, the index or a sample is short.
		for bytes in [REGULAR, FASTSTART] {
			refused(&bytes[..bytes.len() - 1]);
		}
		// Set each entry of a table counting them after `skip` bytes.
		let fill = |body: &mut [u8], skip: usize, value: u32| {
			let count = u32::from_be_bytes(body[skip..skip + 4].try_into().unwrap()) as usize;
			for entry in body[skip + 4..][..count * 4].chunks_mut(4) {
				entry.copy_from_slice(&value.to_be_bytes());
			}
		};
		// Every sample 4 GiB large, past the end of the file.
		let err = refused(&edited(REGULAR, b"stsz", |_, body| fill(body, 8, u32::MAX)));
		assert!(err.contains("sample"), "{err}");
		// Every chunk of both starting at the media's first byte, with samples
		// that sum past the file.
		let overlapping = edited(REGULAR, b"stco", |_, body| fill(body, 4, 48));
		let overlapping = edited(&overlapping, b"stsz", |_, body| fill(body, 8, 1_000));
		let err = refused(&overlapping);
		assert!(err.contains("overlap"), "{err}");
	}

	/// Video or sound the studio cannot read is said, not left out.
	#[test]
	fn an_mp4_with_an_unread_track_is_refused() {
		for (track, codec, kind) in [(0, b"avc1", "video"), (1, b"Opus", "sound")] {
			let mp4 = edited(REGULAR, b"stsd", |index, body| {
				if index == track {
					// Past the version, the entry count, and the entry's size.
					assert_eq!(&body[12..16], codec);
					body[12..16].copy_from_slice(b"zzzz");
				}
			});
			let err = open(&mp4).err().expect("refused");
			assert!(
				err.contains(&format!("its {kind} is not read")) && err.contains("zzzz"),
				"{err}"
			);
		}
	}

	/// A recorder's index comes after all its media, however much that is, past
	/// the 64 MiB moq-mux's streaming import holds.
	#[test]
	fn a_large_mp4_with_its_index_last_opens() {
		let moov = (0..REGULAR.len())
			.find(|at| REGULAR[*at..].starts_with(b"moov"))
			.unwrap() - 4;
		let more = 64 * 1024 * 1024u32;
		let mut mp4 = REGULAR[..moov].to_vec();
		mp4.extend_from_slice(&more.to_be_bytes());
		mp4.extend_from_slice(b"mdat");
		mp4.resize(moov + more as usize, 0);
		mp4.extend_from_slice(&REGULAR[moov..]);
		let clip = open(&mp4).unwrap();
		assert!(clip.video.is_some() && clip.audio.is_some());
	}
}
