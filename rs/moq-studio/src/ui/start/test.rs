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
	for named in [None, Some("Display")] {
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

#[test]
fn web_addresses_get_a_safe_scheme() {
	assert_eq!(
		parse_web_url(" example.com ").unwrap().unwrap().as_str(),
		"https://example.com/"
	);
	assert_eq!(
		parse_web_url("192.168.1.20:8080").unwrap().unwrap().as_str(),
		"http://192.168.1.20:8080/"
	);
	assert_eq!(
		parse_web_url("studio.local/path").unwrap().unwrap().as_str(),
		"http://studio.local/path"
	);
	assert_eq!(
		parse_web_url("localhost:3000").unwrap().unwrap().as_str(),
		"http://localhost:3000/"
	);
	assert_eq!(
		parse_web_url("[::1]:8080").unwrap().unwrap().as_str(),
		"http://[::1]:8080/"
	);
	assert_eq!(
		parse_web_url("file:///tmp/page").unwrap_err(),
		"Use an http:// or https:// address"
	);
	assert_eq!(parse_web_url("http://").unwrap_err(), "Enter a valid web address");
}

#[test]
fn quick_start_copy_only_promises_file_drops_when_supported() {
	for browser in [false, true] {
		assert!(quick_start_line(true, browser).contains("drop"));
		assert!(!quick_start_line(false, browser).contains("drop"));
	}
}
