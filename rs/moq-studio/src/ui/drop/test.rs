use super::*;

#[test]
fn headless_pastes_only_the_runs_own_text() {
	let frame = eframe::Frame::_new_kittest();
	let mut dropping = Dropping::default();
	for text in [None, Some(""), Some("ordinary text")] {
		let err = dropping.paste(&frame, text, None).unwrap_err();
		assert!(err.to_string().contains("clipboard holds no layers"));
		// A desktop read always queues either files or a clipboard image.
		assert!(dropping.take_arrived().0.is_empty());
	}

	let url = url::Url::parse("https://example.org/overlay").unwrap();
	assert!(dropping.paste(&frame, Some(url.as_str()), None).unwrap().is_none());
	assert_eq!(dropping.take_arrived().0, [(Arrival::Page(url), None)]);
}
