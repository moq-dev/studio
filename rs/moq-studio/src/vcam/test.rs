use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use super::*;

#[test]
fn flatpak_camera_failure_does_not_suggest_a_kernel_device() {
	let refused = || anyhow::anyhow!("access denied").context("connecting");
	let error = after_pipewire::<()>(true, refused(), || panic!("attempted loopback in Flatpak")).unwrap_err();
	let why = format!("{error:#}");
	assert!(
		why.contains("PipeWire") && why.contains("connecting: access denied"),
		"{why}"
	);
	assert!(!why.contains("v4l2"), "{why}");

	let error = after_pipewire::<()>(false, refused(), || anyhow::bail!("no device")).unwrap_err();
	let why = format!("{error:#}");
	assert!(
		why.contains("access denied") && why.contains("v4l2loopback: no device"),
		"{why}"
	);
	assert_eq!(after_pipewire(false, refused(), || Ok("camera")).unwrap(), "camera");
}

struct SinkThatShouldNotWrite;

impl Sink for SinkThatShouldNotWrite {
	fn write(&mut self, _: &[u8]) -> anyhow::Result<bool> {
		panic!("a failed camera must stop before writing another picture")
	}
}

struct SinkThatQueues(bool);

impl Sink for SinkThatQueues {
	fn write(&mut self, _: &[u8]) -> anyhow::Result<bool> {
		Ok(self.0)
	}
}

#[test]
fn dropped_sink_frames_are_not_counted_as_sent() {
	let shared = Shared::default();
	let (_, sent) = SinkThatQueues(true).write_owned(vec![0; 4]).unwrap();
	if sent {
		shared.sent.fetch_add(1, Ordering::Relaxed);
	}
	let (_, sent) = SinkThatQueues(false).write_owned(vec![0; 4]).unwrap();
	if sent {
		shared.sent.fetch_add(1, Ordering::Relaxed);
	}
	assert_eq!(shared.sent.load(Ordering::Relaxed), 1);
}

#[test]
fn backend_failure_wakes_run_and_ends_the_thread() {
	let (work, pending) = mpsc::channel();
	let work = Arc::new(work);
	let shared = Arc::new(Shared {
		wake: Arc::downgrade(&work),
		..Default::default()
	});
	let ended = Arc::new(Ended::default());
	let thread_ended = ended.clone();
	let thread_shared = shared.clone();
	let thread = std::thread::spawn(move || {
		let _ended = EndOnDrop(thread_ended);
		run(pending, Box::new(SinkThatShouldNotWrite), &thread_shared, None, None);
	});

	shared.fail("the backend failed");
	assert!(
		ended.wait_timeout(crate::engine::CLOSE),
		"no further frame or drop is needed"
	);
	thread.join().expect("the camera thread exits");
	assert!(ended.done(), "the failure signals the camera thread's end");
}

#[test]
fn drain_closing_keeps_a_thread_after_its_bound() {
	let ended = Arc::new(Ended::default());
	CLOSING.lock().unwrap().push(ended.clone());
	assert!(!drain_closing(Duration::ZERO));
	assert_eq!(CLOSING.lock().unwrap().len(), 1);

	{
		let _ended = EndOnDrop(ended);
	}
	assert!(drain_closing(Duration::ZERO));
	assert!(CLOSING.lock().unwrap().is_empty());
}
