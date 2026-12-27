//! The program as a system camera for video-call and
//! conferencing apps that offer no ingest.
//!
//! On Linux the camera is a PipeWire video node (with the `pipewire` feature),
//! which PipeWire-aware apps such as browsers list as a camera. Without
//! PipeWire it is an existing v4l2loopback device, since that kernel module
//! needs root to load and so is never the first choice. On macOS it is a
//! camera of the CoreMediaIO camera extension the app bundle carries.
//!
//! The program clock offers every frame it draws of what a camera shows.
//! macOS snapshots the texture on the GPU, while Linux uses a pooled CPU
//! readback until its GPU export path lands. The `vcam` thread waits for each
//! handoff and delivers it to the backend only while an app reads the camera.

#[cfg(target_os = "linux")]
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak, mpsc};
use std::time::Duration;

use anyhow::Context;
use moq_scene::Canvas;
#[cfg(not(target_os = "macos"))]
use moq_video::render::readback::Pending;
use moq_video::render::readback::Readback;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(target_os = "linux", feature = "pipewire"))]
mod pipewire;
#[cfg(test)]
mod test;
#[cfg(target_os = "linux")]
mod v4l2;

/// Whether this build can publish the program as a system camera.
pub const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos"));

/// The program as a camera other apps can open.
///
/// Dropping it removes the camera, on its own thread.
pub struct Camera {
	device: wgpu::Device,
	queue: wgpu::Queue,
	/// The canvas the backend was opened for.
	canvas: Canvas,
	readback: Readback,
	#[cfg(target_os = "macos")]
	texture_pool: Arc<TexturePool>,
	work: Option<Arc<mpsc::Sender<Work>>>,
	/// Set once the `vcam` thread, and the backend with it, has ended.
	ended: Arc<Ended>,
	shared: Arc<Shared>,
}

/// What the program clock hands the `vcam` thread.
enum Work {
	/// Wake the camera thread after its backend reports a failure.
	Failed,
	/// A copy on its way back from the GPU. Unbounded in the channel
	/// only in name: the readback lends out at most [`Readback::DEPTH`] at once.
	#[cfg(not(target_os = "macos"))]
	Picture(Pending),
	/// A snapshot of the program texture for a GPU-native sink. The snapshot
	/// stays on the device and the sink aliases its destination surface directly.
	#[cfg(target_os = "macos")]
	Texture {
		texture: wgpu::Texture,
		pool: Arc<TexturePool>,
	},
	/// What the camera shows changed size or frame rate: close the backend
	/// and open it again for this canvas.
	Reopen(Canvas),
}

#[cfg(target_os = "macos")]
struct TexturePool {
	free: Mutex<Vec<wgpu::Texture>>,
}

#[cfg(target_os = "macos")]
impl TexturePool {
	fn new(device: &wgpu::Device, canvas: Canvas) -> Arc<Self> {
		let descriptor = wgpu::TextureDescriptor {
			label: Some("moq-studio virtual camera snapshot"),
			size: wgpu::Extent3d {
				width: canvas.width,
				height: canvas.height,
				depth_or_array_layers: 1,
			},
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format: wgpu::TextureFormat::Rgba8Unorm,
			usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
			view_formats: &[],
		};
		let free = (0..Readback::DEPTH)
			.map(|_| device.create_texture(&descriptor))
			.collect();
		Arc::new(Self { free: Mutex::new(free) })
	}

	fn take(&self) -> Option<wgpu::Texture> {
		self.free.lock().unwrap().pop()
	}

	fn release(&self, texture: wgpu::Texture) {
		self.free.lock().unwrap().push(texture);
	}
}

/// What the camera's threads report to the program clock and the UI.
#[derive(Default)]
struct Shared {
	/// Where the camera lives now.
	opened: Mutex<Opened>,
	/// Whether an app reads the camera, so frames are worth copying.
	reading: AtomicBool,
	/// Frames handed to the system camera.
	sent: AtomicU64,
	/// Frames lost to readback pressure, a full queue or an unread overwrite.
	dropped: AtomicU64,
	/// Set with `error`, so the program clock checks it without a lock.
	failed: AtomicBool,
	/// Why the camera stopped, if it did.
	error: Mutex<Option<String>>,
	/// Wake a stalled receiver on callback failure without keeping the
	/// channel open after the camera drops.
	wake: Weak<mpsc::Sender<Work>>,
	/// Wakes the window when opening or the backend fails off-thread.
	repaint: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Shared {
	fn fail(&self, err: impl std::fmt::Display) {
		tracing::error!(%err, "virtual camera stopped");
		self.error.lock().unwrap().get_or_insert_with(|| err.to_string());
		if !self.failed.swap(true, Ordering::Relaxed)
			&& let Some(work) = self.wake.upgrade()
		{
			let _ = work.send(Work::Failed);
		}
		if let Some(repaint) = &self.repaint {
			repaint();
		}
	}

	fn opened(&self) {
		if let Some(repaint) = &self.repaint {
			repaint();
		}
	}

	fn failed(&self) -> bool {
		self.failed.load(Ordering::Relaxed)
	}

	/// Whether a frame is worth copying: an app reads the camera, which has
	/// not stopped.
	fn wanted(&self) -> bool {
		self.reading.load(Ordering::Relaxed) && !self.failed()
	}

	fn status(&self) -> Status {
		let Opened { backend, id, canvas } = self.opened.lock().unwrap().clone();
		Status {
			backend,
			id,
			canvas,
			reading: self.wanted(),
			sent: self.sent.load(Ordering::Relaxed),
			dropped: self.dropped.load(Ordering::Relaxed),
			error: self.error.lock().unwrap().clone(),
		}
	}
}

/// A camera status that remains readable while a program tick offers a frame.
#[derive(Clone)]
pub(crate) struct StatusHandle(Arc<Shared>);

impl StatusHandle {
	pub(crate) fn status(&self) -> Status {
		self.0.status()
	}
}

/// Where an open camera lives.
#[derive(Clone, Default)]
struct Opened {
	/// For the Output panel: `PipeWire`, the v4l2loopback device's path, or
	/// `Camera extension`.
	backend: String,
	/// The id moq-video's camera capture lists it by.
	id: String,
	/// The size and frame rate it shows.
	canvas: Canvas,
}

/// How the camera is doing, for the Output panel.
pub struct Status {
	/// Where the camera lives, such as a PipeWire node or a `/dev/videoN`
	/// path; empty until the backend opens.
	pub backend: String,
	/// The id the Devices panel would list the camera by, so it can leave it out.
	pub id: String,
	/// The size and frame rate it shows.
	pub canvas: Canvas,
	/// Whether an app reads the camera.
	pub reading: bool,
	pub sent: u64,
	pub dropped: u64,
	/// Why the camera stopped, if it did.
	pub error: Option<String>,
}

/// Where the camera's frames go, on the `vcam` thread.
trait Sink: Send {
	/// Show one picture: tightly packed RGBA rows at the canvas size.
	/// True once the system has the picture. On false the backend accounts
	/// for it itself (a full queue, or PipeWire's asynchronous handoff).
	#[allow(
		dead_code,
		reason = "CPU sink method is selected on Linux; macOS uses its GPU texture path"
	)]
	fn write(&mut self, rgba: &[u8]) -> anyhow::Result<bool>;

	/// Take ownership of a reusable CPU picture. The returned buffer is reused
	/// by the caller for the next readback, so an asynchronous sink can swap it
	/// into its slot without a second full-frame allocation or copy.
	#[allow(
		dead_code,
		reason = "CPU sink method is selected on Linux; macOS uses its GPU texture path"
	)]
	fn write_owned(&mut self, rgba: Vec<u8>) -> anyhow::Result<(Vec<u8>, bool)> {
		let sent = self.write(&rgba)?;
		Ok((rgba, sent))
	}

	/// Hand a program texture to a GPU-native sink.
	#[cfg(target_os = "macos")]
	fn write_texture(&mut self, _texture: &wgpu::Texture) -> anyhow::Result<bool> {
		anyhow::bail!("the virtual camera sink has no GPU texture path")
	}
}

impl Camera {
	/// Share the program drawn on `device` at `canvas` as a system camera.
	///
	/// The `vcam` thread opens the backend, since one may wait seconds on the
	/// system, as macOS installing the camera extension does, and this runs
	/// on the UI's thread. Until it has, [`Status::backend`] is empty; a
	/// machine with no way to publish a camera reports why each backend
	/// refused in [`Status::error`].
	pub fn open(
		device: &wgpu::Device,
		queue: &wgpu::Queue,
		canvas: Canvas,
		repaint: Arc<dyn Fn() + Send + Sync>,
	) -> anyhow::Result<Self> {
		let readback = Readback::new(device, queue, size(canvas))?;
		#[cfg(target_os = "macos")]
		let texture_pool = TexturePool::new(device, canvas);
		let (work, pending) = mpsc::channel();
		let work = Arc::new(work);
		let shared = Arc::new(Shared {
			wake: Arc::downgrade(&work),
			repaint: Some(repaint),
			..Default::default()
		});
		let ended = Arc::new(Ended::default());
		// Taken here, before this camera can be dropped itself, so it waits
		// only for cameras turned off before it turned on.
		let closing = closing();
		{
			let shared = shared.clone();
			let ended = ended.clone();
			let device = device.clone();
			let queue = queue.clone();
			std::thread::Builder::new()
				.name("vcam".into())
				.spawn(move || {
					// Set however the thread ends, a panic included.
					let _ended = EndOnDrop(ended);
					for camera in closing {
						camera.wait();
					}
					match open(canvas, &shared, &device, &queue) {
						Ok(sink) => run(pending, sink, &shared, Some(device), Some(queue)),
						Err(err) => shared.fail(format!("{err:#}")),
					}
				})
				.context("cannot start the virtual camera thread")?;
		}
		Ok(Self {
			device: device.clone(),
			queue: queue.clone(),
			canvas,
			readback,
			#[cfg(target_os = "macos")]
			texture_pool,
			work: Some(work),
			ended,
			shared,
		})
	}

	/// Copy the program to the camera if an app reads it.
	///
	/// A canvas of a new size or frame rate reopens the camera for it, so an
	/// app reading it opens it again.
	///
	/// The GPU-native path snapshots and submits without a CPU readback. Other
	/// backends enqueue an asynchronous readback and never wait here.
	pub fn offer(&mut self, picture: &wgpu::Texture, canvas: Canvas) {
		let Some(work) = &self.work else { return };
		if canvas != self.canvas {
			self.canvas = canvas;
			#[cfg(target_os = "macos")]
			{
				self.texture_pool = TexturePool::new(&self.device, canvas);
			}
			match Readback::new(&self.device, &self.queue, size(canvas)) {
				Ok(readback) => self.readback = readback,
				Err(err) => {
					self.shared.fail(format!("{err:#}"));
					return;
				}
			}
			// A send fails only once the thread stopped, having said why.
			let _ = work.send(Work::Reopen(canvas));
		}
		if !self.shared.wanted() {
			return;
		}
		#[cfg(target_os = "macos")]
		{
			let Some(snapshot) = self.texture_pool.take() else {
				self.shared.dropped.fetch_add(1, Ordering::Relaxed);
				return;
			};
			let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
				label: Some("moq-studio virtual camera snapshot"),
			});
			encoder.copy_texture_to_texture(
				picture.as_image_copy(),
				snapshot.as_image_copy(),
				wgpu::Extent3d {
					width: canvas.width,
					height: canvas.height,
					depth_or_array_layers: 1,
				},
			);
			self.queue.submit([encoder.finish()]);
			// Snapshot before the compositor can reuse its program target. CoreVideo
			// owns the destination, and the sink performs channel conversion on the GPU.
			let _ = work.send(Work::Texture {
				texture: snapshot,
				pool: self.texture_pool.clone(),
			});
		}
		#[cfg(not(target_os = "macos"))]
		match self.readback.copy(picture) {
			Ok(Some(pending)) => {
				let _ = work.send(Work::Picture(pending));
			}
			Ok(None) => {
				self.shared.dropped.fetch_add(1, Ordering::Relaxed);
			}
			Err(err) => self.shared.fail(format!("{err:#}")),
		}
	}

	pub fn status(&self) -> Status {
		self.shared.status()
	}

	pub(crate) fn status_handle(&self) -> StatusHandle {
		StatusHandle(self.shared.clone())
	}
}

impl Drop for Camera {
	fn drop(&mut self) {
		// Dropping the sender ends the thread once its backend returns.
		// That may wait on the system for seconds, as macOS finding the camera
		// extension's does, and this runs on the UI's thread, so the next
		// camera to open waits for it instead.
		self.work.take();
		CLOSING.lock().unwrap().push(self.ended.clone());
	}
}

/// Threads whose devices must close before the next open or studio exit.
static CLOSING: Mutex<Vec<Arc<Ended>>> = Mutex::new(Vec::new());

/// Never hold the list across a wait. A drop can still register, and a
/// concurrent open must see every unfinished close, even after a timeout.
fn closing() -> Vec<Arc<Ended>> {
	let mut closing = CLOSING.lock().unwrap();
	closing.retain(|ended| !ended.done());
	closing.clone()
}

/// Give all the cameras still closing one shutdown budget.
pub(crate) fn drain_closing(timeout: Duration) -> bool {
	let start = kio::clock::now();
	closing()
		.iter()
		.all(|ended| ended.wait_timeout(timeout.saturating_sub(start.elapsed())))
}

/// Whether a camera's thread has ended.
#[derive(Default)]
struct Ended {
	done: Mutex<bool>,
	changed: Condvar,
}

impl Ended {
	fn done(&self) -> bool {
		*self.done.lock().unwrap()
	}

	fn wait(&self) {
		let mut done = self.done.lock().unwrap();
		while !*done {
			done = self.changed.wait(done).unwrap();
		}
	}

	fn wait_timeout(&self, timeout: Duration) -> bool {
		let done = self.done.lock().unwrap();
		let (done, _) = self.changed.wait_timeout_while(done, timeout, |done| !*done).unwrap();
		*done
	}
}

/// Sets [`Ended`] when dropped.
struct EndOnDrop(Arc<Ended>);

impl Drop for EndOnDrop {
	fn drop(&mut self) {
		*self.0.done.lock().unwrap() = true;
		self.0.changed.notify_all();
	}
}

fn size(canvas: Canvas) -> moq_video::Size {
	moq_video::Size::new(canvas.width, canvas.height)
}

/// Open the program camera and say where it lives in `shared`.
fn open(
	canvas: Canvas,
	shared: &Arc<Shared>,
	device: &wgpu::Device,
	queue: &wgpu::Queue,
) -> anyhow::Result<Box<dyn Sink>> {
	let (sink, backend, id) = backend(size(canvas), canvas.framerate, shared, device, queue)?;
	tracing::info!(%backend, "virtual camera on");
	*shared.opened.lock().unwrap() = Opened { backend, id, canvas };
	shared.opened();
	Ok(sink)
}

/// The first backend that takes the program, with its location and capture id.
#[cfg(target_os = "linux")]
fn backend(
	size: moq_video::Size,
	framerate: u32,
	shared: &Arc<Shared>,
	device: &wgpu::Device,
	queue: &wgpu::Queue,
) -> anyhow::Result<(Box<dyn Sink>, String, String)> {
	let _ = (device, queue);
	#[cfg(feature = "pipewire")]
	let pipewire = match pipewire::Node::open(size, framerate, shared.clone()) {
		Ok(node) => {
			let id = node.id();
			return Ok((Box::new(node), "PipeWire".to_string(), id));
		}
		Err(err) => err,
	};
	#[cfg(not(feature = "pipewire"))]
	let pipewire = anyhow::anyhow!("this installation does not include PipeWire support");

	let loopback = after_pipewire(Path::new("/.flatpak-info").exists(), pipewire, || {
		v4l2::Loopback::open(size, framerate)
	})?;
	let path = loopback.name();
	// The kernel keeps no count of readers to wait for.
	shared.reading.store(true, Ordering::Relaxed);
	Ok((Box::new(loopback), path.clone(), path))
}

/// Flatpak has no access to loopback devices. Keep the original cause in both cases.
#[cfg(any(target_os = "linux", test))]
fn after_pipewire<T>(
	flatpak: bool,
	error: anyhow::Error,
	loopback: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
	if flatpak {
		return Err(error.context("the Flatpak virtual camera needs PipeWire"));
	}
	tracing::warn!(err = %format!("{error:#}"), "no PipeWire camera, trying v4l2loopback");
	loopback().with_context(|| format!("no virtual camera. PipeWire: {error:#}. v4l2loopback"))
}

#[cfg(target_os = "macos")]
fn backend(
	size: moq_video::Size,
	framerate: u32,
	shared: &Arc<Shared>,
	device: &wgpu::Device,
	queue: &wgpu::Queue,
) -> anyhow::Result<(Box<dyn Sink>, String, String)> {
	let (extension, id) = macos::Extension::open(size, framerate, shared.clone(), device, queue)?;
	Ok((Box::new(extension), "Camera extension".to_string(), id))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn backend(
	size: moq_video::Size,
	framerate: u32,
	shared: &Arc<Shared>,
	device: &wgpu::Device,
	queue: &wgpu::Queue,
) -> anyhow::Result<(Box<dyn Sink>, String, String)> {
	let _ = (size, framerate, shared, device, queue);
	anyhow::bail!("the virtual camera is not available on this platform yet")
}

/// Hand each copy to the camera until it is dropped or fails.
fn run(
	pending: mpsc::Receiver<Work>,
	mut sink: Box<dyn Sink>,
	shared: &Arc<Shared>,
	device: Option<wgpu::Device>,
	queue: Option<wgpu::Queue>,
) {
	// Reused for every CPU fallback frame. `Pending::wait_into` grows this only
	// for the first picture, avoiding the old 8.3--33.2 MB allocation per frame.
	#[cfg(not(target_os = "macos"))]
	let mut rgba = Vec::new();
	while let Ok(work) = pending.recv() {
		// A callback may have failed with a picture or reopen already queued.
		if shared.failed() {
			return;
		}
		let result = match work {
			Work::Failed => return,
			#[cfg(not(target_os = "macos"))]
			Work::Picture(pending) => pending
				.wait_into(&mut rgba)
				.context("reading the picture back")
				.and_then(|()| {
					let (reused, sent) = sink.write_owned(std::mem::take(&mut rgba))?;
					rgba = reused;
					if sent {
						shared.sent.fetch_add(1, Ordering::Relaxed);
					}
					Ok(())
				}),
			#[cfg(target_os = "macos")]
			Work::Texture { texture, pool } => {
				let result = sink.write_texture(&texture);
				pool.release(texture);
				result.map(|sent| {
					if sent {
						shared.sent.fetch_add(1, Ordering::Relaxed);
					}
				})
			}
			Work::Reopen(canvas) => {
				// Closed first, so the new one finds the device free.
				drop(sink);
				shared.reading.store(false, Ordering::Relaxed);
				let Some((device, queue)) = device.as_ref().zip(queue.as_ref()) else {
					return shared.fail("cannot reopen the virtual camera without its GPU device");
				};
				match open(canvas, shared, device, queue) {
					Ok(opened) => {
						sink = opened;
						continue;
					}
					Err(err) => return shared.fail(format!("{err:#}")),
				}
			}
		};
		if let Err(err) = result {
			return shared.fail(format!("{err:#}"));
		}
	}
}
