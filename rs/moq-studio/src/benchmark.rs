//! The repeatable headless mixer performance workload.
//!
//! The benchmark uses the production compositor, export snapshot ring, shared
//! scaler, and exporter call sites. Each case opens 1, 4, or 12 concurrent
//! planar-I420 media sources and renders them onto a 1080p canvas with an
//! active program, half-size simulcast scale, and off-air preview. The source
//! clip is embedded so the benchmark does not depend on a checkout path.
//! The readback probe uses the same submission counter as `RenderLoop::readback`.
//! When batched export moves `Exporter::copy` submission to its caller,
//! `exporter_submits` will drop to zero while the caller-side counter covers it.
//!
//! Each tick times two spans from the same start. `cpu_submit_ns` ends when the
//! last `queue.submit()` returns, and `gpu_complete_ns` when the queue then goes
//! idle, so it covers the whole tick's GPU work and always exceeds
//! `cpu_submit_ns`. Neither includes encoding or mapping the readback, which run
//! after. Every report names the adapter and each exporter's route, since runs
//! that differ in either measure different work.

use std::time::Duration;

use anyhow::Context as _;
use moq_scene::{Canvas, Collection, Item, Layer, Rect, Scene, Source, SubmissionCounter};
use moq_video::Size;
use swole::Counter;

use crate::engine::{self, export};
use crate::summary::{self, Summary};

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const FPS: u32 = 60;
const SOURCES_READY: Duration = Duration::from_secs(10);
const FRAME_PERIOD: Duration = Duration::from_nanos(1_000_000_000 / FPS as u64);
/// Snapshots in the ring, as many as three rungs hold.
const RING: usize = export::SLOTS * 3;
/// The program moves one slot around the ring each tick, and a slot's first use
/// builds its scaler, so one lap leaves nothing to build in a measured tick.
const WARMUP_TICKS: usize = RING;
/// Enough on a GPU for 15 ticks past p95.
const GPU_TICKS: usize = 300;
/// Lavapipe takes about 1 s a tick with 12 sources.
const CPU_TICKS: usize = 30;
/// Blocks on the queue after the last submit, so the time includes waking the
/// CPU and excludes nothing the GPU ran.
const METHOD: &str = "sync-wait";

static CPU_SUBMIT_NS: Counter = Counter::new("cpu_submit_ns").in_ns();
static GPU_COMPLETE_NS: Counter = Counter::new("gpu_complete_ns").in_ns();
static GPU_COPIES: Counter = Counter::new("gpu_copies");
static QUEUE_SUBMITS: Counter = Counter::new("queue_submits");
static ENCODER_LOAD: Counter = Counter::new("encoder_load");

#[derive(Clone, Copy, Debug)]
struct Case(usize);

impl std::fmt::Display for Case {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{}-sources", self.0)
	}
}

fn cases() -> [Case; 3] {
	[Case(1), Case(4), Case(12)]
}

struct Harness {
	_runtime: tokio::runtime::Runtime,
	_media: tempfile::TempDir,
	_mixer: moq_scene::source::Mixer,
	_gpu: engine::Gpu,
	collection: Collection,
	sources: moq_scene::source::Sources,
	compositor: moq_scene::Compositor,
	pool: export::Pool,
	/// Held as a live rung holds it: the pool keeps scaled textures only for one.
	half_scale: std::sync::Arc<export::Scale>,
	readback: moq_video::render::readback::Readback,
	counter: SubmissionCounter,
	full_encoder: EncoderProbe,
	half_encoder: EncoderProbe,
	frame: u64,
	/// Ticks still to discard: the lap the first call runs.
	warmup: usize,
}

struct EncoderProbe {
	exporter: moq_video::render::export::Exporter,
	encoder: moq_video::encode::Encoder,
}

impl EncoderProbe {
	fn encode(&mut self, pending: moq_video::render::export::Pending) -> anyhow::Result<u64> {
		let frame = pending.wait()?;
		self.encoder.encode(&frame)?;
		let mut encoded = 0;
		while self.encoder.receive()?.is_some() {
			encoded += 1;
		}
		Ok(encoded)
	}
}

fn collection(source_count: usize) -> anyhow::Result<Collection> {
	let canvas = Canvas::new(WIDTH, HEIGHT, FPS)?;
	let mut collection = Collection::new();
	let mut draft = collection.draft("mixer performance workload");
	draft.set_canvas(canvas)?;
	draft.insert_scene(1, Scene::new("Preview"))?;
	for index in 0..source_count {
		let name = format!("source-{index}");
		draft.set_source(
			&name,
			Some(Source::Media {
				path: "source.mp4".parse().expect("embedded benchmark asset path"),
				looping: true,
				restart: false,
			}),
		)?;
		// Full-canvas placements make every source participate in the compositor
		// workload, while the layer order remains deterministic.
		draft.insert_item(&Layer::scene("Scene"), index, Item::new(&name, Rect::fill(&canvas)))?;
		draft.insert_item(&Layer::scene("Preview"), index, Item::new(&name, Rect::fill(&canvas)))?;
	}
	collection.apply(&draft.finish()?)?;
	Ok(collection)
}

fn setup(case: Case) -> Harness {
	let runtime = tokio::runtime::Builder::new_multi_thread()
		.enable_all()
		.worker_threads(2)
		.build()
		.expect("benchmark runtime");
	let _entered = runtime.enter();
	let gpu = runtime
		.block_on(engine::Gpu::new())
		.expect("Lavapipe or a hardware GPU is required");
	let collection = collection(case.0).expect("benchmark collection");
	let media = tempfile::tempdir().expect("benchmark media directory");
	std::fs::write(
		media.path().join("source.mp4"),
		include_bytes!("../benches/data/mixer-720p60.mp4"),
	)
	.expect("benchmark media fixture");
	let (mixer, audio) =
		moq_scene::source::AudioBus::new(Default::default(), kio::clock::now()).expect("benchmark audio bus");
	let origin = moq_tokio::origin::spawn();
	let context = moq_scene::source::Context {
		audio,
		origin: origin.consume(),
		media_root: Some(
			moq_scene::source::MediaRoot::new(media.path(), std::iter::empty()).expect("benchmark media root"),
		),
		output: moq_video::render::output(&gpu.device),
	};
	let mut sources = moq_scene::source::Sources::new(context);
	let drivers = sources.sync(&collection);
	for driver in drivers {
		runtime.spawn(driver.run());
	}
	// Keep the mixer alive with the source tasks. The fixture is silent, but
	// retaining the owner keeps this setup valid if the fixture gains audio.
	runtime.block_on(async {
		let deadline = kio::clock::now().saturating_add(SOURCES_READY);
		loop {
			let ready = sources.iter().all(|(_, feed)| {
				matches!(feed.status(), moq_scene::source::Status::Live) && feed.picture_size().is_some()
			});
			if ready {
				break;
			}
			if kio::clock::now() >= deadline {
				let states = sources
					.iter()
					.map(|(name, feed)| format!("{name}: {:?}", feed.status()))
					.collect::<Vec<_>>();
				panic!("mixer sources did not become ready: {}", states.join(", "));
			}
			kio::clock::sleep(Duration::from_millis(10)).await;
		}
	});

	let scene = collection.scene_id("Scene").expect("program scene");
	let preview = collection.scene_id("Preview").expect("preview scene");
	let counter = SubmissionCounter::new();
	let mut compositor = moq_scene::Compositor::with_submission_counter(
		&gpu.device,
		&gpu.queue,
		collection.canvas(),
		Some(counter.clone()),
	)
	.expect("benchmark compositor");
	compositor.cut(&collection, Some(scene)).expect("benchmark program");
	compositor
		.set_off_air(&collection, Some(preview))
		.expect("benchmark preview");
	let mut pool = export::Pool::default();
	pool.scalers = export::Scalers::with_submission_counter(counter.clone());
	let half_scale = pool
		.scalers
		.get(&gpu, Size::new(WIDTH, HEIGHT), Size::new(WIDTH / 2, HEIGHT / 2))
		.expect("half-size scaler");
	let readback = moq_video::render::readback::Readback::new(&gpu.device, &gpu.queue, Size::new(WIDTH, HEIGHT))
		.expect("benchmark readback");

	let make_encoder = |size: Size| {
		let config = crate::ladder::encoder_config(size, collection.canvas().framerate());
		let (exporter, config, _) = runtime
			.block_on(moq_video::render::export::Exporter::new(
				&gpu.device,
				&gpu.queue,
				&config,
			))
			.unwrap_or_else(|error| panic!("cannot open {size} mixer exporter: {error}"));
		let encoder = moq_video::encode::Encoder::new(&config)
			.unwrap_or_else(|error| panic!("cannot open {size} mixer encoder: {error}"));
		EncoderProbe { exporter, encoder }
	};
	let full_encoder = make_encoder(Size::new(WIDTH, HEIGHT));
	let half_encoder = make_encoder(Size::new(WIDTH / 2, HEIGHT / 2));

	Harness {
		_runtime: runtime,
		_media: media,
		_mixer: mixer,
		_gpu: gpu,
		collection,
		sources,
		compositor,
		pool,
		half_scale,
		readback,
		counter,
		full_encoder,
		half_encoder,
		frame: 0,
		warmup: WARMUP_TICKS,
	}
}

impl Harness {
	fn since(&self, start: kio::clock::Instant) -> u64 {
		let elapsed = self
			._runtime
			.block_on(async { kio::clock::now().saturating_duration_since(start) });
		u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
	}

	fn tick(&mut self) -> anyhow::Result<summary::Tick> {
		let entered = self._runtime.block_on(async { kio::clock::now() });
		self._runtime.block_on(async {
			kio::clock::sleep(FRAME_PERIOD).await;
		});
		let started = self._runtime.block_on(async { kio::clock::now() });
		self.counter.reset();
		self.pool
			.metrics
			.studio_submits
			.store(0, std::sync::atomic::Ordering::Relaxed);
		self.pool
			.metrics
			.exporter_submits
			.store(0, std::sync::atomic::Ordering::Relaxed);
		self.pool
			.metrics
			.readback_submits
			.store(0, std::sync::atomic::Ordering::Relaxed);
		let now = self._runtime.block_on(async { kio::clock::now() });
		self.compositor
			.render(&self.collection, &self.sources, now)
			.context("benchmark compositor render")?;
		let timestamp = moq_net::Timestamp::from_millis(self.frame.saturating_mul(1000 / u64::from(FPS)))?;
		let mut copies = 0;
		let mut tick = export::Tick {
			pool: &mut self.pool,
			gpu: &self._gpu,
			compositor: &self.compositor,
			copies: &mut copies,
			timestamp,
			current: None,
			off_air: None,
			capacity: RING,
		};
		let frame = tick.snapshot()?.context("program snapshot")?;
		let full_pending = frame.copy(None, &mut self.full_encoder.exporter, timestamp)?;
		if full_pending.is_some() {
			*tick.copies += 1;
		}
		let half_pending = frame.copy(Some(&self.half_scale), &mut self.half_encoder.exporter, timestamp)?;
		if half_pending.is_some() {
			*tick.copies += 1;
		}
		drop(frame);
		let preview = tick.snapshot_off_air()?.context("off-air snapshot")?;
		drop(preview);
		let texture = self
			.compositor
			.preview()
			.unwrap_or_else(|| self.compositor.program_frame().texture())
			.clone();
		let readback_pending = self.readback.copy(&texture)?;
		if readback_pending.is_some() {
			*tick.copies += 1;
			self.pool
				.metrics
				.readback_submits
				.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
		}
		let cpu_submit_ns = self.since(started);
		// Before anything encodes or maps, which would count as GPU time.
		self._gpu
			.device
			.poll(wgpu::PollType::wait_indefinitely())
			.context("wait for the GPU")?;
		let gpu_complete_ns = self.since(started);
		let (studio_submits, exporter_submits, readback_submits) = self.pool.metrics.snapshot();
		self.frame = self.frame.wrapping_add(1);
		let encoded = full_pending
			.map(|pending| self.full_encoder.encode(pending))
			.transpose()?
			.unwrap_or(0)
			+ half_pending
				.map(|pending| self.half_encoder.encode(pending))
				.transpose()?
				.unwrap_or(0);
		if let Some(pending) = readback_pending {
			pending.wait()?;
		}
		Ok(summary::Tick {
			cpu_submit_ns,
			gpu_complete_ns,
			elapsed_ns: self.since(entered),
			copies,
			scene_submits: self.counter.get(),
			studio_submits,
			exporter_submits,
			readback_submits,
			encoded,
		})
	}
}

#[swole::bench(args = cases(), setup = setup)]
fn mixer(case: &mut Harness) {
	let adapter = case._gpu.device.adapter_info();
	let measured = match adapter.device_type {
		wgpu::DeviceType::Cpu => CPU_TICKS,
		_ => GPU_TICKS,
	};
	let warmup = std::mem::take(&mut case.warmup);
	let ticks = summary::sample(warmup, measured, || case.tick()).expect("mixer benchmark tick");
	let summary = Summary::new(&ticks);
	CPU_SUBMIT_NS.add(summary.cpu_submit_ns.p50);
	GPU_COMPLETE_NS.add(summary.gpu_complete_ns.p50);
	GPU_COPIES.add(summary.copies);
	QUEUE_SUBMITS.add(summary.total_submits);
	ENCODER_LOAD.add(summary.encoder_load);
	eprintln!(
		"mixer sources={} adapter={:?} backend={} device_type={:?} driver={:?} full_encoder={} full_route={:?} half_encoder={} half_route={:?} \
		 method={METHOD} {summary}",
		case.collection.sources().len(),
		adapter.name,
		adapter.backend,
		adapter.device_type,
		format!("{} {}", adapter.driver, adapter.driver_info),
		case.full_encoder.encoder.name(),
		case.full_encoder.exporter.route(),
		case.half_encoder.encoder.name(),
		case.half_encoder.exporter.route(),
	);
}

/// Run the registered `swole` cases.
pub fn main() {
	swole::main();
}
