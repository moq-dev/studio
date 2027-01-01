//! Shared program audio clock, encoder configuration, and worker.
//! The caller's runtime drives the source clock while a dedicated OS worker
//! advances the mixer and performs synchronous codec work.

use super::program::ProgramEvent;
use super::*;
use crate::mix;
use std::sync::mpsc as std_mpsc;
use std::task::Poll;

#[cfg(test)]
mod test;

/// Shared wall-clock mapping for audio and video PTS.
#[derive(Clone, Debug)]
pub struct ProgramClock {
	clock: moq_mux::Clock,
	last_video: Option<moq_net::Timestamp>,
}
impl ProgramClock {
	pub fn new() -> Self {
		Self {
			clock: moq_mux::Clock::new(),
			last_video: None,
		}
	}
	pub fn clock(&self) -> &moq_mux::Clock {
		&self.clock
	}
	pub fn capture_audio(&self, at: Instant) -> anyhow::Result<moq_net::Timestamp> {
		Ok(self.clock.capture(at)?)
	}
	/// Keep sample-exact bus positions while following the host clock across suspend gaps.
	pub fn capture_audio_block(&self, start: Instant, position: u64, rate: u32) -> anyhow::Result<moq_net::Timestamp> {
		let nanos = u128::from(position) * 1_000_000_000 / u128::from(rate);
		self.capture_audio(start.saturating_add(Duration::from_nanos(nanos.min(u128::from(u64::MAX)) as u64)))
	}
	pub fn capture_video(&mut self, at: Instant) -> anyhow::Result<moq_net::Timestamp> {
		let mut timestamp = self.clock.capture(at)?;
		if let Some(previous) = self.last_video
			&& timestamp.as_micros()? <= previous.as_micros()?
		{
			timestamp = moq_net::Timestamp::from_micros(previous.as_micros()?.saturating_add(1) as u64)?;
		}
		self.last_video = Some(timestamp);
		Ok(timestamp)
	}
}
impl Default for ProgramClock {
	fn default() -> Self {
		Self::new()
	}
}

pub fn program_audio_options(input: &moq_audio::encode::Input) -> moq_audio::encode::Options {
	let mut options = moq_audio::encode::Options::default();
	options.track = Some("audio".into());
	options.config = moq_audio::encode::Config::from_input(moq_audio::encode::Codec::Opus, input);
	options.config.bitrate = Some(AUDIO_BITRATE);
	options.clock = Some(moq_audio::encode::Clock::Host);
	options
}

use moq_audio::encode::Producer;
const AUDIO_PERIOD: Duration = Duration::from_millis(10);
type FinishedResult = Option<Result<moq_audio::encode::Finished, String>>;
type FinishedPair = (FinishedResult, FinishedResult);
type Wake = std_mpsc::SyncSender<()>;

enum Command {
	Install(Kind, u64, Option<Box<Producer>>),
	FinishTrack(Kind, std_mpsc::Sender<FinishedResult>),
	Finish(std_mpsc::Sender<FinishedPair>),
	Clear(Kind, u64, std_mpsc::Sender<()>),
	Stop,
}
#[derive(Clone, Copy)]
enum Kind {
	Opus,
	OffAir,
	Aac,
}
#[derive(Default)]
struct State {
	ready: bool,
	error: Option<String>,
	generation: u64,
}

pub(super) struct Worker {
	pub opus: Track,
	pub off_air: Track,
	preview_retry: crate::retry::Retry,
	preview_retry_at: Instant,
	pub aac: Track,
	pub pts: watch::Receiver<Option<moq_net::Timestamp>>,
	pub task: tokio::task::JoinHandle<()>,
	stop: tokio::sync::watch::Sender<bool>,
	commands: std_mpsc::Sender<Command>,
	wake: Wake,
	thread: Option<std::thread::JoinHandle<()>>,
}
impl Worker {
	pub fn start(
		io: &tokio::runtime::Handle,
		mixer: source::Mixer,
		sources: &Sources,
		clock: ProgramClock,
		start: Instant,
		[program, preview]: [Producer; 2],
		events: mpsc::UnboundedSender<ProgramEvent>,
	) -> Self {
		let (commands, receiver) = std_mpsc::channel();
		let (wake, wakes) = std_mpsc::sync_channel(1);
		let pending = Arc::new(Mutex::new(None));
		let (ticks, pts) = watch::channel(None);
		let (stop, mut stopped) = tokio::sync::watch::channel(false);
		let opus = Track::new(commands.clone(), wake.clone(), Kind::Opus, true);
		let off_air = Track::new(commands.clone(), wake.clone(), Kind::OffAir, true);
		let aac = Track::new(commands.clone(), wake.clone(), Kind::Aac, false);
		let rate = sources.context().audio.config().sample_rate;
		let output = Output {
			reader: sources.mix().reader(),
			frames: mix::Frames::new(clock, start, rate),
			last: None,
			opus: Slot::new(program, Kind::Opus, opus.state.clone()),
			off_air: Slot::new(preview, Kind::OffAir, off_air.state.clone()),
			aac: Slot::empty(Kind::Aac, aac.state.clone()),
		};
		let worker_io = io.clone();
		let thread_pending = pending.clone();
		let thread = std::thread::Builder::new()
			.name("program-audio-encode".into())
			.spawn(move || {
				let _runtime = worker_io.enter();
				let mut output = output;
				while wakes.recv().is_ok() {
					while let Ok(command) = receiver.try_recv() {
						match command {
							Command::Install(kind, generation, producer) => {
								output.slot_mut(kind).install(generation, producer)
							}
							Command::FinishTrack(kind, reply) => {
								let _ = reply.send(output.slot_mut(kind).finish());
							}
							Command::Finish(reply) => {
								if let Err(error) = output.encode() {
									tracing::error!(%error, "program audio encoder stopped while flushing");
								}
								let _ = reply.send((output.off_air.finish(), output.opus.finish()));
								return;
							}
							Command::Clear(kind, generation, reply) => {
								output.slot_mut(kind).clear(generation);
								let _ = reply.send(());
							}
							Command::Stop => return,
						}
					}
					let tick = thread_pending.lock().unwrap().take();
					if tick.is_some() {
						if let Err(error) = output.encode() {
							tracing::error!(%error, "program audio encoder stopped");
							let _ = events.send(ProgramEvent::AudioFailed(error));
						}
						let _ = ticks.send(output.last);
					}
				}
			})
			.expect("cannot start program audio encoder");
		let task_pending = pending.clone();
		let task_wake = wake.clone();
		let task = io.spawn(async move {
			let mut mixer = mixer;
			let mut interval = kio::clock::interval_at(start, AUDIO_PERIOD);
			interval.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
			loop {
				let tick = tokio::select! { tick = interval.tick() => tick, _ = stopped.changed() => break };
				mixer.advance_to(tick);
				*task_pending.lock().unwrap() = Some(tick);
				let _ = task_wake.try_send(());
			}
		});
		Self {
			opus,
			off_air,
			preview_retry: Default::default(),
			preview_retry_at: start,
			aac,
			pts,
			task,
			stop,
			commands,
			wake,
			thread: Some(thread),
		}
	}
	/// A failed preview loses its catalog entry and thus its demand. Republish
	/// independently of video subscriptions, pacing persistent failures.
	pub fn recover_preview(&mut self, open: impl FnOnce() -> Result<Producer, moq_audio::Error>) {
		if self.off_air.available() {
			return;
		}
		let now = kio::clock::now();
		if now < self.preview_retry_at {
			return;
		}
		let delay = self
			.preview_retry
			.next(now.saturating_duration_since(self.preview_retry_at));
		self.preview_retry_at = now.saturating_add(delay);
		match open() {
			Ok(producer) => self.off_air.set(Ok(producer)),
			Err(error) => tracing::warn!(%error, "cannot reopen off-air audio"),
		}
	}

	fn notify(&self) {
		let _ = self.wake.try_send(());
	}
	pub fn finish(&self) -> FinishedPair {
		let (reply, receive) = std_mpsc::channel();
		if self.commands.send(Command::Finish(reply)).is_err() {
			return (None, None);
		}
		self.notify();
		receive.recv().unwrap_or((None, None))
	}
	pub fn stop_ticks(&self) {
		self.task.abort();
	}

	pub fn stop(&self) {
		let _ = self.stop.send(true);
		let _ = self.commands.send(Command::Stop);
		self.notify();
	}
}
impl Drop for Worker {
	fn drop(&mut self) {
		self.stop();
		if let Some(thread) = self.thread.take()
			&& thread.join().is_err()
		{
			tracing::error!("program audio worker panicked");
		}
	}
}

#[derive(Clone)]
pub(super) struct Track {
	state: Arc<Mutex<State>>,
	commands: std_mpsc::Sender<Command>,
	wake: Wake,
	kind: Kind,
}
impl Track {
	fn new(commands: std_mpsc::Sender<Command>, wake: Wake, kind: Kind, ready: bool) -> Self {
		Self {
			state: Arc::new(Mutex::new(State {
				ready,
				..State::default()
			})),
			commands,
			wake,
			kind,
		}
	}
	pub fn set(&self, producer: Result<Producer, String>) {
		let generation = {
			let mut state = self.state.lock().unwrap();
			state.generation = state.generation.wrapping_add(1);
			state.ready = producer.is_ok();
			state.error = producer.as_ref().err().cloned();
			state.generation
		};
		let _ = self
			.commands
			.send(Command::Install(self.kind, generation, producer.ok().map(Box::new)));
		let _ = self.wake.try_send(());
	}
	pub fn clear(&self) {
		let generation = {
			let mut state = self.state.lock().unwrap();
			state.generation = state.generation.wrapping_add(1);
			state.ready = false;
			state.error = None;
			state.generation
		};
		let (reply, receive) = std_mpsc::channel();
		let _ = self.commands.send(Command::Clear(self.kind, generation, reply));
		let _ = self.wake.try_send(());
		let _ = receive.recv();
	}
	pub fn finish(&self) -> FinishedResult {
		let (reply, receive) = std_mpsc::channel();
		if self.commands.send(Command::FinishTrack(self.kind, reply)).is_err() {
			return None;
		}
		let _ = self.wake.try_send(());
		receive.recv().ok().flatten()
	}
	pub fn is_empty(&self) -> bool {
		let state = self.state.lock().unwrap();
		!state.ready && state.error.is_none()
	}
	pub fn available(&self) -> bool {
		self.state.lock().unwrap().ready
	}
	pub fn error(&self) -> Option<String> {
		self.state.lock().unwrap().error.clone()
	}
}

struct Slot {
	producer: Option<Producer>,
	demand: Option<moq_net::track::Demand>,
	writing: bool,
	state: Arc<Mutex<State>>,
	generation: u64,
}
impl Slot {
	fn new(producer: Producer, _kind: Kind, state: Arc<Mutex<State>>) -> Self {
		let demand = producer.demand();
		Self {
			producer: Some(producer),
			demand: Some(demand),
			writing: false,
			state,
			generation: 0,
		}
	}
	fn empty(_kind: Kind, state: Arc<Mutex<State>>) -> Self {
		Self {
			producer: None,
			demand: None,
			writing: false,
			state,
			generation: 0,
		}
	}
	fn install(&mut self, generation: u64, producer: Option<Box<Producer>>) {
		if generation < self.generation {
			return;
		}
		self.generation = generation;
		// Track::set has already published this status, possibly followed by
		// another replacement while this command waited in the queue.
		self.producer = producer.map(|producer| *producer);
		self.demand = self.producer.as_ref().map(Producer::demand);
		self.writing = false;
	}
	fn take(&mut self) -> Option<Producer> {
		self.demand = None;
		self.writing = false;
		self.producer.take()
	}
	fn clear(&mut self, generation: u64) {
		if generation >= self.generation {
			self.generation = generation;
			let _ = self.take();
		}
	}
	/// Only the current producer can retire the track. Track::set publishes
	/// its replacement before the encoder thread processes Install.
	fn retire(&self, error: Option<String>) -> bool {
		let mut state = self.state.lock().unwrap();
		if state.generation != self.generation {
			return false;
		}
		state.ready = false;
		state.error = error;
		true
	}
	fn finish(&mut self) -> FinishedResult {
		let producer = self.take();
		self.retire(None);
		producer.map(|producer| producer.finish().map_err(|error| error.to_string()))
	}
	fn wanted(&mut self) -> bool {
		let wanted = self.demand.as_ref().is_some_and(moq_net::track::Demand::wanted);
		self.writing &= wanted;
		wanted
	}
	fn write(&mut self, frame: &moq_audio::Frame, reanchor: bool) -> Result<(), String> {
		let Some(producer) = self.producer.as_mut() else {
			return Ok(());
		};
		if !self.writing && !self.demand.as_ref().is_some_and(moq_net::track::Demand::wanted) {
			return Ok(());
		}
		if reanchor || !self.writing {
			producer.reanchor();
			self.writing = true;
		}
		match producer.write(frame) {
			Ok(()) => Ok(()),
			Err(error) => {
				let error = error.to_string();
				drop(self.take());
				if self.retire(Some(error.clone())) {
					Err(error)
				} else {
					Ok(())
				}
			}
		}
	}
}

struct Output {
	reader: moq_audio::bus::Reader,
	frames: mix::Frames,
	last: Option<moq_net::Timestamp>,
	opus: Slot,
	off_air: Slot,
	aac: Slot,
}
impl Output {
	fn slot_mut(&mut self, kind: Kind) -> &mut Slot {
		match kind {
			Kind::Opus => &mut self.opus,
			Kind::OffAir => &mut self.off_air,
			Kind::Aac => &mut self.aac,
		}
	}
	fn encode(&mut self) -> Result<(), String> {
		let opus = self.opus.wanted();
		let aac = self.aac.wanted();
		let off_air = self.off_air.wanted();
		if !opus && !aac && !off_air {
			let waiter = kio::Waiter::noop();
			while let Poll::Ready(Some(_)) = self.reader.poll_read(&waiter) {}
			self.frames.idle();
			return Ok(());
		}
		let waiter = kio::Waiter::noop();
		while let Poll::Ready(Some(block)) = self.reader.poll_read(&waiter) {
			let (frame, reanchor) = self.frames.frame(&block).map_err(|error| error.to_string())?;
			if aac {
				// AAC failures are reported by destination status while Opus keeps the program alive.
				let _ = self.aac.write(&frame, reanchor);
			}
			if off_air && let Err(error) = self.off_air.write(&frame, reanchor) {
				tracing::warn!(%error, "off-air audio encoder stopped");
			}
			if opus {
				self.opus.write(&frame, reanchor)?;
			}
			self.last = Some(frame.timestamp);
		}
		Ok(())
	}
}
