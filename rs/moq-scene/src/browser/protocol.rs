//! What a browser source says to its helper process, and back.
//!
//! One [`Channel`] carries both directions, each message a little-endian
//! `u32` length and that many bytes of postcard: a Unix stream socket
//! (`super::socket`), or on Windows a pair of pipes (`super::pipe`). On
//! Linux, a shared texture's DMA-BUF descriptors ride with the first byte of
//! its message as `SCM_RIGHTS`, so they arrive with the message that
//! describes them. On macOS its IOSurface goes ahead of the message as a Mach
//! port (`super::mach`), which no socket carries. On Windows the message
//! names the helper's handle, which the studio duplicates.

use std::io;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::Input;
#[cfg(windows)]
pub(crate) use super::pipe::Channel;
#[cfg(unix)]
pub(crate) use super::socket::Channel;

/// The most planes a shared texture has, and so the most descriptors one
/// message carries: CEF's own limit.
#[cfg(unix)]
pub(crate) const MAX_PLANES: usize = 4;

/// Preserve the wire limit for large data URLs and clipboard messages.
/// Pixel payloads live in shared memory, never in the postcard.
pub(crate) const MAX_MESSAGE: usize = (super::MAX_SIDE * super::MAX_SIDE * 4) as usize + 1024;

/// A page's number, unique among those one helper opens.
pub(crate) type Id = u64;

/// Monotonically increasing visibility request for one page. Every paint and
/// popup event carries the request applied by the helper when it emitted it.
pub(crate) type Sequence = u64;

/// What the studio asks of the helper.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum Command {
	/// The first message: how the helper runs every page.
	Start(Start),
	/// Open a page and prime a complete picture at sequence zero, even off air.
	Open(Id, Open),
	/// Close a page.
	Close(Id),
	/// The last picture is copied, so the helper may let CEF reuse it.
	Painted,
	/// Interaction with a page.
	Input(Id, Input),
	/// The canvas's frame rate changed, so the page paints at this one.
	FrameRate(Id, u32),
	/// Suppress hidden paints. On show, send current popup bounds and
	/// repaint both layers with fresh baselines for this sequence.
	Visible(Id, Sequence, bool),
	/// Close every page, save the profile, and exit. Only [`Painted`](Self::Painted)
	/// follows, for each picture painted before the pages close. The studio
	/// holds the channel open until the helper exits, so the helper reads its
	/// end as the studio dying and exits at once.
	Stop,
}

/// How a helper runs every page it opens.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Start {
	pub raster: Raster,
	/// The profile every page shares: cookies, storage, and cache. CEF lets
	/// one process at a time hold it.
	pub profile: String,
}

/// Where a helper's pages paint.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) enum Raster {
	/// On the GPU, into shared textures the studio imports.
	Gpu {
		/// The DRM render node to paint on, the studio's GPU, or else the one
		/// CEF picks.
		#[cfg(target_os = "linux")]
		render_node: Option<String>,
		/// What CEF's GPU process allocates the textures through.
		#[cfg(target_os = "linux")]
		display: Display,
		/// The studio's bootstrap service, which takes each texture's
		/// IOSurface.
		#[cfg(target_os = "macos")]
		service: String,
		/// The studio's GPU, by the locally unique ID Windows gave it, as its
		/// high and low halves.
		#[cfg(windows)]
		adapter: (i32, u32),
	},
	/// In software, into memory the studio uploads, with no display opened.
	/// Startup never waits on a GPU process CEF cannot start, and WebGL runs
	/// on SwiftShader.
	#[default]
	Cpu,
}

impl Raster {
	/// Whether CEF's own copy reaches the desktop's clipboard: on macOS and
	/// Windows always, the clipboard being a system service, and on Linux
	/// only through an X display.
	pub(crate) fn native_copy(&self) -> bool {
		#[cfg(target_os = "linux")]
		return matches!(
			self,
			Raster::Gpu {
				display: Display::X11,
				..
			}
		);
		#[cfg(not(target_os = "linux"))]
		true
	}
}

/// The display server the GPU path connects to, the one the studio runs on.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Display {
	/// `$WAYLAND_DISPLAY`, preferred: CEF paints there on the studio's GPU.
	Wayland,
	/// `$DISPLAY`, whose X server must run on the studio's GPU, since CEF
	/// paints on the X server's.
	X11,
}

/// A page to open.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Open {
	pub url: String,
	/// The page's viewport, in pixels.
	pub width: u32,
	pub height: u32,
	/// How often the page paints: the canvas's frame rate.
	pub framerate: u32,
	/// The sound the page plays is delivered at the program bus's rate and
	/// channel count, so it joins the bus without resampling.
	pub sample_rate: u32,
	pub channels: u32,
}

/// What the helper tells the studio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum Event {
	/// A page painted a layer into a shared texture. Valid until the studio
	/// answers [`Command::Painted`].
	Texture(Id, Sequence, Layer, Texture),
	/// The first update for a size or visibility sequence carries its mapping.
	Pixels(Id, Sequence, Layer, Pixels),
	/// A page's popup opened or moved to this area of its view, or closed.
	Popup(Id, Sequence, Option<Area>),
	/// When the page presents these samples, in milliseconds on CEF's clock,
	/// and the samples, interleaved at the [`Open`] rate and channel count.
	Audio(Id, i64, Vec<f32>),
	/// The text a [`Input::Copy`] or [`Input::Cut`] took from a page, for the
	/// studio's clipboard.
	Copied(String),
	/// A page cannot be shown, and why.
	Failed(Id, String),
	/// No page can be shown, and why. The helper exits next.
	Fatal(String),
}

/// Which of a page's pictures a paint is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Layer {
	/// The page itself.
	View,
	/// Its open popup, such as a `<select>`'s list, which CEF paints apart
	/// from the page, drawn over it at the area the last [`Event::Popup`]
	/// gave.
	Popup,
}

/// A rectangle of a page's view, in pixels from its top-left corner. It may
/// reach past the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Area {
	pub x: i32,
	pub y: i32,
	pub width: u32,
	pub height: u32,
}

/// The changed premultiplied BGRA pixels in one half of a double buffer.
/// Each slot has the full page stride. Only the named rectangles are valid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pixels {
	pub width: u32,
	pub height: u32,
	/// A Windows pipe cannot carry handles. Duplicate this one out of
	/// the helper before answering the first paint of a new mapping.
	#[cfg(windows)]
	pub mapping: Option<u64>,
	pub second: bool,
	pub dirty: Vec<Area>,
}

/// A shared texture's layout, CEF's `cef_accelerated_paint_info_t` minus what
/// crosses apart: DMA-BUF descriptors on Linux, an IOSurface on macOS.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Texture {
	pub width: u32,
	pub height: u32,
	pub format: Format,
	/// The DRM format modifier: how the planes are tiled.
	#[cfg(target_os = "linux")]
	pub modifier: u64,
	#[cfg(target_os = "linux")]
	pub planes: Vec<Plane>,
	/// The helper's own handle on the D3D11 texture, which means nothing in
	/// the studio until duplicated out of the helper.
	#[cfg(windows)]
	pub handle: u64,
}

/// The pixel layouts CEF paints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Format {
	Rgba,
	Bgra,
}

/// One plane of a shared texture.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Plane {
	pub stride: u32,
	pub offset: u64,
	pub size: u64,
}

/// `message` as it goes on the channel: its length, then its bytes.
pub(super) fn encode<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
	let payload = postcard::to_stdvec(message).map_err(io::Error::other)?;
	if payload.len() > MAX_MESSAGE {
		return Err(io::Error::new(io::ErrorKind::InvalidInput, "message too long"));
	}
	let mut bytes = Vec::with_capacity(4 + payload.len());
	bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
	bytes.extend_from_slice(&payload);
	Ok(bytes)
}

/// The rest of the message whose `length` was read, from `reader`.
pub(super) fn decode<T: DeserializeOwned>(length: [u8; 4], mut reader: impl io::Read) -> io::Result<T> {
	let length = u32::from_le_bytes(length) as usize;
	if length > MAX_MESSAGE {
		return Err(invalid("message too long"));
	}
	let mut payload = vec![0u8; length];
	reader.read_exact(&mut payload)?;
	postcard::from_bytes(&payload).map_err(invalid)
}

pub(super) fn invalid(message: impl std::fmt::Display) -> io::Error {
	io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A message larger than the channel's buffer arrives whole.
	#[test]
	fn a_large_message_arrives_whole() {
		let (studio, helper) = Channel::pair().unwrap();
		let sent = Event::Copied("x".repeat(1920 * 1080 * 4));
		let sender = {
			let sent = sent.clone();
			std::thread::spawn(move || helper.send(&sent, &[]).unwrap())
		};
		let (received, _) = studio.recv::<Event>().unwrap().unwrap();
		sender.join().unwrap();
		assert_eq!(received, sent);
	}

	/// A peer cannot make the other side allocate past the bound.
	#[test]
	fn refuses_an_oversized_length() {
		let (studio, helper) = Channel::pair().unwrap();
		helper.write(&u32::MAX.to_le_bytes()).unwrap();
		let err = studio.recv::<Event>().unwrap_err();
		assert_eq!(err.kind(), io::ErrorKind::InvalidData);
	}

	/// A channel closed partway through a message is an error, not a clean end.
	#[test]
	fn a_truncated_message_is_an_error() {
		let (studio, helper) = Channel::pair().unwrap();
		helper.write(&[8, 0]).unwrap();
		drop(helper);
		let err = studio.recv::<Event>().unwrap_err();
		assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
	}
}
