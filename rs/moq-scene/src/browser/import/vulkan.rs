//! Import a packed CEF DMA-BUF, acquire it from the external queue family,
//! copy it once and release it back in GENERAL. A DRM modifier may carry
//! auxiliary planes, which wgpu-hal's single-plane importer cannot describe.

use std::os::fd::{AsRawFd, IntoRawFd};

use ash::vk;
use wgpu::hal::{api::Vulkan, vulkan};

use super::{Handle, Texture};
use crate::browser::protocol::{Format, MAX_PLANES};

/// Also owns partial imports on the error path. The queue callback holds
/// successful imports through the copy and the ownership release.
pub(super) struct Loan {
	device: ash::Device,
	image: vk::Image,
	memory: vk::DeviceMemory,
}

impl Drop for Loan {
	fn drop(&mut self) {
		// SAFETY: the image is either unsubmitted or retired. Destroy the
		// image before its allocation. Vulkan allows a null allocation.
		unsafe {
			self.device.destroy_image(self.image, None);
			self.device.free_memory(self.memory, None);
		}
	}
}

fn import(hal: &vulkan::Device, texture: &Texture, fds: Handle) -> Result<Loan, String> {
	if fds.is_empty() || fds.len() > MAX_PLANES || texture.planes.len() != fds.len() {
		return Err("invalid browser DMA-BUF plane count".into());
	}
	let mut allocation = None;
	let mut layouts = Vec::with_capacity(fds.len());
	for (plane, fd) in texture.planes.iter().zip(&fds) {
		let stat = rustix::fs::fstat(fd).map_err(|err| err.to_string())?;
		let id = (stat.st_dev, stat.st_ino);
		if plane.stride == 0 || allocation.replace(id).is_some_and(|previous| previous != id) {
			return Err("invalid stride or disjoint browser DMA-BUF planes".into());
		}
		layouts.push(
			vk::SubresourceLayout::default()
				.offset(plane.offset)
				.row_pitch(plane.stride.into()),
		);
	}
	let fd = fds.into_iter().next().unwrap();
	let device = hal.raw_device();
	let instance = hal.shared_instance().raw_instance();
	let mut modifier = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
		.drm_format_modifier(texture.modifier)
		.plane_layouts(&layouts);
	let kind = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
	let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(kind);
	let info = vk::ImageCreateInfo::default()
		.image_type(vk::ImageType::TYPE_2D)
		.format(match texture.format {
			Format::Rgba => vk::Format::R8G8B8A8_UNORM,
			Format::Bgra => vk::Format::B8G8R8A8_UNORM,
		})
		.extent(vk::Extent3D {
			width: texture.width,
			height: texture.height,
			depth: 1,
		})
		.mip_levels(1)
		.array_layers(1)
		.samples(vk::SampleCountFlags::TYPE_1)
		.tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
		.usage(vk::ImageUsageFlags::TRANSFER_SRC)
		.sharing_mode(vk::SharingMode::EXCLUSIVE)
		.push_next(&mut external)
		.push_next(&mut modifier);

	// SAFETY: the helper passes CEF's own modifier and layouts with duplicate
	// fds for one allocation on this GPU. The checked device supports external
	// DMA-BUF imports. Every pointer in the chains lives through its call.
	unsafe {
		let mut properties = vk::MemoryFdPropertiesKHR::default();
		ash::khr::external_memory_fd::Device::new(instance, device)
			.get_memory_fd_properties(kind, fd.as_raw_fd(), &mut properties)
			.map_err(|err| format!("cannot query browser DMA-BUF: {err}"))?;
		let image = device
			.create_image(&info, None)
			.map_err(|err| format!("cannot import browser image: {err}"))?;
		let mut loan = Loan {
			device: device.clone(),
			image,
			memory: vk::DeviceMemory::null(),
		};
		let needs = device.get_image_memory_requirements(image);
		let types = properties.memory_type_bits & needs.memory_type_bits;
		if types == 0 {
			return Err("no compatible browser DMA-BUF memory type".into());
		}
		let mut import = vk::ImportMemoryFdInfoKHR::default()
			.handle_type(kind)
			.fd(fd.as_raw_fd());
		let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
		let alloc = vk::MemoryAllocateInfo::default()
			.allocation_size(needs.size)
			.memory_type_index(types.trailing_zeros())
			.push_next(&mut import)
			.push_next(&mut dedicated);
		loan.memory = device
			.allocate_memory(&alloc, None)
			.map_err(|err| format!("cannot import browser memory: {err}"))?;
		// Vulkan takes the fd only once allocation succeeds.
		let _ = fd.into_raw_fd();
		device
			.bind_image_memory(image, loan.memory, 0)
			.map_err(|err| format!("cannot bind browser memory: {err}"))?;
		Ok(loan)
	}
}

pub(super) fn record(
	device: &wgpu::Device,
	encoder: &mut wgpu::CommandEncoder,
	texture: &Texture,
	handle: Handle,
	destination: &wgpu::Texture,
) -> Result<Loan, String> {
	if !device
		.features()
		.contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF)
	{
		return Err("browser requires Vulkan DMA-BUF import".into());
	}
	// SAFETY: only borrow handles on this device. The tracked encoder keeps
	// the destination alive and in TRANSFER_DST_OPTIMAL in the same submit.
	let (loan, local, foreign, dst) = unsafe {
		let hal = device.as_hal::<Vulkan>().ok_or("browser requires Vulkan")?;
		let foreign = if hal
			.enabled_device_extensions()
			.contains(&ash::ext::queue_family_foreign::NAME)
		{
			vk::QUEUE_FAMILY_FOREIGN_EXT
		} else {
			vk::QUEUE_FAMILY_EXTERNAL
		};
		let dst = destination
			.as_hal::<Vulkan>()
			.ok_or("missing Vulkan ring slot")?
			.raw_handle();
		(import(&hal, texture, handle)?, hal.queue_family_index(), foreign, dst)
	};
	let color = vk::ImageSubresourceLayers::default()
		.aspect_mask(vk::ImageAspectFlags::COLOR)
		.layer_count(1);
	let region = vk::ImageCopy::default()
		.src_subresource(color)
		.dst_subresource(color)
		.extent(vk::Extent3D {
			width: texture.width,
			height: texture.height,
			depth: 1,
		});
	let barrier = vk::ImageMemoryBarrier::default()
		.image(loan.image)
		.subresource_range(
			vk::ImageSubresourceRange::default()
				.aspect_mask(vk::ImageAspectFlags::COLOR)
				.level_count(1)
				.layer_count(1),
		)
		.old_layout(vk::ImageLayout::GENERAL)
		.new_layout(vk::ImageLayout::GENERAL);
	let acquire = barrier
		.src_queue_family_index(foreign)
		.dst_queue_family_index(local)
		.dst_access_mask(vk::AccessFlags::TRANSFER_READ);
	let release = barrier
		.src_queue_family_index(local)
		.dst_queue_family_index(foreign)
		.src_access_mask(vk::AccessFlags::TRANSFER_READ);
	// SAFETY: the helper keeps the initialized external image exclusively
	// loaned in GENERAL. The barriers bracket its only use, a read into a
	// matching ring slot. No wgpu commands are recorded on this raw encoder.
	unsafe {
		encoder.as_hal_mut::<Vulkan, _, _>(|raw| {
			let cmd = raw.ok_or("missing Vulkan encoder")?.raw_handle();
			let transfer = vk::PipelineStageFlags::TRANSFER;
			loan.device.cmd_pipeline_barrier(
				cmd,
				vk::PipelineStageFlags::TOP_OF_PIPE,
				transfer,
				vk::DependencyFlags::empty(),
				&[],
				&[],
				&[acquire],
			);
			loan.device.cmd_copy_image(
				cmd,
				loan.image,
				vk::ImageLayout::GENERAL,
				dst,
				vk::ImageLayout::TRANSFER_DST_OPTIMAL,
				&[region],
			);
			loan.device.cmd_pipeline_barrier(
				cmd,
				transfer,
				vk::PipelineStageFlags::BOTTOM_OF_PIPE,
				vk::DependencyFlags::empty(),
				&[],
				&[],
				&[release],
			);
			Ok::<_, String>(())
		})?;
	}
	Ok(loan)
}
