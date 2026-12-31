use std::time::Duration;

use crate::guests::tests::{Relay, key};

/// A first dial the relay refuses is dialed again, so remote sources arrive once it is accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sources_arrive_after_the_first_dial_fails() {
	const TIMEOUT: Duration = Duration::from_secs(20);
	let relay = Relay::start().await;
	let client = relay.settings.clone().init(Default::default()).unwrap();
	let late = key("show/guests", &[""], &[""]);
	let claims = moq_auth::Claims::default()
		.with_subscribe([moq_auth::Prefix::all()])
		.with_publish([moq_auth::Prefix::all()]);
	let url = relay.dial(&late, claims);

	let origin = moq_tokio::origin::spawn();
	let sources = origin.consume();
	let following = tokio::spawn(super::follow_sources(
		client.clone().with_subscriber(origin),
		url.clone(),
	));
	let refused = client.clone().with_reconnect(false).connect(url.clone()).await;
	assert!(refused.is_err(), "the relay does not trust the key yet");

	relay.trust(&late);
	let guest = moq_tokio::origin::spawn();
	let _camera = guest.route("camera.hang", Default::default()).unwrap();
	let _camera_relay = client.with_publisher(&guest).connect(url).await.unwrap();
	kio::clock::timeout(TIMEOUT, sources.follow("camera.hang", None).unwrap().available())
		.await
		.expect("the source reaches the studio")
		.unwrap()
		.expect("an instance");
	following.abort();
}

#[test]
fn output_path_flags_override_defaults() {
	let args = super::Args::parse(
		[
			"--destinations",
			"private.toml",
			"--media-dir",
			"media",
			"--recordings",
			"video",
			"demo.toml",
		]
		.into_iter()
		.map(Into::into),
	)
	.unwrap();
	assert_eq!(args.destinations.as_deref(), Some(std::path::Path::new("private.toml")));
	assert_eq!(args.media_dir.as_deref(), Some(std::path::Path::new("media")));
	assert_eq!(args.recordings, std::path::Path::new("video"));
	assert_eq!(args.scene.as_deref(), Some(std::path::Path::new("demo.toml")));
}

#[test]
fn private_media_paths_cover_co_located_state() {
	let paths = super::private_media_paths(
		Some(std::path::Path::new("shows/demo.toml")),
		Some(std::path::Path::new("shows/demo.destinations.toml")),
		Some(std::path::Path::new("keys/room.jwk")),
		Some(std::path::Path::new("keys/tls.pem")),
	);
	assert!(paths.iter().any(|path| path.ends_with("shows/demo.destinations.toml")));
	assert!(paths.iter().any(|path| path.ends_with("keys/room.jwk")));
	assert!(paths.iter().any(|path| path.ends_with("keys/tls.pem")));
	assert!(paths.iter().any(|path| path.ends_with("shows/.moq-studio")));
	assert!(paths.iter().any(|path| path.ends_with("keys/room.guests.toml")));
}

#[test]
fn cli_errors_are_readable_and_redact_url_credentials() {
	let error = match super::Args::parse(
		["--relay", "relay.example/show?jwt=private"]
			.into_iter()
			.map(Into::into),
	) {
		Ok(_) => panic!("the invalid relay should fail"),
		Err(error) => error.to_string(),
	};
	assert!(!error.contains("private"), "{error}");
	assert!(error.contains("invalid value '[redacted]' for '--relay'"), "{error}");

	let error = match super::Args::parse(["--scnee"].into_iter().map(Into::into)) {
		Ok(_) => panic!("the unknown flag should fail"),
		Err(error) => error.to_string(),
	};
	assert!(error.contains("unexpected argument '--scnee' found"), "{error}");
}

#[test]
fn private_destination_flag_is_explicit() {
	let default = super::Args::parse(std::iter::empty()).unwrap();
	assert!(!default.allow_private_destinations);
	let enabled = super::Args::parse(["--allow-private-destinations"].into_iter().map(Into::into)).unwrap();
	assert!(enabled.allow_private_destinations);
}

#[test]
fn every_parser_flag_is_in_the_startup_documentation() {
	let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
	let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
	let help = super::Args::help_text();
	for flag in super::ParsedArgs::spec()
		.root
		.flags
		.iter()
		.flat_map(|meta| meta.flag.longs)
	{
		assert!(
			readme.contains(&format!("--{flag}")),
			"parser flag --{flag} is missing from README.md"
		);
		assert!(
			help.contains(&format!("--{flag}")),
			"parser flag --{flag} is missing from --help"
		);
	}
}

#[tokio::test(start_paused = true)]
async fn guest_flags_keep_hosted_invites_unless_the_join_page_is_explicit() {
	let dir = tempfile::tempdir().unwrap();
	let web = dir.path().join("dist");
	std::fs::create_dir(&web).unwrap();
	let key_file = dir.path().join("room.jwk");
	let signer = key("show/guests", &[""], &[""]);
	signer.to_file(&key_file).unwrap();
	for (serve, override_page) in [(false, false), (true, false), (true, true)] {
		let mut flags = vec![
			"--relay",
			"https://relay.example/show?jwt=private",
			"--room",
			"guests",
			"--room-key",
			key_file.to_str().unwrap(),
		];
		let hosted = "https://join.studio.moq.dev/join/";
		let local = "http://localhost:8080/join/";
		if serve {
			flags.extend(["--web-dir", web.to_str().unwrap()]);
		}
		if override_page {
			flags.extend(["--join-page", local, "--guest-expiry", "1m"]);
		}
		let mut args = super::Args::parse(flags.into_iter().map(Into::into)).unwrap();
		args.guests
			.prepare(args.relay.as_ref(), None, args.api.web_dir.as_deref())
			.unwrap();
		let room = args.guests.load(args.relay.as_ref()).unwrap().unwrap();
		let invite = room.invite("Alice Smith").unwrap();
		let mut page = invite.link;
		assert!(!page.as_str().contains("private"));
		let fields: std::collections::BTreeMap<_, _> = url::form_urlencoded::parse(page.fragment().unwrap().as_bytes())
			.into_owned()
			.collect();
		page.set_fragment(None);
		assert_eq!(page.as_str(), if override_page { local } else { hosted });
		let claims = signer.verify(&fields["jwt"]).unwrap();
		let lifetime = claims
			.expires
			.unwrap()
			.saturating_duration_since(claims.issued.unwrap());
		let expiry = if override_page {
			crate::guests::MIN_EXPIRY
		} else {
			crate::guests::DEFAULT_EXPIRY
		};
		assert!((expiry..=expiry + Duration::from_secs(1)).contains(&lifetime));
	}
}
