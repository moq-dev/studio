use objc2::rc::{Weak, autoreleasepool};

use super::*;

#[test]
fn the_queue_carries_srgb_samples_and_rejects_a_picture_when_full() {
	let mut queue = std::ptr::null_mut();
	assert_eq!(unsafe { CMSimpleQueue::create(None, 1, NonNull::from(&mut queue)) }, 0);
	let size = Size::new(16, 16);
	let mut pictures = Pictures {
		sink_queue: unsafe { CFRetained::from_raw(NonNull::new(queue).unwrap()) },
		pool: pool(size).unwrap(),
		format: None,
		size,
		framerate: 30,
		shared: Arc::default(),
		device: None,
		gpu_queue: None,
		cache: None,
		pipeline: None,
		layout: None,
	};
	let rgba = [0; 16 * 16 * 4];
	// Check the first sample and another using the cached description.
	for dropped in 1..=2 {
		assert!(pictures.enqueue(&rgba).unwrap());
		assert!(!pictures.enqueue(&rgba).unwrap());
		assert_eq!(pictures.shared.dropped.load(Ordering::Relaxed), dropped);
		// SAFETY: enqueue transfers the sample's create reference to the queue.
		let ptr = unsafe { pictures.sink_queue.dequeue() }
			.cast_mut()
			.cast::<CMSampleBuffer>();
		let sample = unsafe { CFRetained::from_raw(NonNull::new(ptr).unwrap()) };
		let image = unsafe { sample.image_buffer() }.unwrap();
		let format = unsafe { sample.format_description() }.unwrap();
		let tags = unsafe {
			[
				(
					kCVImageBufferColorPrimariesKey,
					kCVImageBufferColorPrimaries_ITU_R_709_2,
				),
				(kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_sRGB),
			]
		};
		for (key, value) in tags {
			let mut mode = CVAttachmentMode::ShouldNotPropagate;
			let attachment = unsafe { image.attachment(key, &mut mode) }.unwrap();
			assert_eq!(mode, CVAttachmentMode::ShouldPropagate);
			assert_eq!(attachment.downcast_ref::<CFString>(), Some(value));
			let extension = unsafe { format.extension(key) }.unwrap();
			assert_eq!(extension.downcast_ref::<CFString>(), Some(value));
		}
	}
}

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
