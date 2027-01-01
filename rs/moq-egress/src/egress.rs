use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Mutex};
use std::task::Poll;

use moq_mux::Source;
use moq_mux::catalog::{CatalogFormat, Stream, hang::Catalog};
use moq_net::{Path, broadcast, origin};
use rand::RngExt;

use crate::destination::{Destination, Target};
use crate::{Dialer, Endpoint, Error, Result};

/// One broadcast, sent to any number of destinations.
///
/// Each destination runs on its own from when it is [added](Self::add), so dropping this leaves
/// them sending.
#[derive(Clone)]
pub struct Egress {
	pub(crate) dialer: Dialer,
	pub(crate) origin: origin::Consumer,
	pub(crate) follow: Arc<Follow>,
	pub(crate) proven: Arc<Proven>,
	/// One consumer per driver, held through its final hang-up.
	pub(crate) drivers: kio::Producer<()>,
}

/// Remember a full rotation of the largest fan-out in benches/egress.rs (16 destinations)
/// alongside its replacements. This only affects retries after removing and re-adding a target.
const PROVEN_CAPACITY: usize = 2 * 16;

/// An ingest may still hold a previous session and refuse a reconnect. Keep only per-egress
/// keyed fingerprints of endpoints that took media, never their keys or URLs.
#[derive(Default)]
pub(crate) struct Proven {
	key: RandomState,
	recent: Mutex<VecDeque<u64>>,
}

impl Proven {
	pub(crate) fn check(&self, endpoint: &Endpoint, took_media: bool) -> bool {
		let fingerprint = self.key.hash_one(endpoint);
		let mut recent = self.recent.lock().unwrap();
		if !took_media {
			return recent.contains(&fingerprint);
		}
		// A fresh success can leave a new session behind. A refusal alone cannot.
		recent.retain(|old| *old != fingerprint);
		if recent.len() == PROVEN_CAPACITY {
			recent.pop_front();
		}
		recent.push_back(fingerprint);
		true
	}
}

#[cfg(test)]
mod test;

impl Egress {
	/// Send `broadcast`, as `origin` resolved it, to destinations dialed by `dialer`.
	///
	/// Every rendition is read through `origin`, including those `broadcast` lists from other
	/// broadcasts. Runs on the caller's tokio runtime.
	pub fn new(dialer: &Dialer, origin: origin::Consumer, broadcast: broadcast::Consumer) -> Result<Self> {
		if broadcast.info().path.is_empty() && broadcast.info().identity.is_none() {
			return Err(Error::Standalone);
		}
		let source = Source::new(origin.clone(), broadcast);
		let state = kio::Producer::new(Listing::default());
		let listing = state.consume();
		// A single component leaves the full path budget for references, and
		// keeps each exporter's private catalog pin away from the origin root.
		let view_path =
			Path::new(&format!("__moq_egress-{}", kio::clock::rng().random::<u64>())).expect("the synthetic view path");
		let base = view_path.clone();
		let task = tokio::spawn(async move {
			if let Err(err) = follow(&source, &base, &state).await {
				tracing::warn!(path = %source.broadcast().info().path, %err, "the broadcast's catalog failed");
			}
			if let Ok(mut listing) = state.write() {
				listing.ended = true;
			}
		});
		Ok(Self {
			dialer: dialer.clone(),
			origin,
			follow: Arc::new(Follow {
				listing,
				view_path,
				task: task.abort_handle(),
			}),
			proven: Arc::default(),
			drivers: kio::Producer::new(()),
		})
	}

	/// Start sending to `target`, until the broadcast ends or the returned handle drops.
	///
	/// An endpoint may be added again as soon as its last handle dropped, such as to take other
	/// renditions. Recently successful endpoints are retried on refusal in case the server
	/// still holds the last session.
	pub fn add(&self, target: Target) -> Destination {
		Destination::spawn(self, target)
	}

	/// After dropping all destinations, wait for their background hang-ups
	/// to finish before shutting down the runtime. A WHIP hang-up takes at
	/// most five seconds. Live destinations keep this pending.
	pub async fn drained(&self) {
		let _ = self.drivers.wanted_changed(true).await;
	}
}

/// What the broadcast lists now, each rendition's reference relative to the private view.
#[derive(Default)]
struct Listing {
	/// Counts each update, so a reader knows one it has seen. Zero lists nothing yet.
	version: u64,
	catalog: Catalog,
	/// The broadcast ended, so nothing changes any more.
	ended: bool,
}

/// The broadcast's one catalog subscription, shared by its destinations.
pub(crate) struct Follow {
	pub(crate) view_path: Path,
	listing: kio::Consumer<Listing>,
	task: tokio::task::AbortHandle,
}

impl Drop for Follow {
	fn drop(&mut self) {
		self.task.abort();
	}
}

/// A change to what the broadcast lists.
pub(crate) enum Update {
	Catalog(Box<Catalog>),
	Ended,
}

impl Follow {
	/// The next listing past `seen`, which it advances, then [`Update::Ended`].
	fn poll_next(&self, waiter: &kio::Waiter, seen: &mut u64) -> Poll<Update> {
		self.listing
			.poll(waiter, |listing| {
				if listing.version > *seen {
					*seen = listing.version;
					return Poll::Ready(Update::Catalog(Box::new(listing.catalog.clone())));
				}
				if listing.ended {
					return Poll::Ready(Update::Ended);
				}
				Poll::Pending
			})
			.map(|update| update.unwrap_or(Update::Ended))
	}

	pub(crate) fn pending(&self, seen: &mut u64) -> Option<Update> {
		match self.poll_next(&kio::Waiter::noop(), seen) {
			Poll::Ready(update) => Some(update),
			Poll::Pending => None,
		}
	}

	pub(crate) async fn next(&self, seen: &mut u64) -> Update {
		kio::wait(|waiter| self.poll_next(waiter, seen)).await
	}

	/// Wait for the broadcast to end.
	pub(crate) async fn ended(&self) {
		let ended = kio::wait(|waiter| {
			self.listing.poll(waiter, |listing| match listing.ended {
				true => Poll::Ready(()),
				false => Poll::Pending,
			})
		});
		ended.await.unwrap_or(())
	}

	/// Whether the broadcast ended.
	pub(crate) fn is_ended(&self) -> bool {
		self.listing.read().ended
	}
}

/// Republish just the media and timeline. Other sections can contain references
/// that would escape the root when resolved from the shallower view.
fn narrow(source: &Source, base: &Path, input: Catalog) -> moq_mux::Result<Catalog> {
	let mut catalog = Catalog::default();
	catalog.video = input.video;
	catalog.audio = input.audio;
	catalog.sync = input.sync;
	let video = catalog
		.video
		.renditions
		.values_mut()
		.map(|config| &mut config.broadcast);
	let audio = catalog
		.audio
		.renditions
		.values_mut()
		.map(|config| &mut config.broadcast);
	for reference in video.chain(audio) {
		let path = source.resolve_reference(reference.as_ref()).ok_or_else(|| {
			moq_mux::Error::EscapingBroadcast(reference.as_ref().expect("only a reference can escape").to_string())
		})?;
		// Never turn a literal dot segment into navigation or a collision
		// with our private path into a reference to the view itself.
		let relative = path
			.relative(base)
			.filter(|rel| !rel.is_empty())
			.ok_or_else(|| moq_mux::Error::EscapingBroadcast(path.to_string()))?;
		*reference = Some(relative);
	}
	Ok(catalog)
}

/// Publish each catalog of `source` to `state` until the broadcast ends.
async fn follow(source: &Source, base: &Path, state: &kio::Producer<Listing>) -> moq_mux::Result<()> {
	let mut catalogs = source.catalog::<()>(CatalogFormat::Hang).await?;
	while let Some(catalog) = catalogs.next().await? {
		let catalog = narrow(source, base, catalog.value)?;
		let Ok(mut listing) = state.write() else { break };
		listing.version += 1;
		listing.catalog = catalog;
	}
	Ok(())
}
