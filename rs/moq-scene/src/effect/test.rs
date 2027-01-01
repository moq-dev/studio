//! What the passes are, checked on wgpu's no-op device, which draws nothing.
//! `compositor::tests` checks what they draw.

use super::*;

const HD: Canvas = Canvas {
	width: 1920,
	height: 1080,
	framerate: 30,
};

const INK: Rgba = Rgba([0, 0, 0, 128]);

fn blur(radius: f32) -> Filter {
	Filter::raw(crate::FilterKind::Blur { radius })
}

fn shadow(blur: f32) -> Filter {
	Filter::raw(crate::FilterKind::DropShadow {
		x: 8.0,
		y: 8.0,
		blur,
		color: INK,
	})
}

fn opacity(amount: f32) -> Filter {
	Filter::raw(crate::FilterKind::Opacity { amount })
}

/// Where a layer is, and its filters.
type Layer = (Rect, Vec<Filter>);

/// A target's canvas, its size in texels, and the layers it shows.
type Target = (Canvas, (u32, u32), Vec<Layer>);

/// A raster pass's texels and format.
type Drawn = ((u32, u32), wgpu::TextureFormat);

struct Bench {
	device: wgpu::Device,
	effects: Effects,
	/// The outline every layer is cut to.
	shape: Shape,
	crop: Crop,
}

impl Bench {
	fn new() -> Self {
		let (device, queue) = wgpu::Device::noop(&Default::default());
		let effects = Effects::new(&device, &queue);
		Self {
			device,
			effects,
			shape: Shape::default(),
			crop: Crop::default(),
		}
	}

	fn picture(&self, size: (u32, u32)) -> Picture {
		self.effects
			.picture(&self.device.create_texture(&wgpu::TextureDescriptor {
				label: None,
				size: wgpu::Extent3d {
					width: size.0,
					height: size.1,
					depth_or_array_layers: 1,
				},
				mip_level_count: 1,
				sample_count: 1,
				dimension: wgpu::TextureDimension::D2,
				format: FORMAT,
				usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
				view_formats: &[],
			}))
	}

	/// Draw each target, and return the raster passes that took.
	fn render(&mut self, targets: &[Target]) -> Vec<Drawn> {
		let source = self.picture((640, 360));
		let mut frame = self.effects.frame();
		for (canvas, size, layers) in targets {
			frame.target(&self.picture(*size), *canvas, wgpu::Color::BLACK);
			for (rect, filters) in layers {
				let item = Item {
					picture: &source,
					rect: *rect,
					crop: self.crop,
					filters: filters.iter().collect(),
					shape: self.shape,
				};
				if let Some(prepared) = self.effects.prepare(&mut frame, item) {
					for area in [prepared.item, prepared.bounds] {
						assert!([area.x0, area.y0, area.x1, area.y1].into_iter().all(f64::is_finite));
					}
					let shadow = prepared.shadow.as_ref().map(|shadow| &shadow.shape);
					for input in shadow.into_iter().chain([&prepared.input]) {
						let area = input.area;
						assert!(area.width().is_finite() && area.height().is_finite(), "{area:?}");
						assert!(input.uv.into_iter().all(f32::is_finite));
					}
					self.effects.draw(&mut frame, &prepared);
				}
			}
		}
		for pass in frame.done.iter().chain(&frame.rasters).chain(&frame.target) {
			for draw in &pass.draws {
				let uniform = &draw.uniform;
				for values in [
					uniform.rect,
					uniform.input,
					uniform.valid,
					uniform.item,
					uniform.blur,
					uniform.color,
				] {
					assert!(values.into_iter().all(f32::is_finite), "{uniform:?}");
				}
				assert!(
					uniform
						.conversion
						.iter()
						.chain(uniform.taps.as_flattened())
						.all(|x| x.is_finite())
				);
				for op in &draw.ops {
					assert!(
						op.matrix
							.as_flattened()
							.iter()
							.chain(&op.params)
							.chain(&op.offset)
							.all(|value| value.is_finite()),
						"{op:?}"
					);
				}
			}
		}
		let targets: Vec<_> = frame.target.iter().map(|pass| &pass.view).collect();
		assert_eq!(targets.len(), 1, "the last target is drawn last");
		let passes = frame.done.iter().chain(&frame.rasters);
		let drawn = passes
			.filter(|pass| pass.clear == wgpu::Color::TRANSPARENT)
			.map(|pass| (pass.size, pass.format))
			.collect();
		self.effects.submit(frame);
		drawn
	}

	/// The bytes every pooled raster takes.
	fn bytes(&self) -> u64 {
		let sizes = self.effects.pool.iter().map(|raster| {
			let texel = raster.format.block_copy_size(None).unwrap();
			u64::from(raster.picture.size.0) * u64::from(raster.picture.size.1) * u64::from(texel)
		});
		sizes.sum()
	}
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
	Rect { x, y, width, height }
}

/// A thumbnail's rasters get the thumbnail's texels, not the canvas's: never
/// more than it has where the effect stays on the canvas, and never more than
/// twice as many each way however far one reaches past it.
#[test]
fn a_thumbnail_rasters_at_its_own_size() {
	let uhd = Canvas {
		width: 3840,
		height: 2160,
		framerate: 60,
	};
	let thumb = (256, 144);
	let inside = rect(400.0, 300.0, 3000.0, 1500.0);
	let filters = vec![blur(12.0), shadow(20.0), opacity(0.5)];
	let mut bench = Bench::new();
	let drawn = bench.render(&[(uhd, thumb, vec![(inside, filters.clone())])]);
	assert!(!drawn.is_empty());
	for ((width, height), _) in &drawn {
		assert!(*width <= thumb.0 && *height <= thumb.1, "{width}x{height}");
	}
	let small = bench.bytes();

	for radius in [1.0, 60.0, 900.0, 1e6, f32::MAX] {
		let drawn = bench.render(&[(uhd, thumb, vec![(Rect::fill(&uhd), vec![blur(radius), shadow(radius)])])]);
		assert!(drawn.iter().any(|(_, format)| *format == RASTER));
		assert!(drawn.iter().any(|(_, format)| *format == SHAPE));
		for ((width, height), _) in &drawn {
			assert!(
				*width <= 2 * thumb.0 && *height <= 2 * thumb.1,
				"{width}x{height} at {radius}"
			);
		}
	}

	let mut bench = Bench::new();
	bench.render(&[(uhd, (uhd.width(), uhd.height()), vec![(inside, filters)])]);
	let whole = bench.bytes();
	assert!(small * 50 < whole, "{small} bytes against {whole} at full size");
}

/// Each layer keeps the one raster its target reads and gives back the rest
/// for the next layer, and a target drawn gives back those too.
#[test]
fn layers_share_the_rasters_between_their_passes() {
	const LAYERS: usize = 12;
	let layers = |filters: Vec<Filter>| -> Vec<Layer> {
		let at = |index: usize| (rect(20.0 * index as f32 + 100.0, 200.0, 640.0, 360.0), filters.clone());
		(0..LAYERS).map(at).collect()
	};
	let size = (HD.width(), HD.height());
	// The passes each layer takes, and the most rasters they need between them.
	for (filters, passes, between) in [
		(vec![blur(3.0)], 3, 1),
		(vec![shadow(3.0)], 3, 1),
		// Its shape's two and its picture's.
		(vec![shadow(3.0), opacity(0.5)], 4, 2),
		(vec![blur(3.0), shadow(3.0), opacity(0.5)], 7, 4),
	] {
		let mut bench = Bench::new();
		let drawn = bench.render(&[(HD, size, layers(filters.clone()))]);
		assert_eq!(drawn.len(), LAYERS * passes, "{filters:?}");
		let peak = bench.effects.pool.len();
		assert!(peak <= LAYERS + between, "{peak} rasters for {filters:?}");

		// As many targets need no more than one.
		let targets: Vec<_> = layers(filters.clone())
			.into_iter()
			.map(|layer| (HD, size, vec![layer]))
			.collect();
		let mut bench = Bench::new();
		bench.render(&targets);
		let peak = bench.effects.pool.len();
		assert!(peak <= 1 + between, "{peak} rasters over targets for {filters:?}");
	}
}

/// The pool draws over neither raster a cached item reads, and the item is
/// gone once the pool retires them.
#[test]
fn a_cached_draw_keeps_both_rasters() {
	for format in [RASTER, SHAPE] {
		let mut bench = Bench::new();
		let picture = bench.picture((640, 360));
		let mut frame = bench.effects.frame();
		frame.target(&bench.picture((HD.width(), HD.height())), HD, wgpu::Color::BLACK);
		let filters = [blur(1.0), shadow(0.0)];
		let item = Item {
			picture: &picture,
			rect: Rect::fill(&HD),
			crop: Crop::default(),
			filters: filters.iter().collect(),
			shape: Shape::default(),
		};
		let prepared = bench.effects.prepare(&mut frame, item).unwrap();
		let input = if format == RASTER {
			&prepared.input
		} else {
			&prepared.shadow.as_ref().unwrap().shape
		};
		let (size, view) = (input.picture.size(), input.picture.view.clone());
		let cached = Cached::new(prepared);
		bench.effects.submit(frame);
		let peak = bench.effects.pool.len();
		let busy: Vec<_> = (0..=peak).map(|_| bench.effects.acquire(format, size)).collect();
		assert!(
			busy.iter().all(|(picture, _)| picture.view != view),
			"{format:?} was drawn over"
		);
		assert!(cached.get().is_some());
		drop(busy);
		for _ in 0..RASTER_IDLE_FRAMES {
			assert!(!bench.effects.pool.is_empty());
			bench.render(&[(HD, (HD.width(), HD.height()), vec![])]);
		}
		assert!(!cached.valid() && cached.get().is_none());
		assert!(bench.effects.pool.is_empty());
	}
}

/// Every coordinate a valid rectangle, outline, or shadow can have draws with
/// finite uniforms, which [`Bench::render`] checks.
#[test]
fn extreme_coordinates_stay_finite() {
	let edges = [-f32::MAX, -1e30, -8.0, 0.0, 1e30, f32::MAX];
	let sides = [f32::MIN_POSITIVE, 1e-45, 64.0, 1e30, f32::MAX];
	let offsets = [-f32::MAX, 0.0, f32::MAX];
	let outline = Shape::new([0.5; 4], f32::MAX, INK).unwrap();
	let mut filters = vec![vec![], vec![blur(4.0), opacity(0.5)]];
	for x in offsets {
		for y in offsets {
			for blur in [0.0, f32::MAX] {
				let shadow = Filter::drop_shadow(x, y, blur, INK).unwrap();
				filters.push(vec![shadow.clone()]);
				filters.push(vec![shadow.clone(), opacity(0.5), shadow]);
			}
		}
	}
	let mut bench = Bench::new();
	let mut drawn = 0;
	for x in edges {
		for y in edges {
			for width in sides {
				for height in sides {
					let rect = Rect::new(x, y, width, height).unwrap();
					let layers = filters.iter().map(|filters| (rect, filters.clone())).collect();
					bench.shape = Shape::default();
					let target = (HD, (HD.width(), HD.height()), layers);
					drawn += bench.render(std::slice::from_ref(&target)).len();
					bench.shape = outline;
					bench.render(&[target]);
				}
			}
		}
	}
	assert!(drawn > 0, "some of them show");
}

/// The next render draws into the last one's rasters, a texel larger or not,
/// and the render after one that needs none drops them.
#[test]
fn a_resized_layer_keeps_its_rasters() {
	let mut bench = Bench::new();
	let mut render = |width: f32| {
		let layer = (rect(100.0, 100.0, width, 400.0), vec![shadow(2.0)]);
		bench.render(&[(HD, (HD.width(), HD.height()), vec![layer])]);
		let mut leases: Vec<_> = bench
			.effects
			.pool
			.iter()
			.map(|raster| Arc::as_ptr(&raster.lease))
			.collect();
		leases.sort();
		leases
	};
	let first = render(600.0);
	assert!(!first.is_empty());
	for step in 1..20 {
		assert_eq!(render(600.0 + step as f32), first, "{step} wider");
	}
	for _ in 0..=super::RASTER_IDLE_FRAMES {
		bench.render(&[(HD, (HD.width(), HD.height()), vec![])]);
	}
	assert!(bench.effects.pool.is_empty());
}

/// A shadow blurs alpha alone. As the last filter that changes anything, it is
/// drawn onto the target with no raster holding color; a filter after it draws
/// one, of the picture over its shadow.
#[test]
fn a_shadow_rasters_only_alpha() {
	let layer = rect(100.0, 100.0, 640.0, 360.0);
	let formats = |filters: Vec<Filter>| -> Vec<_> {
		let mut bench = Bench::new();
		let drawn = bench.render(&[(HD, (HD.width(), HD.height()), vec![(layer, filters)])]);
		drawn.into_iter().map(|(_, format)| format).collect()
	};
	assert_eq!(formats(vec![shadow(0.0)]), [SHAPE]);
	let invisible = Filter::raw(crate::FilterKind::DropShadow {
		x: 5.0,
		y: 5.0,
		blur: f32::MAX,
		color: Rgba([255, 0, 0, 0]),
	});
	assert!(formats(vec![invisible.clone()]).is_empty());
	assert_eq!(formats(vec![shadow(3.0), invisible]), [SHAPE; 3]);
	assert_eq!(formats(vec![shadow(3.0)]), [SHAPE; 3]);
	assert_eq!(formats(vec![shadow(3.0), opacity(1.0), blur(0.0)]), [SHAPE; 3]);
	assert_eq!(formats(vec![opacity(0.5), shadow(3.0)]), [SHAPE; 3]);
	assert_eq!(formats(vec![shadow(3.0), opacity(0.5)]), [SHAPE, SHAPE, SHAPE, RASTER]);
}

/// What `effect.wgsl` does with a matrix.
fn run(op: &Op, color: [f32; 4]) -> [f32; 4] {
	std::array::from_fn(|row| {
		let sum: f32 = (0..4).map(|at| op.matrix[at][row] * color[at]).sum();
		(sum + op.offset[row]).clamp(0.0, 1.0)
	})
}

/// Folding color filters draws what running them one by one does, clamping
/// between them where that matters.
#[test]
fn folded_filters_match_running_each() {
	let mut filters = Vec::new();
	for amount in [0.0, 0.3, 1.0] {
		filters.extend([
			Filter::raw(crate::FilterKind::Opacity { amount }),
			Filter::raw(crate::FilterKind::Grayscale { amount }),
			Filter::raw(crate::FilterKind::Sepia { amount }),
			Filter::raw(crate::FilterKind::Invert { amount }),
		]);
	}
	for amount in [0.4, 1.7] {
		filters.extend([
			Filter::raw(crate::FilterKind::Brightness { amount }),
			Filter::raw(crate::FilterKind::Contrast { amount }),
			Filter::raw(crate::FilterKind::Saturate { amount }),
		]);
	}
	filters.push(Filter::raw(crate::FilterKind::HueRotate { degrees: 70.0 }));
	let ops: Vec<Op> = filters.iter().map(|filter| Op::of(filter).unwrap()).collect();
	let levels = [0.0, 0.35, 1.0];
	let colors: Vec<[f32; 4]> = (0..81)
		.map(|index| [27, 9, 3, 1].map(|place| levels[index / place % 3]))
		.collect();
	let mut folded = 0;
	for a in 0..ops.len() {
		for b in 0..ops.len() {
			for c in 0..ops.len() {
				let mut segment = Segment::default();
				for op in [ops[a], ops[b], ops[c]] {
					assert!(segment.push(op));
				}
				folded += 3 - segment.ops.len();
				for color in &colors {
					let each = [a, b, c].iter().fold(*color, |color, at| run(&ops[*at], color));
					let once = segment.ops.iter().fold(*color, |color, op| run(op, color));
					let near = each.iter().zip(once).all(|(each, once)| (each - once).abs() < 1e-4);
					assert!(
						near,
						"{:?} {:?} {:?} of {color:?}: {once:?} vs {each:?}",
						filters[a], filters[b], filters[c]
					);
				}
			}
		}
	}
	assert!(folded > 0);
}

/// Filters whose output cannot leave 0 to 1 fold into the next, and those that
/// can are kept apart from it: sepia brightens white past 1.
#[test]
fn only_filters_that_never_clamp_fold() {
	let count = |filters: &[Filter]| {
		let mut segment = Segment::default();
		for filter in filters {
			assert!(segment.push(Op::of(filter).unwrap()));
		}
		segment.ops.len()
	};
	let half = opacity(0.5);
	let gray = Filter::raw(crate::FilterKind::Grayscale { amount: 1.0 });
	let invert = Filter::raw(crate::FilterKind::Invert { amount: 1.0 });
	assert_eq!(count(&[half.clone(), gray, invert, half.clone()]), 1);
	for clamps in [
		Filter::raw(crate::FilterKind::Brightness { amount: 1.5 }),
		Filter::raw(crate::FilterKind::Contrast { amount: 1.5 }),
		Filter::raw(crate::FilterKind::Saturate { amount: 1.5 }),
		Filter::raw(crate::FilterKind::HueRotate { degrees: 90.0 }),
		Filter::raw(crate::FilterKind::Sepia { amount: 1.0 }),
	] {
		assert_eq!(count(&[clamps.clone(), half.clone()]), 2, "{clamps:?} first");
		assert_eq!(count(&[half.clone(), clamps.clone()]), 1, "{clamps:?} last");
	}
}

/// Undoing the bilinear pairing gives back the Gaussian's own weights.
#[test]
fn a_kernel_weighs_each_texel_as_the_gaussian_does() {
	for step in 1..=400 {
		let sigma = step as f32 / 100.0;
		let kernel = Kernel::gaussian(sigma);
		let mut weights = [0.0f32; 2 * TAPS + 2];
		weights[0] = kernel.center;
		for tap in &kernel.taps[..kernel.count] {
			let (near, far) = (tap[0].floor(), tap[0].fract());
			weights[near as usize] += tap[1] * (1.0 - far);
			weights[near as usize + 1] += tap[1] * far;
		}
		let last = reach(sigma) as i32;
		let gaussian = |away: i32| (-((away * away) as f32) / (2.0 * sigma * sigma)).exp();
		let total: f32 = (-last..=last).map(gaussian).sum();
		for (away, weight) in weights.iter().enumerate() {
			let expected = match away as i32 <= last {
				true => gaussian(away as i32) / total,
				false => 0.0,
			};
			assert!(
				(weight - expected).abs() < 1e-6,
				"{away} at {sigma}: {weight} vs {expected}"
			);
		}
	}
}

mod property {
	use super::*;
	use proptest::prelude::*;

	fn distance() -> impl Strategy<Value = f32> {
		prop_oneof![5 => 0.0f32..4096., 1 => any::<f32>().prop_map(f32::abs)]
	}

	fn filter() -> impl Strategy<Value = Filter> {
		let unit = 0f32..=1.;
		prop_oneof![
			3 => distance().prop_map(blur),
			3 => (any::<f32>(), any::<f32>(), distance()).prop_map(|(x, y, r)| Filter::drop_shadow(x, y, r, INK).unwrap()),
			1 => unit.clone().prop_map(opacity),
			1 => distance().prop_map(|v| Filter::brightness(v).unwrap()),
			1 => distance().prop_map(|v| Filter::contrast(v).unwrap()),
			1 => distance().prop_map(|v| Filter::saturate(v).unwrap()),
			1 => any::<f32>().prop_map(|v| Filter::hue_rotate(v).unwrap()),
			1 => unit.clone().prop_map(|v| Filter::grayscale(v).unwrap()),
			1 => unit.clone().prop_map(|v| Filter::sepia(v).unwrap()),
			1 => unit.clone().prop_map(|v| Filter::invert(v).unwrap()),
			1 => (unit.clone(), unit.clone(), unit).prop_map(|(s,m,p)| Filter::chroma_key(INK,s,m,p).unwrap()),
		]
	}

	#[test]
	fn bounded_passes() {
		let bench = std::cell::RefCell::new(Bench::new());
		proptest!(ProptestConfig::with_cases(128), |(
			w in 1u32..=4096, h in 1u32..=4096,
			size in (1u32..=2048, 1u32..=2048), headroom in 0u32..=2048,
			x in -2048f32..2048., y in -2048f32..2048., width in distance(), height in distance(),
			crop in prop::array::uniform4(0f32..0.499),
			corners in prop::array::uniform4(0f32..=0.5), border in distance(),
			filters in prop::collection::vec(filter(), 0..=6)
		)| {
			let mut bench = bench.borrow_mut();
			bench.effects.limit = size.0.max(size.1) + headroom;
			bench.shape = Shape::new(corners, border, INK).unwrap();
			let [l, t, r, b] = crop;
			bench.crop = Crop::new(l, t, r, b).unwrap();
			let canvas = Canvas::new(w * 2, h * 2, 30).unwrap();
			let layer = Rect::new(x, y, width, height).unwrap();
			let drawn = bench.render(&[(canvas, size, vec![(layer, filters)])]);
			for ((w, h), _) in drawn {
				for (n, side) in [(w, size.0), (h, size.1)] {
					prop_assert!((1..=(side * 2).min(bench.effects.limit)).contains(&n));
				}
			}
		});
	}
}

#[test]
fn rounding_cannot_grow_a_capped_raster() {
	let mut bench = Bench::new();
	let mut frame = bench.effects.frame();
	frame.target(
		&bench.picture((3, 3)),
		Canvas::new(6, 6, 30).unwrap(),
		wgpu::Color::BLACK,
	);
	// 187 * (6 / 187) rounds to 6.000000000000001.
	let area = Area::of(rect(0., 0., 374., 6.));
	assert_eq!(bench.effects.region(&frame, &area).unwrap().size, (6, 1));
	bench.effects.limit = 5;
	assert_eq!(bench.effects.region(&frame, &area).unwrap().size, (5, 1));
}
