use super::*;

#[test]
fn headless_pastes_only_the_runs_own_text() {
	let frame = eframe::Frame::_new_kittest();
	let mut dropping = Dropping::default();
	for text in [None, Some(""), Some("ordinary text")] {
		assert!(dropping.paste(&frame, text, None).is_none());
		// A desktop read always queues either files or a clipboard image.
		assert!(dropping.take_arrived().0.is_empty());
	}

	let url = url::Url::parse("https://example.org/overlay").unwrap();
	assert!(dropping.paste(&frame, Some(url.as_str()), None).is_none());
	assert_eq!(dropping.take_arrived().0, [(Arrival::Page(url), None)]);
}
