//! How a [`Transition::Move`](crate::Transition::Move) pairs, stacks, and
//! mixes the items of the scenes it takes program between.

use std::borrow::Borrow;
use std::collections::HashMap;

use crate::collection::{Filter, Item};

/// Which item of `entering` each visible item of `leaving` pairs with, and
/// the other way: each visible item of `entering` takes the first visible
/// item of `leaving` that `same` matches and no earlier one took.
pub(crate) fn pair<A: Borrow<Item>, B: Borrow<Item>>(
	leaving: &[A],
	entering: &[B],
	same: impl Fn(&Item, &Item) -> bool,
) -> (Vec<Option<usize>>, Vec<Option<usize>>) {
	let mut left = vec![None; leaving.len()];
	let mut entered = vec![None; entering.len()];
	for (index, item) in entering.iter().enumerate() {
		let item = item.borrow();
		if !item.visible {
			continue;
		}
		let pair = (0..leaving.len()).find(|&at| {
			let old = leaving[at].borrow();
			left[at].is_none() && old.visible && same(old, item)
		});
		if let Some(at) = pair {
			left[at] = Some(index);
			entered[index] = Some(at);
		}
	}
	(left, entered)
}

/// `old`'s filters `progress` of the way to `new`'s, or `None` if their blend
/// modes differ or their filters do not pair up by kind, in order, as
/// [`Filter::toward`] mixes them. An opacity one has past the other's last
/// filter mixes with full opacity.
pub(crate) fn mixed(old: &Item, new: &Item, progress: f32) -> Option<Vec<Filter>> {
	if old.blend != new.blend {
		return None;
	}
	let opaque = Filter::Opacity { amount: 1.0 };
	let padded = |filters: &[Filter], to: usize| -> Option<Vec<Filter>> {
		let mut filters = filters.to_vec();
		match to.checked_sub(filters.len())? {
			0 => {}
			1 => filters.push(opaque.clone()),
			_ => return None,
		}
		Some(filters)
	};
	let len = old.filters.len().max(new.filters.len());
	let (from, to) = (padded(&old.filters, len)?, padded(&new.filters, len)?);
	if old.filters.len() != new.filters.len() {
		let longer = if old.filters.len() > new.filters.len() {
			&from
		} else {
			&to
		};
		if !matches!(longer.last(), Some(Filter::Opacity { .. })) {
			return None;
		}
	}
	let pairs = from.iter().zip(&to);
	pairs.map(|(old, new)| old.toward(new, progress)).collect()
}

/// The order to draw a move's visible items in, back to front, as `lead`
/// stacks them: each slot is an item of `lead`, of `other`, or a pair of
/// both, as `lead_pairs` and `other_pairs` pair them. An unpaired item of
/// `other` goes just over the paired item it was over in `other`, or under
/// every slot if it was under every paired item.
pub(crate) fn stack<A: Borrow<Item>, B: Borrow<Item>>(
	lead: &[A],
	lead_pairs: &[Option<usize>],
	other: &[B],
	other_pairs: &[Option<usize>],
) -> Vec<(Option<usize>, Option<usize>)> {
	let mut over: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
	let mut under = None;
	for index in (0..other.len()).filter(|&index| other[index].borrow().visible) {
		match other_pairs[index] {
			Some(_) => under = Some(index),
			None => over.entry(under).or_default().push(index),
		}
	}
	let mut unpaired = |under: Option<usize>| {
		let items = over.remove(&under).unwrap_or_default();
		items.into_iter().map(|index| (None, Some(index)))
	};

	let mut slots: Vec<_> = unpaired(None).collect();
	for index in (0..lead.len()).filter(|&index| lead[index].borrow().visible) {
		let pair = lead_pairs[index];
		slots.push((Some(index), pair));
		if pair.is_some() {
			slots.extend(unpaired(pair));
		}
	}
	slots
}
