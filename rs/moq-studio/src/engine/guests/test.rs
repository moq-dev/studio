use super::*;
use crate::guests::tests::{EXPIRY, key};

/// Compare both directions with an independent projection of every layer
/// after deleting one guest, including edits at shifted indices.
#[test]
fn revocation_keeps_unrelated_items_undoable() {
	let room = Room::new(
		&"https://relay.example/show".parse().unwrap(),
		"guests",
		key("show/guests", &[""], &[""]),
		"https://studio.example/join/".parse().unwrap(),
		EXPIRY,
	)
	.unwrap();
	let mut show = Collection::new();
	let mut history = History::new();
	let fill = moq_scene::Rect::fill(&show.canvas);
	for name in ["alice", "bob"] {
		show.sources.insert(
			name.into(),
			Source::Broadcast {
				path: format!("guests/{name}/camera.hang"),
			},
		);
		show.audio.insert(name.into(), Audio::default());
	}
	for (index, name) in ["alice", "bob", "alice", "bob"].into_iter().enumerate() {
		let mut draft = show.draft(format!("Place {name}"));
		draft.insert_item(&Layer::top(), index, Item::new(name, fill)).unwrap();
		draft.hear(name).unwrap();
		let edit = draft.finish().unwrap();
		show.apply(&edit).unwrap();
		history.record(edit, None);
	}
	// Include an invited guest who never appeared in the show. Their
	// removal must leave even a completely undone history intact.
	let entries = history.entries().len();
	for guest in ["alice", "bob", "absent"] {
		let mut expected = Vec::new();
		for position in 0..=entries {
			history.seek(&mut show, position).unwrap();
			let mut projected = show.clone();
			projected.top.retain(|item| item.source != guest);
			if let Some(audio) = projected.audio.get_mut(guest) {
				audio.heard = false;
			}
			if expected.last() != Some(&projected) {
				expected.push(projected);
			}
		}
		for position in 0..=entries {
			history.seek(&mut show, position).unwrap();
			let (mut current, mut filtered) = without_guest(&room, guest, &show, &history).unwrap();
			assert_eq!(current, expected[filtered.position()]);
			assert_eq!(
				current.top.len(),
				show.top.iter().filter(|item| item.source != guest).count()
			);
			for state in expected[..filtered.position()].iter().rev() {
				filtered.undo(&mut current).unwrap().unwrap();
				assert_eq!(&current, state);
			}
			assert!(filtered.undo(&mut current).unwrap().is_none());
			for state in expected.iter().skip(1) {
				filtered.redo(&mut current).unwrap().unwrap();
				assert_eq!(&current, state);
			}
			assert!(filtered.redo(&mut current).unwrap().is_none());
		}
	}
}
