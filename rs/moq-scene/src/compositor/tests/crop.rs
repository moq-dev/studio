use super::*;

/// Draw one still through the same source and item paths as a live show.
async fn picture(mut collection: Collection, image: &image::RgbaImage) -> Studio {
	let dir = tempfile::tempdir().unwrap();
	image.save(dir.path().join("picture.png")).unwrap();
	collection.sources.insert(
		"picture".into(),
		Source::Image {
			path: "picture.png".into(),
		},
	);
	collection.scenes[0].items = vec![Item::new("picture", Rect::fill(&collection.canvas))];
	collection.validate().unwrap();
	let mut studio = Studio::with_files(collection, dir).await;
	studio.compositor.set_off_air(Some(studio.collection.scenes[0].id));
	studio
		.compositor
		.cut(&studio.collection, Some(studio.collection.scenes[0].id))
		.unwrap();
	studio
}

async fn black_half() -> Studio {
	let halves = image::RgbaImage::from_fn(8, 4, |x, _| image::Rgba(if x < 4 { [255; 4] } else { BLACK }));
	let mut studio = picture(collection(), &halves).await;
	studio.collection.scenes[0].items[0].crop.left = 0.5;
	studio
}

/// The retained 4x4 half at 1x and 2x.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn white_never_leaks_into_the_black_half() {
	local(async {
		let mut studio = black_half().await;
		for side in [4.0, 8.0] {
			let item = &mut studio.collection.scenes[0].items[0];
			item.rect.width = side;
			item.rect.height = side;
			studio.render(Instant::now());
			for (i, &pixel) in studio.program().as_chunks::<4>().0.iter().enumerate() {
				assert_eq!(pixel, BLACK, "side {side}, pixel {i}");
			}
		}
	})
	.await;
}

#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn blur_does_not_spread_white_across_the_crop() {
	local(async {
		let mut studio = black_half().await;
		studio.collection.scenes[0].items[0]
			.filters
			.push(Filter::Blur { radius: 1.0 });
		studio.render(Instant::now());
		for (i, &pixel) in studio.program().as_chunks::<4>().0.iter().enumerate() {
			assert_eq!(pixel, BLACK, "pixel {i}");
		}
	})
	.await;
}

/// An upscaled crop with contrasting neighbors on all four edges and corners.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn a_shadowed_crop_excludes_the_surrounding_frame() {
	local(async {
		let frame = image::RgbaImage::from_fn(8, 4, |x, y| {
			image::Rgba(if (2..6).contains(&x) && (1..3).contains(&y) {
				BLUE
			} else {
				RED
			})
		});
		let mut studio = picture(collection(), &frame).await;
		let item = &mut studio.collection.scenes[0].items[0];
		item.crop = Crop {
			left: 0.25,
			top: 0.25,
			right: 0.25,
			bottom: 0.25,
		};
		item.filters.push(Filter::DropShadow {
			x: 1.0,
			y: 1.0,
			blur: 1.0,
			color: Rgba(GREEN),
		});
		studio.render(Instant::now());
		for (i, &pixel) in studio.program().as_chunks::<4>().0.iter().enumerate() {
			assert_eq!(pixel, BLUE, "pixel {i}");
		}
	})
	.await;
}

#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn a_subtexel_crop_samples_its_midpoint_only_on_the_narrow_axis() {
	local(async {
		let stripe = image::RgbaImage::from_fn(8, 8, |x, y| {
			image::Rgba(if x != 4 {
				RED
			} else if y < 4 {
				BLUE
			} else {
				GREEN
			})
		});
		let mut studio = picture(collection(), &stripe).await;
		// Keep half a texel centered on column four.
		studio.collection.scenes[0].items[0].crop = Crop {
			left: 4.25 / 8.0,
			right: 3.25 / 8.0,
			..Crop::default()
		};
		studio.render(Instant::now());
		for (i, &pixel) in studio.program().as_chunks::<4>().0.iter().enumerate() {
			assert_eq!(pixel, if i < 32 { BLUE } else { GREEN }, "pixel {i}");
		}
	})
	.await;
}

#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn portrait_trims_both_sides_and_landscape_keeps_the_whole_picture() {
	local(async {
		let mut collection = collection();
		collection.canvas.height = 4;
		let image = image::RgbaImage::from_fn(8, 4, |x, _| image::Rgba(if (3..5).contains(&x) { BLUE } else { RED }));
		let mut studio = picture(collection, &image).await;
		let mut draft = studio.collection.draft("Portrait");
		draft.set_portrait(true).unwrap();
		studio.collection.apply(&draft.finish().unwrap()).unwrap();
		studio.compositor.fit(&studio.collection).unwrap();
		studio.render(Instant::now());
		assert_eq!(studio.program(), *image.as_raw(), "uncropped landscape");
		let portrait = studio.compositor.portrait().unwrap().0.clone();
		for (i, &pixel) in studio.read(&portrait).as_chunks::<4>().0.iter().enumerate() {
			assert_eq!(pixel, BLUE, "portrait pixel {i}");
		}
	})
	.await;
}
