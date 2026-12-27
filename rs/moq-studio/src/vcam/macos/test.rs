use objc2::rc::{Weak, autoreleasepool};

use super::*;

fn sink_queue() -> CFRetained<CMSimpleQueue> {
	let mut queue = std::ptr::null_mut();
	assert_eq!(unsafe { CMSimpleQueue::create(None, 1, NonNull::from(&mut queue)) }, 0);
	unsafe { CFRetained::from_raw(NonNull::new(queue).unwrap()) }
}

fn dequeue(queue: &CMSimpleQueue) -> CFRetained<CMSampleBuffer> {
	let ptr = unsafe { queue.dequeue() }.cast_mut().cast::<CMSampleBuffer>();
	// SAFETY: the queue transferred its create reference to this consumer.
	unsafe { CFRetained::from_raw(NonNull::new(ptr).unwrap()) }
}

/// Read the sample as the extension would, independently of the CPU swizzle.
#[tokio::test]
#[ignore = "needs a Metal device; run by just vcam-metal"]
async fn metal_delivers_bgra_rows_to_the_sink_queue() {
	let gpu = crate::engine::Gpu::new(wgpu::Backends::METAL).await.unwrap();
	let canvas = moq_scene::Canvas {
		width: 2,
		height: 2,
		framerate: 30,
	};
	let size = super::super::size(canvas);
	let snapshots = super::super::TexturePool::new(&gpu.device, canvas);
	let texture = snapshots.take().unwrap();
	let sink_queue = sink_queue();
	let (layout, pipeline) = blit_pipeline(&gpu.device);
	let mut pictures = Pictures {
		threshold: allocation_threshold(&sink_queue),
		sink_queue,
		pool: pool(size).unwrap(),
		format: None,
		size,
		framerate: canvas.framerate,
		shared: Arc::default(),
		device: Some(gpu.device.clone()),
		gpu_queue: Some(gpu.queue.clone()),
		cache: Some(texture_cache(&gpu.device).unwrap()),
		pipeline: Some(pipeline),
		layout: Some(layout),
	};
	let mut held = Vec::new();
	// A different value in every channel catches flips and stale pool contents.
	let retained = (unsafe { pictures.sink_queue.capacity() } + 1 + CLIENT_HELD_HEADROOM) as usize;
	for index in 0..retained {
		let first = 1 + index as u8 * 40;
		let rgba: [u8; 16] = std::array::from_fn(|i| first + i as u8);
		gpu.queue.write_texture(
			texture.as_image_copy(),
			&rgba,
			wgpu::TexelCopyBufferLayout {
				offset: 0,
				bytes_per_row: Some(8),
				rows_per_image: Some(2),
			},
			texture.size(),
		);
		assert!(pictures.enqueue_texture(&texture).unwrap());
		assert!(!pictures.enqueue_texture(&texture).unwrap());
		let sample = dequeue(&pictures.sink_queue);
		let image = unsafe { sample.image_buffer() }.unwrap();
		let flags = CVPixelBufferLockFlags::ReadOnly;
		assert_eq!(unsafe { CVPixelBufferLockBaseAddress(&image, flags) }, 0);
		let stride = CVPixelBufferGetBytesPerRow(&image);
		let base = CVPixelBufferGetBaseAddress(&image).cast::<u8>();
		assert!(!base.is_null() && stride >= 8);
		// SAFETY: the two locked BGRA rows each contain two pixels. Exclude padding.
		let rows = unsafe { [base.cast::<[u8; 8]>().read(), base.add(stride).cast::<[u8; 8]>().read()] };
		assert_eq!(unsafe { CVPixelBufferUnlockBaseAddress(&image, flags) }, 0);
		for (row, source) in rows.iter().zip(rgba.as_chunks::<8>().0) {
			for (pixel, &[r, g, b, a]) in row.as_chunks::<4>().0.iter().zip(source.as_chunks::<4>().0) {
				assert_eq!(*pixel, [b, g, r, a]);
			}
		}
		held.push(sample);
	}
	assert_eq!(pictures.shared.dropped.load(Ordering::Relaxed), retained as u64);
	// The bounded headroom is exhausted by client-held samples even though the
	// queue is empty, so the next frame is dropped until one is released.
	assert!(pictures.available());
	assert!(!pictures.enqueue_texture(&texture).unwrap());
	assert_eq!(pictures.shared.dropped.load(Ordering::Relaxed), retained as u64 + 1);
	drop(held.remove(0));
	assert!(pictures.enqueue_texture(&texture).unwrap());
	drop(dequeue(&pictures.sink_queue));
}

#[test]
fn the_queue_carries_srgb_samples_and_rejects_a_picture_when_full() {
	let sink_queue = sink_queue();
	let size = Size::new(16, 16);
	let mut pictures = Pictures {
		threshold: allocation_threshold(&sink_queue),
		sink_queue,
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
		let sample = dequeue(&pictures.sink_queue);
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
