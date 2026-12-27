//! Repaint cadence shared by the live stage and its meters.

use std::time::Duration;

/// Audio levels are sampled and painted at 20 Hz while their meters are shown.
pub(super) const AUDIO_PERIOD: Duration = Duration::from_millis(50);
/// A non-zero request keeps egui from scheduling the extra immediate pass
/// used for event-driven repaint requests. The program asks at most every
/// 16.67 ms, so this remains capped at 60 Hz after egui's frame-time lead.
pub(super) const FRAME_PERIOD: Duration = Duration::from_millis(20);
/// Counter updates shown by the live Destinations settings pane.
pub(super) const COUNTER_PERIOD: Duration = Duration::from_millis(250);

/// Whether egui should schedule periodic work for this viewport.
pub(super) fn viewport_visible(viewport: &egui::ViewportInfo) -> bool {
	viewport.visible().unwrap_or(true)
}

/// How many canvas frames may pass between visible preview wakeups.
pub(crate) fn stage_stride(framerate: u32) -> u64 {
	framerate.saturating_add(59).checked_div(60).unwrap_or(1).max(1).into()
}

/// Whether an unchanged active thumbnail set needs to be sent to the compositor.
pub(super) fn thumbnail_set_changed<T: Ord>(
	last: &std::collections::BTreeSet<T>,
	next: &std::collections::BTreeSet<T>,
) -> bool {
	last != next
}

/// Whether releasing stale egui textures needs the renderer write lock.
pub(super) const fn renderer_write_needed(gone: bool) -> bool {
	gone
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn stage_wakeups_cap_a_120_hz_canvas_at_60_hz() {
		assert_eq!(stage_stride(120), 2);
		assert_eq!((0..120).filter(|frame| frame % stage_stride(120) == 0).count(), 60);
	}

	#[test]
	fn lower_canvas_rates_keep_every_frame() {
		assert_eq!(stage_stride(30), 1);
		assert_eq!(stage_stride(60), 1);
		assert_eq!(stage_stride(240), 4);
	}

	#[test]
	fn minimized_and_occluded_viewports_have_no_periodic_repaint() {
		let minimized = egui::ViewportInfo {
			minimized: Some(true),
			..Default::default()
		};
		let occluded = egui::ViewportInfo {
			occluded: Some(true),
			..Default::default()
		};
		assert!(!viewport_visible(&minimized));
		assert!(!viewport_visible(&occluded));
	}

	#[test]
	fn background_state_completion_wakes_a_visible_window() {
		use std::sync::Arc;
		use std::sync::atomic::{AtomicUsize, Ordering};

		let wakes = Arc::new(AtomicUsize::new(0));
		let repaint = crate::engine::Repaint::default();
		let count = wakes.clone();
		repaint.set_callback(Arc::new(move || {
			count.fetch_add(1, Ordering::Relaxed);
		}));
		repaint.set_visible(true);
		repaint.request();
		assert_eq!(wakes.load(Ordering::Relaxed), 1);
		repaint.set_visible(false);
		repaint.request();
		assert_eq!(wakes.load(Ordering::Relaxed), 1);
	}

	#[test]
	fn frame_wakes_use_the_delayed_path() {
		use std::sync::Arc;
		use std::sync::atomic::{AtomicUsize, Ordering};

		let wakes = Arc::new(AtomicUsize::new(0));
		let repaint = crate::engine::Repaint::default();
		let count = wakes.clone();
		repaint.set_frame_callback(Arc::new(move || {
			count.fetch_add(1, Ordering::Relaxed);
		}));
		repaint.set_visible(true);
		repaint.set_frame_visible(true);
		repaint.request_frame();
		assert_eq!(wakes.load(Ordering::Relaxed), 1);
	}

	#[test]
	fn unchanged_thumbnail_sets_do_not_need_sync() {
		let last = [1, 2].into_iter().collect();
		let same = [1, 2].into_iter().collect();
		let changed = [1, 3].into_iter().collect();
		assert!(!thumbnail_set_changed(&last, &same));
		assert!(thumbnail_set_changed(&last, &changed));
		assert!(!renderer_write_needed(false));
		assert!(renderer_write_needed(true));
	}
}
