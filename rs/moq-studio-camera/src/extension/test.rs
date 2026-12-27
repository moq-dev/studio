use std::cell::{Cell, RefCell};

use objc2::ClassType;
use objc2_core_media::CMSampleBuffer;

use super::*;

#[test]
fn the_stream_advertises_srgb() {
	let stream = format(&Config::program()).unwrap();
	let description = unsafe { stream.formatDescription() };
	let tags = unsafe {
		[
			(
				kCMFormatDescriptionExtension_ColorPrimaries,
				kCVImageBufferColorPrimaries_ITU_R_709_2,
			),
			(
				kCMFormatDescriptionExtension_TransferFunction,
				kCVImageBufferTransferFunction_sRGB,
			),
		]
	};
	for (key, expected) in tags {
		let value = unsafe { description.extension(key) }.unwrap();
		assert_eq!(value.downcast_ref::<CFString>(), Some(expected));
	}
}

#[test]
fn an_empty_queue_waits_at_most_a_quarter_frame() {
	for rate in 1..=240 {
		let frame = Duration::from_secs(1) / rate;
		let wait = empty_wait(frame);
		assert!(!wait.is_zero() && wait <= frame / 4);
		assert!(wait <= Duration::from_millis(2));
	}
}

/// The studio looks up the program camera by its legacy id.
#[test]
fn the_program_camera_is_listed_by_its_device_id() {
	let provider = Provider::new();
	let camera = Camera::new(Config::program(), &provider).unwrap();
	let device = camera.ivars().device.get().unwrap();
	let expected = moq_studio_camera::PROGRAM;
	assert_eq!(unsafe { device.legacyDeviceID() }.to_string(), expected);
	assert_eq!(unsafe { device.deviceID() }.UUIDString().to_string(), expected);
}

define_class!(
	/// CoreMediaIO's provider, refusing the next `ivars` devices added.
	#[unsafe(super(CMIOExtensionProvider, NSObject))]
	#[name = "MoqStudioCameraTestProvider"]
	#[ivars = Cell<usize>]
	struct Refusing;

	impl Refusing {
		#[unsafe(method(addDevice:error:))]
		fn add(&self, device: &CMIOExtensionDevice, out: *mut *mut NSError) -> Bool {
			if let Some(left) = self.ivars().get().checked_sub(1) {
				self.ivars().set(left);
				fail(out, error("refused"));
				return Bool::NO;
			}
			unsafe { msg_send![super(self), addDevice: device, error: out] }
		}
	}
);

/// A started provider listing the default program camera.
fn started() -> (Retained<Provider>, Retained<Refusing>) {
	let source = Provider::new();
	let this = Refusing::alloc().set_ivars(Cell::new(0));
	let provider: Retained<Refusing> = unsafe {
		msg_send![
			super(this),
			initWithSource: ProtocolObject::<dyn CMIOExtensionProviderSource>::from_ref(&*source),
			clientQueue: None::<&DispatchQueue>
		]
	};
	source.start(&provider);
	(source, provider)
}

fn camera(source: &Provider) -> Option<Retained<Camera>> {
	source.ivars().camera.lock().unwrap().clone()
}

/// The one device `provider` lists is the one `source` holds, showing `config`.
#[track_caller]
fn assert_lists(source: &Provider, provider: &CMIOExtensionProvider, config: &Config) {
	let camera = camera(source).expect("a program camera");
	assert_eq!(&camera.ivars().config, config);
	let devices = unsafe { provider.devices() };
	assert_eq!(devices.count(), 1);
	assert!(std::ptr::eq(&*devices.objectAtIndex(0), camera.device()));
}

fn other() -> Config {
	"1280x720@60".parse().unwrap()
}

#[test]
fn a_replacement_takes_the_program_cameras_place() {
	let (source, provider) = started();
	assert_lists(&source, &provider, &Config::program());
	source.ask(other());
	assert_lists(&source, &provider, &other());
}

#[test]
fn a_refused_replacement_leaves_the_program_a_camera() {
	let (source, provider) = started();
	provider.ivars().set(1);
	source.ask(other());
	assert_lists(&source, &provider, &Config::program());
	// Still there to ask through.
	source.ask(other());
	assert_lists(&source, &provider, &other());
}

/// `ask` ends the extension on this.
#[test]
fn a_refused_restoration_leaves_no_camera() {
	let (source, provider) = started();
	provider.ivars().set(2);
	let old = camera(&source).unwrap();
	assert!(source.replace(&old, other()).is_err());
	assert!(camera(&source).is_none());
}

type Consumed =
	block2::DynBlock<dyn Fn(*mut CMSampleBuffer, u64, CMIOExtensionStreamDiscontinuityFlags, Bool, *mut NSError)>;

define_class!(
	/// A sink that answers only when the test does.
	#[unsafe(super(CMIOExtensionStream, NSObject))]
	#[name = "MoqStudioCameraTestSink"]
	#[ivars = RefCell<Vec<RcBlock<dyn Fn(*mut CMSampleBuffer, u64, CMIOExtensionStreamDiscontinuityFlags, Bool, *mut NSError)>>>]
	struct Sink;

	impl Sink {
		#[unsafe(method(consumeSampleBufferFromClient:completionHandler:))]
		fn consume(&self, _client: &CMIOExtensionClient, done: &Consumed) {
			self.ivars().borrow_mut().push(done.copy());
		}

		#[unsafe(method(notifyScheduledOutputChanged:))]
		fn shown(&self, _output: &CMIOExtensionScheduledOutput) {}
	}
);

impl Sink {
	/// How many asks for a picture wait on an answer.
	fn asks(&self) -> usize {
		self.ivars().borrow().len()
	}

	/// Answer the oldest ask with a picture.
	fn answer(&self) {
		let done = self.ivars().borrow_mut().remove(0);
		let mut picture: *mut CMSampleBuffer = std::ptr::null_mut();
		let status = unsafe {
			CMSampleBuffer::create(
				None,
				None,
				true,
				None,
				std::ptr::null_mut(),
				None,
				0,
				0,
				std::ptr::null(),
				0,
				std::ptr::null(),
				NonNull::from(&mut picture),
			)
		};
		let picture = NonNull::new(picture).filter(|_| status == 0).unwrap();
		let picture = unsafe { CFRetained::from_raw(picture) };
		done.call((
			(&raw const *picture).cast_mut(),
			0,
			CMIOExtensionStreamDiscontinuityFlags::None,
			Bool::NO,
			std::ptr::null_mut(),
		));
	}
}

/// A camera whose sink the test answers for, which the studio may feed.
fn fed() -> (Retained<Camera>, Retained<Sink>, Retained<Stream>) {
	let config = Config::program();
	let format = format(&config).unwrap();
	let framerate = config.framerate;
	let camera = Camera::alloc().set_ivars(CameraIvars {
		config,
		provider: Weak::default(),
		device: OnceLock::new(),
		source: OnceLock::new(),
		sink: OnceLock::new(),
		readers: AtomicUsize::new(0),
	});
	let camera: Retained<Camera> = unsafe { msg_send![super(camera), init] };
	let stream = Stream::new(&camera, true, format, framerate);
	let sink = Sink::alloc().set_ivars(RefCell::new(Vec::new()));
	let sink: Retained<Sink> = unsafe {
		msg_send![
			super(sink),
			initWithLocalizedName: ns_string!("sink"),
			streamID: &*NSUUID::UUID(),
			direction: CMIOExtensionStreamDirection::Sink,
			clockType: CMIOExtensionStreamClockType::HostTime,
			source: ProtocolObject::<dyn CMIOExtensionStreamSource>::from_ref(&*stream)
		]
	};
	let _ = camera.ivars().sink.set((sink.clone().into_super(), stream.clone()));
	(camera, sink, stream)
}

/// Start `stream` as CoreMediaIO does once it allowed the studio to feed it.
fn start(stream: &Stream) {
	let client: Retained<CMIOExtensionClient> = unsafe { msg_send![CMIOExtensionClient::class(), new] };
	*stream.ivars().client.lock().unwrap() = Some(client);
	unsafe { stream.startStreamAndReturnError() }.unwrap();
}

#[test]
fn a_restarted_sink_is_asked_once_at_a_time() {
	let (camera, sink, stream) = fed();
	start(&stream);
	assert_eq!(sink.asks(), 1);
	sink.answer();
	assert_eq!(sink.asks(), 1, "each picture asks for the next");
	assert!(camera.fed());

	unsafe { stream.stopStreamAndReturnError() }.unwrap();
	assert!(!camera.fed());
	start(&stream);
	assert_eq!(sink.asks(), 2, "the first run's last ask still waits");
	sink.answer();
	assert_eq!(sink.asks(), 1, "the first run went on into the second");
	sink.answer();
	assert_eq!(sink.asks(), 1, "the second run ended with the first");

	// A retry the first run scheduled before it stopped.
	stream.consume(1, 0);
	assert_eq!(sink.asks(), 1);
}

#[test]
fn a_stopped_sink_is_not_asked_again() {
	let (_camera, sink, stream) = fed();
	start(&stream);
	unsafe { stream.stopStreamAndReturnError() }.unwrap();
	sink.answer();
	assert_eq!(sink.asks(), 0);
}

#[test]
fn a_failing_sink_is_asked_less_and_less_often() {
	let frame = Duration::from_millis(40);
	let waits: Vec<_> = (1..=7).map(|failures| backoff(frame, failures).as_millis()).collect();
	assert_eq!(waits, [40, 80, 160, 320, 640, 1000, 1000]);
	assert_eq!(backoff(frame, u32::MAX), MAX_BACKOFF);
}
