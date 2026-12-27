use super::*;

fn saved(protocol: Protocol, address: &str) -> Saved {
	let typed = destinations::typed(protocol, address, "key", None).unwrap();
	Saved {
		id: destinations::Id::fresh(),
		name: "Server".into(),
		url: typed.url,
		on: true,
		audio: AudioCodec::Opus,
		encode: Encode::default(),
	}
}

#[test]
fn audio_is_independent_of_the_picture_preset() {
	let mut server = rtmp();
	server.audio = AudioCodec::Aac;
	let mut form = Editing::change(server.clone()).unwrap();
	form.encode = PRESETS[2].1;
	let (edited, token) = form.read(&[server]).unwrap();
	assert_eq!(edited.audio, AudioCodec::Aac);
	assert_eq!(token, None);
	let status = standing(&edited, false, None, true);
	if cfg!(any(target_os = "macos", windows)) {
		assert_eq!(status.said, "720p60, 4.5 Mb/s, AAC");
		assert_eq!(uploads(&[edited], true), [Rate::from_kbps(4628)]);
	} else {
		assert_eq!(status.said, "AAC unavailable");
		assert!(status.why.unwrap().contains("macOS or Windows"));
		assert!(uploads(&[edited], true).is_empty());
	}
}

fn rtmp() -> Saved {
	saved(Protocol::Rtmp, "rtmps://live.example.com/app")
}

#[test]
fn settings_read_as_a_broadcaster_names_them() {
	assert_eq!(summary(&Encode::default()), "1080p60, 6.0 Mb/s");
	let encode = Encode {
		format: Format::Portrait,
		codec: Codec::Av1,
		lines: 720,
		framerate: 30,
		bitrate: 900,
		..Encode::default()
	};
	assert_eq!(summary(&encode), "720p30 portrait AV1, 900 kb/s");
}

/// Only a server sent at another rate than before is dialed again, and never
/// one waiting for a portrait picture the show has not got.
#[test]
fn a_new_frame_rate_reconnects_only_those_it_changes() {
	let at = |framerate, on| {
		let mut saved = Saved { on, ..rtmp() };
		saved.encode.framerate = framerate;
		saved
	};
	let servers = [at(60, true), at(50, true), at(30, true), at(60, false)];
	assert_eq!(reconnects(&servers, false, 60, 60), None);
	assert_eq!(reconnects(&servers, false, 60, 120), None);
	let one = reconnects(&servers, false, 60, 50).unwrap();
	assert!(one.starts_with("One RTMP or WHIP server reconnects"), "{one}");
	let two = reconnects(&servers, false, 60, 30).unwrap();
	assert!(two.starts_with("2 RTMP or WHIP servers reconnect"), "{two}");
	assert_eq!(reconnects(&servers, false, 30, 60), Some(two));
	let mut portrait = at(60, true);
	portrait.encode.format = Format::Portrait;
	assert_eq!(reconnects(&[portrait.clone()], false, 60, 30), None);
	assert!(reconnects(&[portrait], true, 60, 30).is_some());
}

/// Only what going live would upload counts toward the connection: sound with
/// each, and none that is off or has no picture.
#[test]
fn only_what_is_sent_is_uploaded() {
	let on = rtmp();
	let off = Saved { on: false, ..rtmp() };
	let mut tall = rtmp();
	tall.encode.format = Format::Portrait;
	let servers = [on.clone(), off, tall, on];
	let each = Rate::from_kbps(6128);
	assert_eq!(uploads(&servers, false), [each, each]);
	assert_eq!(uploads(&servers, true), [each, each, each]);
}

/// Off air a destination says how it would be sent, never that it works, since
/// nothing has tried it.
#[test]
fn a_destination_says_how_it_is_doing() {
	let mut server = rtmp();
	let said = |server: &Saved, on_air, sending: Option<Sending>| {
		let sending = sending.map(|state| health::Destination::new(server.id.clone(), "Server", state));
		let standing = standing(server, on_air, sending.as_ref(), false);
		(standing.said, standing.why)
	};
	let good = |text: &str| (text.to_string(), None);
	let bad = |text: &str, why: &str| (text.to_string(), Some(why.to_string()));
	assert_eq!(said(&server, false, None), good("1080p60, 6.0 Mb/s"));
	assert_eq!(said(&server, true, None), good("Connecting"));
	assert_eq!(said(&server, true, Some(Sending::Live)), good("Live"));
	let retrying = Sending::Retrying("it dropped".into());
	assert_eq!(said(&server, true, Some(retrying)), bad("Reconnecting", "it dropped"));
	let failed = Sending::Failed("it has no key".into());
	assert_eq!(said(&server, true, Some(failed)), bad("Stopped", "it has no key"));
	server.encode.format = Format::Portrait;
	assert_eq!(said(&server, false, None), bad("No portrait picture", NO_PORTRAIT));
	server.on = false;
	assert_eq!(said(&server, true, None), good("Off"));
	assert_eq!(sentence(NO_PORTRAIT), format!("{NO_PORTRAIT}."));
	assert_eq!(sentence("it has no key"), "It has no key.");
}

/// A change keeps the destination's identity, its key unless another is typed,
/// and its switch as it is now, not as it was when the form opened.
#[test]
fn the_form_reads_as_typed() {
	let before = rtmp();
	let mut form = Editing::change(before.clone()).unwrap();
	assert_eq!(
		form.read(std::slice::from_ref(&before)).unwrap(),
		(before.clone(), None)
	);
	form.name = "  ".into();
	form.key = " another ".into();
	let off = Saved {
		on: false,
		..before.clone()
	};
	let (after, token) = form.read(std::slice::from_ref(&off)).unwrap();
	assert_eq!((after.name.as_str(), after.on), ("RTMP 1", false));
	assert_eq!(
		token,
		Some((Account::Destination(before.id.clone()), Some("another".into())))
	);
	form.encode.bitrate = 1;
	assert!(form.read(&[]).unwrap_err().contains("bitrate"));

	let mut form = Editing::add(Protocol::Whip, std::slice::from_ref(&before));
	assert_eq!(form.name, "WHIP 1");
	form.read(&[]).expect_err("no address yet");
	form.address = "https://whip.example.com/in/secret".into();
	let (added, token) = form.read(&[]).unwrap();
	assert!(added.on && added.id != before.id);
	assert_eq!(added.url.as_str(), "https://whip.example.com/");
	assert_eq!(token.unwrap().1.as_deref(), Some("https://whip.example.com/in/secret"));
}
