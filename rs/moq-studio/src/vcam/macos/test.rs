use objc2::rc::{Weak, autoreleasepool};

use super::*;

#[test]
fn swaps_red_and_blue_into_padded_rows() {
	// Two pixels a row, two rows, into rows padded to 12 bytes.
	let rgba = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
	let mut target = [0xff; 24];
	bgra(&mut target, 12, &rgba, 8);
	assert_eq!(
		target,
		[
			3, 2, 1, 4, 7, 6, 5, 8, 0xff, 0xff, 0xff, 0xff, 11, 10, 9, 12, 15, 14, 13, 16, 0xff, 0xff, 0xff, 0xff
		]
	);
}

/// CoreMediaIO holds a registered block, so what the block captured outlives
/// the listener unless dropping it really unregistered the block.
#[test]
fn a_dropped_listener_is_unregistered() {
	let captured = Arc::new(());
	let listener = {
		let captured = captured.clone();
		Listener::new(
			kCMIOObjectSystemObject,
			kCMIOHardwarePropertyDevices,
			"live.kixel.studio.test",
			move || {
				let _ = &captured;
			},
		)
		.unwrap()
	};
	assert_eq!(Arc::strong_count(&captured), 2);
	drop(listener);
	assert_eq!(Arc::strong_count(&captured), 1, "CoreMediaIO still holds the block");
}

/// A call already on the queue finishes before the drop returns.
#[test]
fn a_dropped_listener_makes_no_more_calls() {
	let listener = Listener::new(
		kCMIOObjectSystemObject,
		kCMIOHardwarePropertyDevices,
		"live.kixel.studio.test",
		|| {},
	)
	.unwrap();
	let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
	let (_open, never) = mpsc::channel::<()>();
	{
		let called = called.clone();
		listener.queue.exec_async(move || {
			// Long enough that a drop which did not wait would return first.
			let _ = never.recv_timeout(Duration::from_millis(50));
			called.store(true, Ordering::Relaxed);
		});
	}
	drop(listener);
	assert!(called.load(Ordering::Relaxed));
}

/// A request to tell a delegate about, never submitted.
fn request() -> Retained<OSSystemExtensionRequest> {
	let queue = DispatchQueue::new("live.kixel.studio.test", None);
	unsafe {
		OSSystemExtensionRequest::activationRequestForExtension_queue(
			&NSString::from_str("live.kixel.studio.test"),
			&queue,
		)
	}
}

#[test]
fn an_activation_lives_until_its_request_ends() {
	let request = request();
	let failure = NSError::new(1, objc2_foundation::ns_string!("live.kixel.studio.test"));
	type End<'a> = &'a dyn Fn(&Activation);
	let ends: [End; 2] = [
		&|delegate| unsafe {
			delegate.request_didFinishWithResult(&request, OSSystemExtensionRequestResult::Completed)
		},
		&|delegate| unsafe { delegate.request_didFailWithError(&request, &failure) },
	];
	for end in ends {
		let (tx, rx) = mpsc::channel();
		let weak = autoreleasepool(|_| {
			let delegate = Activation::new(tx);
			delegate.hold();
			Weak::from_retained(&delegate)
		});

		// Waiting on the user ends nothing.
		autoreleasepool(|_| {
			let delegate = weak.load().expect("held while its request runs");
			unsafe { delegate.requestNeedsUserApproval(&request) };
		});
		assert!(matches!(rx.try_recv(), Ok(Activated::Approval)));

		autoreleasepool(|_| end(&weak.load().expect("held while its request runs")));
		assert!(matches!(rx.try_recv(), Ok(Activated::Done | Activated::Failed(_))));
		assert!(weak.load().is_none(), "leaked after its request ended");
	}
}
