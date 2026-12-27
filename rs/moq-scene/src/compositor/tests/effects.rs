use super::*;

const RADIUS: f32 = 3.0;

fn shadow(x: f32, y: f32, blur: f32, color: [u8; 4]) -> Filter {
	Filter::DropShadow {
		x,
		y,
		blur,
		color: Rgba(color),
	}
}

/// Scene "red" on program, `width` by `height`, showing `items`.
async fn showing(width: u32, height: u32, items: Vec<Item>) -> Studio {
	let mut collection = collection();
	collection.canvas = Canvas {
		width,
		height,
		framerate: 30,
	};
	collection
		.sources
		.insert("green".into(), Source::Color { color: Rgba(GREEN) });
	collection.scenes[0].items = items;
	collection.validate().unwrap();
	let mut studio = Studio::new(collection).await;
	studio.compositor.fit(&studio.collection).unwrap();
	studio
		.compositor
		.cut(&studio.collection, Some(studio.scene("red")))
		.unwrap();
	studio
}

/// An opacity after a shadow fades the two as one, so the shadow does not show
/// through the picture over it.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn a_shadow_fades_with_its_picture() {
	local(async {
		let square = Rect {
			x: 2.0,
			y: 2.0,
			width: 3.0,
			height: 3.0,
		};
		let faded = Item {
			filters: vec![shadow(2.0, 2.0, 0.0, RED), Filter::Opacity { amount: 0.5 }],
			..Item::new("blue", square)
		};
		let mut studio = showing(8, 8, vec![faded]).await;
		studio.render(Instant::now());
		let program = studio.program();
		let over = pixel(&program, 4, 4);
		assert!(near(over, [0, 0, 128, 255]), "the picture over its shadow: {over:?}");
		let alone = pixel(&program, 6, 6);
		assert!(near(alone, [128, 0, 0, 255]), "the shadow alone: {alone:?}");
		assert_eq!(pixel(&program, 1, 1), BLACK);
	})
	.await;
}

/// A soft shadow drawn straight onto the canvas is the Gaussian of its
/// picture's shape, and the picture is untouched over it.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn a_soft_shadow_matches_the_gaussian() {
	local(async {
		let square = Rect {
			x: 20.0,
			y: 16.0,
			width: 12.0,
			height: 10.0,
		};
		let item = Item {
			filters: vec![shadow(9.0, 7.0, RADIUS, [255, 255, 255, 255])],
			..Item::new("blue", square)
		};
		let mut studio = showing(64, 48, vec![item]).await;
		studio.render(Instant::now());
		let program = studio.program();
		let weight = |away: i32| (-((away * away) as f32) / (2.0 * RADIUS * RADIUS)).exp();
		let total: f32 = (-9..=9).map(weight).sum();
		// How much of the Gaussian around `at` falls from `start` to `end`.
		let share = |at: i32, start: i32, end: i32| {
			let inside = (-9..=9).filter(|away| (start..end).contains(&(at + away)));
			inside.map(weight).sum::<f32>() / total
		};
		for y in 0..48 {
			for x in 0..64 {
				let actual = texel(&program, 64, x as usize, y as usize);
				if (20..32).contains(&x) && (16..26).contains(&y) {
					assert_eq!(actual, BLUE, "({x}, {y})");
					continue;
				}
				let expected = 255.0 * share(x, 29, 41) * share(y, 23, 33);
				let off = (f32::from(actual[0]) - expected).abs();
				assert!(off <= 2.0, "({x}, {y}): {actual:?} vs {expected}");
			}
		}
	})
	.await;
}

/// The compositor must release a filtered item's raster after its last
/// target, and reuse the filtered picture while another target still needs it.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn targets_reuse_finished_rasters() {
	local(async {
		let mut collection = collection();
		let fill = Rect::fill(&collection.canvas);
		let blurred = || Item {
			filters: vec![Filter::Blur { radius: 1.0 }],
			..Item::new("red", fill)
		};
		collection.scenes = ["program", "preview", "nested", "output"]
			.map(|name| Scene {
				items: vec![blurred()],
				..Scene::new(name)
			})
			.into();
		collection
			.sources
			.insert("nested".into(), Source::Scene { scene: "nested".into() });
		collection.scenes[0].items.push(Item::new("nested", fill));
		collection.validate().unwrap();
		let mut studio = Studio::new(collection).await;
		studio.off_air_scene("program");
		studio.cut();
		studio.off_air_scene("preview");
		studio
			.compositor
			.set_outputs(BTreeMap::from([(studio.scene("output"), true)]));
		studio.render(Instant::now());
		// Each target runs the three passes of one blur, alternating
		// between the same two textures.
		assert_eq!(studio.compositor.effects.ran, (4 * (1 + 3), 0));
		assert_eq!(studio.compositor.effects.raster_count(), 2);

		// Now the top layer and the nested scene draw twice each. Each
		// still needs only one set of three blur passes.
		studio.collection.top.push(blurred());
		studio
			.compositor
			.set_outputs(BTreeMap::from([(studio.scene("nested"), true)]));
		studio.render(Instant::now());
		assert_eq!(studio.compositor.effects.ran, (4 + 4 * 3, 0));
	})
	.await;
}

/// A new picture below a static overlay should need just its own blur.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn live_blur_preserves_a_static_overlay() {
	local(async {
		let fill = Rect::fill(&collection().canvas);
		let items = ["red", "blue"].map(|name| Item {
			filters: vec![Filter::Blur { radius: 1.0 }],
			..Item::new(name, fill)
		});
		let mut studio = showing(8, 8, items.into()).await;
		studio.render(Instant::now());
		assert_eq!(studio.compositor.effects.ran, (1 + 2 * 3, 0));
		let first = studio.program();
		// Reopen just the lower source to deliver a fresh picture without
		// changing the compositor layout or the overlay's generation.
		let mut without = studio.collection.clone();
		without.sources.remove("red");
		for _ in 0..2 {
			assert!(studio.sources.sync(&without).is_empty());
			assert!(studio.sources.sync(&studio.collection).is_empty());
			studio.render(Instant::now());
			assert_eq!(studio.compositor.effects.ran, (1 + 3, 0));
			assert_eq!(studio.compositor.effects.raster_count(), 3);
			assert_eq!(studio.program(), first);
		}
	})
	.await;
}

/// Many layers drawn through the same few rasters look as each does alone: in
/// the program and off air, which share the top layer, in a scene nested in the
/// program, and in a thumbnail of a scene nothing else draws.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn layers_sharing_rasters_draw_as_each_does_alone() {
	local(async {
		const CELL: u32 = 48;
		let filters = [
			vec![Filter::Blur { radius: 2.0 }],
			vec![shadow(3.0, 3.0, 2.0, [255, 255, 255, 255])],
			vec![shadow(3.0, 3.0, 2.0, RED), Filter::Opacity { amount: 0.6 }],
			vec![Filter::Blur { radius: 1.0 }, shadow(4.0, 2.0, 1.0, GREEN)],
			vec![shadow(-3.0, 3.0, 5.0, BLUE), Filter::Blur { radius: 1.0 }],
		];
		// Each layer in a cell of its own, wide enough for all it draws.
		let mut layers = Vec::new();
		for index in 0..16u32 {
			let (column, row) = (index % 4, index / 4);
			let rect = Rect {
				x: (column * CELL) as f32 + 17.0,
				y: (row * CELL) as f32 + 17.0,
				width: 13.0,
				height: 14.0,
			};
			layers.push(Item {
				filters: filters[index as usize % filters.len()].clone(),
				..Item::new(["red", "green", "blue"][index as usize % 3], rect)
			});
		}
		let side = 4 * CELL;
		let mut studio = showing(side, side, Vec::new()).await;
		let [inner, staged, strip] = ["inner", "staged", "strip"].map(Scene::new);
		let thumbnail = Thumbnail::Scene(strip.id);
		studio
			.compositor
			.set_thumbnails([(thumbnail.clone(), Detail { side, rate: 30 })]);
		let first = studio.collection.scenes.len();
		studio.collection.scenes.extend([inner, staged, strip]);
		studio.off_air_scene("staged");
		studio
			.collection
			.sources
			.insert("inner".into(), Source::Scene { scene: "inner".into() });
		let fill = Rect::fill(&studio.collection.canvas);

		// The program, off air, and thumbnail, each drawing all the `visible`
		// layers: five in the top layer, five in the nested scene, and the
		// rest in the scene on program.
		let mut draw = |visible: &dyn Fn(usize) -> bool| {
			let shown = |range: std::ops::Range<usize>| -> Vec<Item> {
				let shown = |index: usize| Item {
					id: Id::fresh(),
					visible: visible(index),
					..layers[index].clone()
				};
				range.map(shown).collect()
			};
			let all = layers.len();
			let collection = &mut studio.collection;
			collection.top = shown(0..5);
			collection.scenes[0].items = shown(10..all);
			collection.scenes[0].items.push(Item::new("inner", fill));
			collection.scenes[first].items = shown(5..10);
			collection.scenes[first + 1].items = shown(5..all);
			collection.scenes[first + 2].items = shown(0..all);
			collection.validate().unwrap();
			studio.render(Instant::now());
			let program = studio.program();
			[
				studio.compositor.preview().unwrap(),
				studio.compositor.thumbnail(&thumbnail).unwrap(),
			]
			.map(wgpu::Texture::clone)
			.map(|texture| studio.read(&texture))
			.into_iter()
			.chain([program])
			.collect::<Vec<_>>()
		};
		let together = draw(&|_| true);
		for index in 0..layers.len() {
			let alone = draw(&|other| other == index);
			let (column, row) = (index as u32 % 4, index as u32 / 4);
			for (together, (alone, picture)) in
				together
					.iter()
					.zip(alone.iter().zip(["off air", "thumbnail", "program"]))
			{
				let mut drawn = false;
				for y in row * CELL..(row + 1) * CELL {
					for x in column * CELL..(column + 1) * CELL {
						let at = |rgba: &[u8]| texel(rgba, side as usize, x as usize, y as usize);
						assert_eq!(at(together), at(alone), "layer {index} {picture} at ({x}, {y})");
						drawn |= at(alone) != BLACK;
					}
				}
				assert!(drawn, "layer {index} shows in {picture}");
			}
		}
	})
	.await;
}

/// A thumbnail filters its layers at its own size, and still shows the scene
/// as the program does, scaled down. Each edge is on a whole texel of it, where
/// a layer drawn small is cut, filtered or not.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn a_thumbnail_filters_as_the_program_does() {
	local(async {
		let rect = |x, y, width, height| Rect { x, y, width, height };
		let items = vec![
			Item::new("red", rect(0.0, 0.0, 512.0, 128.0)),
			Item {
				filters: vec![Filter::Blur { radius: 24.0 }],
				..Item::new("green", rect(-40.0, 60.0, 260.0, 152.0))
			},
			Item {
				filters: vec![shadow(24.0, 16.0, 12.0, [255, 255, 255, 200])],
				..Item::new("blue", rect(280.0, 40.0, 160.0, 120.0))
			},
		];
		let mut studio = showing(512, 256, items).await;
		studio.render(Instant::now());
		let program = studio.program();

		let thumbnail = Thumbnail::Scene(studio.scene("red"));
		studio
			.compositor
			.cut(&studio.collection, Some(studio.scene("blue")))
			.unwrap();
		let detail = Detail { side: 128, rate: 30 };
		studio.compositor.set_thumbnails([(thumbnail.clone(), detail)]);
		studio.render(Instant::now());
		let texture = studio.compositor.thumbnail(&thumbnail).unwrap().clone();
		assert_eq!((texture.width(), texture.height()), (128, 64));
		let small = studio.read(&texture);
		for y in 0..64 {
			for x in 0..128 {
				let actual = texel(&small, 128, x, y);
				for (channel, actual) in actual.into_iter().enumerate() {
					let mut sum = 0;
					for (dx, dy) in (0..16).map(|at| (at % 4, at / 4)) {
						sum += u32::from(texel(&program, 512, x * 4 + dx, y * 4 + dy)[channel]);
					}
					let expected = (sum / 16) as u8;
					assert!(
						actual.abs_diff(expected) <= 4,
						"({x}, {y})[{channel}]: {actual} vs {expected}"
					);
				}
			}
		}
	})
	.await;
}
