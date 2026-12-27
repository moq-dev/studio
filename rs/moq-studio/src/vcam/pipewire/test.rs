use super::*;

#[test]
fn offers_full_range_srgb() {
	let offer = format(Size::new(1280, 720), 30);
	let mut info = VideoInfoRaw::new();
	info.parse(spa::pod::Pod::from_bytes(&offer).unwrap()).unwrap();
	assert_eq!(info.format(), VideoFormat::RGBA);
	assert_eq!(info.color_range(), spa::sys::SPA_VIDEO_COLOR_RANGE_0_255);
	assert_eq!(info.color_primaries(), spa::sys::SPA_VIDEO_COLOR_PRIMARIES_BT709);
	assert_eq!(info.transfer_function(), spa::sys::SPA_VIDEO_TRANSFER_SRGB);
}

#[test]
fn accounts_once_per_picture_even_when_the_graph_repeats_or_skips_one() {
	let shared = Arc::new(Shared::default());
	let (wake, _messages) = pw::channel::channel();
	let mut node = Node {
		slot: Arc::default(),
		wake,
		thread: None,
		shared: shared.clone(),
	};
	let counts = || {
		(
			shared.sent.load(Ordering::Relaxed),
			shared.dropped.load(Ordering::Relaxed),
		)
	};
	super::super::write(&mut node, &[1; 4], &shared).unwrap();
	assert_eq!(counts(), (0, 0));
	super::super::write(&mut node, &[2; 4], &shared).unwrap();
	assert_eq!(counts(), (0, 1));
	{
		let mut picture = node.slot.picture.lock().unwrap();
		assert_eq!(picture.rgba, [2; 4]);
		picture.sent(&shared);
		picture.sent(&shared);
	}
	assert_eq!(counts(), (1, 1));
	super::super::write(&mut node, &[3; 4], &shared).unwrap();
	assert_eq!(counts(), (1, 1));
	drop(node);
	assert_eq!(counts(), (1, 2));
}
