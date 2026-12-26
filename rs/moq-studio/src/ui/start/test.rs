use super::*;

/// A card names what it adds only when it found one, and a failed listing
/// says so and why, whatever the card calls its device.
#[test]
fn a_failed_listing_never_looks_ready() {
	let display = Pick {
		name: "Built-in display".into(),
		source: Source::Display { id: Some("1".into()) },
		size: None,
	};
	for named in [None, Some("Display or app")] {
		let line = |devices: Option<Result<Vec<Pick>, String>>| device_line(devices.as_ref(), None, named);
		let found = named.unwrap_or("Built-in display").to_string();
		assert_eq!(line(Some(Ok(vec![display.clone()]))), (true, found, None));
		assert_eq!(line(Some(Ok(Vec::new()))), (false, "None found".into(), None));
		assert_eq!(line(None), (false, "Looking…".into(), None));
		let failed = "timed out".to_string();
		assert_eq!(
			line(Some(Err(failed.clone()))),
			(true, "Try again".into(), Some(failed))
		);
		let unbuilt = "rebuild with `--features capture`".to_string();
		assert_eq!(
			line(Some(Err(unbuilt.clone()))),
			(false, "Unavailable".into(), Some(unbuilt))
		);
	}
}
