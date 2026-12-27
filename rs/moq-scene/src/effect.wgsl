// Every draw the compositor makes: a quad sampling one picture, through a list
// of per-pixel filters, a blur, or a drop shadow. Colors are gamma-encoded
// sRGB, as CSS filters see them. Every picture and every raster between passes
// holds premultiplied alpha, so neither scaling nor a blur mixes in a
// transparent pixel's color.

const OPS: u32 = 8u;

// Kinds of `Op`.
const MATRIX: u32 = 0u;
const CHROMA_KEY: u32 = 1u;
const SHAPE: u32 = 2u;

// Rec. 709 luma.
const LUMA: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);

// One per-pixel filter.
struct Op {
	kind: vec4<u32>,
	// MATRIX: unused. CHROMA_KEY: key Cb, key Cr, similarity, smoothness.
	// SHAPE: each corner's radius over the shorter side, clockwise from the
	// top-left.
	params: vec4<f32>,
	// MATRIX: applied to straight RGBA.
	// SHAPE: the item's width, height, and border in canvas pixels in column 0.
	matrix: mat4x4<f32>,
	// MATRIX: added after. CHROMA_KEY: spill in x.
	// SHAPE: the border's straight color.
	offset: vec4<f32>,
}

struct Draw {
	// The quad: top-left and bottom-right, in clip space.
	rect: vec4<f32>,
	// The input's texture coordinates at the quad's corners.
	input: vec4<f32>,
	// Where the input has a picture, in texture coordinates; zero outside.
	valid: vec4<f32>,
	// The item's own coordinates at the quad's corners, 0 to 1 over the item.
	item: vec4<f32>,
	// The aux texture's coordinates at the quad's corners.
	aux: vec4<f32>,
	// Ops in x.
	mode: vec4<u32>,
	// A blur's step between taps in xy, its standard deviation in z, and its
	// taps each side in w, all in texels.
	blur: vec4<f32>,
	// A shadow's straight color.
	color: vec4<f32>,
	ops: array<Op, OPS>,
}

@group(0) @binding(0) var<uniform> draw: Draw;
@group(1) @binding(0) var input: texture_2d<f32>;
@group(1) @binding(1) var bilinear: sampler;
// A drop shadow's blurred shape.
@group(2) @binding(0) var aux: texture_2d<f32>;

struct Varyings {
	@builtin(position) position: vec4<f32>,
	@location(0) input: vec2<f32>,
	@location(1) item: vec2<f32>,
	@location(2) aux: vec2<f32>,
}

// A four-vertex triangle strip covering the quad.
@vertex fn vs_main(@builtin(vertex_index) index: u32) -> Varyings {
	let corner = vec2<f32>(f32(index & 1u), f32((index >> 1u) & 1u));
	var out: Varyings;
	out.position = vec4<f32>(mix(draw.rect.xy, draw.rect.zw, corner), 0.0, 1.0);
	out.input = mix(draw.input.xy, draw.input.zw, corner);
	out.item = mix(draw.item.xy, draw.item.zw, corner);
	out.aux = mix(draw.aux.xy, draw.aux.zw, corner);
	return out;
}

fn within(uv: vec2<f32>, low: vec2<f32>, high: vec2<f32>) -> bool {
	return all(uv >= low) && all(uv <= high);
}

// The input at `uv`, premultiplied, and transparent outside its picture, as
// CSS's edge mode none.
fn fetch(uv: vec2<f32>) -> vec4<f32> {
	if !within(uv, draw.valid.xy, draw.valid.zw) {
		return vec4<f32>(0.0);
	}
	// Keep the bilinear footprint inside the crop. Where less than a texel
	// remains on an axis, sample its midpoint instead of reversing the bounds.
	let half = 0.5 / vec2<f32>(textureDimensions(input));
	let mid = (draw.valid.xy + draw.valid.zw) * 0.5;
	let low = min(draw.valid.xy + half, mid);
	let high = max(draw.valid.zw - half, mid);
	return textureSampleLevel(input, bilinear, clamp(uv, low, high), 0.0);
}

// The input at `uv`, with straight alpha.
fn straight(uv: vec2<f32>) -> vec4<f32> {
	let color = fetch(uv);
	if color.a <= 0.0 {
		return vec4<f32>(0.0);
	}
	return vec4<f32>(color.rgb / color.a, color.a);
}

fn chroma_key(color: vec4<f32>, op: Op) -> vec4<f32> {
	let chroma = vec2<f32>(
		dot(color.rgb, vec3<f32>(-0.1146, -0.3854, 0.5)),
		dot(color.rgb, vec3<f32>(0.5, -0.4542, -0.0458)),
	);
	let past = distance(chroma, op.params.xy) - op.params.z;
	let alpha = pow(clamp(past / max(op.params.w, 1e-4), 0.0, 1.0), 1.5);
	let kept = pow(clamp(past / max(op.offset.x, 1e-4), 0.0, 1.0), 1.5);
	let gray = vec3<f32>(dot(color.rgb, LUMA));
	return vec4<f32>(mix(gray, color.rgb, kept), color.a * alpha);
}

// `color` at `item` cut to the shape's outline, with its border over it.
fn shape(color: vec4<f32>, item: vec2<f32>, op: Op) -> vec4<f32> {
	let size = op.matrix[0].xy;
	let border = op.matrix[0].z;
	let at = item * size;
	// A canvas pixel's footprint on the target, so the edge is a texel soft
	// at any size it is drawn, a thumbnail's included.
	let soft = max(length(fwidth(at)) * 0.7071, 1e-3);
	let half = size * 0.5;
	let p = at - half;
	let radii = op.params * min(size.x, size.y);
	let top = select(radii.x, radii.y, p.x >= 0.0);
	let bottom = select(radii.w, radii.z, p.x >= 0.0);
	let radius = select(bottom, top, p.y < 0.0);
	// The signed distance to the rounded outline: negative inside.
	let q = abs(p) - half + vec2<f32>(radius);
	let distance = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
	var out = color;
	if border > 0.0 {
		let edge = clamp(0.5 + (distance + border) / soft, 0.0, 1.0) * op.offset.a;
		let alpha = edge + out.a * (1.0 - edge);
		let rgb = (op.offset.rgb * edge + out.rgb * out.a * (1.0 - edge)) / max(alpha, 1e-4);
		out = vec4<f32>(rgb, alpha);
	}
	return vec4<f32>(out.rgb, out.a * clamp(0.5 - distance / soft, 0.0, 1.0));
}

// Run the draw's ops, in order, on a straight-alpha color.
fn apply(start: vec4<f32>, item: vec2<f32>) -> vec4<f32> {
	var color = start;
	for (var index = 0u; index < draw.mode.x; index++) {
		let op = draw.ops[index];
		switch op.kind.x {
			case MATRIX: {
				color = clamp(op.matrix * color + op.offset, vec4<f32>(0.0), vec4<f32>(1.0));
			}
			case CHROMA_KEY: {
				color = chroma_key(color, op);
			}
			case SHAPE: {
				color = shape(color, item, op);
			}
			default: {}
		}
	}
	return color;
}

// The input through the ops, premultiplied: drawn over a canvas or into a raster.
@fragment fn fs_effect(in: Varyings) -> @location(0) vec4<f32> {
	let color = apply(straight(in.input), in.item);
	return vec4<f32>(color.rgb * color.a, color.a);
}

// One direction of a separable Gaussian blur of a premultiplied raster. With
// no taps, one bilinear sample: a 2x2 average when halving a raster.
@fragment fn fs_blur(in: Varyings) -> @location(0) vec4<f32> {
	let sigma = draw.blur.z;
	let taps = i32(draw.blur.w);
	var sum = vec4<f32>(0.0);
	var total = 0.0;
	for (var tap = -taps; tap <= taps; tap++) {
		let weight = exp(-f32(tap * tap) / (2.0 * sigma * sigma));
		sum += weight * fetch(in.input + f32(tap) * draw.blur.xy);
		total += weight;
	}
	return sum / total;
}

// The premultiplied input over its shadow: the blurred shape in `aux`, filled
// with the shadow's color.
@fragment fn fs_shadow(in: Varyings) -> @location(0) vec4<f32> {
	let picture = fetch(in.input);
	var shape = 0.0;
	if within(in.aux, vec2<f32>(0.0), vec2<f32>(1.0)) {
		shape = textureSampleLevel(aux, bilinear, in.aux, 0.0).a;
	}
	let shadow = vec4<f32>(draw.color.rgb, 1.0) * draw.color.a * shape;
	return picture + shadow * (1.0 - picture.a);
}
