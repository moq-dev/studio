use std::io::Read;

use super::*;

/// A V4L2 app reading the loopback device gets the picture written to it,
/// and another camera never writes to the same device.
#[test]
#[ignore = "needs a v4l2loopback device; run by just v4l2loopback"]
fn a_v4l2_app_reads_the_program() {
	let size = Size::new(320, 180);
	let mut loopback = Loopback::open(size, 30).expect("a v4l2loopback device");
	let red = [255, 0, 0, 255].repeat((size.width * size.height) as usize);
	// A reader opens the device once a writer has set it up, as an app does.
	loopback.write(&red).expect("write");
	let mut reader = kodecs_v4l::Device::with_path(&loopback.path).expect("the reader opens");
	let mut frame = vec![0; I420::len(size).unwrap()];
	loopback.write(&red).expect("write");
	let read = reader.read(&mut frame).expect("read");
	assert_eq!(read, frame.len());

	let i420 = I420::new(size, frame).expect("an I420 frame");
	let center = |plane: &[u8], width: u32, height: u32| plane[(height / 2 * width + width / 2) as usize];
	let (y, u, v) = (
		center(i420.y(), size.width, size.height),
		center(i420.u(), size.width / 2, size.height / 2),
		center(i420.v(), size.width / 2, size.height / 2),
	);
	// Red, in any matrix: dim luma, blue-difference below gray, and
	// red-difference well above it.
	assert!(
		y < 100 && u < 128 && v > 200,
		"the reader got y={y} u={u} v={v}, not red"
	);

	if let Ok(other) = Loopback::open(size, 30) {
		assert_ne!(other.path, loopback.path, "two cameras share a device");
	}
	let path = loopback.path.clone();
	drop(loopback);
	assert_eq!(Loopback::open(size, 30).expect("the device is free again").path, path);
}
