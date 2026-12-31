use super::*;
use std::path::Path;

const RTMP: Protocol = Protocol::Rtmp;
const WHIP: Protocol = Protocol::Whip;

fn read(protocol: Protocol, address: &str, key: &str) -> Result<(String, Option<String>), String> {
	typed(protocol, address, key, None).map(|typed| (typed.url.to_string(), typed.secret))
}

/// A destination at `url`, as the stream file keeps one.
fn saved(url: &str) -> Saved {
	Saved {
		id: Id::fresh(),
		name: "RTMP 1".into(),
		url: url.parse().unwrap(),
		on: true,
		audio: AudioCodec::Opus,
		encode: Encode::default(),
	}
}

#[test]
fn a_stream_key_never_stays_in_the_address() {
	let kept = |url: &str, key: &str| Ok((url.to_string(), Some(key.to_string())));
	assert_eq!(
		read(RTMP, " rtmps://a.example/live ", " key "),
		kept("rtmps://a.example/live", "key")
	);
	assert_eq!(
		read(RTMP, "rtmp://a.example/live/key", ""),
		kept("rtmp://a.example/live", "key"),
		"pasted whole"
	);
	assert_eq!(
		read(RTMP, "rtmp://a.example/live/key?auth=1", ""),
		kept("rtmp://a.example/live", "key?auth=1"),
		"with its query"
	);
	// Nothing says which part of a WHIP address is secret.
	let whole = "https://user:pass@a.example:8443/whip/key?token=1";
	assert_eq!(read(WHIP, whole, ""), kept("https://a.example:8443/", whole));
}

#[test]
fn an_address_that_cannot_work_says_why() {
	for (protocol, address, key) in [
		(RTMP, "", "key"),
		(RTMP, "a.example/live", "key"),
		(RTMP, "https://a.example/live", "key"),
		(RTMP, "rtmp://a.example", "key"),
		(RTMP, "rtmp://a.example/live", ""),
		(RTMP, "rtmp://a.example/live/extra", "key"),
		(WHIP, "rtmp://a.example/live", ""),
		(WHIP, "whip", ""),
	] {
		let err = read(protocol, address, key).expect_err(address);
		assert!(err.ends_with('.'), "{address}: {err}");
		assert!(!err.contains("extra"), "it may be a key: {err}");
	}
}

/// Leaving a saved destination's address alone keeps its secret, and moving it
/// asks for one, so a key typed for one server never reaches another.
#[test]
fn a_kept_secret_stays_with_its_server() {
	let rtmp = saved("rtmp://a.example/live");
	let keep = |address, key| typed(RTMP, address, key, Some(&rtmp)).map(|typed| typed.secret);
	assert_eq!(keep("rtmp://a.example/live", ""), Ok(None));
	assert_eq!(keep("rtmp://a.example/live", "new"), Ok(Some("new".into())));
	keep("rtmp://b.example/live", "").expect_err("another server");

	let whip = saved("https://a.example/");
	let keep = |address| typed(WHIP, address, "", Some(&whip)).map(|typed| typed.secret);
	assert_eq!(keep("https://a.example/"), Ok(None));
	assert_eq!(
		keep("https://a.example/whip/2"),
		Ok(Some("https://a.example/whip/2".into()))
	);
}

/// What is typed, saved, and read back is what is dialed.
#[test]
fn what_is_typed_is_what_is_dialed() {
	let dialed = |protocol, address: &str, key: &str| {
		let typed = typed(protocol, address, key, None).unwrap();
		endpoint(&typed.url, &typed.secret.unwrap()).unwrap()
	};
	let url = |text: &str| text.parse::<Url>().unwrap();
	assert_eq!(
		dialed(RTMP, "rtmp://a.example/live/key", ""),
		Endpoint::rtmp(url("rtmp://a.example/live"), "key").unwrap()
	);
	assert_eq!(
		dialed(WHIP, "https://a.example/whip?k=1", ""),
		Endpoint::whip(url("https://a.example/whip?k=1")).unwrap()
	);
}

#[test]
fn a_list_no_show_can_go_out_on_is_refused() {
	let one = saved("rtmp://a.example/live");
	validate(std::slice::from_ref(&one)).unwrap();
	validate(&[one.clone(), one.clone()]).expect_err("one id twice");
	validate(&[saved("ftp://a.example/")]).expect_err("not a protocol it speaks");
	let mut wrong = one;
	wrong.encode.lines = 3;
	validate(&[wrong]).expect_err("no encoder takes it");
}

#[test]
fn a_new_one_takes_the_first_free_name() {
	let mut taken = vec![saved("rtmp://a.example/live")];
	assert_eq!(name(RTMP, &taken), "RTMP 2");
	assert_eq!(name(WHIP, &taken), "WHIP 1");
	taken[0].name = "Mine".into();
	assert_eq!(name(RTMP, &taken), "RTMP 1");
}

/// A hand-written file needs only what has no default.
#[test]
fn the_file_fills_in_what_it_leaves_out() {
	let text = "id = \"a\"\nname = \"RTMP 1\"\nurl = \"rtmp://a.example/live\"\nencode = {}";
	let saved: Saved = toml::from_str(text).unwrap();
	assert!(saved.on);
	assert_eq!(saved.audio, AudioCodec::Opus);
	assert!(!toml::to_string(&saved).unwrap().contains("audio"));
	assert_eq!(saved.encode.preset(), Some("1080p60"));
	assert_eq!(
		toml::from_str::<Saved>(&toml::to_string(&saved).unwrap()).unwrap(),
		saved
	);
}

#[test]
fn only_rtmp_takes_aac() {
	for scheme in ["rtmp", "rtmps", "https"] {
		let mut server = saved(&format!("{scheme}://a.example/live"));
		server.audio = AudioCodec::Aac;
		let text = toml::to_string(&server).unwrap();
		assert!(text.contains("audio = \"aac\""));
		let decoded: Saved = toml::from_str(&text).unwrap();
		assert_eq!(decoded, server);
		let valid = validate(&[decoded]);
		if scheme == "https" {
			assert!(valid.unwrap_err().to_string().contains("WHIP"));
		} else {
			valid.unwrap();
		}
	}
}

#[test]
fn credentials_stay_out_of_the_web_folder() {
	let dir = tempfile::tempdir().unwrap();
	let web = dir.path().join("dist");
	std::fs::create_dir_all(web.join("shows")).unwrap();
	let check = |path: &str| check_private(&dir.path().join(path), Some(&web), "--destinations").is_ok();
	assert!(check("show.destinations.toml"));
	assert!(check("dist/../show.destinations.toml"));
	assert!(!check("dist/show.destinations.toml"));
	assert!(!check("dist/shows/show.destinations.toml"));
	assert!(!check("dist"));
	assert!(check_private(&web.join("show.destinations.toml"), None, "--destinations").is_ok());
	assert!(check_private(Path::new("show.destinations.toml"), Some(&web), "--destinations").is_ok());
}

#[cfg(unix)]
#[test]
fn dangling_parent_symlink_into_the_web_folder_is_refused() {
	let dir = tempfile::tempdir().unwrap();
	let web = dir.path().join("dist");
	std::fs::create_dir_all(&web).unwrap();
	let link = dir.path().join("link");
	std::os::unix::fs::symlink(web.join("missing"), &link).unwrap();
	assert!(check_private(&link.join("secrets.toml"), Some(&web), "--room-key").is_err());
}

#[cfg(unix)]
#[test]
fn symlinked_credentials_into_the_web_folder_are_refused() {
	let dir = tempfile::tempdir().unwrap();
	let web = dir.path().join("dist");
	std::fs::create_dir_all(&web).unwrap();
	let link = dir.path().join("show.destinations.toml");
	std::os::unix::fs::symlink(web.join("credentials.toml"), &link).unwrap();
	assert!(check_private(&link, Some(&web), "--destinations").is_err());
}
