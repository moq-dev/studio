//! Compare the incremental history projection to filtering complete snapshots.
//! The oracle never rewrites a change, a successor anchor or a route delta.
use super::*;
use crate::Rect;
use proptest::prelude::*;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
	show: Collection,
	heard: BTreeSet<String>,
	// Collection equality deliberately ignores both kinds of identity.
	scenes: Vec<SceneId>,
	items: Vec<Id>,
}

fn snapshot(show: &Collection, heard: &BTreeSet<String>) -> Snapshot {
	Snapshot {
		show: show.clone(),
		heard: heard.clone(),
		scenes: show.scenes().iter().map(Scene::id).collect(),
		items: show
			.layers()
			.flat_map(|(_, items)| items.iter().map(Item::id))
			.collect(),
	}
}

fn excluded(source: &Source) -> bool {
	matches!(source, Source::Broadcast{path} if path.as_ref().starts_with("guest/"))
}

fn strip(show: &Collection, heard: &BTreeSet<String>) -> Snapshot {
	let mut graph = show.graph().clone();
	let keep = |name: &String| !excluded(&graph.sources[name]);
	for items in graph.scenes.iter_mut().map(|s| &mut s.items).chain([&mut graph.top]) {
		items.retain(|i| keep(&i.source));
	}
	for (name, audio) in &mut graph.audio {
		if !keep(name) {
			audio.set_heard(false);
		}
	}
	let heard = heard.iter().filter(|n| keep(n)).cloned().collect();
	snapshot(&Collection::from_graph(graph, 0, 0).unwrap(), &heard)
}

fn camera(guest: bool) -> Source {
	Source::Broadcast {
		path: if guest { "guest/camera" } else { "local/camera" }.parse().unwrap(),
	}
}

#[derive(Clone, Copy, Debug)]
enum Op {
	Insert,
	Rename,
	MoveScene,
	DeleteScene,
	Place,
	Patch,
	MoveItem,
	DeleteItem,
	Put,
	DeleteSource,
	Audio,
	Route,
	Canvas,
	Fade,
}

fn operation() -> impl Strategy<Value = (Op, usize, usize, bool, bool)> {
	use Op::*;
	(
		prop::sample::select(vec![
			Insert,
			Rename,
			MoveScene,
			DeleteScene,
			Place,
			Patch,
			MoveItem,
			DeleteItem,
			Put,
			DeleteSource,
			Audio,
			Route,
			Canvas,
			Fade,
		]),
		0usize..=255,
		0usize..=255,
		any::<bool>(),
		any::<bool>(),
	)
}

// Choose indices against the current graph, so shrunk sequences stay valid.
fn change(
	show: &Collection,
	heard: &mut BTreeSet<String>,
	n: usize,
	(op, a, b, flag, first): (Op, usize, usize, bool, bool),
) -> (Collection, Edit) {
	let mut draft = show.draft(n.to_string());
	let count = show.scenes().len();
	let index = a % count;
	let layer = if flag {
		Layer::top()
	} else {
		Layer::scene(&show.scenes()[index].name)
	};
	let items = show.items(&layer).unwrap();
	let from = b % items.len().max(1);
	let name = if first { "a" } else { "b" };
	let available = show.sources().contains_key(name);
	let item = || Item::new(name, Rect::fill(&show.canvas()));
	match op {
		Op::Insert => draft.insert_scene(a % (count + 1), Scene::new(format!("scene{n}"))),
		Op::Rename => draft.rename_scene(index, format!("renamed{n}")),
		Op::MoveScene => draft.move_scene(index, b % count),
		Op::DeleteScene if count > 1 => draft.remove_scene(index),
		Op::DeleteSource if available => {
			heard.remove(name);
			draft.remove_source(name)
		}
		Op::Put => {
			heard.remove(name);
			draft.set_source(name, Some(camera(a.is_multiple_of(2))))
		}
		Op::Audio if available => draft.set_audio(
			name,
			Some(
				Audio::default()
					.with_heard(a.is_multiple_of(2))
					.with_muted(b.is_multiple_of(2)),
			),
		),
		Op::Route if available => {
			if !heard.remove(name) {
				heard.insert(name.into());
			}
			Ok(())
		}
		Op::Canvas => draft.set_canvas(Canvas::new(2 * (a as u32 + 1), 2 * (b as u32 + 1), 30).unwrap()),
		Op::Fade => draft.set_transition(Transition::fade(Duration::from_millis(a as u64 + 1)).unwrap()),
		Op::Patch if !items.is_empty() && available => {
			let mut changed = items[from].clone();
			changed.visible = !changed.visible;
			changed.source = name.to_owned();
			draft.set_item(&layer, from, changed)
		}
		Op::MoveItem if !items.is_empty() => draft.move_item(&layer, from, a % items.len()),
		Op::DeleteItem if !items.is_empty() => draft.remove_item(&layer, from).map(drop),
		_ if available => draft.insert_item(&layer, b % (items.len() + 1), item()),
		_ => draft.set_source(name, Some(camera(flag))),
	}
	.unwrap();
	draft.into_parts().unwrap()
}

proptest! {
	#[test]
	fn edit_inverse_and_projected_history(ops in prop::collection::vec(operation(), 1..=24), cursor in any::<usize>()) {
		let mut setup = Collection::new().draft("setup");
		for (n, name) in ["a", "b"].iter().enumerate() {
			setup.set_source(name, Some(camera(n == 0))).unwrap();
			for layer in [Layer::top(), Layer::scene("Scene")] {
				setup
					.insert_item(&layer, n, Item::new(*name, Rect::default()))
					.unwrap();
			}
		}
		let (mut show, _) = setup.into_parts().unwrap();
		let mut history = History::new();
		let mut heard = BTreeSet::new();
		let mut states = vec![snapshot(&show, &heard)];
		for (i, op) in ops.into_iter().enumerate() {
			let before = heard.clone();
			let (next, edit) = change(&show, &mut heard, i, op);
			let mut replay = show.clone();
			replay.apply(&edit).unwrap();
			prop_assert_eq!(snapshot(&replay, &heard), snapshot(&next, &heard));
			replay.apply(&edit.inverse()).unwrap();
			prop_assert_eq!(snapshot(&replay, &before), snapshot(&show, &before));
			let routes = heard
				.symmetric_difference(&before)
				.map(|s| (s.clone(), heard.contains(s)))
				.collect();
			history.record_routed(edit, None, routes);
			show = next;
			let current = snapshot(&show, &heard);
			if states.last() != Some(&current) {
				states.push(current);
			}
			prop_assert_eq!(history.position() + 1, states.len());
		}
		for state in states.iter().rev().skip(1) {
			prop_assert!(history.undo(&mut show).unwrap().is_some());
			prop_assert_eq!(&snapshot(&show, &state.heard), state);
		}
		prop_assert!(history.undo(&mut show).unwrap().is_none());
		for state in states.iter().skip(1) {
			prop_assert!(history.redo(&mut show).unwrap().is_some());
			prop_assert_eq!(&snapshot(&show, &state.heard), state);
		}
		prop_assert!(history.redo(&mut show).unwrap().is_none());
		let cursor = cursor % states.len();
		let mut expected = Vec::new();
		let mut projected_cursor = 0;
		for i in (0..states.len()).rev().chain(0..states.len()) {
			history.seek_routed(&mut show, &mut heard, i).unwrap();
			prop_assert_eq!(&snapshot(&show, &heard), &states[i]);
		}
		for (i, state) in states.iter().enumerate() {
			let projected = strip(&state.show, &state.heard);
			if expected.last() != Some(&projected) {
				expected.push(projected);
			}
			if i == cursor {
				projected_cursor = expected.len() - 1;
			}
		}
		history.seek_routed(&mut show, &mut heard, cursor).unwrap();
		let mut filtered = history.without_placements(&show, excluded).unwrap();
		let Snapshot {
			mut show, mut heard, ..
		} = strip(&show, &heard);
		prop_assert_eq!(filtered.position(), projected_cursor);
		prop_assert_eq!(filtered.entries().len() + 1, expected.len());
		for i in (0..=projected_cursor)
			.rev()
			.chain(0..expected.len())
			.chain((0..expected.len()).rev())
		{
			filtered.seek_routed(&mut show, &mut heard, i).unwrap();
			prop_assert_eq!(&snapshot(&show, &heard), &expected[i]);
		}
	}
}

// Every step edits the same caption in two layers and optionally moves a
// guest. Adjacent matching gestures must undo to the start of the run,
// including after the guest is stripped from both sides of the cursor.
proptest! {
	#![proptest_config(ProptestConfig::with_cases(48))]
	#[test]
	fn gesture_projection(steps in prop::collection::vec((prop::option::of(0u64..3),any::<bool>(), 0u8..5),2..14), cursor in any::<usize>()) {
		let mut setup = Collection::new().draft("setup");
		setup.set_source("guest", Some(camera(true))).unwrap();
		setup
			.set_source("caption", Some(Source::Text(Text::new("title").unwrap())))
			.unwrap();
		setup
			.set_source("scene", Some(Source::Scene { scene: "Scene".into() }))
			.unwrap();
		for (index, name) in ["caption", "guest", "scene"].into_iter().enumerate() {
			setup
				.insert_item(&Layer::top(), index, Item::new(name, Rect::default()))
				.unwrap();
		}
		setup
			.insert_item(&Layer::scene("Scene"), 0, Item::new("caption", Rect::default()))
			.unwrap();
		let (mut show, _) = setup.into_parts().unwrap();
		let mut history = History::new();
		let mut previous = None;
		let heard = BTreeSet::new();
		let mut states = vec![snapshot(&show, &heard)];
		for (i, (gesture, move_guest, scene)) in steps.into_iter().enumerate() {
			let mut draft = show.draft("title");
			draft
				.set_text("caption", Text::new("x".repeat(i + 1)).unwrap())
				.unwrap();
			let structural = scene < 2 && show.sources().contains_key("scene");
			if structural {
				match scene {
					0 => draft.rename_scene(0, format!("scene {i}")).unwrap(),
					1 => draft.remove_scene(0).unwrap(),
					_ => {}
				}
			}
			if move_guest {
				let mut guest = show.top()[1].clone();
				guest.rect.x += 1.;
				draft.set_item(&Layer::top(), 1, guest).unwrap();
			}
			let (next, edit) = draft.into_parts().unwrap();
			history.record(edit, gesture);
			// Structural edits always occupy their own undo step.
			let mergeable = gesture.filter(|_| !structural);
			if mergeable.is_some() && mergeable == previous {
				states.pop();
			}
			states.push(snapshot(&next, &heard));
			prop_assert_eq!(history.position() + 1, states.len());
			previous = mergeable;
			show = next;
		}
		let cursor = cursor % states.len();
		history.seek(&mut show, cursor).unwrap();
		let mut filtered = history.without_placements(&show, excluded).unwrap();
		let mut clean = strip(&show, &heard).show;
		for i in (0..states.len()).rev().chain(0..states.len()) {
			history.seek(&mut show, i).unwrap();
			filtered.seek(&mut clean, i).unwrap();
			prop_assert_eq!(snapshot(&show, &heard), states[i].clone());
			prop_assert_eq!(snapshot(&clean, &heard), strip(&states[i].show, &heard));
		}
	}
}
