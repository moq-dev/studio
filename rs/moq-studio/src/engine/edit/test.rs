use super::*;
use proptest::prelude::*;

proptest! {
	#[test]
	fn patches_follow_identity_and_undo(
		steps in prop::collection::vec((0usize..3, 0usize..4, any::<bool>(), prop::option::of(any::<u64>())), 1..24)
	) {
		let mut setup = Collection::new().draft("setup");
		setup
			.set_source(
				"cam",
				Some(Source::Broadcast {
					path: "cam".parse().unwrap(),
				}),
			)
			.unwrap();
		for index in 0..3 {
			setup
				.insert_item(&moq_scene::Layer::top(), index, Item::new("cam", Rect::default()))
				.unwrap();
		}
		let (mut show, _) = setup.into_parts().unwrap();
		let items = |show: &Collection| {
			show.items_by_id(LayerId::Top)
				.unwrap()
				.iter()
				.map(|i| (i.id(), i.visible))
				.collect::<Vec<_>>()
		};
		let mut expected = items(&show);
		for (from, to, visible, gesture) in steps {
			let before = expected.clone();
			let id = before[from].0;
			let patch = ItemPatch {
				visible: Some(visible),
				index: Some(to),
				gesture,
				..Default::default()
			};
			let result = Mutation::PatchItem(id, patch).draft(&show);
			if to == before.len() {
				prop_assert!(result.is_err());
				prop_assert_eq!(items(&show), before);
				continue;
			}
			let (draft, actual) = result.unwrap();
			prop_assert_eq!(actual, gesture);
			let (next, edit) = draft.into_parts().unwrap();
			expected.remove(from);
			expected.insert(to, (id, visible));
			prop_assert_eq!(items(&next), expected.clone());
			let mut restored = next.clone();
			restored.apply(&edit.inverse()).unwrap();
			prop_assert_eq!(items(&restored), before);
			show = next;
		}
	}
}

proptest! {
	#[test]
	fn audio_policy_and_source_replacement(heard in any::<bool>(), muted in any::<bool>(),
		pan in -2.0f32..=2., gesture in prop::option::of(any::<u64>())) {
		let camera = Source::Broadcast {
			path: "cam".parse().unwrap(),
		};
		let (create, _) = Mutation::PutSource("cam".into(), camera, None)
			.draft(&Collection::new())
			.unwrap();
		let (show, _) = create.into_parts().unwrap();
		let patch = AudioPatch {
			heard: Some(heard),
			muted: Some(muted),
			pan: Some(pan),
			gesture,
			..Default::default()
		};
		let result = Mutation::PatchAudio("cam".into(), patch).draft(&show);
		if !heard && !muted {
			let Err(err) = result else {
				panic!("invalid patch accepted")
			};
			prop_assert!(matches!(err.downcast_ref(), Some(Rejected::HeardMuted)));
		} else if pan.abs() > 1. {
			let Err(err) = result else {
				panic!("invalid patch accepted")
			};
			prop_assert!(matches!(err.downcast_ref(), Some(Rejected::InvalidAudio)));
		} else {
			let (update, id) = result.unwrap();
			prop_assert_eq!(id, gesture);
			let (show, _) = update.into_parts().unwrap();
			let audio = &show.audio()["cam"];
			prop_assert_eq!((audio.heard(), audio.muted(), audio.pan()), (heard, muted, pan));
			let silent = Source::Color {
				color: moq_scene::Rgba([255; 4]),
			};
			let (replace, _) = Mutation::PutSource("cam".into(), silent, None).draft(&show).unwrap();
			let (mut after, edit) = replace.into_parts().unwrap();
			prop_assert!(!after.audio().contains_key("cam"));
			after.apply(&edit.inverse()).unwrap();
			prop_assert_eq!(after, show);
		}
	}
}

// Every structural draft must undo to the exact scene and item identities
// the caller used, even after moving a renamed duplicate.
fn apply(show: &mut Collection, mutation: Mutation) {
	let (draft, _) = mutation.draft(show).unwrap();
	let (next, edit) = draft.into_parts().unwrap();
	let mut restored = next.clone();
	restored.apply(&edit.inverse()).unwrap();
	assert_eq!(&restored, show);
	for (before, after) in show.scenes().iter().zip(restored.scenes()) {
		assert_eq!(before.id(), after.id());
		assert!(before.items.iter().map(Item::id).eq(after.items.iter().map(Item::id)));
	}
	*show = next;
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(32))]
	#[test]
	fn structural_drafts(name in "[a-z]{1,8}", copies in 2..6usize, width in 1u32..4096, first in any::<bool>()) {
		let mut show = Collection::new();
		apply(&mut show, Mutation::PatchShow(ShowPatch { width: Some(width * 2), ..Default::default() }));
		prop_assert_eq!(show.canvas().width(), width * 2);
		let index = usize::from(!first);
		apply(&mut show, Mutation::CreateScene(CreateScene { name: name.clone(), index: Some(index) }));
		let original = show.scenes()[index].id();
		prop_assert_eq!(&show.scenes()[index].name, &name);
		apply(&mut show, Mutation::PutSource("ink".into(), Source::Color { color: moq_scene::Rgba([0; 4]) }, None));
		let item = Item::new("ink", Rect::default());
		let placed = item.id();
		apply(&mut show, Mutation::AddItem(LayerId::Scene(original), item, None, None));
		prop_assert_eq!(show.scenes()[index].items[0].id(), placed);
		for n in 1..=copies {
			apply(&mut show, Mutation::DuplicateScene { id: original, name: None, index: None, gesture: None });
			let copy = &show.scenes()[index + 1];
			let suffix = if n == 1 { String::new() } else { format!(" {n}") };
			prop_assert_eq!(&copy.name, &format!("{name} copy{suffix}"));
			prop_assert_ne!(copy.id(), original);
			prop_assert_ne!(copy.items[0].id(), placed);
		}
		let copy = show.scenes()[index + 1].id();
		apply(&mut show, Mutation::PatchScene(copy, ScenePatch { name: Some("moved copy".into()), index: Some(0) }));
		prop_assert_eq!(show.scenes()[0].id(), copy);
		prop_assert_eq!(&show.scenes()[0].name, "moved copy");
		apply(&mut show, Mutation::DeleteScene(copy));
		prop_assert!(show.scene("moved copy").is_none());
		apply(&mut show, Mutation::DeleteItem(placed));
		prop_assert!(show.scene(&name).unwrap().items.is_empty());
		apply(&mut show, Mutation::DeleteSource("ink".into()));
		prop_assert!(show.scenes().iter().all(|s| s.items.is_empty()));
		prop_assert!(!show.sources().contains_key("ink"));
	}
}
