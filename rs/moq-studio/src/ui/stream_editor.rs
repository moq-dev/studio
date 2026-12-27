//! One draft and one outstanding write for the show's stream file. Only
//! autosaves acknowledge typed fields. The other writers can update the same
//! file without losing an edit, even on the same pane.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use super::Setting;
use crate::stream::{Saved, Stream, Token};
use crate::task::Task;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum Field {
	Relay,
	RelayToken,
	Failover,
	FailoverToken,
	Broadcast,
	OnDemand,
	Room,
	RoomKey,
	JoinPage,
	GuestExpiry,
}

impl Field {
	fn pane(self) -> Setting {
		match self {
			Self::Room | Self::RoomKey | Self::JoinPage | Self::GuestExpiry => Setting::Guests,
			Self::Relay
			| Self::RelayToken
			| Self::Failover
			| Self::FailoverToken
			| Self::Broadcast
			| Self::OnDemand => Setting::Destinations,
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Writer {
	Autosave(Setting),
	GoLive,
	Recording,
	Servers,
}

impl Writer {
	pub(super) fn pane(self) -> Setting {
		match self {
			Self::Autosave(pane) => pane,
			Self::GoLive | Self::Servers => Setting::Destinations,
			Self::Recording => Setting::Recording,
		}
	}
}

type Generations = HashMap<Field, u64>;
type Landed = Result<Stream, String>;

#[derive(Default)]
enum SaveState {
	#[default]
	Idle,
	Saving {
		writer: Writer,
		retokened: bool,
		in_flight: Generations,
		task: Box<Task<Landed>>,
	},
}

#[derive(Default)]
pub(super) struct StreamEditor {
	pub(super) relay: String,
	pub(super) relay_token: String,
	pub(super) forget_relay_token: bool,
	pub(super) failover: String,
	pub(super) failover_token: String,
	pub(super) forget_failover_token: bool,
	pub(super) broadcast: String,
	pub(super) on_demand: bool,
	pub(super) room: String,
	pub(super) key: String,
	pub(super) page: String,
	pub(super) expiry: Duration,
	/// What the edits were made over, for recognizing undo.
	base: Saved,
	dirty: Generations,
	state: SaveState,
	/// Each refusal applies only to the unchanged draft in that pane.
	/// Never retain an extra copy of the submitted credentials.
	failed: HashMap<Setting, String>,
	pub(super) note: Option<(Setting, String)>,
}

impl StreamEditor {
	pub(super) fn new(saved: &Saved) -> Self {
		let mut editor = Self {
			base: saved.clone(),
			..Self::default()
		};
		editor.settle(saved);
		editor
	}

	pub(super) fn saving(&self) -> Option<Setting> {
		match &self.state {
			SaveState::Idle => None,
			SaveState::Saving { writer, .. } => Some(writer.pane()),
		}
	}

	pub(super) fn edited(&self, pane: Setting) -> bool {
		self.dirty.keys().any(|field| field.pane() == pane)
	}

	fn holds(&self, field: Field) -> bool {
		self.dirty.contains_key(&field)
			|| match field {
				Field::Relay => self.dirty.contains_key(&Field::RelayToken),
				Field::Failover => self.dirty.contains_key(&Field::FailoverToken),
				_ => false,
			}
	}

	pub(super) fn mark(&mut self, field: Field) {
		self.retry(field.pane());
		*self.dirty.entry(field).or_default() += 1;
		// A credential belongs only to the address it was typed beside.
		// An outstanding write has its own copy for the old address.
		match field {
			Field::Relay => {
				self.relay_token.clear();
				self.forget_relay_token = false;
			}
			Field::Failover => {
				self.failover_token.clear();
				self.forget_failover_token = false;
			}
			_ => {}
		}
	}

	pub(super) fn pick_key(&mut self, key: &Path) {
		self.key = key.display().to_string();
		self.mark(Field::RoomKey);
	}

	pub(super) fn failure(&self, pane: Setting) -> Option<&str> {
		self.failed.get(&pane).map(String::as_str)
	}

	pub(super) fn retry(&mut self, pane: Setting) {
		self.failed.remove(&pane);
	}

	/// Refresh clean fields after any save. A pending token pins its address
	/// until the token saves or is cleared.
	fn settle(&mut self, saved: &Saved) {
		let text = |url: &Option<url::Url>| url.as_ref().map(ToString::to_string).unwrap_or_default();
		if !self.holds(Field::Relay) {
			self.relay = text(&saved.relay);
			self.base.relay.clone_from(&saved.relay);
		}
		if !self.holds(Field::Failover) {
			self.failover = text(&saved.failover);
			self.base.failover.clone_from(&saved.failover);
		}
		if !self.holds(Field::RelayToken) {
			self.relay_token.clear();
			self.forget_relay_token = false;
		}
		if !self.holds(Field::FailoverToken) {
			self.failover_token.clear();
			self.forget_failover_token = false;
		}
		if !self.holds(Field::Broadcast) {
			self.broadcast = saved.broadcast.clone().unwrap_or_default();
			self.base.broadcast.clone_from(&saved.broadcast);
		}
		if !self.holds(Field::OnDemand) {
			self.on_demand = saved.on_demand;
			self.base.on_demand = saved.on_demand;
		}
		if !self.holds(Field::Room) {
			self.room = saved.room.clone().unwrap_or_default();
			self.base.room.clone_from(&saved.room);
		}
		if !self.holds(Field::RoomKey) {
			self.key = saved
				.room_key
				.as_ref()
				.map(|key| key.display().to_string())
				.unwrap_or_default();
			self.base.room_key.clone_from(&saved.room_key);
		}
		if !self.holds(Field::JoinPage) {
			self.page = text(&saved.join_page);
			self.base.join_page.clone_from(&saved.join_page);
		}
		if !self.holds(Field::GuestExpiry) {
			self.expiry = saved.guest_expiry.unwrap_or(crate::guests::DEFAULT_EXPIRY);
			self.base.guest_expiry = saved.guest_expiry;
		}
	}

	/// Parse only this pane's dirty fields. A half-typed join page must
	/// never block an otherwise valid relay edit.
	pub(super) fn saved(&self, pane: Setting, saved: &Saved) -> Result<Saved, String> {
		let text = |text: &str| Some(text.trim().to_string()).filter(|text| !text.is_empty());
		let url = |text: &str, name: &str| match text.trim() {
			"" => Ok(None),
			text => crate::stream::relay_url(text)
				.map(Some)
				.map_err(|err| format!("The {name} address is invalid. {err}")),
		};
		let mut out = saved.clone();
		let include = |field: Field| field.pane() == pane && self.holds(field);
		if include(Field::Relay) {
			out.relay = url(&self.relay, "relay")?;
		}
		if include(Field::Failover) {
			out.failover = url(&self.failover, "failover relay")?;
		}
		if include(Field::Broadcast) {
			out.broadcast = text(&self.broadcast);
		}
		if include(Field::OnDemand) {
			out.on_demand = self.on_demand;
		}
		if include(Field::Room) {
			out.room = text(&self.room);
		}
		if include(Field::RoomKey) {
			out.room_key = text(&self.key).map(Into::into);
		}
		if include(Field::JoinPage) {
			out.join_page = text(&self.page)
				.map(|page| page.parse())
				.transpose()
				.map_err(|err| format!("The join page is not a URL: {err}."))?;
		}
		if include(Field::GuestExpiry) && Some(self.expiry) != self.base.guest_expiry {
			out.guest_expiry = (self.expiry != crate::guests::DEFAULT_EXPIRY).then_some(self.expiry);
		}
		Ok(out)
	}

	/// Only drop undone edits while idle. During a write, returning to the
	/// old value may itself be a new edit over what the worker saves.
	fn undone(&mut self, pane: Setting) {
		if pane == Setting::Destinations {
			if self.relay_token.trim().is_empty() && !self.forget_relay_token {
				self.dirty.remove(&Field::RelayToken);
			}
			if self.failover_token.trim().is_empty() && !self.forget_failover_token {
				self.dirty.remove(&Field::FailoverToken);
			}
		}
		let base = &self.base;
		let Ok(draft) = self.saved(pane, base) else { return };
		self.dirty.retain(|field, _| {
			field.pane() != pane
				|| match field {
					Field::Relay => draft.relay != base.relay,
					Field::Failover => draft.failover != base.failover,
					Field::Broadcast => draft.broadcast != base.broadcast,
					Field::OnDemand => draft.on_demand != base.on_demand,
					Field::Room => draft.room != base.room,
					Field::RoomKey => draft.room_key != base.room_key,
					Field::JoinPage => draft.join_page != base.join_page,
					Field::GuestExpiry => draft.guest_expiry != base.guest_expiry,
					Field::RelayToken | Field::FailoverToken => true,
				}
		});
	}

	fn tokens(&self, stream: &Stream) -> Vec<Token> {
		let mut tokens = Vec::new();
		for (flagged, url, token, forget) in [
			(
				stream.relay_layered().flag(),
				&self.relay,
				&self.relay_token,
				self.forget_relay_token,
			),
			(
				stream.failover_layered().flag(),
				&self.failover,
				&self.failover_token,
				self.forget_failover_token,
			),
		] {
			if token.trim().is_empty() && !forget {
				continue;
			}
			let Some(url) = flagged.cloned().or_else(|| url.trim().parse::<url::Url>().ok()) else {
				continue;
			};
			let value = (!token.trim().is_empty()).then(|| token.trim().to_string());
			tokens.push((url.into(), value));
		}
		tokens
	}

	pub(super) fn stuck(&self, stream: &Stream) -> bool {
		let pane = Setting::Destinations;
		self.edited(pane) && (self.failure(pane).is_some() || self.saved(pane, stream.saved()).is_err())
	}

	pub(super) fn next(&mut self, stream: &Stream) -> Option<(Setting, Saved, Vec<Token>)> {
		if self.saving().is_some() {
			return None;
		}
		for pane in [Setting::Destinations, Setting::Guests] {
			if !self.edited(pane) || self.failure(pane).is_some() {
				continue;
			}
			self.undone(pane);
			self.settle(stream.saved());
			if self.edited(pane)
				&& let Ok(saved) = self.saved(pane, stream.saved())
			{
				let tokens = if pane == Setting::Destinations {
					self.tokens(stream)
				} else {
					Vec::new()
				};
				return Some((pane, saved, tokens));
			}
		}
		None
	}

	/// Check exclusion before starting the worker. Only autosave carries
	/// draft fields, even when a different writer uses the same pane.
	pub(super) fn start(&mut self, writer: Writer, retokened: bool, spawn: impl FnOnce() -> Task<Landed>) -> bool {
		if self.saving().is_some() {
			self.note = Some((
				writer.pane(),
				"Another save is still running; try again once it finishes.".into(),
			));
			return false;
		}
		self.note = None;
		let in_flight = self
			.dirty
			.iter()
			.filter(|(field, _)| writer == Writer::Autosave(field.pane()))
			.map(|(&field, &generation)| (field, generation))
			.collect();
		self.state = SaveState::Saving {
			writer,
			retokened,
			in_flight,
			task: Box::new(spawn()),
		};
		true
	}

	pub(super) fn wait(&mut self) -> Option<(Setting, &Landed)> {
		let SaveState::Saving { writer, task, .. } = &mut self.state else {
			return None;
		};
		Some((writer.pane(), task.wait()))
	}

	pub(super) fn poll(&mut self) -> Option<(Writer, bool, Landed)> {
		let SaveState::Saving { task, .. } = &mut self.state else {
			return None;
		};
		task.poll()?;
		let SaveState::Saving {
			writer,
			retokened,
			in_flight,
			task,
		} = std::mem::take(&mut self.state)
		else {
			unreachable!()
		};
		let Task::Done(result) = *task else {
			unreachable!("polled above")
		};
		match &result {
			Ok(stream) => {
				let after = stream.saved();
				for (field, generation) in in_flight {
					if self.dirty.get(&field) == Some(&generation) {
						self.dirty.remove(&field);
					}
				}
				// New edits to submitted fields start from what actually landed,
				// including any token stripped from the relay URL. The popover
				// can also set the relay while an unrelated edit is held.
				let relay = self.base.relay.take();
				self.base = after.clone();
				if writer != Writer::Autosave(Setting::Destinations) && self.holds(Field::Relay) {
					self.base.relay = relay;
				}
				self.failed.clear();
				self.settle(after);
			}
			Err(err) => {
				// Suppress just this revision. Edits made while the worker ran
				// still get their own attempt.
				if let Writer::Autosave(pane) = writer
					&& self
						.dirty
						.iter()
						.filter(|(field, _)| field.pane() == pane)
						.all(|(field, generation)| in_flight.get(field) == Some(generation))
				{
					self.failed.insert(pane, err.clone());
				}
			}
		}
		Some((writer, retokened, result))
	}
}

#[cfg(test)]
mod test;
