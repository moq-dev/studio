//! The program actor serializes discovery, invites, revocation and renewal.
//! The room session runs on the I/O runtime. Guest encoders have their own workers.

use super::program::Program;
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
	wake: watch::Receiver<()>,
}

impl Guests {
	pub(super) fn new(
		joining: Joining,
		sources: &Sources,
		clock: &ProgramClock,
		start: Instant,
	) -> anyhow::Result<Self> {
		let Joining { room, renewal, runtime } = joining;
		let wake = renewal.wake();
		let announced = sources
			.context()
			.origin
			.scope(room.path().clone(), &moq_net::Prefixes::all())?
			.announced();
		let (program, rx) = watch::channel(None);
		let origin = room.origin().context("no room publisher")?.clone();
		let _entered = runtime.enter();
		let feeds = Feeds::new_with_wake(room.clone(), origin, rx, clock.clone(), start, renewal.wake_sender())?;
		Ok(Self {
			room,
			announced,
			renewal,
			feeds,
			program,
			wake,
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
	Wake,
}

pub(super) async fn next(guests: &mut Option<Guests>) -> Event {
	let Some(guests) = guests else {
		return std::future::pending().await;
	};
	tokio::select! {
		Some(event) = guests.announced.next() => Event::Broadcast(event),
		_ = guests.renewal.tick() => Event::Renew,
		_ = guests.wake.changed() => Event::Wake,
	}
}

impl Program {
	pub(super) fn guest_event(&mut self, event: Event) -> anyhow::Result<()> {
		if matches!(&event, Event::Renew) {
			let guests = self.guests.as_mut().context("no room")?;
			guests.renewal.renew();
			self.publish();
			return Ok(());
		}
		if matches!(&event, Event::Wake) {
			let guests = self.guests.as_mut().context("no room")?;
			guests.sync(&self.doc.collection, &self.render.sources);
			self.publish();
			return Ok(());
		}
		let guests = self.guests.as_mut().context("no room")?;
		let (announce, online) = match event {
			Event::Broadcast(announce::Event::Present(announce)) => (announce, true),
			Event::Broadcast(announce::Event::Absent(announce)) => (announce, false),
			_ => return Ok(()),
		};
		if !guests.room.expects(&announce.prefix) {
			return Ok(());
		}
		let collection_changed = if let Some((name, source)) =
			guests
				.room
				.observe(&announce.prefix, online, &self.doc.collection, &self.doc.history)
		{
			let mut draft = self.doc.collection.draft("Discover guest");
			draft.set_source(&name, Some(source))?;
			draft.set_audio(&name, Some(Audio::default()))?;
			self.doc
				.history
				.apply_outside(Arc::make_mut(&mut self.doc.collection), &draft.finish()?)?;
			self.doc.dirty = true;
			true
		} else {
			false
		};
		self.sync_sources();
		if collection_changed {
			self.changed();
		} else {
			self.publish();
		}
		Ok(())
	}

	pub(super) fn guest_command(&mut self, action: Action) -> anyhow::Result<CommandResult> {
		let program = self.visible_sources();
		let guests = self.guests.as_mut().context("configure --room to invite guests")?;
		match action {
			Action::Invite(name) => {
				let before_collection = self.doc.collection.clone();
				let before_history = self.doc.history.clone();
				let before_live_heard = self.doc.live_heard.clone();
				let was_removed = guests
					.room
					.participants()
					.get(name.trim())
					.is_some_and(|participant| participant.removed);
				let invite = guests.room.invite(&name)?;
				let reconciled = if was_removed {
					guests
						.room
						.reconcile(&self.doc.collection, &self.doc.history, name.trim())
				} else {
					Vec::new()
				};
				if !reconciled.is_empty() {
					let mut draft = self.doc.collection.draft("Discover guest");
					for (source_name, source) in reconciled {
						draft.set_source(&source_name, Some(source))?;
						draft.set_audio(&source_name, Some(Audio::default()))?;
					}
					self.doc
						.history
						.apply_outside(Arc::make_mut(&mut self.doc.collection), &draft.finish()?)?;
					self.doc.dirty = true;
				}
				let staged = guests.room.staged(&self.doc.collection, &program, Some(name.trim()));
				if !staged.is_empty() {
					self.doc.history.clear_heard(&staged);
					self.doc.live_heard.retain(|source| !staged.contains(source));
					self.doc.dirty |= clear_heard(&mut self.doc.collection, &staged)?;
				}
				let durable_changed = self.doc.collection.as_ref() != before_collection.as_ref()
					|| history_changed(&before_history, &self.doc.history)
					|| before_live_heard != self.doc.live_heard;
				self.sync_sources();
				if durable_changed {
					self.changed();
				} else {
					self.publish();
				}
				Ok(CommandResult::Invite(invite, self.snapshot()))
			}
			Action::Remove(name) => {
				if !guests.room.known(&self.doc.collection).contains_key(&name) {
					return Err(crate::guests::GuestError::Missing.into());
				}
				let (next, history) = without_guest(&guests.room, &name, &self.doc.collection, &self.doc.history)?;
				// Revoke only after validating the candidate. A failed sidecar
				// write leaves the mix, history and invitation intact.
				let before_live_heard = self.doc.live_heard.clone();
				guests.room.stop_renewing(&name)?;
				for source in guests.room.sources_of(&self.doc.collection, &name) {
					self.doc.live_heard.remove(&source);
				}
				let before_history = self.doc.history.clone();
				self.doc.history = history;
				let durable_changed = next != *self.doc.collection
					|| history_changed(&before_history, &self.doc.history)
					|| before_live_heard != self.doc.live_heard;
				if durable_changed {
					self.render.compositor.end_transition();
					self.doc.collection = Arc::new(next);
					self.render.compositor.retain(&self.doc.collection);
					self.doc.dirty = true;
				}
				self.sync_sources();
				if durable_changed {
					self.changed();
				} else {
					self.publish();
				}
				Ok(CommandResult::Snapshot(self.snapshot()))
			}
		}
	}

	/// Undo, redo, and edits based on an older snapshot cannot put a kicked
	/// guest back on program while their last signed token still works.
	pub(super) fn check_guests(&self, collection: &Collection) -> anyhow::Result<()> {
		if let Some(guests) = &self.guests {
			guests.room.check_revoked(collection).map_err(|error| {
				if error.downcast_ref::<crate::guests::RevokedGuest>().is_some() {
					crate::engine::edit::Rejected::RemovedGuest.into()
				} else {
					error
				}
			})?;
		}
		Ok(())
	}
}

fn history_changed(before: &History, after: &History) -> bool {
	before.position() != after.position() || before.entries().ne(after.entries())
}

pub(super) fn clear_heard(
	collection: &mut Arc<Collection>,
	names: &BTreeSet<String>,
) -> Result<bool, moq_scene::Error> {
	let mut draft = collection.draft("Reset guest audio");
	for name in names {
		if let Some(audio) = collection.audio().get(name).filter(|audio| audio.heard()) {
			draft.set_audio(name, Some(audio.clone().with_heard(false)))?;
		}
	}
	let (next, edit) = draft.into_parts()?;
	if edit.changes.is_empty() {
		return Ok(false);
	}
	*collection = Arc::new(next);
	Ok(true)
}

/// Validate before persisting revocation. The same predicate filters
/// placements and audio on both sides of the history cursor.
fn without_guest(
	room: &Room,
	name: &str,
	collection: &Collection,
	history: &History,
) -> anyhow::Result<(Collection, History)> {
	let mut draft = collection.draft("Remove guest");
	room.take_off(&mut draft, name)?;
	let mut next = collection.clone();
	next.apply(&draft.finish()?)?;
	let history = history.without_placements(collection, |source| room.belongs_to(source, name))?;
	Ok((next, history))
}

#[cfg(test)]
mod test;
