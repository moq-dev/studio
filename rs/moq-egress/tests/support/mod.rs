//! A live broadcast of made-up H.264 and Opus, for tests and benches to send somewhere.
#![allow(dead_code, reason = "each test and bench uses its own part")]

use std::time::Duration;

use bytes::{BufMut, Bytes, BytesMut};
use kio::clock::Instant;
use moq_net::{Path, origin};
use moq_rtmp::{Import, Importer, Message, MessageKind};

/// 30 fps, with a keyframe every half second so a destination joins soon.
const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 30);
const GOP: u64 = 15;
/// One Opus packet's length.
const PACKET: Duration = Duration::from_millis(20);

/// What each frame of a broadcast weighs.
#[derive(Clone, Copy, Debug)]
pub struct Weight {
	pub keyframe: usize,
	pub delta: usize,
}

/// About 2.5 Mb/s, a 720p stream.
pub const HD: Weight = Weight {
	keyframe: 40_000,
	delta: 8_500,
};

/// About 120 Mb/s, to fill a connection's buffers in a second.
pub const HEAVY: Weight = Weight {
	keyframe: 500_000,
	delta: 500_000,
};

/// Writes a broadcast frame by frame, each at its own timestamp.
pub struct Show {
	importer: Importer,
	weight: Weight,
	video: u64,
	audio: u64,
}

impl Show {
	/// Announce the broadcast at `path`, listing its video and audio.
	pub fn open(origin: &origin::Producer, path: &str, weight: Weight) -> Self {
		let mut import = Import::new(origin, Path::new(path).expect("a path"));
		import.ingest.linger = Duration::from_secs(5);
		// What a reader that stopped may leave behind is measured against this.
		import.ingest.max_age = Some(Duration::from_secs(1));
		let mut importer = import.open().expect("a free path");

		// An avcC with one baseline 320x240 SPS and its PPS, then an OpusHead: stereo at 48 kHz.
		let mut video = BytesMut::from(&[0x17, 0, 0, 0, 0][..]);
		video.put_slice(&[0x01, 0x42, 0xc0, 0x1e, 0xff, 0xe1, 0x00, 0x08]);
		video.put_slice(&[0x67, 0x42, 0xc0, 0x1e, 0xda, 0x05, 0x07, 0xe4]);
		video.put_slice(&[0x01, 0x00, 0x04, 0x68, 0xce, 0x3c, 0x80]);
		let mut audio = BytesMut::from(&b"\x90OpusOpusHead\x01\x02"[..]);
		audio.put_u16_le(312);
		audio.put_u32_le(48_000);
		audio.put_slice(&[0, 0, 0]);
		for (kind, data) in [(MessageKind::Video, video), (MessageKind::Audio, audio)] {
			importer.push(&Message::new(kind, data.freeze(), 0)).expect("a header");
		}
		Self {
			importer,
			weight,
			video: 0,
			audio: 0,
		}
	}

	/// Write every frame due before `elapsed` into the broadcast.
	pub fn advance(&mut self, elapsed: Duration) {
		loop {
			let (video, audio) = (FRAME * self.video as u32, PACKET * self.audio as u32);
			if video.min(audio) >= elapsed {
				return;
			}
			let message = match audio <= video {
				true => {
					self.audio += 1;
					// Twenty silent milliseconds.
					let packet = Bytes::from_static(b"\x91Opus\xfc\xff\xfe");
					Message::new(MessageKind::Audio, packet, audio.as_millis() as u32)
				}
				false => {
					let key = self.video.is_multiple_of(GOP);
					self.video += 1;
					Message::new(MessageKind::Video, self.frame(key), video.as_millis() as u32)
				}
			};
			self.importer.push(&message).expect("a frame");
		}
	}

	/// One coded frame: its header, then one length-prefixed NAL unit.
	fn frame(&self, key: bool) -> Bytes {
		let size = if key { self.weight.keyframe } else { self.weight.delta };
		let mut data = BytesMut::with_capacity(size + 16);
		data.put_slice(&[if key { 0x17 } else { 0x27 }, 1, 0, 0, 0]);
		data.put_u32(size as u32 + 1);
		data.put_u8(if key { 0x65 } else { 0x41 });
		data.put_bytes(0xa5, size);
		data.freeze()
	}

	/// Write frames as they come due, until `duration` has passed.
	pub async fn play(&mut self, duration: Duration) {
		let start = Instant::now();
		let mut tick = kio::clock::interval(Duration::from_millis(5));
		while start.elapsed() < duration {
			tick.tick().await;
			self.advance(start.elapsed().min(duration));
		}
	}

	/// End the broadcast cleanly.
	pub async fn finish(self) {
		self.importer.finish().await.expect("a clean end");
	}
}
