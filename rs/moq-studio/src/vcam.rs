//! The program as a system camera for video-call and
//! conferencing apps that offer no ingest.
//!
//! On Linux the camera is a PipeWire video node (with the `pipewire` feature),
//! which PipeWire-aware apps such as browsers list as a camera. Without
//! PipeWire it is an existing v4l2loopback device, since that kernel module
//! needs root to load and so is never the first choice. On macOS it is a
//! camera of the CoreMediaIO camera extension the app bundle carries.
//!
//! The program clock offers every frame it draws of what a camera shows;
//! [`Camera::offer`] has moq-video read it back only while an app reads the
//! camera, and the `vcam` thread waits for the copy and hands the pixels to
//! the backend.

#[cfg(target_os = "linux")]
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak, mpsc};
use std::time::Duration;

use anyhow::Context;
use moq_scene::Canvas;
#[cfg(not(target_os = "windows"))]
use moq_video::render::readback::{Pending, Readback};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows::GpuCopies;
#[cfg(all(target_os = "linux", feature = "pipewire"))]
mod pipewire;
#[cfg(all(test, not(target_os = "windows")))]
mod test;
#[cfg(target_os = "linux")]
mod v4l2;

/// Whether this build can publish the program as a system camera.
pub const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos", windows));

/// The program as a camera other apps can open.
///
/// Dropping it removes the camera, on its own thread.
pub struct Camera {
	#[cfg(not(target_os = "windows"))]
	device: wgpu::Device,
	#[cfg(not(target_os = "windows"))]
	queue: wgpu::Queue,
	/// The canvas the backend was opened for.
	canvas: Canvas,
	#[cfg(not(target_os = "windows"))]
	readback: Readback,
	#[cfg(target_os = "windows")]
	gpu: GpuCopies,
	#[cfg(target_os = "windows")]
	reader: windows::Reader,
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
	#[cfg(not(target_os = "windows"))]
	Picture(Pending),
	#[cfg(target_os = "windows")]
	/// A GPU copy retained until the camera thread has handed it to DXGI.
	Texture(GpuPicture),
	/// What the camera shows changed size or frame rate: close the backend
	/// and open it again for this canvas.
	Reopen(Canvas),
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

#[cfg(target_os = "windows")]
struct Slot {
	texture: wgpu::Texture,
	available: Arc<AtomicBool>,
}

#[cfg(target_os = "windows")]
struct SlotLease(Arc<AtomicBool>);

#[cfg(target_os = "windows")]
impl Drop for SlotLease {
	fn drop(&mut self) {
		self.0.store(true, Ordering::Release);
	}
}

#[cfg(target_os = "windows")]
struct GpuPicture {
	texture: wgpu::Texture,
	_lease: SlotLease,
	slot: usize,
}

/// Where the camera's frames go, on the `vcam` thread.
trait Sink: Send {
	/// Show one picture: tightly packed RGBA rows at the canvas size.
	/// True once the system has the picture. On false the backend accounts
	/// for it itself (a full queue, or PipeWire's asynchronous handoff).
	#[cfg(not(target_os = "windows"))]
	fn write(&mut self, rgba: &[u8]) -> anyhow::Result<bool>;
	#[cfg(target_os = "windows")]
	fn write_texture(&mut self, picture: GpuPicture) -> anyhow::Result<bool>;
}

#[cfg(not(windows))]
struct GpuHandle;
#[cfg(windows)]
struct GpuHandle {
	device: wgpu::Device,
	queue: wgpu::Queue,
}

#[cfg(windows)]
impl GpuHandle {
	fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
		Self {
			device: device.clone(),
			queue: queue.clone(),
		}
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
		#[cfg(not(target_os = "windows"))]
		let readback = Readback::new(device, queue, size(canvas))?;
		#[cfg(target_os = "windows")]
		let gpu = GpuCopies::new(device, queue, canvas)?;
		#[cfg(target_os = "windows")]
		let reader = windows::Reader::new()?;
		let (work, pending) = mpsc::channel();
		let work = Arc::new(work);
		let shared = Arc::new(Shared {
			wake: Arc::downgrade(&work),
			repaint: Some(repaint),
			..Default::default()
		});
		let ended = Arc::new(Ended::default());
		#[cfg(windows)]
		let gpu_handle = GpuHandle::new(device, queue);
		#[cfg(not(windows))]
		let gpu_handle = GpuHandle;
		// Taken here, before this camera can be dropped itself, so it waits
		// only for cameras turned off before it turned on.
		let closing = closing();
		{
			let shared = shared.clone();
			let ended = ended.clone();
			std::thread::Builder::new()
				.name("vcam".into())
				.spawn(move || {
					// Set however the thread ends, a panic included.
					let _ended = EndOnDrop(ended);
					#[cfg(target_os = "windows")]
					let _com = match windows::ComGuard::new() {
						Ok(com) => com,
						Err(err) => {
							shared.fail(err);
							return;
						}
					};
					for camera in closing {
						camera.wait();
					}
					match open(canvas, &shared, &gpu_handle) {
						Ok(sink) => run(pending, sink, &shared, gpu_handle),
						Err(err) => shared.fail(format!("{err:#}")),
					}
				})
				.context("cannot start the virtual camera thread")?;
		}
		Ok(Self {
			#[cfg(not(target_os = "windows"))]
			device: device.clone(),
			#[cfg(not(target_os = "windows"))]
			queue: queue.clone(),
			canvas,
			#[cfg(not(target_os = "windows"))]
			readback,
			#[cfg(target_os = "windows")]
			gpu,
			#[cfg(target_os = "windows")]
			reader,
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
	/// The copy is submitted before this returns, so the caller draws into
	/// `picture` again freely. Never waits on the GPU.
	pub fn offer(&mut self, picture: &wgpu::Texture, canvas: Canvas) {
		let Some(work) = &self.work else { return };
		if canvas != self.canvas {
			self.canvas = canvas;
			#[cfg(target_os = "windows")]
			if let Err(err) = self.gpu.resize(canvas) {
				return self.shared.fail(format!("{err:#}"));
			}
			#[cfg(not(target_os = "windows"))]
			match Readback::new(&self.device, &self.queue, size(canvas)) {
				Ok(readback) => self.readback = readback,
				Err(err) => return self.shared.fail(format!("{err:#}")),
			}
			// A send fails only once the thread stopped, having said why.
			let _ = work.send(Work::Reopen(canvas));
		}
		#[cfg(target_os = "windows")]
		let requested_slot = {
			let slot = match self.reader.poll() {
				Ok(slot) => slot,
				Err(err) => return self.shared.fail(err),
			};
			self.shared.reading.store(slot.is_some(), Ordering::Release);
			let Some(slot) = slot else { return };
			slot
		};
		#[cfg(not(windows))]
		if !self.shared.wanted() {
			return;
		}
		#[cfg(target_os = "windows")]
		match self.gpu.copy(picture, requested_slot) {
			Ok(Some(picture)) => {
				let _ = work.send(Work::Texture(picture));
			}
			Ok(None) => {
				if let Err(err) = self.reader.cancel(requested_slot) {
					return self.shared.fail(err);
				}
				self.shared.dropped.fetch_add(1, Ordering::Relaxed);
			}
			Err(err) => self.shared.fail(format!("{err:#}")),
		}
		#[cfg(not(target_os = "windows"))]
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
		let Opened { backend, id, canvas } = self.shared.opened.lock().unwrap().clone();
		Status {
			backend,
			id,
			canvas,
			reading: self.shared.wanted(),
			sent: self.shared.sent.load(Ordering::Relaxed),
			dropped: self.shared.dropped.load(Ordering::Relaxed),
			error: self.shared.error.lock().unwrap().clone(),
		}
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
fn open(canvas: Canvas, shared: &Arc<Shared>, gpu: &GpuHandle) -> anyhow::Result<Box<dyn Sink>> {
	let (sink, backend, id) = backend(size(canvas), canvas.framerate, shared, gpu)?;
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
	_gpu: &GpuHandle,
) -> anyhow::Result<(Box<dyn Sink>, String, String)> {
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
#[cfg(any(target_os = "linux", all(test, not(windows))))]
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
	_gpu: &GpuHandle,
) -> anyhow::Result<(Box<dyn Sink>, String, String)> {
	let (extension, id) = macos::Extension::open(size, framerate, shared.clone())?;
	Ok((Box::new(extension), "Camera extension".to_string(), id))
}

#[cfg(target_os = "windows")]
fn backend(
	size: moq_video::Size,
	framerate: u32,
	shared: &Arc<Shared>,
	gpu: &GpuHandle,
) -> anyhow::Result<(Box<dyn Sink>, String, String)> {
	let sink = windows::Sink::open(size, framerate, shared.clone(), &gpu.device, &gpu.queue)?;
	let id = sink.camera_id().to_owned();
	Ok((Box::new(sink), "Media Foundation virtual camera".into(), id))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn backend(
	size: moq_video::Size,
	framerate: u32,
	shared: &Arc<Shared>,
	_gpu: &GpuHandle,
) -> anyhow::Result<(Box<dyn Sink>, String, String)> {
	let _ = (size, framerate, shared);
	anyhow::bail!("the virtual camera is not available on this platform yet")
}

/// Hand each copy to the camera until it is dropped or fails.
fn run(pending: mpsc::Receiver<Work>, mut sink: Box<dyn Sink>, shared: &Arc<Shared>, gpu: GpuHandle) {
	while let Ok(work) = pending.recv() {
		// A callback may have failed with a picture or reopen already queued.
		if shared.failed() {
			return;
		}
		let result = match work {
			Work::Failed => return,
			#[cfg(not(target_os = "windows"))]
			Work::Picture(pending) => pending
				.wait()
				.context("reading the picture back")
				.and_then(|rgba| write(&mut *sink, rgba.data(), shared)),
			#[cfg(target_os = "windows")]
			Work::Texture(picture) => sink.write_texture(picture).map(|sent| {
				if sent {
					shared.sent.fetch_add(1, Ordering::Relaxed);
				}
			}),
			Work::Reopen(canvas) => {
				// Closed first, so the new one finds the device free.
				drop(sink);
				shared.reading.store(false, Ordering::Relaxed);
				match open(canvas, shared, &gpu) {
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

#[cfg(not(target_os = "windows"))]
fn write(sink: &mut dyn Sink, rgba: &[u8], shared: &Shared) -> anyhow::Result<()> {
	if sink.write(rgba)? {
		shared.sent.fetch_add(1, Ordering::Relaxed);
	}
	Ok(())
}
