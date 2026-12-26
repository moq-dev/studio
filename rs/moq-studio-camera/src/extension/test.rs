use super::*;

/// Apps and the studio find a camera by its legacy id, so it must be the
/// device id the studio looks for, for the program's camera and a scene's.
#[test]
fn cameras_are_listed_by_their_device_id() {
	let provider = Provider::new();
	let scene = Config {
		scene: Some("Main".to_string()),
		..Config::program()
	};
	for config in [Config::program(), scene] {
		let expected = config.device();
		let camera = Camera::new(config, &provider).unwrap();
		let device = camera.ivars().device.get().unwrap();
		assert_eq!(unsafe { device.legacyDeviceID() }.to_string(), expected);
		assert_eq!(unsafe { device.deviceID() }.UUIDString().to_string(), expected);
	}
}
