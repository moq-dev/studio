//! Scale a texture down on the GPU, for the program's smaller rendition.

use crate::compositor::FORMAT;

// GLES (including WebGL) lacks DownlevelFlags::VIEW_FORMATS. A Device exposes
// its backend, while only the Adapter exposes the downlevel flags.
pub(crate) fn view_formats(device: &wgpu::Device) -> &'static [wgpu::TextureFormat] {
	match device.adapter_info().backend {
		wgpu::Backend::Gl => &[],
		_ => &[wgpu::TextureFormat::Rgba8UnormSrgb],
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

/// Averages program pixels in linear light. The sRGB views (or the shader
/// on GL) decode before filtering and encode on store, leaving [`FORMAT`]
/// for [`moq_video::render::export`].
pub struct Scaler {
	queue: wgpu::Queue,
	device: wgpu::Device,
	pipeline: wgpu::RenderPipeline,
	layout: wgpu::BindGroupLayout,
	sampler: wgpu::Sampler,
	output: wgpu::Texture,
	view: wgpu::TextureView,
	view_format: wgpu::TextureFormat,
}

impl Scaler {
	/// Scale [`FORMAT`] textures to `size`.
	pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, size: moq_video::Size) -> Self {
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
		// What the exporter copies from: a texture it can sample and copy.
		let output = device.create_texture(&wgpu::TextureDescriptor {
			label: Some("moq-scene scaled"),
			size: wgpu::Extent3d {
				width: size.width,
				height: size.height,
				depth_or_array_layers: 1,
			},
			mip_level_count: 1,
			sample_count: 1,
			dimension: wgpu::TextureDimension::D2,
			format: FORMAT,
			usage: wgpu::TextureUsages::RENDER_ATTACHMENT
				| wgpu::TextureUsages::TEXTURE_BINDING
				| wgpu::TextureUsages::COPY_SRC,
			view_formats,
		});
		let view = scale_view(&output, view_format);
		Self {
			queue: queue.clone(),
			device: device.clone(),
			pipeline,
			layout,
			sampler,
			output,
			view,
			view_format,
		}
	}

	/// Draw `source` into the smaller texture and return it after submission.
	/// Like [`crate::Compositor::program`], `source` must be a [`FORMAT`] texture
	/// created with `TEXTURE_BINDING`. Include `Rgba8UnormSrgb` in `view_formats`
	/// except on GL, where the list must be empty.
	///
	/// Bound per call rather than once, since the compositor replaces its
	/// program texture when the canvas changes size.
	pub fn scale(&self, source: &wgpu::Texture) -> &wgpu::Texture {
		let source = scale_view(source, self.view_format);
		let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
			label: Some("moq-scene scale"),
			layout: &self.layout,
			entries: &[
				wgpu::BindGroupEntry {
					binding: 0,
					resource: wgpu::BindingResource::TextureView(&source),
				},
				wgpu::BindGroupEntry {
					binding: 1,
					resource: wgpu::BindingResource::Sampler(&self.sampler),
				},
			],
		});
		let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
			label: Some("moq-scene scale"),
		});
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
			pass.set_pipeline(&self.pipeline);
			pass.set_bind_group(0, &bind, &[]);
			pass.draw(0..3, 0..1);
		}
		self.queue.submit([encoder.finish()]);
		&self.output
	}
}

fn scale_view(texture: &wgpu::Texture, format: wgpu::TextureFormat) -> wgpu::TextureView {
	texture.create_view(&wgpu::TextureViewDescriptor {
		format: Some(format),
		..Default::default()
	})
}

#[cfg(test)]
mod test;
