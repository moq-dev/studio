//! Program catalog and video encoder lifecycle helpers.
//!
//! Source tracks are intentionally absent. Sources render into the program
//! compositor and the program encoder is the only video publisher owned by
//! this crate.

use std::sync::{Arc, Mutex};

use crate::Error;

/// The track-name suffix a video rendition of `codec` is published under.
pub fn suffix(codec: &hang::catalog::VideoCodec) -> Result<&'static str, Error> {
	match codec {
		hang::catalog::VideoCodec::H264(_) => Ok(".avc3"),
		hang::catalog::VideoCodec::H265(_) => Ok(".hev1"),
		other => Err(Error::Unsupported(format!(
			"{other} is not a codec the studio publishes"
		))),
	}
}

pub type Catalog = moq_mux::catalog::Producer;

pub fn edit<E: moq_mux::catalog::hang::CatalogExt>(
	catalog: &mut moq_mux::catalog::Producer<E>,
	f: impl FnOnce(&mut moq_mux::catalog::hang::Catalog<E>),
) -> moq_mux::Result<()> {
	catalog.mutate(f, None)
}

/// The video encoder sessions held by the program's renditions.
#[derive(Clone, Debug, Default)]
pub struct Sessions(Arc<Mutex<State>>);

#[derive(Debug, Default)]
struct State {
	open: usize,
	cap: Option<usize>,
}

impl Sessions {
	pub fn capped(cap: usize) -> Self {
		Self(Arc::new(Mutex::new(State {
			open: 0,
			cap: Some(cap),
		})))
	}

	pub fn open(&self) -> usize {
		self.0.lock().unwrap().open
	}

	fn hold(&self) -> Result<Session, Error> {
		let mut state = self.0.lock().unwrap();
		if let Some(cap) = state.cap
			&& state.open >= cap
		{
			return Err(Error::Sessions(cap));
		}
		state.open += 1;
		Ok(Session(self.clone()))
	}
}

pub struct Session(Sessions);

impl Drop for Session {
	fn drop(&mut self) {
		self.0.0.lock().unwrap().open -= 1;
	}
}

pub trait Encode {
	fn encode(&mut self, frame: &moq_video::Frame) -> Result<(), moq_video::Error>;
	fn receive(&mut self) -> Result<Option<moq_video::encode::Encoded>, moq_video::Error>;
	fn flush(&mut self) -> Result<(), moq_video::Error>;
	fn cut(&mut self) -> Result<(), moq_video::Error>;
	fn set_bitrate(&mut self, bitrate: moq_net::bandwidth::Rate) -> Result<(), moq_video::Error>;
}

impl Encode for moq_video::encode::Encoder {
	fn encode(&mut self, frame: &moq_video::Frame) -> Result<(), moq_video::Error> {
		self.encode(frame)
	}
	fn receive(&mut self) -> Result<Option<moq_video::encode::Encoded>, moq_video::Error> {
		self.receive()
	}
	fn flush(&mut self) -> Result<(), moq_video::Error> {
		self.flush()
	}
	fn cut(&mut self) -> Result<(), moq_video::Error> {
		self.cut()
	}
	fn set_bitrate(&mut self, bitrate: moq_net::bandwidth::Rate) -> Result<(), moq_video::Error> {
		self.set_bitrate(bitrate)
	}
}

fn publish_ready<E: Encode>(encoder: &mut E, producer: &mut moq_video::encode::Publisher) -> Result<(), Error> {
	while let Some(encoded) = encoder.receive()? {
		producer.publish(&encoded)?;
	}
	Ok(())
}

/// An encoder and the program video track it publishes into.
pub struct Encoding<E: Encode = moq_video::encode::Encoder> {
	producer: Option<moq_video::encode::Publisher>,
	encoder: Option<(E, Session)>,
	sessions: Sessions,
}

impl<E: Encode> Encoding<E> {
	pub fn new(producer: moq_video::encode::Publisher, sessions: Sessions) -> Self {
		Self {
			producer: Some(producer),
			encoder: None,
			sessions,
		}
	}

	pub fn is_open(&self) -> bool {
		self.encoder.is_some()
	}

	pub fn watched(&self) -> bool {
		self.demand().wanted()
	}

	pub fn demand(&self) -> moq_net::track::Demand {
		self.producer.as_ref().expect("open until it ends").demand()
	}

	pub fn hold(&mut self) -> Result<Session, Error> {
		self.drain()?;
		self.sessions.hold()
	}

	pub fn open(&mut self, session: Session, encoder: E) -> Result<(), Error> {
		self.drain()?;
		self.encoder = Some((encoder, session));
		Ok(())
	}

	pub fn encode(&mut self, frame: &moq_video::Frame) -> Result<(), Error> {
		let (encoder, _) = self.encoder.as_mut().expect("an encoder is open");
		encoder.encode(frame)?;
		publish_ready(encoder, self.producer.as_mut().expect("open until it ends"))
	}

	pub fn cut(&mut self) -> Result<(), Error> {
		let (encoder, _) = self.encoder.as_mut().expect("an encoder is open");
		Ok(encoder.cut()?)
	}

	pub fn set_bitrate(&mut self, bitrate: moq_net::bandwidth::Rate) -> Result<(), Error> {
		let (encoder, _) = self.encoder.as_mut().expect("an encoder is open");
		Ok(encoder.set_bitrate(bitrate)?)
	}

	pub fn set_enabled(&mut self, enabled: bool) -> Result<(), Error> {
		self.producer
			.as_mut()
			.expect("open until it ends")
			.set_enabled(enabled)?;
		Ok(())
	}

	pub fn drain(&mut self) -> Result<(), Error> {
		let (Some((mut encoder, session)), Some(producer)) = (self.encoder.take(), &mut self.producer) else {
			return Ok(());
		};
		let drained = encoder
			.flush()
			.map_err(Error::from)
			.and_then(|()| publish_ready(&mut encoder, producer));
		drop(encoder);
		drop(session);
		drained
	}

	pub fn discontinuity(&mut self) -> Result<(), Error> {
		self.drain()?;
		self.producer.as_mut().expect("open until it ends").discontinuity()?;
		Ok(())
	}

	pub fn pause(&mut self) -> Result<(), Error> {
		let producer = self.producer.as_mut().expect("open until it ends");
		if let Some((encoder, _)) = &mut self.encoder {
			encoder.flush()?;
			publish_ready(encoder, producer)?;
			encoder.cut()?;
		}
		producer.discontinuity()?;
		Ok(())
	}

	pub fn finish(mut self) -> Result<(), Error> {
		self.end()
	}

	pub fn abort(mut self) {
		self.encoder = None;
		self.producer = None;
	}

	fn end(&mut self) -> Result<(), Error> {
		let drained = self.drain();
		let Some(producer) = self.producer.take() else {
			return drained;
		};
		drained?;
		drop(producer.finish()?);
		Ok(())
	}
}

impl<E: Encode> Drop for Encoding<E> {
	fn drop(&mut self) {
		let _ = self.end();
	}
}
