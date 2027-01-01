//! Scale a texture on the GPU, for the program's smaller rendition and for a
//! destination that takes another size.

use moq_video::Size;

use crate::{Error, FORMAT, SubmissionCounter};

// GLES (including WebGL) lacks DownlevelFlags::VIEW_FORMATS. A Device exposes
// its backend, while only the Adapter exposes the downlevel flags.
pub(crate) fn view_formats(device: &wgpu::Device) -> &'static [wgpu::TextureFormat] {
	match device.adapter_info().backend {
		wgpu::Backend::Gl => &[],
		_ => &[wgpu::TextureFormat::Rgba8UnormSrgb],
	}
}

fn extent(device: &wgpu::Device, size: Size) -> Result<wgpu::Extent3d, Error> {
	let limit = device.limits().max_texture_dimension_2d;
	if !(1..=limit).contains(&size.width) || !(1..=limit).contains(&size.height) {
		return Err(Error::Invalid(format!(
			"frame {}x{} must be between 1 and {limit} pixels per side on this GPU",
			size.width, size.height
		)));
	}
	Ok(wgpu::Extent3d {
		width: size.width,
		height: size.height,
		depth_or_array_layers: 1,
	})
}

/// A program frame borrowed from a [compositor](crate::Compositor::program_frame)
/// or a [snapshot](FrameTexture). Use it on the device that produced it.
#[derive(Clone, Copy)]
pub struct FrameRef<'a> {
	texture: &'a wgpu::Texture,
	revision: u64,
	// A snapshot can be overwritten from two compositors at the same revision.
	// Track writes to this texture separately from the program clock.
	write: u64,
}

impl<'a> FrameRef<'a> {
	pub(crate) fn program(texture: &'a wgpu::Texture, revision: u64) -> Self {
		Self::thumbnail(texture, revision)
	}

	pub(crate) fn thumbnail(texture: &'a wgpu::Texture, revision: u64) -> Self {
		Self {
			texture,
			revision,
			write: revision,
		}
	}

	pub(crate) fn preview(texture: &'a wgpu::Texture, revision: u64) -> Self {
		Self {
			texture,
			revision,
			write: revision,
		}
	}

	/// The sampleable, copyable [`FORMAT`] texture for readback or export.
	/// Treat its pixels as read-only.
	pub fn texture(&self) -> &'a wgpu::Texture {
		self.texture
	}

	/// The content revision on the originating compositor's render clock.
	pub fn revision(&self) -> u64 {
		self.revision
	}
}

/// A reusable GPU snapshot that keeps the program revision with the pixels.
pub struct FrameTexture {
	texture: wgpu::Texture,
	revision: u64,
	write: u64,
}

impl FrameTexture {
	/// Allocate a blank snapshot at revision zero within the device's texture limits.
	pub fn new(device: &wgpu::Device, size: Size) -> Result<Self, Error> {
		let texture = device.create_texture(&wgpu::TextureDescriptor {
			label: Some("moq-scene frame"),
			size: extent(device, size)?,
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format: FORMAT,
			usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
			view_formats: view_formats(device),
		});
		Ok(Self {
			texture,
			revision: 0,
			write: 0,
		})
	}

	/// Record a full copy on the same device. Submit the encoder before using
	/// the snapshot in another submission or changing the source.
	pub fn copy_from(&mut self, encoder: &mut wgpu::CommandEncoder, src: FrameRef<'_>) -> Result<(), Error> {
		if self.texture.size() != src.texture.size() {
			return Err(Error::Invalid(format!(
				"cannot copy a {}x{} frame into a {}x{} snapshot",
				src.texture.width(),
				src.texture.height(),
				self.texture.width(),
				self.texture.height()
			)));
		}
		encoder.copy_texture_to_texture(
			src.texture.as_image_copy(),
			self.texture.as_image_copy(),
			self.texture.size(),
		);
		self.revision = src.revision;
		self.write = self.write.wrapping_add(1);
		Ok(())
	}

	/// Borrow the latest snapshot.
	pub fn frame(&self) -> FrameRef<'_> {
		FrameRef {
			texture: &self.texture,
			revision: self.revision,
			write: self.write,
		}
	}
}

const SHADER: &str = r#"
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var image_sampler: sampler;
override manual_srgb: bool = false;

struct Varyings {
	@builtin(position) position: vec4<f32>,
	@location(0) uv: vec2<f32>,
}

// One triangle covering the whole target.
@vertex fn vs_main(@builtin(vertex_index) index: u32) -> Varyings {
	let corner = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
	var out: Varyings;
	out.position = vec4<f32>(corner * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
	out.uv = corner;
	return out;
}

// GL has no alternate texture views. Decode each texel before interpolation
// using the sRGB transfer function (IEC 61966-2-1). Alpha is already linear.
fn linear_texel(p: vec2<i32>) -> vec4<f32> {
	let c = textureLoad(image, p, 0);
	let high = pow((c.rgb + 0.055) / 1.055, vec3<f32>(2.4));
	return vec4<f32>(select(high, c.rgb / 12.92, c.rgb <= vec3<f32>(0.04045)), c.a);
}

fn tap(uv: vec2<f32>) -> vec4<f32> {
	if !manual_srgb {
		return textureSample(image, image_sampler, uv);
	}
	let size = vec2<i32>(textureDimensions(image));
	let pos = uv * vec2<f32>(size) - 0.5;
	let base = vec2<i32>(floor(pos));
	let lo = max(base, vec2<i32>(0));
	let hi = min(base + 1, size - 1);
	let t = fract(pos);
	let top = mix(linear_texel(lo), linear_texel(vec2<i32>(hi.x, lo.y)), t.x);
	let bottom = mix(linear_texel(vec2<i32>(lo.x, hi.y)), linear_texel(hi), t.x);
	return mix(top, bottom, t.y);
}

// Four bilinear taps a quarter of a target pixel from its center, each
// averaging four source texels: a box over the pixel's footprint, so a third
// of the size still averages every texel rather than skipping some.
@fragment fn fs_main(in: Varyings) -> @location(0) vec4<f32> {
	let offset = fwidth(in.uv) * 0.25;
	let sum = tap(in.uv - offset) + tap(in.uv + offset)
		+ tap(in.uv + vec2<f32>(offset.x, -offset.y))
		+ tap(in.uv + vec2<f32>(-offset.x, offset.y));
	let c = sum * 0.25;
	if !manual_srgb {
		return c;
	}
	let high = 1.055 * pow(c.rgb, vec3<f32>(1.0 / 2.4)) - 0.055;
	return vec4<f32>(select(high, c.rgb * 12.92, c.rgb <= vec3<f32>(0.0031308)), c.a);
}
"#;

/// The compiled resources shared by every scale target on one device.
pub struct ScalePipeline {
	pipeline: wgpu::RenderPipeline,
	layout: wgpu::BindGroupLayout,
	sampler: wgpu::Sampler,
	view_format: wgpu::TextureFormat,
}

impl ScalePipeline {
	pub fn new(device: &wgpu::Device) -> Self {
		let view_formats = view_formats(device);
		let view_format = view_formats.first().copied().unwrap_or(FORMAT);
		let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
			label: Some("moq-scene scale"),
			entries: &[
				wgpu::BindGroupLayoutEntry {
					binding: 0,
					visibility: wgpu::ShaderStages::FRAGMENT,
					ty: wgpu::BindingType::Texture {
						sample_type: wgpu::TextureSampleType::Float { filterable: true },
						view_dimension: wgpu::TextureViewDimension::D2,
						multisampled: false,
					},
					count: None,
				},
				wgpu::BindGroupLayoutEntry {
					binding: 1,
					visibility: wgpu::ShaderStages::FRAGMENT,
					ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
					count: None,
				},
			],
		});
		let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
			label: Some("moq-scene scale"),
			bind_group_layouts: &[Some(&layout)],
			immediate_size: 0,
		});
		let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
			label: Some("moq-scene scale"),
			source: wgpu::ShaderSource::Wgsl(SHADER.into()),
		});
		let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
			label: Some("moq-scene scale"),
			layout: Some(&pipeline_layout),
			vertex: wgpu::VertexState {
				module: &shader,
				entry_point: Some("vs_main"),
				compilation_options: Default::default(),
				buffers: &[],
			},
			primitive: Default::default(),
			depth_stencil: None,
			multisample: Default::default(),
			fragment: Some(wgpu::FragmentState {
				module: &shader,
				entry_point: Some("fs_main"),
				compilation_options: wgpu::PipelineCompilationOptions {
					constants: &[("manual_srgb", f64::from(view_formats.is_empty()))],
					..Default::default()
				},
				targets: &[Some(wgpu::ColorTargetState {
					format: view_format,
					blend: None,
					write_mask: wgpu::ColorWrites::ALL,
				})],
			}),
			multiview_mask: None,
			cache: None,
		});
		let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
			label: Some("moq-scene scale"),
			mag_filter: wgpu::FilterMode::Linear,
			min_filter: wgpu::FilterMode::Linear,
			..Default::default()
		});
		Self {
			pipeline,
			layout,
			sampler,
			view_format,
		}
	}
}

/// Averages program pixels in linear light and draws them at another size.
/// The sRGB views (or the shader on GL) decode before filtering and encode on
/// store, leaving [`FORMAT`] for [`moq_video::render::export`].
pub struct Scaler {
	queue: wgpu::Queue,
	device: wgpu::Device,
	pipeline: std::sync::Arc<ScalePipeline>,
	output: wgpu::Texture,
	view: wgpu::TextureView,
	last: Option<(wgpu::Texture, u64, [u32; 4])>,
	/// The source bind group is independent of the content revision.
	/// Revisions only invalidate the draw, so keep this GPU object while the
	/// source texture remains the same.
	bind: Option<(wgpu::Texture, wgpu::BindGroup)>,
	submissions: Option<SubmissionCounter>,
}

impl Scaler {
	/// Scale [`FORMAT`] textures to `size`.
	pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, size: Size) -> Result<Self, Error> {
		Self::with_pipeline_and_counter(
			device,
			queue,
			size,
			std::sync::Arc::new(ScalePipeline::new(device)),
			None,
		)
	}

	/// Construct a scaler using a pipeline compiled for this device.
	pub fn with_pipeline(
		device: &wgpu::Device,
		queue: &wgpu::Queue,
		size: Size,
		pipeline: std::sync::Arc<ScalePipeline>,
	) -> Result<Self, Error> {
		Self::with_pipeline_and_counter(device, queue, size, pipeline, None)
	}

	/// Construct a scaler that records each standalone submission in `counter`.
	pub fn with_pipeline_and_counter(
		device: &wgpu::Device,
		queue: &wgpu::Queue,
		size: Size,
		pipeline: std::sync::Arc<ScalePipeline>,
		submissions: Option<SubmissionCounter>,
	) -> Result<Self, Error> {
		let size = extent(device, size)?;
		let view_formats = view_formats(device);
		// What the exporter copies from: a texture it can sample and copy.
		let output = device.create_texture(&wgpu::TextureDescriptor {
			label: Some("moq-scene scaled"),
			size,
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format: FORMAT,
			usage: wgpu::TextureUsages::RENDER_ATTACHMENT
				| wgpu::TextureUsages::TEXTURE_BINDING
				| wgpu::TextureUsages::COPY_SRC,
			view_formats,
		});
		let view = scale_view(&output, pipeline.view_format);
		Ok(Self {
			queue: queue.clone(),
			device: device.clone(),
			pipeline,
			output,
			view,
			last: None,
			bind: None,
			submissions,
		})
	}

	/// Draw a frame from this device, reusing the output for an unchanged frame.
	pub fn scale(&mut self, source: FrameRef<'_>) -> &wgpu::Texture {
		let size = self.output.size();
		self.draw(source, [0, 0, size.width, size.height])
	}

	/// [`Self::scale`], but keeping `source`'s shape with black bars.
	pub fn fit(&mut self, source: FrameRef<'_>) -> &wgpu::Texture {
		let size = |texture: &wgpu::Texture| moq_video::Size::new(texture.width(), texture.height());
		self.draw(source, fitted(size(source.texture), size(&self.output)))
	}

	fn cached(&self, source: FrameRef<'_>, rect: [u32; 4]) -> bool {
		self.last.as_ref().is_some_and(|(cached, last, old_rect)| {
			cached == source.texture && *last == source.write && *old_rect == rect
		})
	}

	fn draw(&mut self, source: FrameRef<'_>, rect: [u32; 4]) -> &wgpu::Texture {
		if self.cached(source, rect) {
			return &self.output;
		}
		let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
			label: Some("moq-scene scale"),
		});
		self.record(&mut encoder, source, rect);
		self.queue.submit([encoder.finish()]);
		self.last = Some((source.texture.clone(), source.write, rect));
		if let Some(counter) = &self.submissions {
			counter.record();
		}
		&self.output
	}

	/// Record the scale pass into an existing encoder and return the output
	/// texture, drawing into `rect` of it (`[x, y, width, height]`) and black
	/// around that. This lets callers batch scaling with other GPU work.
	/// Submit `encoder` before recording another pass with this scaler.
	///
	/// The pass is skipped while the output holds the same frame in the same
	/// place from [`Self::scale`] or [`Self::fit`]. One recorded here is never
	/// reused, since `encoder` may be dropped without running it.
	///
	/// Fails, recording nothing, if `rect` is empty or leaves the output.
	pub fn encode_into(
		&mut self,
		encoder: &mut wgpu::CommandEncoder,
		source: FrameRef<'_>,
		rect: [u32; 4],
	) -> Result<&wgpu::Texture, Error> {
		let [x, y, width, height] = rect;
		let within =
			|at: u32, length: u32, side: u32| length > 0 && at.checked_add(length).is_some_and(|end| end <= side);
		let output = self.output.size();
		if !within(x, width, output.width) || !within(y, height, output.height) {
			return Err(Error::Invalid(format!(
				"{width}x{height} at {x},{y} is not within the {}x{} output",
				output.width, output.height
			)));
		}
		if !self.cached(source, rect) {
			self.record(encoder, source, rect);
		}
		Ok(&self.output)
	}

	/// Record the scale pass. What the output holds is unknown until the
	/// caller submits it.
	fn record(&mut self, encoder: &mut wgpu::CommandEncoder, source: FrameRef<'_>, rect: [u32; 4]) {
		self.last = None;
		let [x, y, width, height] = rect;
		if self.bind.as_ref().is_none_or(|(cached, _)| cached != source.texture) {
			let source_view = scale_view(source.texture, self.pipeline.view_format);
			let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
				label: Some("moq-scene scale"),
				layout: &self.pipeline.layout,
				entries: &[
					wgpu::BindGroupEntry {
						binding: 0,
						resource: wgpu::BindingResource::TextureView(&source_view),
					},
					wgpu::BindGroupEntry {
						binding: 1,
						resource: wgpu::BindingResource::Sampler(&self.pipeline.sampler),
					},
				],
			});
			self.bind = Some((source.texture.clone(), bind));
		}
		{
			let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
				label: Some("moq-scene scale"),
				color_attachments: &[Some(wgpu::RenderPassColorAttachment {
					view: &self.view,
					depth_slice: None,
					resolve_target: None,
					ops: wgpu::Operations {
						load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
						store: wgpu::StoreOp::Store,
					},
				})],
				depth_stencil_attachment: None,
				timestamp_writes: None,
				occlusion_query_set: None,
				multiview_mask: None,
			});
			pass.set_pipeline(&self.pipeline.pipeline);
			pass.set_bind_group(0, &self.bind.as_ref().expect("scale bind group was created").1, &[]);
			pass.set_viewport(x as f32, y as f32, width as f32, height as f32, 0.0, 1.0);
			pass.draw(0..3, 0..1);
		}
	}
}

/// Where a picture of size `source` sits in one of size `target`, as large as
/// it goes in its own shape, centered: `[x, y, width, height]`. Each bar is an
/// even number of pixels, so no pixel of chroma straddles its edge, and one
/// thinner than that, as an uneven scale rounds to, is filled instead.
fn fitted(source: moq_video::Size, target: moq_video::Size) -> [u32; 4] {
	// How thick each of the two bars is that `length` leaves of `limit`.
	let bar = |length: u64, limit: u32| (limit.saturating_sub(length.max(1) as u32) / 2) & !1;
	let [source_width, source_height] = [source.width, source.height].map(u64::from);
	let [width, height] = [target.width, target.height].map(u64::from);
	let (x, y) = match source_width * height >= width * source_height {
		true => (0, bar(width * source_height / source_width, target.height)),
		false => (bar(height * source_width / source_height, target.width), 0),
	};
	[x, y, target.width - 2 * x, target.height - 2 * y]
}

fn scale_view(texture: &wgpu::Texture, format: wgpu::TextureFormat) -> wgpu::TextureView {
	texture.create_view(&wgpu::TextureViewDescriptor {
		format: Some(format),
		..Default::default()
	})
}

#[cfg(test)]
mod test;
