//! Headless device selection for the encoder probe.

pub const AUDIO_BITRATE: moq_net::bandwidth::Rate = moq_net::bandwidth::Rate::from_kbps(128);

#[derive(Clone)]
pub struct Gpu {
	pub device: wgpu::Device,
	pub queue: wgpu::Queue,
}

impl Gpu {
	/// Open the best adapter for headless rendering.
	pub async fn new() -> anyhow::Result<Self> {
		let backends = wgpu::Backends::PRIMARY;
		let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
			backends,
			..wgpu::InstanceDescriptor::new_without_display_handle()
		});
		let descriptor = wgpu::DeviceDescriptor {
			label: Some("moq-studio"),
			..Default::default()
		};
		let mut adapters = instance.enumerate_adapters(backends).await;
		adapters.sort_by_key(|adapter| match adapter.get_info().device_type {
			wgpu::DeviceType::DiscreteGpu => 0,
			wgpu::DeviceType::IntegratedGpu => 1,
			wgpu::DeviceType::VirtualGpu => 2,
			wgpu::DeviceType::Other => 3,
			wgpu::DeviceType::Cpu => 4,
		});
		if adapters.is_empty() {
			anyhow::bail!("no GPU adapter for {backends:?}");
		}
		let mut failures = Vec::new();
		for adapter in adapters {
			let info = adapter.get_info();
			match moq_video::render::request_device(&adapter, &descriptor).await {
				Ok((device, queue)) => {
					tracing::info!(adapter = %info.name, backend = %info.backend, "using GPU adapter");
					return Ok(Self { device, queue });
				}
				Err(error) => {
					tracing::warn!(adapter = %info.name, backend = %info.backend, %error, "skipping GPU adapter");
					failures.push(format!("{} ({}) => {error:#}", info.name, info.backend));
				}
			}
		}
		anyhow::bail!("cannot open any GPU adapter: {}", failures.join("; "))
	}
}
