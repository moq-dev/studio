//! Serve the existing H.264 ladder once, without granting guests the
//! unmodified program audio. A relay authorizes broadcasts, not tracks.

use super::*;
use moq_net::{broadcast, track};
use tokio::sync::watch;

pub(super) async fn serve(
	origin: moq_net::origin::Producer,
	mut program: Program,
	clock: moq_mux::Clock,
	listed: watch::Sender<Option<broadcast::Consumer>>,
) {
	loop {
		let current = program.borrow_and_update().clone();
		if let Some(source) = current {
			tokio::select! {
				result = publish(&origin, &source, &clock, &listed) => {
					if let Err(error) = result {
						tracing::error!(%error, "room program video ended");
					}
				}
				_ = program.changed() => {
					listed.send_replace(None);
					if program.has_changed().is_err() { return; }
					continue;
				}
			}
			listed.send_replace(None);
		}
		if program.changed().await.is_err() {
			return;
		}
	}
}

async fn publish(
	origin: &moq_net::origin::Producer,
	source: &broadcast::Consumer,
	clock: &moq_mux::Clock,
	listed: &watch::Sender<Option<broadcast::Consumer>>,
) -> anyhow::Result<()> {
	let route = origin.route(PROGRAM, moq_net::origin::RouteOptions::hidden())?;
	let mut video = route.broadcast().clone();
	let mut catalog = moq_mux::catalog::Producer::new(
		&mut video,
		moq_mux::catalog::Config::default().with_clock(clock.clone()),
	)?;
	let mut requests = video.requests();
	let mut tracks = tokio::task::JoinSet::new();
	let mut updates = moq_mux::catalog::Consumer::<()>::new(source, moq_mux::catalog::CatalogFormat::Hang).await?;
	route.announce()?;
	listed.send_replace(Some(video.consume()));
	loop {
		tokio::select! {
			update = updates.next() => {
				let Some(update) = update? else { break };
				catalog.mutate(|catalog| catalog.video = update.value.video, None)?;
			}
			request = requests.requested_track() => {
				let request = request?;
				if !catalog.snapshot().video.renditions.contains_key(request.name()) {
					request.reject(moq_net::Error::Stream(moq_net::StreamError::NotFound));
					continue;
				}
				let input = source.track(request.name())?;
				tracks.spawn(forward(input, request));
			}
			Some(result) = tracks.join_next() => {
				if let Err(error) = result? {
					tracing::warn!(%error, "room video rendition ended");
				}
			}
		}
	}
	Ok(())
}

/// One subscription per requested rendition, regardless of guest count.
/// Forward encoded frame handles and release demand when the last reader leaves.
async fn forward(input: track::Consumer, request: track::Request) -> anyhow::Result<()> {
	let mut demand = request.demand();
	tokio::select! {
		result = async {
			let mut reader = input.subscribe(None).await?;
			let output = request.accept(reader.info().clone());
			while let Some(mut group) = reader.recv_group().await? {
				let first = group.read_frame().await?.context("empty video group")?;
				let mut writer = output.append_group(first)?;
				while let Some(frame) = group.read_frame().await? {
					writer.write_frame(frame)?;
				}
				if let Some(end) = group.end() {
					writer.finish_at(end)?;
				} else {
					// An encoder going idle writes a discontinuity marker
					// without a span. The next watched GOP follows that marker.
					#[expect(deprecated, reason = "mirror groups with no declared end exactly")]
					writer.finish()?;
				}
			}
			let _ = output.finish()?;
			anyhow::Ok(())
		} => result,
		_ = async { while let Ok(true) = demand.wanted_changed().await {} } => Ok(()),
	}
}

#[cfg(test)]
mod test;
