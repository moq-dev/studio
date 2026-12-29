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
				path: format!("guests/{name}/camera.hang").parse().unwrap(),
			},
		);
		show.audio.insert(name.into(), Audio::default());
	}
	for (index, name) in ["alice", "bob", "alice", "bob"].into_iter().enumerate() {
		let mut draft = show.draft(format!("Place {name}"));
		draft.insert_item(&Layer::top(), index, Item::new(name, fill)).unwrap();
		draft.set_audio(name, Some(Audio::default().with_heard(true))).unwrap();
		let edit = draft.finish().unwrap();
		show.apply(&edit).unwrap();
		history.record(edit, None);
	}
	// Both the old and new anchors can disappear. Replacing the source of
	// an item can become an insertion or removal in the projected history.
	let mut commit = |draft: Draft| {
		let (next, edit) = draft.into_parts().unwrap();
		history.record(edit, None);
		next
	};
	let mut draft = show.draft("Restack");
	draft.move_item(&Layer::top(), 3, 0).unwrap();
	show = commit(draft);
	let mut draft = show.draft("Switch camera");
	draft
		.set_item(&Layer::top(), 1, {
			let mut item = show.top[1].clone();
			item.source = "bob".into();
			item
		})
		.unwrap();
	show = commit(draft);
	let mut draft = show.draft("New scene");
	let mut scene = moq_scene::Scene::new("Mix");
	scene.items = ["alice", "bob"].map(|name| Item::new(name, fill)).into();
	draft.insert_scene(1, scene).unwrap();
	show = commit(draft);
	let mut draft = show.draft("Rename");
	draft.rename_scene(1, "Pair").unwrap();
	show = commit(draft);
	let mut draft = show.draft("Delete scene");
	draft.remove_scene(1).unwrap();
	show = commit(draft);
	let mut draft = show.draft("Rebind source name");
	draft
		.set_source(
			"bob",
			Some(Source::Broadcast {
				path: "guestless".parse().unwrap(),
			}),
		)
		.unwrap();
	show = commit(draft);

	// Include an invited guest who never appeared in the show. Their
	// removal must leave even a completely undone history intact.
	let entries = history.entries().len();
	for guest in ["alice", "bob", "absent"] {
		let mut expected = Vec::new();
		for position in 0..=entries {
			history.seek(&mut show, position).unwrap();
			let mut projected = show.clone();
			let sources = room.sources_of(&show, guest);
			projected.top.retain(|item| !sources.contains(&item.source));
			for scene in &mut projected.scenes {
				scene.items.retain(|item| !sources.contains(&item.source));
			}
			for source in sources {
				if let Some(audio) = projected.audio.get_mut(&source) {
					audio.set_heard(false);
				}
			}
			// Item equality omits IDs, even when two identical cameras swap.
			if expected.last() != Some(&projected)
				|| expected.last().is_some_and(|last: &Collection| {
					last.top.iter().map(Item::id).ne(projected.top.iter().map(Item::id))
				}) {
				expected.push(projected);
			}
		}
		for position in 0..=entries {
			history.seek(&mut show, position).unwrap();
			let (mut current, mut filtered) = without_guest(&room, guest, &show, &history).unwrap();
			assert_eq!(current, expected[filtered.position()]);
			assert_eq!(filtered.entries().len(), expected.len() - 1);
			let surviving: Vec<_> = show
				.top
				.iter()
				.filter(|item| !room.sources_of(&show, guest).contains(&item.source))
				.map(Item::id)
				.collect();
			assert_eq!(current.top.iter().map(Item::id).collect::<Vec<_>>(), surviving);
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
