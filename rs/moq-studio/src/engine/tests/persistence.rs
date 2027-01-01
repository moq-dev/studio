//! Exercise the public store and the same status projection as the actor.
use super::*;
use crate::destinations::{Change, DestinationError, Store};
use proptest::prelude::*;
use serde_json::json;
use std::fs;

#[derive(Debug, Clone, Copy)]
enum Action {
	Add,
	Update,
	Remove,
	Edit,
	Delete,
	Chmod,
	Reload,
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(32))]
	#[test]
	fn persistence_compares_the_last_saved_bytes(
		actions in prop::collection::vec((
			prop::sample::select(vec![Action::Add, Action::Update, Action::Remove, Action::Edit,
				Action::Delete, Action::Chmod, Action::Reload]), any::<bool>(), any::<u16>()), 1..16),
		nonce in any::<u64>(),
	) {
		let dir = tempfile::tempdir().unwrap();
		let private = dir.path().join("destinations.toml");
		let show = dir.path().join("show.toml");
		let mut store = Store::load(private.clone()).unwrap();
		let mut saved = None;
		let mut scene = None;
		let secret = format!("credential-{nonce:016x}");
		// Always start with a successful write and end by probing both CAS gates.
		let add = (Action::Add, false, 0);
		for (i, (action, whip, index)) in std::iter::once(add).chain(actions).chain([add]).enumerate() {
			match action {
				Action::Edit => {
					for path in [&private, &show] {
						fs::write(path, format!("# external {i}\n")).unwrap();
					}
					continue;
				}
				Action::Delete => {
					for path in [&private, &show] {
						if path.exists() { fs::remove_file(path).unwrap(); }
					}
					continue;
				}
				Action::Chmod => {
					#[cfg(unix)]
					if private.exists() {
						use std::os::unix::fs::PermissionsExt;
						for path in [&private, &show] {
							fs::set_permissions(path, fs::Permissions::from_mode(0o640)).unwrap();
						}
					}
					continue;
				}
				Action::Reload => {
					store = Store::load(private.clone()).unwrap();
					saved = fs::read(&private).ok();
					scene = fs::read(&show).ok();
					continue;
				}
				_ => {}
			}
			let before = fs::read(&private).ok();
			let old = fs::read(&show).ok();
			let text = format!("show {i}");
			let wrote = autosave::write_file_if_unchanged(&show, &text, scene.as_deref()).unwrap();
			prop_assert_eq!(wrote, old == scene);
			if wrote { scene = Some(text.into_bytes()); }
			prop_assert_eq!(fs::read(&show).ok(), if wrote { scene.clone() } else { old });

			let key = format!("{secret}-{i}");
			let (patch, endpoint) = if whip {
				let url = format!("https://host.test/whip/{key}?token={key}");
				(json!({"kind":"whip","url":url}), moq_egress::Endpoint::whip(url.parse().unwrap()).unwrap())
			} else {
				let url = "rtmp://host.test/live";
				(json!({"kind":"rtmp","url":url,"stream_key":key}), moq_egress::Endpoint::rtmp(url.parse().unwrap(), key).unwrap())
			};
			let patch = serde_json::from_value(patch).unwrap();
			let mut expected: Vec<_> = store.entries().map(|(_, endpoint)| endpoint).collect();
			let at = usize::from(index) % expected.len().max(1);
			let id = store.settings().nth(at).map(|s| s.id.as_str().to_owned());
			let change = match (action, id) {
				(Action::Update, Some(id)) => {
					expected[at] = endpoint;
					Change::Update(id, patch)
				}
				(Action::Remove, Some(id)) => {
					expected.remove(at);
					Change::Remove(id)
				}
				_ => {
					expected.push(endpoint);
					Change::Add(patch)
				}
			};
			prop_assert!(!format!("{:?}", change).contains(&secret), "change leaked credential");
			let result = store.clone().changed(change);
			if before != saved {
				let error = result.err().expect("overwrote external change");
				assert!(matches!(error.downcast_ref(), Some(DestinationError::External)));
				assert!(!format!("{error:?} {error}").contains(&secret));
				prop_assert_eq!(fs::read(&private).ok(), before);
				continue;
			}
			store = result.unwrap();
			saved = Some(fs::read(&private).unwrap());
			#[cfg(unix)] {
				use std::os::unix::fs::PermissionsExt;
				prop_assert_eq!(private.metadata().unwrap().permissions().mode() & 0o777, 0o600);
			}
			let outputs = outputs::Outputs::new(private.clone(), DialPolicy::public()).unwrap();
			assert!(store.entries().eq(outputs.store.entries()));
			assert!(outputs.store.entries().map(|(_, endpoint)| endpoint).eq(expected));
			let statuses = outputs.snapshot();
			assert_eq!(statuses.len(), store.settings().count());
			let mut public = format!("{statuses:?} {}", serde_json::to_string(&statuses).unwrap());
			for (settings, endpoint) in store.entries() {
				public.push_str(&format!("{settings:?} {endpoint} {endpoint:?}"));
			}
			prop_assert!(!public.contains(&secret));
		}
	}
}
