use std::time::Duration;

use crate::{Backoff, Config, Dialer, Endpoint, Error, Target};
use moq_mux::select;

fn rtmp(url: &str, key: &str) -> Result<Endpoint, Error> {
	Endpoint::rtmp(url.parse().unwrap(), key)
}

fn whip(url: &str) -> Result<Endpoint, Error> {
	Endpoint::whip(url.parse().unwrap())
}

#[test]
fn endpoints_are_checked_before_dialing() {
	for url in ["rtmp://h/live", "rtmps://h:1936/live/", "rtmp://[::1]/app"] {
		rtmp(url, "key").unwrap_or_else(|err| panic!("{url}: {err}"));
	}
	for url in [
		"http://h/live",
		"rtmp://h",
		"rtmp://h/",
		"rtmp://h/live/key",
		"rtmp://user@h/live",
		"rtmp://user:pass@h/live",
		"rtmp://h/live?token=1",
		"rtmp://h/live#1",
	] {
		assert!(rtmp(url, "key").is_err(), "{url}");
	}
	assert!(rtmp("rtmp://h/live", "").is_err());
	assert!(rtmp("rtmp://h/live", "  \t").is_err());
	assert!(rtmp("rtmp://h/live", "key\nvalue").is_err());

	for url in ["https://h/whip", "http://user:pass@h/whip?token=1"] {
		whip(url).unwrap_or_else(|err| panic!("{url}: {err}"));
	}
	assert!(whip("https://h/whip#secret").is_err());
	assert!(whip("rtmp://h/live").is_err());
}

/// A key or token never reaches a log or a window, even when the server quotes it.
#[test]
fn secrets_are_never_printed() {
	let endpoints = [
		rtmp("rtmp://h/live", "sekrit").unwrap(),
		whip("https://h/whip?key=sekrit").unwrap(),
		whip("https://h:8443/whip/sekrit").unwrap(),
		whip("https://user:sekrit@h/whip").unwrap(),
	];
	for endpoint in &endpoints {
		for printed in [endpoint.to_string(), format!("{endpoint:?}")] {
			assert!(!printed.contains("sekrit"), "{printed}");
		}
	}
	assert_eq!(endpoints[0].to_string(), "rtmp://h/live");
	assert_eq!(endpoints[2].to_string(), "https://h:8443");
	for key in ["sekrit", "sekrit?auth=sekrit"] {
		let endpoint = rtmp("rtmp://h/live", key).unwrap();
		for quoted in [key, "sekrit"] {
			let printed = endpoint.redact(format!("unknown stream {quoted}, or in use"));
			assert_eq!(printed, "unknown stream …, or in use");
		}
	}
	let nameless = rtmp("rtmp://h/live", "?auth=sekrit").unwrap();
	assert_eq!(nameless.redact("no stream name".into()), "no stream name");
	let endpoint = whip("https://user:sekrit@example.test/whip/secret?token=sekrit").unwrap();
	for message in [
		"POST https://user:sekrit@example.test/whip/secret?token=sekrit failed",
		"password sekrit failed",
		"path /whip/secret failed",
		"query token=sekrit failed",
	] {
		let redacted = endpoint.redact(message.into());
		assert!(!redacted.contains("sekrit"), "{redacted}");
		assert!(!redacted.contains("/whip/secret"), "{redacted}");
	}
}

#[test]
fn defaults_are_public_and_invalid_configs_fail_at_construction() {
	assert_eq!(Config::default().policy, kuic_sock::DialPolicy::public());
	for config in [
		Config {
			stall: Duration::ZERO,
			..Default::default()
		},
		Config {
			backoff: Backoff {
				initial: Duration::ZERO,
				..Default::default()
			},
			..Default::default()
		},
		Config {
			backoff: Backoff {
				initial: Duration::from_secs(2),
				max: Duration::from_secs(1),
			},
			..Default::default()
		},
	] {
		assert!(matches!(Dialer::new(config), Err(Error::Config(_))));
	}
}

#[test]
fn targets_require_a_rendition() {
	let endpoint = rtmp("rtmp://h/live", "key").unwrap();
	let target = Target::new(endpoint);
	assert!(matches!(
		target.with_renditions(select::Broadcast::default()),
		Err(Error::Config(_))
	));
}

/// Each failure in a row waits twice as long, less up to half, and never past the longest.
#[test]
fn backoff_doubles_up_to_its_longest() {
	let backoff = Backoff {
		initial: Duration::from_secs(1),
		max: Duration::from_secs(30),
	};
	for (failures, longest) in [(1, 1), (2, 2), (3, 4), (5, 16), (6, 30), (7, 30), (u32::MAX, 30)] {
		let longest = Duration::from_secs(longest);
		for _ in 0..100 {
			let delay = backoff.delay(failures);
			assert!((longest / 2..=longest).contains(&delay), "{failures}: {delay:?}");
		}
	}
}
