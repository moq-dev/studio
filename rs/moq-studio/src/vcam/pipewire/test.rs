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
fn offers_dma_buf_before_shared_memory() {
	let dma = format_dmabuf(Size::new(1280, 720), 30);
	let object = spa::pod::Pod::from_bytes(&dma).unwrap().as_object().unwrap();
	assert!(
		object
			.find_prop(spa::utils::Id(FormatProperties::VideoModifier.as_raw()))
			.is_some()
	);
	let shared = format(Size::new(1280, 720), 30);
	let object = spa::pod::Pod::from_bytes(&shared).unwrap().as_object().unwrap();
	assert!(
		object
			.find_prop(spa::utils::Id(FormatProperties::VideoModifier.as_raw()))
			.is_none()
	);
}

#[test]
fn owned_picture_reuses_the_previous_slot() {
	let shared = Shared::default();
	let mut picture = Picture::default();
	let first = picture.replace_owned(vec![1; 4], &shared);
	assert!(first.is_empty());
	let pointer = picture.rgba.as_ptr();
	let second = picture.replace_owned(vec![2; 4], &shared);
	assert_eq!(second.as_ptr(), pointer);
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
	let (_, sent) = node.write_owned(vec![1; 4]).unwrap();
	if sent {
		shared.sent.fetch_add(1, Ordering::Relaxed);
	}
	assert_eq!(counts(), (0, 0));
	let (_, sent) = node.write_owned(vec![2; 4]).unwrap();
	if sent {
		shared.sent.fetch_add(1, Ordering::Relaxed);
	}
	assert_eq!(counts(), (0, 1));
	{
		let mut picture = node.slot.picture.lock().unwrap();
		assert_eq!(picture.rgba, [2; 4]);
		picture.sent(&shared);
		picture.sent(&shared);
	}
	assert_eq!(counts(), (1, 1));
	let (_, sent) = node.write_owned(vec![3; 4]).unwrap();
	if sent {
		shared.sent.fetch_add(1, Ordering::Relaxed);
	}
	assert_eq!(counts(), (1, 1));
	drop(node);
	assert_eq!(counts(), (1, 2));
}
