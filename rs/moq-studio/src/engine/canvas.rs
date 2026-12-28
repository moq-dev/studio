//! A congested uplink may hide the canvas from viewers. The recorder still
//! subscribes to the same track, so deciding whether to encode and whether to
//! advertise it must be independent.
use crate::ladder::{Gate, Step};
use moq_net::bandwidth::{Allocator, Rate};
use moq_video::encode::Producer;
use tokio::sync::watch;

pub(super) struct RungGate {
	gate: Gate,
	allocator: watch::Receiver<Allocator>,
	lower: Option<Rate>,
	canvas: bool,
	catalog: moq_mux::catalog::Producer,
	ceiling: Rate,
	enabled: bool,
	refused: Option<Rate>,
}

impl RungGate {
	pub fn new(
		mut allocator: watch::Receiver<Allocator>,
		producer: &Producer,
		catalog: moq_mux::catalog::Producer,
		ceiling: Rate,
		lower: Option<Rate>,
		canvas: bool,
	) -> Self {
		let gate = Gate::new(&allocator.borrow_and_update(), producer.demand(), ceiling, lower, false);
		Self {
			gate,
			allocator,
			lower,
			canvas,
			catalog,
			ceiling,
			enabled: true,
			refused: None,
		}
	}

	pub async fn encode(&mut self, producer: &mut Producer, recording: bool) -> anyhow::Result<bool> {
		// The connection owns the probe and counts only its remote readers.
		// Swap reservations across Go Live and End Stream without replacing tracks.
		if self.allocator.has_changed().unwrap_or(false) {
			self.gate = Gate::new(
				&self.allocator.borrow_and_update(),
				producer.demand(),
				self.ceiling,
				self.lower,
				false,
			);
		}
		let recording = recording && self.canvas;
		let step = self.gate.step();
		let enabled = step != Step::Disabled;
		if enabled != self.enabled {
			let demand = producer.demand();
			self.catalog.mutate(
				|catalog| {
					if let Some(video) = catalog.video.renditions.get_mut(demand.name()) {
						video.enabled = enabled;
					}
				},
				None,
			)?;
			self.enabled = enabled;
		}
		let rate = match step {
			Step::Disabled | Step::Idle if !recording => {
				if producer.name().is_some() {
					producer.discontinuity().await?;
				}
				return Ok(false);
			}
			// OpenH264 can only raise the bitrate to the rate at open.
			// Reopen at the ceiling and adapt down on subsequent frames.
			Step::Encode(rate) if producer.name().is_some() => rate,
			_ => self.ceiling,
		};
		if producer.name().is_none() || self.refused != Some(rate) {
			self.refused = None;
			if producer.bitrate() != Some(rate)
				&& let Err(error) = producer.set_bitrate(rate).await
			{
				if matches!(error, moq_video::Error::CodecGone(_)) {
					return Err(error.into());
				}
				// A refused retune leaves the encoder running at its old rate.
				tracing::warn!(%error, bitrate = rate.as_bps(), "video encoder kept its previous bitrate");
				self.refused = Some(rate);
			}
		}
		Ok(true)
	}
}
