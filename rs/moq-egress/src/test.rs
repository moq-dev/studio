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
	assert_eq!(
		rtmp("rtmp://h/live", "key").unwrap(),
		rtmp("rtmp://h/live/", "key").unwrap()
	);
	assert!(rtmp("rtmp://h:0/live", "key").is_err());
	assert!(whip("https://h:0/whip").is_err());
	assert_ne!(whip("https://h/whip").unwrap(), whip("https://h/whip/").unwrap());
	for url in [
		"http://h/live",
		"rtmp://h",
		"rtmp://h/",
		"rtmp://h/live/key",
		"rtmp://user@h/live",
		"rtmp://user:pass@h/live",
		"rtmp://h/live?token=1",
		"rtmp://h/live#1",
		"rtmp://bad%20host/live",
		"rtmp://bad..host/live",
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
	let query = rtmp("rtmp://h/live", "cam?token=token-9f8e7d").unwrap();
	assert_eq!(query.redact("invalid token=token-9f8e7d".into()), "invalid token=…");
	for key in ["cam?sig=ab%2Bcd%3D%3D", "cam?sig=abc+def", "cam?sekrit"] {
		let endpoint = rtmp("rtmp://h/live", key).unwrap();
		let quoted = key.split_once('?').unwrap().1;
		assert!(!endpoint.redact(format!("invalid {quoted}")).contains(quoted), "{key}");
	}
	let endpoint = whip("https://us%65r:sek%72it@example.test/whip/%73ecret?token=sek%72it&sig=ab%2Bcd+ef").unwrap();
	for credential in ["us%65r", "user", "ab%2Bcd+ef", "ab+cd+ef", "ab+cd ef"] {
		assert_eq!(endpoint.redact(credential.into()), "…");
	}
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
	let tiny = Backoff {
		initial: Duration::from_nanos(1),
		max: Duration::from_secs(30),
	};
	assert!(tiny.delay(1) > Duration::ZERO);
	assert_eq!(
		tiny.delay_range(40),
		Duration::from_secs(15).as_nanos()..=tiny.max.as_nanos()
	);
	let saturated = Backoff {
		initial: Duration::MAX,
		max: Duration::MAX,
	};
	assert_eq!(*saturated.delay_range(u32::MAX).end(), Duration::MAX.as_nanos());
	assert!(saturated.delay(u32::MAX) >= Duration::MAX / 2);
}

use proptest::prelude::*;

fn duration() -> impl Strategy<Value = Duration> {
	prop_oneof![
		Just(Duration::MAX),
		Just(Duration::from_nanos(1)),
		(any::<u64>(), 0..1_000_000_000u32).prop_map(|(s, ns)| Duration::new(s, ns)),
	]
}

proptest! {
	#[test]
	fn backoff_stays_in_the_capped_jitter_window(
		a in duration(), b in duration(), failures in prop_oneof![0..100u32, any::<u32>()],
	) {
		let backoff = Backoff { initial: a.min(b), max: a.max(b) };
		let mut upper = backoff.initial;
		// Even doubling a single nanosecond 94 times exceeds Duration::MAX.
		for _ in 1..failures.min(95) {
			upper = upper.saturating_mul(2).min(backoff.max);
		}
		let sample = backoff.delay(failures);
		prop_assert!(sample <= upper && sample.as_nanos() * 2 >= upper.as_nanos());
		prop_assert_eq!(backoff.delay_range(failures), upper.as_nanos().div_ceil(2)..=upper.as_nanos());
	}

	#[test]
	fn endpoint_components_are_private(
		app in "[a-zA-Z0-9_-]{1,16}", secure in any::<bool>(), port in 1..=u16::MAX,
		parts in prop::array::uniform4("[a-zA-Z0-9 _+?&=/é]{1,16}"),
	) {
		use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
		let plain = std::array::from_fn::<_, 4, _>(|i| format!("credential{i}-{}", parts[i]));
		let [user, pass, name, token] = plain.each_ref().map(|p| utf8_percent_encode(p, NON_ALPHANUMERIC).to_string());
		let scheme = if secure { "rtmps" } else { "rtmp" };
		let base = format!("{scheme}://h:{port}/{app}");
		let key = format!("{name}?sig={token}");
		let stream = rtmp(&base, &key).unwrap();
		prop_assert_eq!(&stream, &rtmp(&format!("{base}/"), &key).unwrap());
		prop_assert!(rtmp(&format!("{base}/{name}"), &key).is_err(), "accepted invalid endpoint");
		let scheme = if secure { "https" } else { "http" };
		let address = format!("{scheme}://{user}:{pass}@h:{port}/{name}?sig={token}");
		let http = whip(&address).unwrap();
		prop_assert!(whip(&format!("{address}#fragment")).is_err(), "accepted invalid endpoint");
		prop_assert_ne!(&http, &whip(&address.replace("?sig", "/?sig")).unwrap());
		for endpoint in [&stream, &http] {
			let printed = format!("{endpoint:?} {endpoint}");
			for (i, raw) in [&user, &pass, &name, &token].into_iter().enumerate() {
				if i < 2 && endpoint == &stream { continue; }
				for value in [raw, &plain[i]] {
					prop_assert!(!printed.contains(value));
					let quote = if i == 2 && endpoint == &http { format!("/{value}") } else { value.clone() };
					prop_assert_eq!(endpoint.redact(format!("refused {quote}")), "refused …");
				}
			}
		}
	}
}
