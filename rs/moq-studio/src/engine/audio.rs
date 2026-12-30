//! The caller's runtime drives source decoding and the sample clock while
//! the program thread may be blocked in a synchronous GPU submission.
use std::task::Poll;

use super::*;
use moq_audio::encode::Producer;

const AUDIO_PERIOD: Duration = Duration::from_millis(10);
const AUDIO_RESYNC: Duration = Duration::from_millis(100);

pub(super) struct Worker {
	pub opus: Track,
	pub off_air: Track,
	pub aac: Track,
	pub pts: watch::Receiver<Option<moq_net::Timestamp>>,
	pub task: tokio::task::JoinHandle<()>,
}

impl Worker {
	pub fn start(
		io: &tokio::runtime::Handle,
		mut mixer: source::Mixer,
		sources: &Sources,
		clock: ProgramClock,
		start: Instant,
		[program, preview]: [Producer; 2],
		events: mpsc::UnboundedSender<ProgramEvent>,
	) -> Self {
		let opus = Track::default();
		opus.set(Ok(program));
		let off_air = Track::default();
		off_air.set(Ok(preview));
		let aac = Track::default();
		let mut output = Output {
			reader: sources.mix().reader(),
			rate: sources.context().audio.config().sample_rate,
			clock,
			start,
			position: None,
			last: None,
			opus: opus.clone(),
			off_air: off_air.clone(),
			aac: aac.clone(),
		};
		// Coalesce demand notifications and PTS while the actor is rendering.
		let (ticks, pts) = watch::channel(None);
		let task = io.spawn(async move {
			let mut interval = kio::clock::interval_at(start, AUDIO_PERIOD);
			interval.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
			loop {
				let tick = interval.tick().await;
				mixer.advance_to(tick.saturating_duration_since(start));
				if let Err(error) = output.encode() {
					tracing::error!(%error, "program audio encoder stopped");
					let _ = events.send(ProgramEvent::AudioFailed(error));
				}
				if ticks.send(output.last).is_err() {
					break;
				}
			}
		});
		Self {
			opus,
			off_air,
			aac,
			pts,
			task,
		}
	}
}

/// The actor installs and retires encoders. Only audio writes and short
/// track state changes take this lock, never rendering or encoder setup.
#[derive(Clone, Default)]
pub(super) struct Track(Arc<Mutex<Option<Result<Encoder, String>>>>);

struct Encoder {
	producer: Producer,
	demand: moq_net::track::Demand,
	writing: bool,
}

impl Track {
	pub fn set(&self, producer: Result<Producer, String>) {
		*self.0.lock().unwrap() = Some(producer.map(|producer| Encoder {
			demand: producer.demand(),
			producer,
			writing: false,
		}));
	}

	pub fn take(&self) -> Option<Producer> {
		self.0.lock().unwrap().take()?.ok().map(|encoder| encoder.producer)
	}

	pub fn clear(&self) {
		self.take();
	}

	pub fn is_empty(&self) -> bool {
		self.0.lock().unwrap().is_none()
	}

	pub fn available(&self) -> bool {
		matches!(*self.0.lock().unwrap(), Some(Ok(_)))
	}

	pub fn error(&self) -> Option<String> {
		self.0.lock().unwrap().as_ref()?.as_ref().err().cloned()
	}

	fn wanted(&self) -> bool {
		let mut slot = self.0.lock().unwrap();
		let Some(Ok(encoder)) = slot.as_mut() else { return false };
		let wanted = encoder.demand.wanted();
		encoder.writing &= wanted;
		wanted
	}

	fn write(&self, frame: &moq_audio::Frame, reanchor: bool) -> Result<(), String> {
		let mut slot = self.0.lock().unwrap();
		let Some(Ok(encoder)) = slot.as_mut() else {
			return Ok(());
		};
		// The actor may have replaced the track since the tick sampled demand.
		if !encoder.writing && !encoder.demand.wanted() {
			return Ok(());
		}
		if reanchor || !encoder.writing {
			encoder.producer.reanchor();
			encoder.writing = true;
		}
		if let Err(error) = encoder.producer.write(frame) {
			let error = error.to_string();
			*slot = Some(Err(error.clone()));
			return Err(error);
		}
		Ok(())
	}
}

struct Output {
	reader: moq_audio::bus::Reader,
	rate: u32,
	clock: ProgramClock,
	start: Instant,
	position: Option<u64>,
	last: Option<moq_net::Timestamp>,
	opus: Track,
	off_air: Track,
	aac: Track,
}

impl Output {
	fn encode(&mut self) -> Result<(), String> {
		let opus = self.opus.wanted();
		let aac = self.aac.wanted();
		let off_air = self.off_air.wanted();
		if !opus && !aac && !off_air {
			let waiter = kio::Waiter::noop();
			while let Poll::Ready(Some(_)) = self.reader.poll_read(&waiter) {}
			self.position = None;
			return Ok(());
		}
		let waiter = kio::Waiter::noop();
		while let Poll::Ready(Some(block)) = self.reader.poll_read(&waiter) {
			let mut reanchor = self.position.is_none();
			if let Some(previous) = self.position
				&& block.position > previous
			{
				// `Mixer::advance_to` skips old bus blocks after a suspend or a
				// long encoder stall. Reanchor the Host-clock encoder at the next
				// block instead of leaving it with a stale sample timeline.
				reanchor = true;
			}
			self.position = Some(block.position.saturating_add(block.frames() as u64));
			let Ok(timestamp) = self.clock.capture_audio_block(self.start, block.position, self.rate) else {
				continue;
			};
			if let Some(previous) = self.last {
				let duration = block.frames() as u128 * 1_000_000 / u128::from(self.rate);
				if timestamp.as_micros().is_ok_and(|now| {
					previous.as_micros().is_ok_and(|before| {
						now > before.saturating_add(duration).saturating_add(AUDIO_RESYNC.as_micros())
					})
				}) {
					reanchor = true;
				}
			}
			let data: Vec<u8> = block.data.iter().flat_map(|sample| sample.to_le_bytes()).collect();
			let frame = moq_audio::Frame::new(timestamp, bytes::Bytes::from(data));
			if aac {
				// Destination status reports AAC errors independently of Opus.
				let _ = self.aac.write(&frame, reanchor);
			}
			if off_air && let Err(error) = self.off_air.write(&frame, reanchor) {
				tracing::warn!(%error, "off-air audio encoder stopped");
			}
			if opus {
				self.opus.write(&frame, reanchor)?;
			}
			self.last = Some(timestamp);
		}
		Ok(())
	}
}
