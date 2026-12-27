use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::process::Stdio;
use std::sync::Barrier;

use super::*;
use crate::browser::protocol::encode;

#[test]
fn only_close_seals_every_clone() {
	let dir = tempfile::tempdir().unwrap();
	let (device, queue) = wgpu::Device::noop(&Default::default());
	let helper = Helper {
		// Distinguish an actual start attempt from rejection before spawn.
		program: dir.path().join("missing"),
		profile: dir.path().join("profile"),
		device,
		queue,
		raster: Default::default(),
		fallback: Default::default(),
		running: Default::default(),
		#[cfg(target_os = "macos")]
		surfaces: None,
	};
	let source = helper.clone();
	let attempt = || match source.instance() {
		Err(Error::Browser(reason)) => reason,
		_ => panic!("the program does not exist"),
	};
	helper.stop();
	assert!(attempt().starts_with("cannot start "));

	let race = Barrier::new(2);
	std::thread::scope(|scope| {
		scope.spawn(|| {
			race.wait();
			let reason = attempt();
			assert!(reason == "the studio is stopping" || reason.starts_with("cannot start "));
		});
		race.wait();
		helper.close();
	});
	assert_eq!(attempt(), "the studio is stopping");
	helper.stop();
	helper.close();
	assert_eq!(attempt(), "the studio is stopping");
}

const LOCK: &str = "MOQ_SCENE_TEST_BROWSER_LOCK";
const CLEAN: &str = "MOQ_SCENE_TEST_BROWSER_CLEAN";

fn mock() -> std::process::Command {
	let mut command = std::process::Command::new(std::env::current_exe().unwrap());
	command.args(["--exact", "browser::run::test::mock_helper", "--nocapture"]);
	command
}

/// Only subprocesses run this body. A wedged helper waits for its renderer,
/// which blocks on the test's file lock so it can't outlive a failed test.
#[test]
fn mock_helper() {
	let receive = |command| {
		let expected = encode(&command).unwrap();
		let mut bytes = vec![0; expected.len()];
		std::io::stdin().read_exact(&mut bytes).unwrap();
		assert_eq!(bytes, expected);
	};
	if std::env::var_os(CLEAN).is_some() {
		receive(Command::Stop);
		return;
	}
	let Some(path) = std::env::var_os(LOCK) else { return };
	let file = File::open(path).unwrap();
	if std::env::var_os("MOQ_SCENE_TEST_RENDERER").is_some() {
		eprintln!("renderer ready");
	} else {
		// As on Windows, only start a subprocess after joining the job.
		receive(Command::Start(Start::default()));
		let mut renderer = mock().env("MOQ_SCENE_TEST_RENDERER", "1").spawn().unwrap();
		receive(Command::Stop);
		eprintln!("ignoring stop");
		renderer.wait().unwrap();
	}
	file.lock().unwrap();
	eprintln!("escaped");
}

/// A group with only its exited leader still needs to be reaped, even
/// on platforms where signalling that group reports an error.
#[test]
fn stop_reaps_a_clean_exit() {
	let mut command = mock();
	command.env(CLEAN, "1");
	let process = spawn(command).unwrap();
	let (instance, exit) = watch(process, false);
	instance.stop();
	assert!(exit.try_recv().unwrap().success());
}

#[test]
fn stop_interrupts_the_wait_for_exit_and_kills_the_whole_group() {
	check_stuck(false);
}

#[cfg(unix)]
#[test]
fn stop_interrupts_a_blocked_event_read() {
	check_stuck(true);
}

fn check_stuck(read: bool) {
	let lock = tempfile::NamedTempFile::new().unwrap();
	lock.as_file().lock().unwrap();
	let mut command = mock();
	command.env(LOCK, lock.path()).stderr(Stdio::piped());
	let mut process = spawn(command).unwrap();
	let guard = process.guard.clone();
	let mut output = BufReader::new(process.child.stderr.take().unwrap()).lines();
	guard.events.send(&Command::Start(Start::default()), &[]).unwrap();
	assert_eq!(output.next().unwrap().unwrap(), "renderer ready");
	// An outstanding loan with nobody else polling the device.
	let (device, queue) = wgpu::Device::noop(&Default::default());
	let loan = Arc::new(());
	let held = Arc::downgrade(&loan);
	let index = queue.submit([]);
	queue.on_submitted_work_done(move || drop(loan));
	guard.group.lock().unwrap().as_mut().unwrap().copy = Some((device, index));
	assert!(held.upgrade().is_some());
	let (instance, rx) = watch(process, read);
	let start = kio::clock::now();
	instance.stop();
	assert!(start.elapsed() >= GRACE);
	assert!(held.upgrade().is_none());
	// Releasing the renderer must find it dead. A leader-only kill would
	// leave it to print "escaped" on the inherited stderr.
	lock.as_file().unlock().unwrap();
	assert_eq!(output.next().unwrap().unwrap(), "ignoring stop");
	assert!(output.next().is_none());
	let exit = rx.try_recv().unwrap();
	#[cfg(unix)]
	{
		use std::os::unix::process::ExitStatusExt;
		assert_eq!(exit.signal(), Some(rustix::process::Signal::KILL.as_raw()));
	}
	#[cfg(windows)]
	assert_eq!(exit.code(), Some(1));
	assert!(guard.group.lock().unwrap().is_none());
	assert!(matches!(
		rx.try_recv(),
		Err(std::sync::mpsc::TryRecvError::Disconnected)
	));
}

fn watch(mut process: Process, read: bool) -> (Instance, std::sync::mpsc::Receiver<ExitStatus>) {
	let guard = process.guard.clone();
	let commands = writer(guard.events.try_clone().unwrap()).unwrap();
	let reading = commands.clone();
	let (tx, rx) = std::sync::mpsc::channel();
	let thread = std::thread::Builder::new()
		.name("browser-events".into())
		.spawn(move || {
			if read {
				assert!(process.guard.events.recv::<Event>().unwrap().is_none());
			}
			tx.send(process.exited().unwrap()).unwrap();
			reading.stop();
		})
		.unwrap();
	let instance = Instance {
		commands,
		routes: Default::default(),
		next: AtomicU64::new(0),
		reader: Mutex::new(Some(Reader { thread, guard })),
	};
	(instance, rx)
}

// Drive the real route and shared-memory reader, without a helper process.
// The test controls exactly when a paint races the visibility commands.
struct Browser {
	page: Page,
	instance: Arc<Instance>,
	gpu: Gpu,
	status: kio::Consumer<Status>,
	_opened: Opened,
}

impl Browser {
	fn new() -> Self {
		let page = Page::default();
		let instance = Arc::new(Instance {
			commands: Commands::default(),
			routes: Default::default(),
			next: AtomicU64::new(0),
			reader: Mutex::new(None),
		});
		let route = Route {
			page: page.clone(),
			picture: Mailbox::default(),
			sound: None,
			status: kio::Producer::new(Status::Starting),
			layers: Layers::default(),
			sequence: 0,
			live: false,
			end: kio::Producer::new(None),
		};
		let status = route.status.consume();
		let opened = instance.open(Open::default(), route).unwrap();
		assert!(matches!(instance.commands.take()[..], [Command::Open(0, _)]));
		let (device, queue) = wgpu::Device::noop(&Default::default());
		Self {
			page,
			instance,
			gpu: Gpu { device, queue },
			status,
			_opened: opened,
		}
	}

	fn draw(&self, sequence: Sequence, layer: Layer, writer: &mut crate::browser::pixels::Writer) -> bool {
		let (pixels, fd) = writer.write(2, 2, &[42; 16], vec![AREA]).unwrap();
		let mut imported = false;
		paint(
			&self.instance.routes,
			&self.instance.commands,
			0,
			sequence,
			layer,
			|surface| {
				imported = true;
				surface.upload(&self.gpu, &pixels, fd.into_iter().collect())?;
				Ok(Paint::Cpu("test".into()))
			},
		);
		assert!(self.instance.routes.lock().unwrap().pages.contains_key(&0));
		imported
	}

	fn commands(&self) -> Vec<Command> {
		self.instance.commands.take()
	}
}

const AREA: Area = Area {
	x: 0,
	y: 0,
	width: 1,
	height: 1,
};

#[test]
fn an_off_air_page_publishes_one_baseline_before_hiding() {
	let browser = Browser::new();
	let mut writer = Default::default();
	browser.page.set_visible(false);
	assert!(browser.draw(0, Layer::View, &mut writer));
	assert_eq!(*browser.status.read(), Status::Live);
	assert_eq!(browser.commands(), [Command::Visible(0, 1, false), Command::Painted]);
	assert!(!browser.draw(0, Layer::View, &mut writer));
	assert_eq!(browser.commands(), [Command::Painted]);
}

#[test]
fn a_descriptorless_update_cannot_complete_a_thumbnail_refresh() {
	let browser = Browser::new();
	assert!(browser.draw(0, Layer::View, &mut Default::default()));
	// The old writer replaces its mapping while hidden. Drop it, then
	// deliver its partial, descriptor-less update during the next show.
	let mut old = Default::default();
	assert!(!browser.draw(0, Layer::View, &mut old));
	browser.page.set_visible(true);
	browser.page.set_visible(false);
	assert!(!browser.draw(0, Layer::View, &mut old));
	assert_eq!(
		browser.commands(),
		[
			Command::Visible(0, 2, true),
			Command::Painted,
			Command::Painted,
			Command::Painted
		]
	);
	assert!(browser.draw(2, Layer::View, &mut Default::default()));
	assert_eq!(browser.commands(), [Command::Visible(0, 3, false), Command::Painted]);
}

#[test]
fn a_show_during_import_waits_for_the_new_sequence() {
	let browser = Browser::new();
	assert!(!browser.page.set_visible(true));
	assert!(browser.draw(0, Layer::View, &mut Default::default()));
	assert!(browser.page.set_visible(true));
	assert_eq!(browser.commands(), [Command::Painted]);
	paint(
		&browser.instance.routes,
		&browser.instance.commands,
		0,
		0,
		Layer::View,
		|_| {
			browser.page.set_visible(false);
			browser.page.set_visible(true);
			browser.page.set_visible(false);
			Ok(Paint::Cpu("stale".into()))
		},
	);
	assert_eq!(browser.page.paint(), Some(Paint::Cpu("test".into())));
	paint(
		&browser.instance.routes,
		&browser.instance.commands,
		0,
		0,
		Layer::View,
		|_| panic!("old GPU loan imported before the helper applied visibility"),
	);
	assert_eq!(
		browser.commands(),
		[Command::Visible(0, 2, true), Command::Painted, Command::Painted]
	);
	assert!(browser.draw(2, Layer::View, &mut Default::default()));
	assert_eq!(browser.commands(), [Command::Visible(0, 3, false), Command::Painted]);
}

#[test]
fn a_restored_popup_and_view_reach_the_mailbox_together_in_either_order() {
	for first in [Layer::Popup, Layer::View] {
		let browser = Browser::new();
		let place = |sequence, area| browser.instance.routes.lock().unwrap().place(0, sequence, area);
		place(0, Some(AREA));
		assert!(browser.draw(0, Layer::Popup, &mut Default::default()));
		assert!(browser.draw(0, Layer::View, &mut Default::default()));
		browser.page.set_visible(true);
		browser.page.set_visible(false);
		assert_eq!(
			browser.commands(),
			[Command::Visible(0, 2, true), Command::Painted, Command::Painted]
		);
		place(2, Some(AREA));
		place(0, None);
		assert!(!browser.draw(0, Layer::Popup, &mut Default::default()));
		assert!(browser.draw(2, first, &mut Default::default()));
		assert_eq!(browser.commands(), [Command::Painted, Command::Painted]);
		let last = if first == Layer::View {
			Layer::Popup
		} else {
			Layer::View
		};
		assert!(browser.draw(2, last, &mut Default::default()));
		assert_eq!(browser.commands(), [Command::Visible(0, 3, false), Command::Painted]);
		assert!(matches!(
			browser.instance.routes.lock().unwrap().pages[&0].layers.picture(),
			Some(crate::source::Picture::Texture { popup: Some(_), .. })
		));
	}
}

#[test]
fn closing_a_popup_while_restoring_releases_the_waiting_view() {
	let browser = Browser::new();
	let place = |sequence, area| browser.instance.routes.lock().unwrap().place(0, sequence, area);
	assert!(browser.draw(0, Layer::View, &mut Default::default()));
	assert_eq!(browser.commands(), [Command::Visible(0, 1, false), Command::Painted]);
	browser.page.set_visible(true);
	assert_eq!(browser.commands(), [Command::Visible(0, 2, true)]);
	place(2, Some(AREA));
	place(2, None);
	assert!(browser.draw(2, Layer::View, &mut Default::default()));
	assert_eq!(browser.commands(), [Command::Painted]);
	assert!(matches!(
		browser.instance.routes.lock().unwrap().pages[&0].layers.picture(),
		Some(crate::source::Picture::Texture { popup: None, .. })
	));
	browser.page.set_visible(false);
	assert_eq!(browser.commands(), [Command::Visible(0, 3, false)]);
}
