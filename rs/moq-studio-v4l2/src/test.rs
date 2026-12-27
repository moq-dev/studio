use std::io::Read;

use super::*;

#[test]
fn format_names_the_inferred_color() {
	let sd = format(Size::new(640, 480)).unwrap();
	assert_eq!(sd.colorspace, sys::v4l2_colorspace_V4L2_COLORSPACE_SMPTE170M);
	assert_eq!(
		unsafe { sd.__bindgen_anon_1.ycbcr_enc },
		sys::v4l2_ycbcr_encoding_V4L2_YCBCR_ENC_601
	);
	assert_eq!(sd.quantization, sys::v4l2_quantization_V4L2_QUANTIZATION_LIM_RANGE);
	assert_eq!(sd.xfer_func, sys::v4l2_xfer_func_V4L2_XFER_FUNC_709);

	let hd = format(Size::new(1280, 720)).unwrap();
	assert_eq!(hd.colorspace, sys::v4l2_colorspace_V4L2_COLORSPACE_REC709);
	assert_eq!(
		unsafe { hd.__bindgen_anon_1.ycbcr_enc },
		sys::v4l2_ycbcr_encoding_V4L2_YCBCR_ENC_709
	);
	assert_eq!(hd.quantization, sys::v4l2_quantization_V4L2_QUANTIZATION_LIM_RANGE);
	assert_eq!(hd.xfer_func, sys::v4l2_xfer_func_V4L2_XFER_FUNC_709);
}

#[test]
fn conversion_writes_into_a_reused_i420_slot() {
	let size = Size::new(4, 2);
	let rgba = [255, 0, 0, 255].repeat((size.width * size.height) as usize);
	let mut output = vec![0; I420::len(size).unwrap()];
	convert_rgba_to_i420(&rgba, size, &mut output).unwrap();
	let pointer = output.as_ptr();
	let reference = moq_video::Surface::rgba(&rgba, size).unwrap().into_i420().unwrap();
	assert_eq!(output, reference.data());
	convert_rgba_to_i420(&rgba, size, &mut output).unwrap();
	assert_eq!(output.as_ptr(), pointer);
}

/// A V4L2 app reading the loopback device gets the picture written to it.
#[test]
#[ignore = "needs a v4l2loopback device; run by just v4l2loopback"]
fn a_v4l2_app_reads_the_program() {
	let size = Size::new(320, 180);
	let mut loopback = Loopback::open(size, 30).expect("a v4l2loopback device");
	let red = [255, 0, 0, 255].repeat((size.width * size.height) as usize);
	// A reader opens the device once a writer has set it up, as an app does.
	loopback.write(&red).expect("write");
	let mut reader = kodecs_v4l::Device::with_path(&loopback.path).expect("the reader opens");
	// SAFETY: zeros are valid, and the driver fills them in.
	let blank = unsafe { std::mem::zeroed() };
	let seen = pixels(
		&reader,
		v4l2::vidioc::VIDIOC_G_FMT,
		kodecs_v4l::buffer::Type::VideoCapture,
		blank,
	)
	.expect("the reader's format");
	if keeps_color() {
		assert!(
			same_color(&seen, &format(size).unwrap()),
			"the reader sees other colors"
		);
	}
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

	let path = loopback.path.clone();
	drop(loopback);
	assert_eq!(Loopback::open(size, 30).expect("the device is free again").path, path);
}

/// Whether the loaded v4l2loopback passes on the writer's color description:
/// before 0.13 it always says sRGB, and publishes no version.
fn keeps_color() -> bool {
	let version = match std::fs::read_to_string("/sys/module/v4l2loopback/version") {
		Ok(version) => version,
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => return false,
		Err(err) => panic!("the module's version: {err}"),
	};
	let mut numbers = version
		.trim()
		.split('.')
		.map(|part| part.parse::<u32>().expect("a number"));
	(numbers.next(), numbers.next()) >= (Some(0), Some(13))
}
