use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use moq_mux::Source;
use moq_mux::catalog::{CatalogFormat, Stream, hang::Catalog};
use moq_net::path::Relative;
use moq_net::{broadcast, origin};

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
	pub(crate) proven: Proven,
	/// One consumer per driver, held through its final hang-up.
	pub(crate) drivers: kio::Producer<()>,
}

/// The endpoints that took the broadcast's media, which proves their addresses and keys. Kept
/// after their destinations are gone, since a server may still hold a session that ended and
/// refuse the next.
pub(crate) type Proven = Arc<Mutex<HashSet<Endpoint>>>;

impl Egress {
	/// Send `broadcast`, as `origin` resolved it, to destinations dialed by `dialer`.
	///
	/// Every rendition is read through `origin`, including those `broadcast` lists from other
	/// broadcasts. Runs on the caller's tokio runtime.
	pub fn new(dialer: &Dialer, origin: origin::Consumer, broadcast: broadcast::Consumer) -> Result<Self> {
		if broadcast.info().path.is_empty() {
			return Err(Error::Standalone);
		}
		let source = Source::new(origin.clone(), broadcast);
		let state = kio::Producer::new(Listing::default());
		let listing = state.consume();
		let task = tokio::spawn(async move {
			if let Err(err) = follow(&source, &state).await {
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
				task: task.abort_handle(),
			}),
			proven: Proven::default(),
			drivers: kio::Producer::new(()),
		})
	}

	/// Start sending to `target`, until the broadcast ends or the returned handle drops.
	///
	/// An endpoint may be added again as soon as its last handle dropped, such as to take other
	/// renditions. A server that still holds the last session and refuses this one is dialed again.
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

/// What the broadcast lists now, each rendition's reference resolved from the origin's root.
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
	pub(crate) async fn next(&self, seen: &mut u64) -> Update {
		let update = kio::wait(|waiter| {
			self.listing.poll(waiter, |listing| {
				if listing.version > *seen {
					*seen = listing.version;
					return Poll::Ready(Update::Catalog(Box::new(listing.catalog.clone())));
				}
				if listing.ended {
					return Poll::Ready(Update::Ended);
				}
				Poll::Pending
			})
		});
		update.await.unwrap_or(Update::Ended)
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

/// Publish each catalog of `source` to `state` until the broadcast ends.
async fn follow(source: &Source, state: &kio::Producer<Listing>) -> moq_mux::Result<()> {
	let mut catalogs = source.catalog::<()>(CatalogFormat::Hang).await?;
	while let Some(catalog) = catalogs.next().await? {
		let mut catalog = catalog.value;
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
			// The catalog refuses a reference that names nothing, and an origin's paths are valid.
			let path = source.resolve_reference(reference.as_ref()).unwrap_or_default();
			*reference = Some(Relative::new(path.as_str()).map_err(moq_net::Error::from)?);
		}
		let Ok(mut listing) = state.write() else { break };
		listing.version += 1;
		listing.catalog = catalog;
	}
	Ok(())
}
