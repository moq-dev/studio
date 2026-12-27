//! The Windows 11 Media Foundation virtual-camera sink.
//!
//! Studio keeps three reusable RGBA textures on its DX12 device. Each frame is
//! copied into one slot and handed to this thread. The sink copies that slot
//! into the named DXGI resource, waits for the submission to complete, and
//! only then releases the slot. No frame is mapped or swizzled on the CPU.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context;
use moq_scene::FORMAT;
use moq_video::Size;
use wgpu::hal::{self, api::Dx12};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{SetEvent, WaitForSingleObject};

use super::{GpuPicture, Shared, Sink as SinkTrait, Slot, SlotLease};

const SLOT_COUNT: usize = 3;
const SHARED_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
const SWIZZLE_SHADER: &str = r#"
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
  return vec4<f32>(p[i], 0.0, 1.0);
}
@group(0) @binding(0) var input_texture: texture_2d<f32>;
@fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
  let c = textureLoad(input_texture, vec2<i32>(p.xy), 0);
  return c;
}
"#;
pub(super) struct ComGuard;

impl ComGuard {
	pub(super) fn new() -> anyhow::Result<Self> {
		unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
			.ok()
			.map_err(|error| anyhow::anyhow!("initializing COM for the virtual camera: {error}"))?;
		Ok(Self)
	}
}

impl Drop for ComGuard {
	fn drop(&mut self) {
		unsafe { CoUninitialize() };
	}
}

pub(super) struct GpuCopies {
	device: wgpu::Device,
	queue: wgpu::Queue,
	size: wgpu::Extent3d,
	slots: Vec<Slot>,
}

impl GpuCopies {
	pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue, canvas: moq_scene::Canvas) -> anyhow::Result<Self> {
		Ok(Self {
			device: device.clone(),
			queue: queue.clone(),
			size: extent(canvas),
			slots: make_slots(device, extent(canvas)),
		})
	}

	pub(super) fn resize(&mut self, canvas: moq_scene::Canvas) -> anyhow::Result<()> {
		self.size = extent(canvas);
		self.slots = make_slots(&self.device, self.size);
		Ok(())
	}

	pub(super) fn copy(&mut self, source: &wgpu::Texture) -> anyhow::Result<Option<GpuPicture>> {
		if source.size() != self.size || source.format() != FORMAT {
			anyhow::bail!(
				"virtual camera source is {}x{} {:?}, expected {}x{} {:?}",
				source.width(),
				source.height(),
				source.format(),
				self.size.width,
				self.size.height,
				FORMAT
			);
		}
		let Some(slot) = self
			.slots
			.iter_mut()
			.find(|slot| slot.available.swap(false, Ordering::AcqRel))
		else {
			return Ok(None);
		};
		let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
			label: Some("virtual camera GPU copy"),
		});
		encoder.copy_texture_to_texture(source.as_image_copy(), slot.texture.as_image_copy(), self.size);
		self.queue.submit(Some(encoder.finish()));
		Ok(Some(GpuPicture {
			texture: slot.texture.clone(),
			_lease: SlotLease(slot.available.clone()),
		}))
	}
}

fn extent(canvas: moq_scene::Canvas) -> wgpu::Extent3d {
	wgpu::Extent3d {
		width: canvas.width,
		height: canvas.height,
		depth_or_array_layers: 1,
	}
}

fn make_slots(device: &wgpu::Device, size: wgpu::Extent3d) -> Vec<Slot> {
	(0..SLOT_COUNT)
		.map(|_| Slot {
			texture: device.create_texture(&wgpu::TextureDescriptor {
				label: Some("virtual camera GPU copy slot"),
				size,
				mip_level_count: 1,
				sample_count: 1,
				dimension: wgpu::TextureDimension::D2,
				format: FORMAT,
				usage: wgpu::TextureUsages::COPY_DST
					| wgpu::TextureUsages::COPY_SRC
					| wgpu::TextureUsages::TEXTURE_BINDING,
				view_formats: &[],
			}),
			available: Arc::new(AtomicBool::new(true)),
		})
		.collect()
}

pub(super) struct Sink {
	device: wgpu::Device,
	queue: wgpu::Queue,
	shared: wgpu::Texture,
	_surface: moq_studio_vcam::Surface,
	_config: moq_studio_vcam::ConfigMapping,
	pipeline: wgpu::RenderPipeline,
	layout: wgpu::BindGroupLayout,
	_size: Size,
	_framerate: u32,
	camera_id: String,
	ready: usize,
	_camera: moq_studio_vcam::Camera,
}

impl Sink {
	pub(super) fn open(
		size: Size,
		framerate: u32,
		shared: Arc<Shared>,
		device: &wgpu::Device,
		queue: &wgpu::Queue,
	) -> anyhow::Result<Self> {
		let hal = unsafe { device.as_hal::<Dx12>() }
			.ok_or_else(|| anyhow::anyhow!("Windows virtual camera requires a Direct3D 12 device"))?;
		let raw_device = hal.raw_device();
		let luid = unsafe { raw_device.GetAdapterLuid() };
		let adapter_luid = u64::from(luid.LowPart) | (u64::from(luid.HighPart as u32) << 32);
		let config = moq_studio_vcam::write_config(size.width, size.height, framerate, adapter_luid)
			.map_err(|error| anyhow::anyhow!("publishing the camera format: {error}"))?;
		let path = std::env::current_exe()
			.context("finding the Studio executable")?
			.with_file_name("moq_studio_vcam.dll");
		let path = path
			.as_os_str()
			.to_string_lossy()
			.encode_utf16()
			.chain(std::iter::once(0))
			.collect::<Vec<_>>();
		let surface = moq_studio_vcam::create_surface(raw_device, size.width, size.height)
			.map_err(|error| anyhow::anyhow!("creating the shared DXGI surface: {error}"))?;
		let destination = wrap_surface(device, surface.resource(), size)?;
		let ready =
			moq_studio_vcam::ready_event().map_err(|error| anyhow::anyhow!("creating camera ready event: {error}"))?;
		let camera = moq_studio_vcam::open_camera(&path).context("starting the Windows virtual camera")?;
		let camera_id = camera.id().to_owned();
		let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
			label: Some("virtual camera swizzle"),
			entries: &[wgpu::BindGroupLayoutEntry {
				binding: 0,
				visibility: wgpu::ShaderStages::FRAGMENT,
				ty: wgpu::BindingType::Texture {
					sample_type: wgpu::TextureSampleType::Float { filterable: false },
					view_dimension: wgpu::TextureViewDimension::D2,
					multisampled: false,
				},
				count: None,
			}],
		});
		let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
			label: Some("virtual camera swizzle"),
			bind_group_layouts: &[Some(&layout)],
			immediate_size: 0,
		});
		let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
			label: Some("virtual camera swizzle"),
			source: wgpu::ShaderSource::Wgsl(SWIZZLE_SHADER.into()),
		});
		let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
			label: Some("virtual camera swizzle"),
			layout: Some(&pipeline_layout),
			vertex: wgpu::VertexState {
				module: &shader,
				entry_point: Some("vs"),
				compilation_options: Default::default(),
				buffers: &[],
			},
			primitive: Default::default(),
			depth_stencil: None,
			multisample: Default::default(),
			fragment: Some(wgpu::FragmentState {
				module: &shader,
				entry_point: Some("fs"),
				compilation_options: Default::default(),
				targets: &[Some(wgpu::ColorTargetState {
					format: SHARED_FORMAT,
					blend: None,
					write_mask: wgpu::ColorWrites::ALL,
				})],
			}),
			multiview_mask: None,
			cache: None,
		});
		let _ = shared;
		Ok(Self {
			device: device.clone(),
			queue: queue.clone(),
			shared: destination,
			_surface: surface,
			_config: config,
			pipeline,
			layout,
			_size: size,
			_framerate: framerate,
			camera_id,
			ready: ready.0 as usize,
			_camera: camera,
		})
	}

	pub(super) fn camera_id(&self) -> &str {
		&self.camera_id
	}
}

fn wrap_surface(device: &wgpu::Device, resource: ID3D12Resource, size: Size) -> anyhow::Result<wgpu::Texture> {
	let extent = wgpu::Extent3d {
		width: size.width,
		height: size.height,
		depth_or_array_layers: 1,
	};
	let hal_texture = unsafe {
		hal::dx12::Device::texture_from_raw(resource, SHARED_FORMAT, wgpu::TextureDimension::D2, extent, 1, 1)
	};
	let descriptor = wgpu::TextureDescriptor {
		label: Some("virtual camera shared DXGI surface"),
		size: extent,
		mip_level_count: 1,
		sample_count: 1,
		dimension: wgpu::TextureDimension::D2,
		format: SHARED_FORMAT,
		usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
		view_formats: &[],
	};
	Ok(unsafe { device.create_texture_from_hal::<Dx12>(hal_texture, &descriptor, wgpu::TextureUses::UNINITIALIZED) })
}

impl SinkTrait for Sink {
	fn write_texture(&mut self, picture: GpuPicture) -> anyhow::Result<bool> {
		let input = picture.texture.create_view(&Default::default());
		let output = self.shared.create_view(&Default::default());
		let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
			label: Some("virtual camera swizzle"),
			layout: &self.layout,
			entries: &[wgpu::BindGroupEntry {
				binding: 0,
				resource: wgpu::BindingResource::TextureView(&input),
			}],
		});
		let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
			label: Some("virtual camera shared-surface swizzle"),
		});
		{
			let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
				label: Some("virtual camera shared-surface swizzle"),
				color_attachments: &[Some(wgpu::RenderPassColorAttachment {
					view: &output,
					resolve_target: None,
					depth_slice: None,
					ops: wgpu::Operations {
						load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
						store: wgpu::StoreOp::Store,
					},
				})],
				..Default::default()
			});
			pass.set_pipeline(&self.pipeline);
			pass.set_bind_group(0, &bind, &[]);
			pass.draw(0..3, 0..1);
		}
		let submission = self.queue.submit(Some(encoder.finish()));
		self.device
			.poll(wgpu::PollType::Wait {
				submission_index: Some(submission),
				timeout: None,
			})
			.map_err(|error| anyhow::anyhow!("waiting for the DXGI copy: {error}"))?;
		let ready = windows::Win32::Foundation::HANDLE(self.ready as *mut std::ffi::c_void);
		unsafe {
			SetEvent(ready).map_err(|error| anyhow::anyhow!("signaling camera frame: {error}"))?;
		}
		Ok(true)
	}
}

impl Drop for Sink {
	fn drop(&mut self) {
		let ready = windows::Win32::Foundation::HANDLE(self.ready as *mut std::ffi::c_void);
		let _ = unsafe { windows::Win32::Foundation::CloseHandle(ready) };
	}
}

pub(super) struct Reader {
	event: usize,
}

impl Reader {
	pub(super) fn new() -> anyhow::Result<Self> {
		let event = moq_studio_vcam::request_event()
			.map_err(|error| anyhow::anyhow!("creating camera request event: {error}"))?;
		Ok(Self {
			event: event.0 as usize,
		})
	}

	pub(super) fn poll(&self, shared: &Shared) {
		let event = windows::Win32::Foundation::HANDLE(self.event as *mut std::ffi::c_void);
		let reading = unsafe { WaitForSingleObject(event, 0) == windows::Win32::Foundation::WAIT_OBJECT_0 };
		shared.reading.store(reading, Ordering::Release);
	}
}

impl Drop for Reader {
	fn drop(&mut self) {
		let event = windows::Win32::Foundation::HANDLE(self.event as *mut std::ffi::c_void);
		let _ = unsafe { windows::Win32::Foundation::CloseHandle(event) };
	}
}
