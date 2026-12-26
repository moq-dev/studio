//! Lucide's icons (`assets/icons`, ISC), baked at build time. Add one with
//! `sh/kit-assets.sh <lucide name>` and map its role to the generated sprite.

use std::sync::{Arc, OnceLock};

use egui::{Color32, Rect, TextureHandle, Vec2, pos2};

#[cfg(test)]
mod test;

mod atlas {
	use super::{Rect, pos2};

	const fn uv(x: usize, y: usize, size: usize) -> Rect {
		let [width, height] = [SIZE[0] as f32, SIZE[1] as f32];
		Rect::from_min_max(
			pos2(x as f32 / width, y as f32 / height),
			pos2((x + size) as f32 / width, (y + size) as f32 / height),
		)
	}

	include!(concat!(env!("OUT_DIR"), "/icons.rs"));
}

fn texture(ctx: &egui::Context) -> egui::TextureId {
	// Release the context lock before load_texture takes it again.
	let atlas = ctx.data_mut(|data| {
		data.get_temp_mut_or_default::<Arc<OnceLock<TextureHandle>>>(egui::Id::new("Lucide"))
			.clone()
	});
	atlas
		.get_or_init(|| {
			let png = include_bytes!(concat!(env!("OUT_DIR"), "/icons.png"));
			let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
			let mut alpha = vec![0; atlas::SIZE[0] * atlas::SIZE[1]];
			reader.next_frame(&mut alpha).unwrap();
			let pixels = alpha.into_iter().map(Color32::from_white_alpha).collect();
			ctx.load_texture(
				"Lucide",
				egui::ColorImage::new(atlas::SIZE, pixels),
				egui::TextureOptions::LINEAR,
			)
		})
		.id()
}

/// An icon, by its role in the studio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
	Undo,
	Redo,
	Settings,
	Mic,
	Sound,
	Muted,
	Listen,
	Clip,
	Shown,
	Hidden,
	Panic,
	Add,
	Close,
	Rename,
	Up,
	Down,
	Remove,
	Copy,
	Paste,
	Hotkeys,
	Play,
	Stop,
	Reload,
	Link,
	MicMuted,
	Minimize,
	Maximize,
	Live,
	Layers,
	Mix,
	Review,
	Lock,
	Unlock,
	Crop,
	/// Passing the pointer and keyboard to a web page.
	Interact,
	History,
	/// What a layer shows, by its source's kind.
	Camera,
	Display,
	Window,
	Web,
	Text,
	Image,
	Media,
	Color,
	Broadcast,
	Scene,
	Replay,
	Folder,
	Save,
	Repaired,
	Open,
	Check,
	Encoder,
	Warning,
	Landscape,
	Portrait,
	Uplink,
	Record,
	Guests,
	Advanced,
	/// Opens in a window of its own.
	Detach,
	Info,
	/// Opens the command palette.
	Search,
	/// A moment marked in the show.
	Marker,
	/// Opens the menu of what a pad or row can do.
	More,
}

impl Icon {
	/// Every icon, for the gallery.
	#[cfg(test)]
	pub const ALL: [Self; 65] = [
		Self::Undo,
		Self::Redo,
		Self::Settings,
		Self::Mic,
		Self::Sound,
		Self::Muted,
		Self::Listen,
		Self::Clip,
		Self::Shown,
		Self::Hidden,
		Self::Panic,
		Self::Add,
		Self::Close,
		Self::Rename,
		Self::Up,
		Self::Down,
		Self::Remove,
		Self::Copy,
		Self::Paste,
		Self::Hotkeys,
		Self::Play,
		Self::Stop,
		Self::Reload,
		Self::Link,
		Self::MicMuted,
		Self::Minimize,
		Self::Maximize,
		Self::Live,
		Self::Layers,
		Self::Mix,
		Self::Review,
		Self::Lock,
		Self::Unlock,
		Self::Crop,
		Self::Interact,
		Self::History,
		Self::Camera,
		Self::Display,
		Self::Window,
		Self::Web,
		Self::Text,
		Self::Image,
		Self::Media,
		Self::Color,
		Self::Broadcast,
		Self::Scene,
		Self::Replay,
		Self::Folder,
		Self::Save,
		Self::Repaired,
		Self::Open,
		Self::Check,
		Self::Encoder,
		Self::Warning,
		Self::Landscape,
		Self::Portrait,
		Self::Uplink,
		Self::Record,
		Self::Guests,
		Self::Advanced,
		Self::Detach,
		Self::Info,
		Self::Search,
		Self::Marker,
		Self::More,
	];

	fn sprites(self) -> &'static [Rect; atlas::TIERS.len()] {
		match self {
			Self::Undo => &atlas::ICON_UNDO_2,
			Self::Redo => &atlas::ICON_REDO_2,
			Self::Settings => &atlas::ICON_SETTINGS,
			Self::Mic => &atlas::ICON_MIC,
			Self::Sound => &atlas::ICON_VOLUME_2,
			Self::Muted => &atlas::ICON_VOLUME_X,
			Self::Listen => &atlas::ICON_HEADPHONES,
			Self::Clip => &atlas::ICON_SCISSORS,
			Self::Shown => &atlas::ICON_EYE,
			Self::Hidden => &atlas::ICON_EYE_OFF,
			Self::Panic => &atlas::ICON_SHIELD,
			Self::Add => &atlas::ICON_PLUS,
			Self::Close => &atlas::ICON_X,
			Self::Rename => &atlas::ICON_PENCIL,
			Self::Up => &atlas::ICON_ARROW_UP,
			Self::Down => &atlas::ICON_ARROW_DOWN,
			Self::Remove => &atlas::ICON_TRASH_2,
			Self::Copy => &atlas::ICON_COPY,
			Self::Paste => &atlas::ICON_CLIPBOARD_PASTE,
			Self::Hotkeys => &atlas::ICON_KEYBOARD,
			Self::Play => &atlas::ICON_PLAY,
			Self::Stop => &atlas::ICON_SQUARE,
			Self::Reload => &atlas::ICON_ROTATE_CCW,
			Self::Link => &atlas::ICON_LINK,
			Self::MicMuted => &atlas::ICON_MIC_OFF,
			Self::Minimize => &atlas::ICON_MINUS,
			Self::Maximize => &atlas::ICON_SQUARE,
			Self::Live => &atlas::ICON_VIDEO,
			Self::Layers => &atlas::ICON_LAYERS,
			Self::Mix => &atlas::ICON_SLIDERS_VERTICAL,
			Self::Review => &atlas::ICON_FILM,
			Self::Lock => &atlas::ICON_LOCK,
			Self::Unlock => &atlas::ICON_LOCK_OPEN,
			Self::Crop => &atlas::ICON_CROP,
			Self::Interact => &atlas::ICON_MOUSE_POINTER_CLICK,
			Self::History => &atlas::ICON_HISTORY,
			Self::Camera => &atlas::ICON_VIDEO,
			Self::Display => &atlas::ICON_MONITOR,
			Self::Window => &atlas::ICON_APP_WINDOW,
			Self::Web => &atlas::ICON_GLOBE,
			Self::Text => &atlas::ICON_TYPE,
			Self::Image => &atlas::ICON_IMAGE,
			Self::Media => &atlas::ICON_FILM,
			Self::Color => &atlas::ICON_PALETTE,
			Self::Broadcast => &atlas::ICON_RADIO_TOWER,
			Self::Scene => &atlas::ICON_LAYERS,
			Self::Replay => &atlas::ICON_REWIND,
			Self::Folder => &atlas::ICON_FOLDER,
			Self::Save => &atlas::ICON_DOWNLOAD,
			Self::Repaired => &atlas::ICON_SHIELD,
			Self::Open => &atlas::ICON_FOLDER_OPEN,
			Self::Check => &atlas::ICON_CHECK,
			Self::Encoder => &atlas::ICON_CPU,
			Self::Warning => &atlas::ICON_TRIANGLE_ALERT,
			Self::Landscape => &atlas::ICON_RECTANGLE_HORIZONTAL,
			Self::Portrait => &atlas::ICON_RECTANGLE_VERTICAL,
			Self::Uplink => &atlas::ICON_UPLOAD,
			Self::Record => &atlas::ICON_CIRCLE_DOT,
			Self::Guests => &atlas::ICON_USERS,
			Self::Advanced => &atlas::ICON_SLIDERS_HORIZONTAL,
			Self::Detach => &atlas::ICON_EXTERNAL_LINK,
			Self::Info => &atlas::ICON_INFO,
			Self::Search => &atlas::ICON_SEARCH,
			Self::Marker => &atlas::ICON_FLAG,
			Self::More => &atlas::ICON_ELLIPSIS,
		}
	}

	/// The icon `size` points square, in `color`.
	pub fn image(self, ctx: &egui::Context, size: f32, color: Color32) -> egui::Image<'static> {
		let pixels = (size * ctx.pixels_per_point()).ceil() as usize;
		let tier = atlas::TIERS
			.partition_point(|&side| side < pixels)
			.min(atlas::TIERS.len() - 1);
		egui::Image::from_texture((texture(ctx), Vec2::splat(size)))
			.uv(self.sprites()[tier])
			.tint(color)
	}

	/// Draw the icon `size` points square, centered in `rect`, in `color`.
	pub fn paint(self, ui: &egui::Ui, rect: Rect, size: f32, color: Color32) {
		let at = Rect::from_center_size(rect.center(), Vec2::splat(size));
		self.image(ui.ctx(), size, color).paint_at(ui, at);
	}
}
