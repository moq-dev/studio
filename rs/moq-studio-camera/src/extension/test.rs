use super::*;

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
