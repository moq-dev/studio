//! Remove a set of sources from the mix across undo and redo. Follow only
//! placement order and audio, once in each direction from the cursor. No
//! historical collections are constructed or replayed.
use super::*;

impl History {
	/// Return the history for a collection with matching placements removed
	/// and their audio gates cleared. Retains unrelated changes and pending redo.
	pub fn without_placements(&self, show: &Collection, exclude: impl Fn(&Source) -> bool) -> Result<Self, Error> {
		let current = Order {
			layers: show
				.scenes()
				.iter()
				.map(|s| (LayerId::Scene(s.id), s.items.clone()))
				.chain([(LayerId::Top, show.top().to_vec())])
				.collect(),
			excluded: show
				.sources()
				.iter()
				.filter(|(_, source)| exclude(source))
				.map(|(name, _)| name.clone())
				.collect(),
			audio: show.audio().clone(),
		};
		let mut result = self.clone();
		let (done, pending) = result.entries.make_contiguous().split_at_mut(self.position);
		let mut previous = current.clone();
		for entry in done.iter_mut().rev() {
			previous.strip_routes(entry, true);
			entry.edit = previous.filter(entry.edit.inverse(), &exclude)?.inverse();
			previous.strip_routes(entry, false);
		}
		let mut next = current;
		for entry in pending {
			next.strip_routes(entry, false);
			entry.edit = next.filter(entry.edit.clone(), &exclude)?;
			next.strip_routes(entry, true);
		}
		result.compact();
		Ok(result)
	}

	/// A new session clears earlier Hear choices without discarding gain or mute edits.
	pub fn clear_heard(&mut self, names: &BTreeSet<String>) {
		for entry in &mut self.entries {
			entry.routes.retain(|name, _| !names.contains(name));
			for change in &mut entry.edit.changes {
				if let Change::Audio { name, before, after } = change
					&& names.contains(name)
				{
					for audio in before.iter_mut().chain(after) {
						audio.heard = false;
					}
				}
			}
		}
		self.compact();
	}

	fn compact(&mut self) {
		for entry in &mut self.entries {
			entry.edit.changes.retain(|change| !change.is_noop());
		}
		self.position = self.entries.range(..self.position).filter(|e| !e.is_empty()).count();
		self.entries.retain(|e| !e.is_empty());
	}
}

#[derive(Clone)]
struct Order {
	layers: BTreeMap<LayerId, Vec<Item>>,
	excluded: BTreeSet<String>,
	audio: BTreeMap<String, Audio>,
}

impl Order {
	// A route may belong to a different source on each side of a PUT.
	// Strip it on the side where undo or redo would turn it on.
	fn strip_routes(&self, entry: &mut Entry, after: bool) {
		entry
			.routes
			.retain(|name, enabled| *enabled != after || !self.excluded.contains(name));
	}

	fn filter(&mut self, mut edit: Edit, exclude: &impl Fn(&Source) -> bool) -> Result<Edit, Error> {
		let changes = std::mem::take(&mut edit.changes);
		for mut change in changes {
			let visible = |item: &Item| !self.excluded.contains(&item.source);
			match &mut change {
				Change::Scene { scene, insert, .. } => {
					let layer = LayerId::Scene(scene.id);
					if *insert {
						self.layers.insert(layer, scene.items.clone());
					} else {
						self.layers.remove(&layer);
					}
					scene.items.retain(visible);
				}
				Change::Item {
					layer,
					id,
					next,
					before,
					after,
				} => {
					let items = self
						.layers
						.get_mut(layer)
						.ok_or_else(|| conflict("missing layer".into()))?;
					let at = if before.is_some() {
						let at = position(items, Some(*id), |i| i.id)?;
						items.remove(at);
						at
					} else {
						position(items, *next, |i| i.id)?
					};
					*next = items[at..].iter().find(|i| visible(i)).map(|i| i.id);
					if let Some(item) = after.as_deref() {
						items.insert(at, item.clone());
					}
					if before.as_deref().is_some_and(|i| !visible(i)) {
						*before = None;
					}
					if after.as_deref().is_some_and(|i| !visible(i)) {
						*after = None;
					}
				}
				Change::MoveItem {
					layer,
					id,
					before,
					after,
				} => {
					let items = self
						.layers
						.get_mut(layer)
						.ok_or_else(|| conflict("missing layer".into()))?;
					let from = position(items, Some(*id), |i| i.id)?;
					let item = items.remove(from);
					let to = position(items, *after, |i| i.id)?;
					let anchor = |at: usize| items[at..].iter().find(|i| visible(i)).map(|i| i.id);
					*before = anchor(from);
					*after = anchor(to);
					let keep = visible(&item);
					items.insert(to, item);
					if !keep {
						continue;
					}
				}
				Change::Audio { name, before, after } => {
					if let Some(audio) = after.as_ref() {
						self.audio.insert(name.clone(), audio.clone());
					} else {
						self.audio.remove(name);
					}
					if self.excluded.contains(name) {
						for audio in before.iter_mut().chain(after) {
							audio.heard = false;
						}
					}
				}
				Change::Source { name, after, .. } => {
					// Reusing a name can turn an existing placement into a guest
					// or back. Only that boundary needs extra insertions/removals.
					let hide = after.as_ref().is_some_and(exclude);
					if hide != self.excluded.contains(name) {
						if hide {
							edit.changes.extend(self.removals(name));
							self.excluded.insert(name.clone());
						} else {
							self.excluded.remove(name);
							edit.changes
								.extend(self.removals(name).into_iter().rev().map(|c| c.inverse()));
						}
					}
				}
				_ => {}
			}
			edit.changes.push(change);
		}
		Ok(edit)
	}

	fn removals(&self, name: &str) -> Vec<Change> {
		let mut changes = Vec::new();
		for (&layer, items) in &self.layers {
			let mut visible = items
				.iter()
				.filter(|item| !self.excluded.contains(&item.source))
				.peekable();
			while let Some(item) = visible.next() {
				if item.source == name {
					changes.push(Change::Item {
						layer,
						id: item.id,
						next: visible.peek().map(|i| i.id),
						before: Some(Box::new(item.clone())),
						after: None,
					});
				}
			}
		}
		if let Some(audio) = self.audio.get(name)
			&& audio.heard
		{
			changes.push(Change::Audio {
				name: name.to_owned(),
				before: Some(audio.clone()),
				after: Some(Audio {
					heard: false,
					..audio.clone()
				}),
			});
		}
		changes
	}
}
