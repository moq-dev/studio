pub(super) use moq_studio_v4l2::Loopback;

use super::Sink;

impl Sink for Loopback {
	fn write(&mut self, rgba: &[u8]) -> anyhow::Result<()> {
		Loopback::write(self, rgba)
	}
}
