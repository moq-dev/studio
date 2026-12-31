//! Scenes, live sources, and a GPU compositor for a MoQ streaming studio.
//!
//! The UI-free half of `moq-studio`, so the same scenes can be composed by a
//! headless renderer or test:
//!
//! - [`Collection`] is the scene graph: the program's [`Canvas`], named
//!   [`Source`]s, and [`Scene`]s placing them under a top layer that stays on
//!   across scene switches. A scene can draw another scene. The collection
//!   saves to a versioned TOML file that holds no credentials.
//! - [`Edit`] is every change to a collection, built with a [`Draft`]. Each
//!   one undoes itself, so a [`History`] undoes and redoes them.
//! - [`source::Sources`] runs each source: a still image, a [`Text`], a video
//!   or audio file, a solid color, a broadcast subscribed over MoQ, or a nested
//!   scene. Pictures go to the compositor and sound goes to the program mix.
//! - [`Compositor`] draws the scene off air and the scene on program into
//!   textures on the caller's `wgpu` device, from one upload of each source's picture, cutting or running a
//!   [`Transition`] on program. A scene source shows another scene, drawn
//!   first into a texture of its own. `moq_video::render::export` hands the
//!   program to an encoder, on the GPU where the platform allows, and a
//!   [`Scaler`] draws it smaller for a smaller rendition.
//!
//! Every picture is drawn on the program clock the caller ticks
//! [`Compositor::render`] with, from whatever each source delivered last: a
//! source that stalls repeats its last picture rather than holding up the
//! canvas.

mod collection;
mod compositor;
mod edit;
mod effect;
mod media;
mod playout;
mod scale;
pub mod source;
mod text;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Counts GPU queue submissions made by scene objects.
#[derive(Clone, Default)]
pub struct SubmissionCounter(Arc<AtomicU64>);

impl SubmissionCounter {
	/// Create a counter whose value starts at zero.
	pub fn new() -> Self {
		Self::default()
	}

	/// Return the number of submissions since the last reset.
	pub fn get(&self) -> u64 {
		self.0.load(Ordering::Relaxed)
	}

	/// Clear the count for the next tick.
	pub fn reset(&self) {
		self.0.store(0, Ordering::Relaxed);
	}

	pub(crate) fn record(&self) {
		self.0.fetch_add(1, Ordering::Relaxed);
	}
}

#[cfg(test)]
mod property;

#[allow(unused_imports, reason = "tests construct deliberately invalid filter values")]
pub(crate) use collection::FilterKind;
pub use collection::{
	AssetPath, Audio, BroadcastPath, Canvas, Collection, Crop, Direction, Filter, Id, Item, Layer, LayerId, Rect, Rgba,
	Scene, SceneId, Shape, Source, Transition,
};
pub use compositor::{Compositor, Detail, FORMAT, Thumbnail};
pub use edit::{Change, Draft, Edit, History};
pub use scale::{FrameRef, FrameTexture, ScalePipeline, Scaler};
pub use text::Text;

/// Errors from loading scenes, opening sources, and drawing them.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
	/// The scene file is not valid TOML of the expected shape.
	#[error("scene file: {0}")]
	Format(String),

	/// The scene file is from another version of the format.
	#[error("scene file version {found} is not supported; this build reads version {supported}")]
	Version {
		/// The version the file names.
		found: i64,
		/// The version this build reads.
		supported: u32,
	},

	/// The collection breaks a rule the types cannot express, such as an item
	/// naming a source that does not exist.
	#[error("invalid scene collection: {0}")]
	Invalid(String),

	/// An edit does not apply, since the collection no longer holds what the
	/// edit replaces.
	#[error("the edit no longer applies: {0}")]
	Conflict(String),

	/// An image source could not be read or decoded.
	#[error("image: {0}")]
	Image(String),

	/// A media source's file could not be read, or holds nothing the studio
	/// plays.
	#[error("media: {0}")]
	Media(String),

	/// This build or platform cannot open the source.
	#[error("unsupported source: {0}")]
	Unsupported(String),

	/// The source stopped, with the reason, so it takes nothing more.
	#[error("the source stopped: {0}")]
	Stopped(String),

	/// Capturing, decoding, or drawing video failed.
	#[error(transparent)]
	Video(#[from] moq_video::Error),

	/// Capturing, decoding, or mixing audio failed.
	#[error(transparent)]
	Audio(#[from] moq_audio::Error),

	/// Reading a broadcast's catalog or media failed.
	#[error(transparent)]
	Mux(#[from] moq_mux::Error),

	/// The broadcast subscription failed.
	#[error(transparent)]
	Net(#[from] moq_net::Error),

	/// A text source holds what the bundled face lacks, or is too large.
	#[error("text: {0}")]
	Text(String),
}
