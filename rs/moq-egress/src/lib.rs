//! Fan one MoQ broadcast out to many RTMP, RTMPS and WHIP destinations.
//!
//! [`Egress`] reads a broadcast through an origin, once however many destinations take it, and
//! remuxes the renditions each [`Destination`] names. It never decodes or encodes, so a
//! destination that needs another codec or bitrate needs a rendition that has it.
//!
//! Destinations are independent. Each reads the broadcast's cache at its own pace and holds only
//! what its muxer and socket buffer, so one that stops reading skips the media it is too late for
//! and never holds back the rest. One that drops is dialed again until it is dropped here, the
//! broadcast ends, or it [refuses](State::Failed) the stream.
//!
//! [`Config::default`] permits public destination addresses only. A server host
//! should keep that default when users name destinations, and opt into private
//! addresses only for trusted internal deployments.
//!
//! ```no_run
//! # async fn run(origin: moq_net::origin::Consumer) -> Result<(), Box<dyn std::error::Error>> {
//! use moq_egress::{Dialer, Egress, Endpoint, State, Target};
//!
//! let broadcast = origin.request("live/cam", None).await?;
//! let egress = Egress::new(&Dialer::new(Default::default())?, origin, broadcast)?;
//!
//! let endpoint = Endpoint::rtmp("rtmps://ingest.example.com/live".parse()?, "stream-key")?;
//! let mut destination = egress.add(Target::new(endpoint));
//! while let Some(state) = destination.next().await {
//!     if let State::Failed { error, .. } = state {
//!         eprintln!("refused: {error}");
//!     }
//! }
//! # Ok(())
//! # }
//! ```

mod destination;
mod dialer;
mod egress;
mod endpoint;
mod error;
#[cfg(test)]
mod test;

pub use destination::{Destination, State, Stats, Target};
pub use dialer::{Backoff, Config, Dialer, FailureKind};
pub use egress::Egress;
pub use endpoint::Endpoint;
pub use error::{Error, Result};
