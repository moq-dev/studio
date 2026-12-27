//! The studio's side of browser sources: start the helper every page shares,
//! then deliver what it paints and plays to each page's source until the
//! source stops.

use std::collections::HashMap;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::io::{AsHandle, OwnedHandle};
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::layers::{Gpu, Layers, Surface};
use super::outbox::Commands;
use super::protocol::{Area, Channel, Command, Event, Id, Layer, Open, Sequence, Start};
use super::sound::Sound;
use super::{ARG, Helper, Page, PageState, Paint};
use crate::Error;
use crate::source::{Mailbox, Status};

/// Match the studio engine's CLOSE budget for a graceful shutdown.
const GRACE: Duration = Duration::from_secs(3);

/// Run the page `open` describes until it fails or its helper stops,
/// delivering pictures to `picture` and sound to `sound`. Dropping the future
/// closes the page.
///
/// Fills in the page's frame rate: `open` names only the page and the bus's
/// format.
pub(crate) async fn run(
	helper: &Helper,
	mut open: Open,
	page: &Page,
	picture: &Mailbox,
	sound: Option<Sound>,
	status: &kio::Producer<Status>,
) -> Result<(), Error> {
	// A later change waits for the writer, which sends it after `open`.
	open.framerate = {
		let mut state = page.state.lock().unwrap();
		state.retime = false;
		state.framerate
	};
	let instance = helper.instance()?;
	let route = Route {
		page: page.clone(),
		picture: picture.clone(),
		sound,
		status: status.clone(),
		layers: Layers::default(),
		sequence: 0,
		live: false,
		end: kio::Producer::new(None),
	};
	let ended = route.end.consume();
	let opened = instance.open(open, route)?;
	let reason = ended
		.wait(|end: &kio::Ref<'_, Option<String>>| match end.as_ref() {
			Some(reason) => std::task::Poll::Ready(reason.clone()),
			None => std::task::Poll::Pending,
		})
		.await
		.unwrap_or_else(|_| "the page's reader stopped".into());
	drop(opened);
	// A stopped page leaves the canvas rather than freezing on its last
	// picture, which for an alert or a ticker would show stale news.
	picture.lock().unwrap().clear();
	page.state.lock().unwrap().paint = None;
	Err(Error::Browser(reason))
}

impl Helper {
	/// The running helper, started if there is none or it stopped.
	fn instance(&self) -> Result<Arc<Instance>, Error> {
		let mut running = self.running.lock().unwrap();
		if running.closed {
			return Err(Error::Browser("the studio is stopping".into()));
		}
		if let Some(instance) = &running.instance {
			if instance.routes.lock().unwrap().ended.is_none() {
				return Ok(instance.clone());
			}
			// The process has exited. Join its reader before replacing it so
			// shutdown accounts for every thread holding the device.
			running.stop();
		}
		let instance = Arc::new(Instance::start(self)?);
		running.instance = Some(instance.clone());
		Ok(instance)
	}
}

/// The helper every page runs in.
pub(crate) struct Instance {
	/// What waits for [`writer`] to write it.
	commands: Commands,
	routes: Arc<Mutex<Routes>>,
	/// The next page's number.
	next: AtomicU64,
	/// The thread delivering the helper's events, which ends once the helper
	/// has exited.
	reader: Mutex<Option<Reader>>,
}

struct Reader {
	thread: JoinHandle<()>,
	guard: Arc<ProcessGuard>,
}

/// Where each open page's events go.
#[derive(Default)]
struct Routes {
	pages: HashMap<Id, Route>,
	/// Why the helper stopped, once it has: no page opens in it after.
	ended: Option<String>,
	/// What a page last copied or cut, until the studio takes it. One slot
	/// for every page, so a newer copy always replaces an older one.
	copied: Option<String>,
	/// Why a page that paints into memory does.
	fallback: Arc<str>,
}

/// One open page's source.
struct Route {
	page: Page,
	picture: Mailbox,
	sound: Option<Sound>,
	status: kio::Producer<Status>,
	layers: Layers,
	/// Both surfaces must belong to the same visibility request.
	sequence: Sequence,
	/// Whether a picture has arrived.
	live: bool,
	/// Why the page stopped, once it has.
	end: kio::Producer<Option<String>>,
}

impl Route {
	/// Never apply damage to an old mapping or combine a new view with
	/// a pre-hide popup. The mailbox keeps its last complete picture.
	fn select(&mut self, sequence: Sequence) {
		if self.sequence != sequence {
			self.sequence = sequence;
			self.layers = Layers::default();
		}
	}

	fn show(&mut self, state: &mut PageState) {
		if !state.visibility.ready && self.layers.waiting_for_popup() {
			return;
		}
		let Some(picture) = self.layers.picture() else { return };
		self.picture.lock().unwrap().show(picture);
		state.presented();
		if !std::mem::replace(&mut self.live, true)
			&& let Ok(mut status) = self.status.write()
		{
			*status = Status::Live;
		}
	}

	fn end(self, reason: String) {
		if let Ok(mut end) = self.end.write() {
			*end = Some(reason);
		}
	}
}

impl Routes {
	/// Stop the page `id`, if it is still open, saying why.
	fn end(&mut self, id: Id, reason: String) {
		if let Some(route) = self.pages.remove(&id) {
			route.end(reason);
		}
	}

	/// Page `id`'s popup opened or moved to `area`, or closed.
	fn place(&mut self, id: Id, sequence: Sequence, area: Option<Area>) {
		let Some(route) = self.pages.get_mut(&id) else { return };
		let page = route.page.clone();
		let mut state = page.state.lock().unwrap();
		if state.visibility.accepts(sequence) {
			route.select(sequence);
			route.layers.place(area);
			route.show(&mut state);
		}
	}

	/// Play page `id`'s `samples`, stamped `pts` milliseconds.
	fn play(&mut self, id: Id, pts: i64, samples: &[f32]) {
		let Some(route) = self.pages.get_mut(&id) else { return };
		if let Some(sound) = &mut route.sound
			&& let Err(err) = sound.play(pts, samples)
		{
			self.end(id, format!("the page's sound: {err}"));
		}
	}
}

impl Instance {
	/// Start a helper on `helper`'s profile.
	fn start(helper: &Helper) -> Result<Self, Error> {
		let failed = |what: &str, err: std::io::Error| Error::Browser(format!("{what}: {err}"));
		let profile =
			std::path::absolute(&helper.profile).map_err(|err| failed("cannot find the browser profile", err))?;
		create_private(&profile)
			.map_err(|err| failed(&format!("cannot create the browser profile {}", profile.display()), err))?;
		let start = Start {
			raster: helper.raster.clone(),
			profile: profile
				.to_str()
				.ok_or_else(|| Error::Browser(format!("the browser profile {} is not UTF-8", profile.display())))?
				.to_string(),
		};

		let process =
			spawn(command(helper)).map_err(|err| failed(&format!("cannot start {}", helper.program.display()), err))?;
		let guard = process.guard.clone();
		let commands = guard
			.events
			.try_clone()
			.map_err(|err| failed("the browser process's channel", err))?;
		commands
			.send(&Command::Start(start), &[])
			.map_err(|err| failed("the browser process's channel", err))?;
		let routes = Arc::new(Mutex::new(Routes {
			fallback: helper.fallback.clone(),
			..Default::default()
		}));
		let commands = writer(commands).map_err(|err| failed("cannot start the page writer", err))?;
		let reader = {
			// Not the helper, whose hold on this instance would keep it running
			// once every other owner is gone.
			let gpu = Gpu::new(&helper.device, &helper.queue);
			let (reading, routes) = (commands.clone(), routes.clone());
			#[cfg(target_os = "macos")]
			let surfaces = Surfaces {
				receiver: helper.surfaces.clone(),
				pid: process.child.id(),
			};
			#[cfg(windows)]
			let surfaces = Surfaces {
				process: process
					.child
					.as_handle()
					.try_clone_to_owned()
					.map_err(|err| failed("the browser process's handle", err))?,
			};
			let spawned = std::thread::Builder::new()
				.name("browser-events".into())
				.spawn(move || {
					read(
						&gpu,
						process,
						&reading,
						&routes,
						#[cfg(any(target_os = "macos", windows))]
						&surfaces,
					)
				});
			// The writer ends with it; the helper, dropped with the closure, is
			// killed.
			let thread = spawned.map_err(|err| {
				commands.stop();
				failed("cannot start the page reader", err)
			})?;
			Reader { thread, guard }
		};
		Ok(Self {
			commands,
			routes,
			next: AtomicU64::new(0),
			reader: Mutex::new(Some(reader)),
		})
	}

	/// Open a page, delivering its events to `route` until it is closed or
	/// stops. Dropping the returned guard closes it.
	fn open(self: &Arc<Self>, open: Open, route: Route) -> Result<Opened, Error> {
		let id = self.next.fetch_add(1, Ordering::Relaxed);
		let page = route.page.clone();
		{
			let mut routes = self.routes.lock().unwrap();
			if let Some(reason) = &routes.ended {
				return Err(Error::Browser(reason.clone()));
			}
			// Routed before it opens, so none of its events miss it.
			routes.pages.insert(id, route);
		}
		let opened = Opened {
			instance: self.clone(),
			page: page.clone(),
			id,
		};
		// An open the queue refuses, since the writer lost the channel or the
		// helper is exiting, ends with the helper, when the reader ends the
		// page.
		// Register the queue before a fast first paint can request a hide.
		let mut state = page.state.lock().unwrap();
		self.commands.open(id, open);
		state.id = id;
		state.commands = Some(self.commands.clone());
		state.flush();
		Ok(opened)
	}

	/// Take what a page last copied or cut, once.
	pub(super) fn copied(&self) -> Option<String> {
		self.routes.lock().unwrap().copied.take()
	}

	/// Ask the helper to exit, and wait until it has.
	pub(super) fn stop(&self) {
		self.end();
		if let Some(reader) = self.reader.lock().unwrap().take() {
			reader.guard.wait();
			let _ = reader.thread.join();
		}
	}

	/// Ask the helper to exit, which it does once it has closed every page.
	fn end(&self) {
		self.commands.quit();
	}
}

impl Drop for Instance {
	fn drop(&mut self) {
		self.end();
	}
}

/// An open page, closed when dropped.
struct Opened {
	instance: Arc<Instance>,
	page: Page,
	id: Id,
}

impl Drop for Opened {
	fn drop(&mut self) {
		self.page.state.lock().unwrap().disconnect();
		self.instance.routes.lock().unwrap().pages.remove(&self.id);
		self.instance.commands.close(self.id);
	}
}

/// The helper process, killed with every CEF process it started when
/// dropped.
///
/// The helper leads its own process group, which CEF's subprocesses join, so
/// killing the group leaves none of them behind. The group is killed before
/// the helper is reaped, while its id cannot belong to anything else. On
/// Windows a job object is the group, and Windows itself kills it if the
/// studio dies.
struct Process {
	child: Child,
	guard: Arc<ProcessGuard>,
}

/// Only the reader reaps. Never hold the lock while receiving an event
/// or waiting for a voluntary exit: the other thread may need to kill the
/// group to unblock either one.
struct ProcessGuard {
	events: Channel,
	group: Mutex<Option<Group>>,
	reaped: Condvar,
}

struct Group {
	#[cfg(unix)]
	pid: rustix::process::Pid,
	#[cfg(windows)]
	job: super::job::Job,
	/// GPU submissions are ordered. Waiting through the newest browser copy
	/// covers every loan without waiting for later compositor work.
	copy: Option<(wgpu::Device, wgpu::SubmissionIndex)>,
}

// Always dropped under the group lock before reaping, even if polling a
// lost device unwinds during forced shutdown.
impl Drop for Group {
	fn drop(&mut self) {
		#[cfg(unix)]
		{
			// A group of only zombies can return EPERM on macOS. The
			// leader still needs to be reaped and its status reported.
			let _ = rustix::process::kill_process_group(self.pid, rustix::process::Signal::KILL);
		}
		#[cfg(windows)]
		if let Err(err) = self.job.kill() {
			tracing::error!(%err, "cannot terminate the browser job before closing it");
		}
	}
}

impl ProcessGuard {
	fn wait(&self) {
		// A paint can panic on device loss. Still kill and reap the helper.
		let group = self.group.lock().unwrap_or_else(PoisonError::into_inner);
		let (mut group, _) = self
			.reaped
			.wait_timeout_while(group, GRACE, |group| group.is_some())
			.unwrap_or_else(PoisonError::into_inner);
		let Some(stuck) = group.take() else { return };
		tracing::warn!(timeout = ?GRACE, "forcing the browser helper to quit");
		// No new paint can start. Drive completion here even if the command
		// writer is blocked sending to a helper that stopped reading.
		if let Some((device, index)) = &stuck.copy
			&& let Err(err) = device.poll(wgpu::PollType::Wait {
				submission_index: Some(index.clone()),
				timeout: None,
			}) {
			tracing::error!(%err, "cannot finish the browser copy");
		}
		drop(stuck);
		drop(group);
		// Wake recv even if another process still holds the peer socket.
		// On Windows terminating the job closes the peer's pipe handles.
		#[cfg(unix)]
		self.events.shutdown();
	}
}

impl Process {
	/// Wait for the helper to exit on its own, then stop the rest of its
	/// group, returning how it exited.
	#[cfg(windows)]
	fn exited(&mut self) -> std::io::Result<ExitStatus> {
		self.child.wait()?;
		self.stop()
	}

	/// Wait for the helper to exit on its own, then stop the rest of its
	/// group, returning how it exited.
	#[cfg(unix)]
	fn exited(&mut self) -> std::io::Result<ExitStatus> {
		let pid = rustix::process::Pid::from_child(&self.child);
		let options = rustix::process::WaitIdOptions::EXITED | rustix::process::WaitIdOptions::NOWAIT;
		rustix::process::waitid(rustix::process::WaitId::Pid(pid), options)?;
		self.stop()
	}

	/// Kill the helper's group and reap the helper.
	fn stop(&mut self) -> std::io::Result<ExitStatus> {
		let mut group = self.guard.group.lock().unwrap_or_else(PoisonError::into_inner);
		// Child caches the status for Drop. No thread can still hold the
		// group id when wait makes it available for reuse.
		*group = None;
		let exit = self.child.wait();
		self.guard.reaped.notify_all();
		exit
	}
}

impl Drop for Process {
	fn drop(&mut self) {
		let _ = self.stop();
	}
}

/// Even if polling a lost device panics, the helper must see EOF. The
/// reader holds another handle, so dropping the writer's channel alone
/// would strand a paint waiting for an answer.
struct Writer {
	channel: Channel,
	commands: Commands,
}

impl Drop for Writer {
	fn drop(&mut self) {
		self.channel.hang_up();
		self.commands.stop();
	}
}

/// Write the commands queued on the returned handle to `channel`, on a thread
/// of its own, so a helper that stops reading blocks only that thread, never a
/// sender holding the studio's state. The thread ends once the handle is
/// stopped, or a write fails, as one does when the helper exits.
///
/// Once quit it still writes the answers to pictures, which the helper waits
/// for before it exits, and leaves the channel open, since the helper reads its
/// end as the studio dying, and exits at once.
fn writer(channel: Channel) -> std::io::Result<Commands> {
	let commands = Commands::default();
	let writer = Writer {
		channel,
		commands: commands.clone(),
	};
	std::thread::Builder::new()
		.name("browser-commands".into())
		.spawn(move || {
			while let Some(batch) = writer.commands.next() {
				for command in batch {
					if writer.channel.send(&command, &[]).is_err() {
						return;
					}
				}
			}
		})?;
	Ok(commands)
}

/// Create `dir`, which only its owner may read, for the logins it keeps.
fn create_private(dir: &std::path::Path) -> std::io::Result<()> {
	let mut builder = std::fs::DirBuilder::new();
	builder.recursive(true);
	// Even when it already existed; a directory another user owns refuses the
	// change. On Windows it takes the access rules of the user's own data
	// directory.
	#[cfg(unix)]
	{
		use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
		builder.mode(0o700).create(dir)?;
		std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
	}
	#[cfg(windows)]
	builder.create(dir)
}

fn command(helper: &Helper) -> std::process::Command {
	let mut command = std::process::Command::new(&helper.program);
	command.arg(ARG);
	// Given a Wayland compositor's modifiers, Mesa's Intel driver picks a
	// compressed layout with a second, auxiliary plane, and Chromium's frame
	// capturer drops multi-plane buffers: the page never paints. Without
	// compression, the texture is a single plane.
	// Chromium's allocator needs macOS's nano malloc zone off, which Chrome's
	// and CEF's own app bundles ask of Launch Services. The helper is started
	// directly, so it asks here, for itself and every process CEF starts.
	#[cfg(target_os = "macos")]
	command.env("MallocNanoZone", "0");
	#[cfg(target_os = "linux")]
	if let super::protocol::Raster::Gpu { .. } = helper.raster {
		let mut debug = std::env::var_os("INTEL_DEBUG").unwrap_or_default();
		if !debug.is_empty() {
			debug.push(",");
		}
		debug.push("noccs");
		command.env("INTEL_DEBUG", debug);
	}
	command
}

/// Start a helper, handing it one end of the channel. On Windows the
/// bootstrap loads our DLL in this process. It waits for Start before
/// initializing CEF, so every subprocess inherits the job.
fn spawn(mut command: std::process::Command) -> std::io::Result<Process> {
	let (events, theirs) = Channel::pair()?;
	#[cfg(unix)]
	let child = theirs.spawn(command.process_group(0))?;
	#[cfg(windows)]
	let (child, job) = {
		let job = super::job::Job::new()?;
		let mut child = theirs.spawn(&mut command)?;
		if let Err(err) = job.assign(&child) {
			let _ = child.kill();
			let _ = child.wait();
			return Err(err);
		}
		(child, job)
	};
	let group = Group {
		#[cfg(unix)]
		pid: rustix::process::Pid::from_child(&child),
		#[cfg(windows)]
		job,
		copy: None,
	};
	let guard = Arc::new(ProcessGuard {
		events,
		group: Mutex::new(Some(group)),
		reaped: Condvar::new(),
	});
	Ok(Process { child, guard })
}

/// Where a helper's shared textures come from on macOS: the IOSurfaces it
/// sends the studio's service, which only it, process `pid`, may hand over.
#[cfg(target_os = "macos")]
struct Surfaces {
	/// The service, on the GPU path.
	receiver: Option<Arc<super::mach::Receiver>>,
	pid: u32,
}

#[cfg(target_os = "macos")]
impl Surfaces {
	/// The surface sent ahead of the texture message just read.
	fn take(&self) -> Result<objc2_core_foundation::CFRetained<objc2_io_surface::IOSurfaceRef>, String> {
		let receiver = self
			.receiver
			.as_ref()
			.ok_or("the browser process sent a shared texture, though its pages paint into memory")?;
		receiver.surface(self.pid)
	}
}

/// Where a helper's shared textures come from on Windows: handles of its own,
/// which the studio duplicates out of it.
#[cfg(windows)]
struct Surfaces {
	/// The helper.
	process: OwnedHandle,
}

#[cfg(windows)]
impl Surfaces {
	/// The studio's own handle on the texture or mapping the helper has as `handle`.
	fn take(&self, handle: u64) -> Result<OwnedHandle, String> {
		use std::os::windows::io::{AsRawHandle, FromRawHandle};

		use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
		use windows_sys::Win32::System::Threading::GetCurrentProcess;

		let mut ours = std::ptr::null_mut();
		// SAFETY: `ours` outlives the call. The source is read in the helper,
		// where a handle it does not have only fails.
		let duplicated = unsafe {
			DuplicateHandle(
				self.process.as_raw_handle(),
				handle as usize as _,
				GetCurrentProcess(),
				&mut ours,
				0,
				0,
				DUPLICATE_SAME_ACCESS,
			)
		};
		if duplicated == 0 {
			return Err(format!(
				"cannot take the page's shared handle from the browser process: {}",
				std::io::Error::last_os_error()
			));
		}
		// SAFETY: just duplicated, and owned here alone.
		Ok(unsafe { OwnedHandle::from_raw_handle(ours) })
	}
}

/// Deliver the helper's events until it exits or breaks the protocol, then
/// stop it and every page still open, saying why.
///
/// A protocol error can end the helper while a GPU copy is in flight.
/// The completion callback retains the studio's own reference to the
/// imported image until the GPU finishes reading it.
fn read(
	gpu: &Gpu,
	mut process: Process,
	commands: &Commands,
	routes: &Mutex<Routes>,
	#[cfg(any(target_os = "macos", windows))] surfaces: &Surfaces,
) {
	let reason = match deliver(
		gpu,
		&process.guard,
		commands,
		routes,
		#[cfg(any(target_os = "macos", windows))]
		surfaces,
	) {
		// Gone, or exiting: wait for it, so the next helper finds the profile
		// free.
		Ok(()) => match process.exited() {
			Ok(exit) => format!("the browser process exited: {exit}"),
			Err(err) => format!("the browser process: {err}"),
		},
		Err(reason) => {
			let _ = process.stop();
			reason
		}
	};
	// Nothing more reaches it, so the writer ends.
	commands.stop();
	let mut routes = routes.lock().unwrap();
	routes.ended = Some(reason.clone());
	for (_, route) in routes.pages.drain() {
		route.end(reason.clone());
	}
}

/// Route the helper's events to their pages until it closes the channel, or
/// fail with why it cannot go on.
fn deliver(
	gpu: &Gpu,
	guard: &ProcessGuard,
	commands: &Commands,
	routes: &Mutex<Routes>,
	#[cfg(any(target_os = "macos", windows))] surfaces: &Surfaces,
) -> Result<(), String> {
	use std::io::ErrorKind::*;

	let fallback = routes.lock().unwrap().fallback.clone();

	loop {
		let (event, fds) = match guard.events.recv::<Event>() {
			Ok(Some(received)) => received,
			Ok(None) => return Ok(()),
			Err(err) if matches!(err.kind(), BrokenPipe | ConnectionReset | UnexpectedEof) => return Ok(()),
			Err(err) => return Err(format!("the browser process's channel: {err}")),
		};
		#[cfg(windows)]
		drop(fds);
		match event {
			Event::Texture(id, sequence, layer, texture) => {
				let mut group = guard.group.lock().unwrap();
				let Some(group) = group.as_mut() else { return Ok(()) };
				// Drain even a closed page's Mach port so the next event
				// is still paired with its own surface.
				#[cfg(target_os = "linux")]
				let handle = Ok::<_, String>(fds);
				#[cfg(windows)]
				let handle = surfaces.take(texture.handle);
				#[cfg(target_os = "macos")]
				let handle = surfaces.take();
				paint(routes, commands, id, sequence, layer, |surface| {
					let index = super::import::texture(gpu, commands, surface, &texture, handle?)?;
					group.copy = Some((gpu.device.clone(), index));
					Ok(Paint::Gpu)
				});
			}
			Event::Pixels(id, sequence, layer, pixels) => {
				let group = guard.group.lock().unwrap();
				if group.is_none() {
					return Ok(());
				}
				paint(routes, commands, id, sequence, layer, |surface| {
					#[cfg(windows)]
					let fds = pixels
						.mapping
						.map(|id| surfaces.take(id))
						.transpose()?
						.into_iter()
						.collect();
					surface.upload(gpu, &pixels, fds)?;
					Ok(Paint::Cpu(fallback.clone()))
				});
			}
			Event::Popup(id, sequence, area) => routes.lock().unwrap().place(id, sequence, area),
			Event::Audio(id, pts, samples) => routes.lock().unwrap().play(id, pts, &samples),
			Event::Copied(text) => routes.lock().unwrap().copied = Some(text),
			Event::Failed(id, reason) => routes.lock().unwrap().end(id, reason),
			Event::Fatal(reason) => return Err(reason),
		}
	}
}

/// Take the storage out while importing, so closing a page never waits
/// on the GPU. Even a closed page owes an answer for the helper to proceed.
fn paint(
	routes: &Mutex<Routes>,
	commands: &Commands,
	id: Id,
	sequence: Sequence,
	layer: Layer,
	update: impl FnOnce(&mut Surface) -> Result<Paint, String>,
) {
	let mut surface = {
		let mut routes = routes.lock().unwrap();
		let Some(route) = routes.pages.get_mut(&id) else {
			commands.painted();
			return;
		};
		if !route.page.state.lock().unwrap().visibility.accepts(sequence) {
			commands.painted();
			return;
		}
		route.select(sequence);
		std::mem::take(route.layers.surface(layer))
	};
	let result = update(&mut surface);
	// Only a successful GPU submission hands the answer to the callback.
	if !matches!(result, Ok(Paint::Gpu)) {
		commands.painted();
	}
	let mut routes = routes.lock().unwrap();
	let Some(route) = routes.pages.get_mut(&id) else { return };
	// Demand may have changed during the import. Check under the same
	// lock as publication so an old paint cannot complete a new show.
	let page = route.page.clone();
	let mut state = page.state.lock().unwrap();
	if !state.visibility.accepts(sequence) {
		return;
	}
	let paint = match result {
		Ok(paint) => paint,
		Err(reason) => return routes.end(id, reason),
	};
	*route.layers.surface(layer) = surface;
	if layer == Layer::View {
		state.paint = Some(paint);
	}
	route.show(&mut state);
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod tests {
	use super::*;
	use crate::browser::Input;

	/// A command the writer cannot send ends the channel, which the helper
	/// reads as the studio gone, rather than leave it waiting unheard.
	#[test]
	fn a_command_too_long_to_send_ends_the_channel() {
		let (ours, theirs) = Channel::pair().unwrap();
		// Held open, as the studio's reader does.
		let _events = ours.try_clone().unwrap();
		let commands = writer(ours).unwrap();
		let long = Open {
			url: "x".repeat(crate::browser::protocol::MAX_MESSAGE),
			..Default::default()
		};
		commands.open(0, long);
		assert!(theirs.recv::<Command>().unwrap().is_none());
	}

	/// A picture still being copied as the helper is told to stop is answered
	/// after the stop, once the copy is done. Until then the helper keeps CEF
	/// from painting over it, so with no answer it would never exit.
	#[test]
	fn a_picture_copied_during_a_stop_is_answered() {
		let (ours, helper) = Channel::pair().unwrap();
		// Held open, as the studio's reader does.
		let _events = ours.try_clone().unwrap();
		let commands = writer(ours).unwrap();
		commands.quit();
		assert!(matches!(helper.recv::<Command>().unwrap(), Some((Command::Stop, _))));

		commands.painted();
		assert!(matches!(helper.recv::<Command>().unwrap(), Some((Command::Painted, _))));
		commands.stop();
	}

	/// A helper that stops reading costs dropped input, never a sender stuck
	/// on a full channel while it holds the studio's state. Pages still open
	/// and close without waiting, and reloads meanwhile leave only the newest
	/// page to open once the helper reads again.
	#[test]
	fn a_helper_that_stops_reading_blocks_nothing() {
		let (ours, helper) = Channel::pair().unwrap();
		let commands = writer(ours).unwrap();
		let page = Page::default();
		page.state.lock().unwrap().commands = Some(commands.clone());
		// An open far larger than the channel's buffers: once the writer takes
		// it, it is stuck writing it until the helper reads.
		let stuck = Open {
			url: "x".repeat(16 << 20),
			..Default::default()
		};
		commands.open(0, stuck);
		while !commands.is_empty() {
			std::thread::yield_now();
		}

		for _ in 0..1024 {
			page.send(Input::Text("x".into()));
		}
		assert!(page.state.lock().unwrap().backlogged);
		for id in 1..100 {
			commands.open(id, Open::default());
			commands.close(id);
		}
		commands.open(100, Open::default());

		assert!(matches!(
			helper.recv::<Command>().unwrap(),
			Some((Command::Open(0, _), _))
		));
		loop {
			match helper.recv::<Command>().unwrap() {
				Some((Command::Open(100, _), _)) => break,
				Some((Command::Open(id, _) | Command::Close(id), _)) => panic!("page {id} was reloaded away"),
				Some(_) => {}
				None => panic!("the writer stopped"),
			}
		}
	}
}
