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
