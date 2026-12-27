use super::*;
use crate::record::Recorder;
use crate::stream::Credentials;
use Setting::{Destinations, Guests};

fn load(dir: &Path) -> Stream {
	Stream::load(
		&dir.join("show.toml"),
		Default::default(),
		Default::default(),
		Default::default(),
		Credentials::memory(),
	)
	.unwrap()
}

/// Control completion independently of when the worker finishes.
fn submit(editor: &mut StreamEditor, stream: &Stream, recorder: &Recorder, expected: Setting) {
	let (pane, saved, tokens) = editor.next(stream).expect("an edit to save");
	assert_eq!(pane, expected);
	let mut copy = stream.clone();
	assert!(editor.start(Writer::Autosave(pane), !tokens.is_empty(), || {
		Task::Done(
			copy.save(saved, &tokens, recorder)
				.map(|()| copy)
				.map_err(|err| format!("{err:#}")),
		)
	}));
}

fn finish(editor: &mut StreamEditor) -> Stream {
	editor.poll().unwrap().2.unwrap()
}

#[tokio::test]
async fn only_unchanged_submitted_edits_settle() {
	let dir = tempfile::tempdir().unwrap();
	let recorder = Recorder::idle(dir.path());
	let stream = load(dir.path());
	let mut editor = StreamEditor::new(stream.saved());
	assert!(editor.next(&stream).is_none());
	editor.relay = "https://relay.example/anon?jwt=secret".into();
	editor.mark(Field::Relay);
	editor.on_demand = true;
	editor.mark(Field::OnDemand);
	submit(&mut editor, &stream, &recorder, Destinations);
	assert!(editor.next(&stream).is_none());
	editor.on_demand = false;
	editor.mark(Field::OnDemand);
	editor.broadcast = "friday".into();
	editor.mark(Field::Broadcast);
	let stream = finish(&mut editor);
	assert!(stream.on_demand());
	assert_eq!(editor.relay, "https://relay.example/anon", "the token was stripped");
	assert!(!editor.on_demand, "returning to the pre-save value is a new edit");
	submit(&mut editor, &stream, &recorder, Destinations);
	editor.relay = "https://next.example/".into();
	editor.mark(Field::Relay);
	let stream = finish(&mut editor);
	assert_eq!(stream.broadcast(), "friday");
	assert!(!stream.on_demand());
	assert_eq!(editor.relay, "https://next.example/");
	submit(&mut editor, &stream, &recorder, Destinations);
	let stream = finish(&mut editor);
	assert!(!editor.edited(Destinations));
	assert!(editor.next(&stream).is_none());
	assert_eq!(load(dir.path()).saved(), stream.saved());
}

#[tokio::test]
async fn a_refused_guest_room_retries_after_a_relay_lands() {
	let dir = tempfile::tempdir().unwrap();
	let recorder = Recorder::idle(dir.path());
	let stream = load(dir.path());
	let mut editor = StreamEditor::new(stream.saved());
	editor.room = "guests".into();
	editor.mark(Field::Room);
	submit(&mut editor, &stream, &recorder, Guests);
	assert!(editor.poll().unwrap().2.is_err());
	assert!(editor.failure(Guests).unwrap().contains("both a room and a room key"));
	assert!(editor.next(&stream).is_none());
	editor.retry(Guests);
	assert_eq!(editor.next(&stream).unwrap().0, Guests);

	editor.relay = "https://relay.example/".into();
	editor.mark(Field::Relay);
	submit(&mut editor, &stream, &recorder, Destinations);
	let stream = finish(&mut editor);
	assert_eq!(stream.relay().unwrap().as_str(), "https://relay.example/");
	assert_eq!(stream.saved().room, None);
	assert_eq!(editor.room, "guests");
	submit(&mut editor, &stream, &recorder, Guests);
	assert!(editor.poll().unwrap().2.is_err());
	assert!(editor.next(&stream).is_none());
	let key = dir.path().join("room.jwk");
	crate::guests::tests::key("guests", &[""], &[""]).to_file(&key).unwrap();
	editor.pick_key(&key);
	submit(&mut editor, &stream, &recorder, Guests);
	let stream = finish(&mut editor);
	assert_eq!(stream.saved().room.as_deref(), Some("guests"));
	assert!(!editor.edited(Guests));
}

#[tokio::test]
async fn a_missing_relay_is_fixed_without_retyping_the_room() {
	let dir = tempfile::tempdir().unwrap();
	let recorder = Recorder::idle(dir.path());
	let stream = load(dir.path());
	let mut editor = StreamEditor::new(stream.saved());
	editor.room = "guests".into();
	editor.mark(Field::Room);
	let key = dir.path().join("room.jwk");
	crate::guests::tests::key("guests", &[""], &[""]).to_file(&key).unwrap();
	editor.pick_key(&key);
	submit(&mut editor, &stream, &recorder, Guests);
	assert!(editor.poll().unwrap().2.is_err());
	assert!(editor.failure(Guests).unwrap().contains("relay"));
	assert!(editor.next(&stream).is_none());
	editor.relay = "https://relay.example/".into();
	editor.mark(Field::Relay);
	submit(&mut editor, &stream, &recorder, Destinations);
	let stream = finish(&mut editor);
	assert!(stream.saved().room.is_none());
	submit(&mut editor, &stream, &recorder, Guests);
	let stream = finish(&mut editor);
	assert_eq!(stream.saved().room.as_deref(), Some("guests"));
	assert!(editor.next(&stream).is_none());
}

#[test]
fn all_writers_exclude_each_other_before_starting_work() {
	let writers = [
		Writer::Autosave(Destinations),
		Writer::Autosave(Guests),
		Writer::Recording,
		Writer::GoLive,
		Writer::Servers,
	];
	for first in writers {
		let mut editor = StreamEditor::new(&Saved::default());
		let (tx, rx) = std::sync::mpsc::channel();
		assert!(editor.start(first, false, || Task::Running(rx)));
		for second in writers {
			assert!(!editor.start(second, false, || panic!("started {second:?} during {first:?}")));
			assert_eq!(editor.saving(), Some(first.pane()));
			assert!(editor.poll().is_none());
		}
		tx.send(Err("refused".into())).unwrap();
		assert_eq!(editor.poll().unwrap().0, first);
		assert_eq!(editor.saving(), None);
	}
}

#[test]
fn a_failed_write_suppresses_only_the_unchanged_draft() {
	let dir = tempfile::tempdir().unwrap();
	let stream = load(dir.path());
	let mut editor = StreamEditor::new(stream.saved());
	editor.relay = "invalid".into();
	editor.mark(Field::Relay);
	assert!(editor.stuck(&stream));
	assert!(editor.next(&stream).is_none());
	editor.relay = "https://a.example/".into();
	editor.mark(Field::Relay);
	assert!(!editor.stuck(&stream));
	let refuse = |editor: &mut StreamEditor| {
		assert_eq!(editor.next(&stream).unwrap().0, Destinations);
		assert!(editor.start(Writer::Autosave(Destinations), false, || Task::Done(Err(
			"refused".into()
		))));
	};
	refuse(&mut editor);
	editor.relay = "https://b.example/".into();
	editor.mark(Field::Relay);
	assert!(editor.poll().unwrap().2.is_err());
	assert!(!editor.stuck(&stream));
	refuse(&mut editor);
	assert!(editor.poll().unwrap().2.is_err());
	editor.settle(stream.saved());
	assert_eq!(editor.relay, "https://b.example/");
	assert!(editor.stuck(&stream));
	assert!(editor.next(&stream).is_none());
	editor.relay.clear();
	editor.mark(Field::Relay);
	assert!(editor.next(&stream).is_none());
	assert!(!editor.edited(Destinations));
	editor.relay = "https://b.example/".into();
	editor.mark(Field::Relay);
	refuse(&mut editor);
}

#[tokio::test]
async fn a_partial_edit_keeps_its_token_until_cleared_or_readdressed() {
	let dir = tempfile::tempdir().unwrap();
	let recorder = Recorder::idle(dir.path());
	let mut stream = load(dir.path());
	let relay = |address: &str| Saved {
		relay: Some(address.parse().unwrap()),
		..Saved::default()
	};
	stream.save(relay("https://a.example/"), &[], &recorder).unwrap();
	let mut editor = StreamEditor::new(stream.saved());
	editor.relay_token = "secret".into();
	editor.mark(Field::RelayToken);
	editor.failover = "invalid".into();
	editor.mark(Field::Failover);
	stream.save(relay("https://b.example/"), &[], &recorder).unwrap();
	assert!(editor.start(Writer::GoLive, false, || Task::Done(Ok(stream))));
	let stream = finish(&mut editor);
	assert_eq!(editor.relay, "https://a.example/");
	assert_eq!(editor.failover, "invalid");
	editor.relay_token.clear();
	editor.mark(Field::RelayToken);
	editor.failover = "https://c.example/".into();
	editor.mark(Field::Failover);
	let (_, saved, _) = editor.next(&stream).unwrap();
	assert_eq!(saved.relay, stream.saved().relay);
	assert_eq!(editor.relay, "https://b.example/");
	editor.relay_token = "secret".into();
	editor.forget_relay_token = true;
	editor.mark(Field::RelayToken);
	editor.failover_token = "other".into();
	editor.mark(Field::FailoverToken);
	let (_, _, tokens) = editor.next(&stream).unwrap();
	assert_eq!(tokens.len(), 2);
	assert_eq!(
		tokens[0],
		(stream.relay().unwrap().clone().into(), Some("secret".into()))
	);
	submit(&mut editor, &stream, &recorder, Destinations);
	editor.relay = "https://d.example/".into();
	editor.mark(Field::Relay);
	assert!(editor.relay_token.is_empty() && !editor.forget_relay_token);
	editor.failover_token = "new".into();
	editor.mark(Field::FailoverToken);
	let stream = finish(&mut editor);
	let (_, saved, tokens) = editor.next(&stream).unwrap();
	assert_eq!(saved.relay.unwrap().as_str(), "https://d.example/");
	assert_eq!(
		tokens,
		[(stream.failover().unwrap().clone().into(), Some("new".into()))]
	);
}

#[test]
fn undo_leaves_only_other_edits_and_keeps_an_explicit_default() {
	let dir = tempfile::tempdir().unwrap();
	let saved = Saved {
		room: Some("room".into()),
		room_key: Some("room.jwk".into()),
		guest_expiry: Some(crate::guests::DEFAULT_EXPIRY),
		..Saved::default()
	};
	std::fs::write(dir.path().join("show.stream.toml"), toml::to_string(&saved).unwrap()).unwrap();
	let stream = load(dir.path());
	let mut editor = StreamEditor::new(stream.saved());
	assert!(editor.next(&stream).is_none());
	editor.expiry *= 2;
	editor.mark(Field::GuestExpiry);
	assert_eq!(editor.next(&stream).unwrap().1.guest_expiry, Some(editor.expiry));
	editor.expiry = crate::guests::DEFAULT_EXPIRY;
	editor.mark(Field::GuestExpiry);
	editor.room = "another".into();
	editor.mark(Field::Room);
	editor.page = "https://studio.example/join/".into();
	editor.mark(Field::JoinPage);
	assert!(editor.start(Writer::Autosave(Guests), false, || Task::Done(Err("refused".into()))));
	assert!(editor.poll().unwrap().2.is_err());
	editor.room = "room".into();
	editor.mark(Field::Room);
	let (_, next, _) = editor.next(&stream).unwrap();
	assert_eq!(next.room, saved.room);
	assert_eq!(next.guest_expiry, saved.guest_expiry);
	assert!(next.join_page.is_some());
	editor.page.clear();
	editor.mark(Field::JoinPage);
	assert!(editor.next(&stream).is_none());
	assert!(!editor.edited(Guests));
}
