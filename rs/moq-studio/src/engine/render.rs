//! Program video encoding workers and GPU readback.

use super::program::RenderLoop;
use super::*;

/// The program video ladder.  GPU copies and codec work happen on this
/// dedicated worker so the program actor keeps accepting control commands at
/// the frame clock even when a hardware encoder is draining a frame.
pub(super) struct VideoOutput {
	pub(super) idle: bool,
	pub(super) frames: Option<std_mpsc::SyncSender<VideoWorkerInput>>,
	pub(super) thread: Option<JoinHandle<Vec<moq_video::encode::Finished>>>,
	pub(super) encoded: Arc<AtomicU64>,
	pub(super) copies: Arc<AtomicU64>,
	pub(super) failed: Arc<Mutex<Option<String>>>,
	pub(super) demands: Vec<moq_net::track::Demand>,
}

pub(super) struct VideoInput {
	pub(super) recording: bool,
	pub(super) frame: export::Frame,
	pub(super) timestamp: moq_net::Timestamp,
}

pub(super) enum VideoWorkerInput {
	Idle,
	Frame(VideoInput),
	Flush(std_mpsc::SyncSender<()>),
}

pub(super) struct VideoRung {
	pub(super) gate: Option<canvas::RungGate>,
	pub(super) exporter: moq_video::render::export::Exporter,
	pub(super) producer: moq_video::encode::Producer,
	pub(super) scaler: Option<Arc<export::Scale>>,
}
impl VideoOutput {
	pub(super) async fn new(
		gpu: &Gpu,
		scalers: &export::Scalers,
		broadcast: &moq_net::broadcast::Producer,
		catalog: moq_mux::catalog::Producer,
		canvas: moq_scene::Canvas,
		allocator: watch::Receiver<moq_net::bandwidth::Allocator>,
		generation: u64,
	) -> anyhow::Result<Self> {
		let sizes = crate::ladder::sizes(canvas.size());
		let mut rungs = Vec::with_capacity(sizes.len());
		let mut lower = None;
		let mut lower_rate = None;
		for (index, size) in sizes.iter().copied().enumerate().rev() {
			let config = crate::ladder::encoder_config(size, canvas.framerate());
			let (exporter, config, _) = moq_video::render::export::Exporter::new(&gpu.device, &gpu.queue, &config)
				.await
				.with_context(|| format!("cannot open H.264 {}x{} exporter", size.width, size.height))?;
			let ceiling = config.resolved_bitrate();
			let mut options = moq_video::encode::Options::new(config);
			if index == 0 {
				options.track = Some(format!("canvas-{generation}"));
			}
			options.lower = lower.take();
			let producer = moq_video::encode::Producer::new(broadcast, catalog.clone(), options)
				.await
				.with_context(|| format!("cannot open H.264 {}x{} producer", size.width, size.height))?;
			lower = Some(producer.rung());
			let gate = canvas::RungGate::new(
				allocator.clone(),
				&producer,
				catalog.clone(),
				ceiling,
				lower_rate,
				index == 0,
			);
			lower_rate = Some(ceiling);
			rungs.push(VideoRung {
				gate: Some(gate),
				exporter,
				producer,
				scaler: scalers.get(gpu, canvas.size(), size),
			});
		}
		rungs.reverse();
		Self::spawn(rungs)
	}

	pub(super) fn spawn(rungs: Vec<VideoRung>) -> anyhow::Result<Self> {
		let encoded = Arc::new(AtomicU64::new(0));
		let worker_encoded = encoded.clone();
		let copies = Arc::new(AtomicU64::new(0));
		let worker_copies = copies.clone();
		let failed = Arc::new(Mutex::new(None));
		let worker_failed = failed.clone();
		let demands = rungs.iter().map(|rung| rung.producer.demand()).collect();
		let (sender, receiver) = std_mpsc::sync_channel(export::QUEUED);
		let thread = std::thread::Builder::new()
			.name("program-video".into())
			.spawn(move || -> Vec<moq_video::encode::Finished> {
				let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
					Ok(runtime) => runtime,
					Err(error) => {
						tracing::error!(%error, "cannot start program video runtime");
						*worker_failed.lock().unwrap() = Some(error.to_string());
						return Vec::new();
					}
				};
				runtime.block_on(video_worker(
					receiver,
					rungs,
					worker_encoded,
					worker_copies,
					worker_failed,
				))
			})
			.context("cannot start program video worker")?;
		Ok(Self {
			idle: false,
			frames: Some(sender),
			thread: Some(thread),
			encoded,
			copies,
			failed,
			demands,
		})
	}

	pub(super) fn demanded(&self) -> bool {
		self.demands.iter().any(moq_net::track::Demand::wanted)
	}

	pub(super) fn failure(&self) -> Option<String> {
		self.failed.lock().unwrap().clone().or_else(|| {
			self.thread
				.as_ref()
				.is_some_and(std::thread::JoinHandle::is_finished)
				.then(|| "program video worker stopped unexpectedly".to_owned())
		})
	}

	pub(super) fn send(&mut self, tick: &mut export::Tick, recording: bool) {
		self.send_frame(tick, recording, false);
	}

	pub(super) fn send_off_air(&mut self, tick: &mut export::Tick) {
		self.send_frame(tick, false, true);
	}

	pub(super) fn send_frame(&mut self, tick: &mut export::Tick, recording: bool, off_air: bool) {
		let Some(sender) = &self.frames else { return };
		// Release hardware after the last subscriber leaves, including a
		// failed initial dial. A recording can still be attaching to its track.
		if !self.demanded() {
			if !recording && !self.idle {
				self.idle = sender.try_send(VideoWorkerInput::Idle).is_ok();
			}
			return;
		}
		self.idle = false;
		let frame = match if off_air {
			tick.snapshot_off_air()
		} else {
			tick.snapshot()
		} {
			Ok(Some(frame)) => frame,
			Ok(None) => return,
			Err(error) => {
				*self.failed.lock().unwrap() = Some(error.to_string());
				return;
			}
		};
		// A full bounded queue is normal backpressure. The worker will encode
		// the next frame and the compositor remains responsive. A disconnected
		// queue means the worker exited and is a real output failure.
		match sender.try_send(VideoWorkerInput::Frame(VideoInput {
			recording,
			frame,
			timestamp: tick.timestamp,
		})) {
			Ok(()) | Err(std_mpsc::TrySendError::Full(_)) => {}
			Err(std_mpsc::TrySendError::Disconnected(_)) => {
				*self.failed.lock().unwrap() = Some("program video worker stopped".into());
			}
		}
	}

	pub(super) fn stop(&mut self) -> Vec<moq_video::encode::Finished> {
		self.frames.take();
		match self.thread.take() {
			Some(thread) => match thread.join() {
				Ok(finished) => finished,
				Err(_) => {
					tracing::error!("program video worker panicked");
					Vec::new()
				}
			},
			None => Vec::new(),
		}
	}

	pub(super) fn flush_sender(sender: &std_mpsc::SyncSender<VideoWorkerInput>) {
		let (done, complete) = std_mpsc::sync_channel(0);
		if sender.send(VideoWorkerInput::Flush(done)).is_ok() {
			let _ = complete.recv();
		}
	}

	/// Release the actor immediately when an off-air viewer leaves. The worker
	/// still drains its bounded queue and finishes its producers on a joiner
	/// thread, so a control command never waits for codec teardown.
	pub(super) fn stop_background(&mut self) {
		self.frames.take();
		let Some(thread) = self.thread.take() else { return };
		std::thread::Builder::new()
			.name("program-video-stop".into())
			.spawn(move || {
				if thread.join().is_err() {
					tracing::error!("program video worker panicked while stopping");
				}
			})
			.expect("cannot start program video stop thread");
	}
}

impl Drop for VideoOutput {
	fn drop(&mut self) {
		self.frames.take();
		let Some(thread) = self.thread.take() else { return };
		if thread.thread().id() == std::thread::current().id() {
			return;
		}
		if thread.join().is_err() {
			tracing::error!("program video worker panicked while dropping");
		}
	}
}

async fn video_worker(
	receiver: std_mpsc::Receiver<VideoWorkerInput>,
	mut rungs: Vec<VideoRung>,
	encoded: Arc<AtomicU64>,
	copies: Arc<AtomicU64>,
	failed: Arc<Mutex<Option<String>>>,
) -> Vec<moq_video::encode::Finished> {
	'frames: while let Ok(input) = receiver.recv() {
		let input = match input {
			VideoWorkerInput::Frame(input) => input,
			VideoWorkerInput::Idle => {
				for rung in &mut rungs {
					if let Err(error) = rung.producer.discontinuity().await {
						*failed.lock().unwrap() = Some(error.to_string());
						break 'frames;
					}
				}
				continue;
			}
			VideoWorkerInput::Flush(done) => {
				let _ = done.send(());
				continue;
			}
		};
		for rung in &mut rungs {
			if let Some(canvas) = &mut rung.gate {
				match canvas.encode(&mut rung.producer, input.recording).await {
					Ok(true) => {}
					Ok(false) => continue,
					Err(error) => {
						*failed.lock().unwrap() = Some(error.to_string());
						break 'frames;
					}
				}
			}
			let pending = match input
				.frame
				.copy(rung.scaler.as_deref(), &mut rung.exporter, input.timestamp)
			{
				Ok(Some(pending)) => {
					copies.fetch_add(1, Ordering::Relaxed);
					pending
				}
				Ok(None) => continue,
				Err(error) => {
					tracing::error!(%error, "program video GPU copy failed");
					*failed.lock().unwrap() = Some(error.to_string());
					continue;
				}
			};
			let frame = match pending.wait() {
				Ok(frame) => frame,
				Err(error) => {
					tracing::error!(%error, "program video readback failed");
					*failed.lock().unwrap() = Some(error.to_string());
					continue;
				}
			};
			if let Err(error) = rung.producer.write(Arc::new(frame)).await {
				tracing::error!(%error, "video encoder failed");
				*failed.lock().unwrap() = Some(error.to_string());
				break 'frames;
			}
			if rung.producer.name().is_some() {
				encoded.fetch_add(1, Ordering::Relaxed);
			}
		}
	}
	let mut finished = Vec::new();
	for rung in rungs {
		match rung.producer.finish().await {
			Ok(handle) => finished.push(handle),
			Err(error) => tracing::error!(%error, "program H.264 encoder did not finish cleanly"),
		}
	}
	finished
}

pub(super) fn encode_preview(
	size: moq_video::Size,
	pending: moq_video::render::readback::Pending,
) -> anyhow::Result<bytes::Bytes> {
	let rgba = pending.wait()?.into_data();
	let mut jpeg = Vec::new();
	jpeg_encoder::Encoder::new(&mut jpeg, 85).encode(
		&rgba,
		size.width.try_into().context("preview is too wide for JPEG")?,
		size.height.try_into().context("preview is too tall for JPEG")?,
		jpeg_encoder::ColorType::Rgba,
	)?;
	Ok(jpeg.into())
}

impl RenderLoop {
	pub(super) fn preview_copy(
		&mut self,
		canvas: moq_scene::Canvas,
	) -> anyhow::Result<Option<(moq_video::Size, moq_video::render::readback::Pending)>> {
		let texture = self
			.compositor
			.preview()
			.unwrap_or_else(|| self.compositor.program_frame().texture())
			.clone();
		let canvas = self.compositor.preview_canvas().unwrap_or(canvas);
		let size = moq_video::Size::new(canvas.width(), canvas.height());
		let Some(pending) = self.readback(&texture)? else {
			return Ok(None);
		};
		Ok(Some((size, pending)))
	}

	pub(super) fn readback(
		&mut self,
		texture: &wgpu::Texture,
	) -> anyhow::Result<Option<moq_video::render::readback::Pending>> {
		let size = moq_video::Size::new(texture.width(), texture.height());
		const READBACK_POOL_LIMIT: usize = 8;
		if let Some(position) = self.readback_lru.iter().position(|cached| *cached == size) {
			self.readback_lru.remove(position);
		}
		self.readback_lru.push_back(size);
		if !self.readbacks.contains_key(&size)
			&& self.readbacks.len() >= READBACK_POOL_LIMIT
			&& let Some(oldest) = self.readback_lru.pop_front()
		{
			self.readbacks.remove(&oldest);
		}
		let readback = match self.readbacks.entry(size) {
			std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
			std::collections::hash_map::Entry::Vacant(entry) => entry.insert(
				moq_video::render::readback::Readback::new(&self.gpu.device, &self.gpu.queue, size)?,
			),
		};
		Ok(readback.copy(texture)?)
	}

	pub(super) fn update_peaks(&mut self) {
		let now = kio::clock::now();
		if now.saturating_duration_since(self.peak_window_start) >= PEAK_WINDOW {
			self.peak_audio_levels.values_mut().for_each(|peak| *peak = 0.0);
			self.peak_window_start = now;
		}
		for (name, feed) in self.sources.iter() {
			let peak = feed.strip().map_or(0.0, |strip| strip.level().peak());
			self.peak_audio_levels
				.entry(name.to_owned())
				.and_modify(|held| *held = held.max(peak))
				.or_insert(peak);
		}
	}
}
