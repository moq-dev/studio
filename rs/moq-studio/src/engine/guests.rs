//! The program actor serializes discovery, invites, revocation and renewal.
//! Only the room session and per-guest Opus encoding run on the I/O runtime.

use super::*;
use crate::feed::Feeds;
use crate::guests::{Joining, Renewal, Room};
use moq_net::announce;

#[derive(Debug)]
pub enum Action {
	Invite(String),
	Remove(String),
}

pub use crate::guests::Roster;

pub(super) struct Guests {
	pub(super) room: Arc<Room>,
	announced: announce::Consumer,
	renewal: Renewal,
	feeds: Feeds,
	program: watch::Sender<Option<moq_net::broadcast::Consumer>>,
}

impl Guests {
	pub(super) fn new(
		joining: Joining,
		sources: &Sources,
		clock: &ProgramClock,
		start: Instant,
	) -> anyhow::Result<Self> {
		let Joining { room, renewal, runtime } = joining;
		let announced = sources
			.context()
			.origin
			.scope(room.path().clone(), &moq_net::Prefixes::all())?
			.announced();
		let (program, rx) = watch::channel(None);
		let origin = room.origin().context("no room publisher")?.clone();
		let epoch = Duration::from_micros(clock.capture_audio(start)?.as_micros()?.try_into()?);
		let _entered = runtime.enter();
		let feeds = Feeds::new(room.clone(), origin, rx, clock.clock().clone(), epoch)?;
		Ok(Self {
			room,
			announced,
			renewal,
			feeds,
			program,
		})
	}

	/// An autosave can be older than the durable revocation, or come from a
	/// different show using this key. Remove stale placements before first cut.
	pub(super) fn restore(&self, collection: &mut Collection) -> anyhow::Result<bool> {
		let mut draft = collection.draft("Remove revoked guests");
		for (name, guest) in self.room.participants() {
			if guest.removed {
				self.room.take_off(&mut draft, &name)?;
			}
		}
		let edit = draft.finish()?;
		if edit.changes.is_empty() {
			return Ok(false);
		}
		collection.apply(&edit)?;
		Ok(true)
	}

	pub(super) fn sync(&mut self, collection: &Collection, sources: &Sources) {
		self.renewal.sync();
		self.feeds.sync(collection, sources);
	}

	pub(super) fn publish(&self, live: LiveState, broadcast: &moq_net::broadcast::Producer) -> Roster {
		let live = live == LiveState::Live;
		self.program.send_if_modified(|program| {
			if live == program.is_some() {
				return false;
			}
			*program = live.then(|| broadcast.consume());
			true
		});
		self.renewal.roster()
	}
}

pub(super) enum Event {
	Broadcast(announce::Event),
	Renew,
}

pub(super) async fn next(guests: &mut Option<Guests>) -> Event {
	let Some(guests) = guests else {
		return std::future::pending().await;
	};
	tokio::select! {
		Some(event) = guests.announced.next() => Event::Broadcast(event),
		_ = guests.renewal.tick() => Event::Renew,
	}
}

impl Program {
	pub(super) fn guest_event(&mut self, event: Event) -> anyhow::Result<()> {
		let guests = self.guests.as_mut().context("no room")?;
		let (announce, online) = match event {
			Event::Renew => {
				guests.renewal.renew();
				return Ok(());
			}
			Event::Broadcast(announce::Event::Present(announce)) => (announce, true),
			Event::Broadcast(announce::Event::Absent(announce)) => (announce, false),
			_ => return Ok(()),
		};
		if !guests.room.expects(&announce.prefix) {
			return Ok(());
		}
		if let Some((name, source)) = guests
			.room
			.observe(&announce.prefix, online, &self.collection, &self.history)
		{
			let mut draft = self.collection.draft("Discover guest");
			draft.set_source(&name, Some(source))?;
			draft.set_audio(&name, Some(Audio::default()))?;
			self.history.apply_outside(&mut self.collection, &draft.finish()?)?;
			self.dirty = true;
		}
		self.sync_sources()?;
		self.changed(false);
		Ok(())
	}

	pub(super) fn guest_command(&mut self, action: Action) -> anyhow::Result<CommandResult> {
		let program = self.visible_sources();
		let guests = self.guests.as_mut().context("configure --room to invite guests")?;
		match action {
			Action::Invite(name) => {
				let invite = guests.room.invite(&name)?;
				self.dirty |= guests.room.stage(&mut self.collection, &program, Some(name.trim()));
				self.sync_sources()?;
				self.changed(false);
				Ok(CommandResult::Invite(invite, self.snapshot()))
			}
			Action::Remove(name) => {
				anyhow::ensure!(guests.room.known(&self.collection).contains_key(&name), "unknown guest");
				let (next, history) = without_guest(&guests.room, &name, &self.collection, &self.history)?;
				// Revoke only after validating the candidate. A failed sidecar
				// write leaves the mix, history and invitation intact.
				guests.room.stop_renewing(&name)?;
				self.history = history;
				if next != self.collection {
					self.compositor.end_transition();
					self.collection = next;
					self.compositor.retain(&self.collection);
					self.dirty = true;
				}
				self.sync_sources()?;
				self.changed(false);
				Ok(CommandResult::Snapshot(self.snapshot()))
			}
		}
	}

	/// Undo, redo, and edits based on an older snapshot cannot put a kicked
	/// guest back on program while their last signed token still works.
	pub(super) fn check_guests(&self, collection: &Collection) -> anyhow::Result<()> {
		if let Some(guests) = &self.guests {
			guests.room.check_revoked(collection)?;
		}
		Ok(())
	}
}

/// Revocation persists across undo and redo. Project both sides of each
/// undo step into a show without this guest. Item edits use layer indices,
/// so filtering out edits that mention the guest would break a later edit
/// that addresses a different item in that same layer.
fn without_guest(
	room: &Room,
	name: &str,
	collection: &Collection,
	history: &History,
) -> anyhow::Result<(Collection, History)> {
	let strip = |show: &Collection| -> anyhow::Result<_> {
		let mut draft = show.draft("Remove guest");
		room.take_off(&mut draft, name)?;
		Ok((draft.collection().clone(), draft.finish()?))
	};
	let (next, _) = strip(collection)?;
	let mut raw = collection.clone();
	// Walk back from the end so a revocation between undo and redo
	// projects the pending edits too, including any shifted indices.
	let edits: Vec<_> = history.entries().collect();
	for edit in &edits[history.position()..] {
		align_history_audio(&mut raw, edit, true);
		raw.apply(edit)?;
	}
	let (mut end, _) = strip(&raw)?;
	let mut keep = Vec::new();
	let mut pending = 0;
	for (index, edit) in edits.into_iter().enumerate().rev() {
		align_history_audio(&mut raw, edit, false);
		let (after, remove_after) = strip(&raw)?;
		raw.apply(&edit.inverse())?;
		let (before, remove_before) = strip(&raw)?;
		if before == after {
			continue;
		}
		if index >= history.position() {
			pending += 1;
		}
		// Each edit applies atomically. Undo the old projection, perform
		// the original edit at its original indices, then project again.
		let mut changes = remove_before.inverse().changes;
		changes.extend(edit.changes.iter().cloned());
		changes.extend(remove_after.changes);
		keep.push(Edit {
			label: edit.label.clone(),
			changes,
		});
	}
	let mut history = History::new();
	for edit in keep.into_iter().rev() {
		history.record(edit, None);
	}
	// Restore the cursor on scratch state. The live collection can have
	// different audio gates from a Take or Cut outside the edit history.
	for _ in 0..pending {
		let edit = history.entries().nth(history.position() - 1).expect("pending redo");
		align_history_audio(&mut end, edit, false);
		history.undo(&mut end)?;
	}
	Ok((next, history))
}

#[cfg(test)]
mod test;
