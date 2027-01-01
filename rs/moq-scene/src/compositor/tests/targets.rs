//! When each target is drawn again, and what stays cached while it is not.

use moq_video::{I420, Size, Surface};

use super::*;
use crate::Shape;
use crate::source::test::{clear, show_frame};

/// Deliver a new gray picture of `luma` to the source called `name`.
fn show(studio: &Studio, name: &str, size: Size, luma: u8) {
	let pixels = (size.width * size.height) as usize;
	let chroma = (size.width.div_ceil(2) * size.height.div_ceil(2)) as usize;
	let mut data = vec![luma; pixels];
	data.resize(pixels + 2 * chroma, 128);
	let frame = moq_video::Frame::new(moq_net::Timestamp::ZERO, Surface::I420(I420::new(size, data).unwrap()));
	show_frame(studio.sources.get(name).unwrap(), frame);
}

fn blurred(source: &str) -> Item {
	Item {
		filters: vec![Filter::blur(1.0).unwrap()],
		..Item::new(source, Rect::fill(&collection().canvas()))
	}
}

/// A detail redrawn on every render.
fn live() -> Detail {
	Detail {
		rate: collection().canvas().framerate_value(),
		..Detail::default()
	}
}

/// A static blurred overlay over live video is blurred once, however long
/// another target is drawn after it in the same frames, and however many of
/// those hold a static overlay of their own.
#[tokio::test]
async fn static_overlays_stay_cached_across_targets() {
	local(async {
		for (staged, passes) in [(vec![], 0), (vec![blurred("blue")], 3)] {
			let fill = Rect::fill(&collection().canvas());
			let mut collection = collection();
			collection.put_source("live", Source::Color { color: Rgba(GREEN) });
			let mut draft = collection.draft("Overlay live video");
			draft.replace_items(0, vec![Item::new("live", fill), blurred("blue")]);
			draft.replace_items(1, [vec![Item::new("live", fill)], staged].concat());
			collection.apply(&draft.finish().unwrap()).unwrap();
			let mut studio = Studio::noop(collection).await;
			studio.off_air_scene("red");
			studio.cut();
			studio.off_air_scene("blue");

			studio.render(Instant::now());
			assert_eq!(studio.compositor.effects.ran.0, 2 + 3 + passes, "each blurred once");
			let rasters = studio.compositor.effects.rasters();
			for tick in 0..90 {
				show(&studio, "live", Size::new(2, 2), tick);
				studio.render(Instant::now());
				assert_eq!(studio.compositor.effects.ran.0, 2, "only the targets on tick {tick}");
			}
			// Scratch the blurs no longer need may go, but nothing is made anew.
			let kept = studio.compositor.effects.rasters();
			assert!(!kept.is_empty() && kept.iter().all(|raster| rasters.contains(raster)));
			studio.compositor.cut(&studio.collection, None).unwrap();
			for _ in 0..crate::effect::RASTER_IDLE_FRAMES {
				studio.render(Instant::now());
			}
			assert!(studio.compositor.effects.rasters().is_empty(), "unused rasters retire");
		}
	})
	.await;
}

/// A source that cleared shows nothing at all: no picture, no size, no
/// thumbnail, and no border around where it was.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn a_cleared_source_shows_nothing() {
	local(async {
		let mut collection = collection();
		let bordered = Item {
			shape: Shape::new([0.0; 4], 2.0, Rgba(RED)).unwrap(),
			..Item::new("blue", Rect::fill(&collection.canvas()))
		};
		let mut draft = collection.draft("Border it");
		draft.replace_items(0, vec![bordered]);
		collection.apply(&draft.finish().unwrap()).unwrap();
		let mut studio = Studio::new(collection).await;
		studio.off_air_scene("red");
		studio.cut();
		let thumbnail = Thumbnail::Source("blue".into());
		studio.compositor.set_thumbnails([(thumbnail.clone(), live())]);
		studio.render(Instant::now());
		assert_eq!(pixel(&studio.program(), 0, 0), RED);
		assert_eq!(pixel(&studio.program(), 4, 4), BLUE);
		assert!(studio.compositor.thumbnail(&thumbnail).is_some());

		let feed = studio.sources.get("blue").unwrap();
		show(&studio, "blue", Size::new(2, 2), 200);
		assert_eq!(feed.picture_size(), Some((2, 2)));
		clear(feed);
		assert_eq!(feed.picture_size(), None);
		for _ in 0..2 {
			studio.render(Instant::now());
			assert_eq!(studio.compositor.picture_size("blue"), None);
			assert!(studio.compositor.thumbnail(&thumbnail).is_none());
			assert!(studio.program().chunks(4).all(|pixel| pixel == BLACK));
		}
	})
	.await;
}

/// A source on program that clears between its thumbnail's redraws loses the
/// thumbnail on the render that takes the clear.
#[tokio::test]
async fn a_cleared_source_drops_its_thumbnail_before_it_is_due() {
	local(async {
		let mut studio = Studio::noop(collection()).await;
		studio.off_air_scene("blue");
		studio.cut();
		let thumbnail = Thumbnail::Source("blue".into());
		studio
			.compositor
			.set_thumbnails([(thumbnail.clone(), Detail::default())]);
		studio.render(Instant::now());
		assert!(studio.compositor.thumbnail(&thumbnail).is_some());
		clear(studio.sources.get("blue").unwrap());
		studio.render(Instant::now());
		assert!(
			!studio.compositor.thumbnails[&thumbnail].due,
			"a render that skips the thumbnail"
		);
		assert!(studio.compositor.thumbnail(&thumbnail).is_none());
	})
	.await;
}

/// An item prepared for the program does not outlive its picture while only a
/// thumbnail still shows its scene, which would pin the producer's storage.
#[tokio::test]
async fn a_superseded_picture_is_released() {
	local(async {
		for cleared in [false, true] {
			let mut studio = Studio::noop(collection()).await;
			studio.off_air_scene("blue");
			studio.cut();
			let thumbnail = Thumbnail::Scene(studio.scene("blue"));
			studio.compositor.set_thumbnails([(thumbnail, live())]);
			studio.render(Instant::now());
			let item = studio.collection.scenes()[1].items[0].id();
			assert!(studio.compositor.prepared.contains_key(&item));
			studio.compositor.cut(&studio.collection, None).unwrap();
			studio.render(Instant::now());
			assert!(studio.compositor.prepared.contains_key(&item), "still its picture");
			if cleared {
				clear(studio.sources.get("blue").unwrap());
			} else {
				show(&studio, "blue", Size::new(2, 2), 9);
			}
			studio.render(Instant::now());
			assert!(!studio.compositor.prepared.contains_key(&item), "cleared: {cleared}");
		}
	})
	.await;
}

/// A thumbnail is never larger than the GPU allows, though a canvas shaped to
/// a picture with an odd side is a pixel longer than it.
#[tokio::test]
async fn a_thumbnail_fits_the_texture_limit() {
	local(async {
		let limit = 2049;
		let gpu = wgpu::Device::noop(&wgpu::DeviceDescriptor {
			required_limits: wgpu::Limits {
				max_texture_dimension_2d: limit,
				..Default::default()
			},
			..Default::default()
		});
		let dir = tempfile::tempdir().unwrap();
		image::RgbaImage::new(limit, 1)
			.save(dir.path().join("wide.png"))
			.unwrap();
		image::RgbaImage::new(limit + 1, 1)
			.save(dir.path().join("wider.png"))
			.unwrap();
		let mut collection = collection();
		let mut draft = collection.draft("Add images");
		for name in ["wide", "wider"] {
			let path = format!("{name}.png").parse().unwrap();
			draft.set_source(name, Some(Source::Image { path })).unwrap();
		}
		collection.apply(&draft.finish().unwrap()).unwrap();
		let mut studio = Studio::on(gpu, collection, dir).await;
		let [wide, wider] = ["wide", "wider"].map(|name| Thumbnail::Source(name.into()));
		let detail = Detail {
			side: u32::MAX,
			..live()
		};
		studio
			.compositor
			.set_thumbnails([wide.clone(), wider.clone()].map(|thumbnail| (thumbnail, detail)));
		studio.render(Instant::now());
		assert_eq!(studio.compositor.thumbnail(&wide).unwrap().width(), limit);
		assert!(studio.compositor.thumbnail(&wider).is_none(), "no picture fits");
		assert!(studio.compositor.error("wider").is_some());
	})
	.await;
}

/// A render with nothing to draw submits nothing.
#[tokio::test]
async fn a_clean_render_submits_nothing() {
	local(async {
		let mut studio = Studio::noop(collection()).await;
		let counter = SubmissionCounter::default();
		studio.compositor = Compositor::with_submission_counter(
			&studio.device,
			&studio.queue,
			studio.collection.canvas(),
			Some(counter.clone()),
		)
		.unwrap();
		studio.off_air_scene("red");
		studio.cut();
		studio.render(Instant::now());
		let generation = studio.compositor.generation();
		assert_eq!(counter.get(), 1);
		for _ in 0..3 {
			studio.render(Instant::now());
		}
		assert_eq!(counter.get(), 1, "clean renders submit nothing");
		assert_eq!(studio.compositor.generation(), generation);
		show(&studio, "red", Size::new(2, 2), 9);
		studio.render(Instant::now());
		assert_eq!(counter.get(), 2);
		assert!(studio.compositor.generation() > generation);
	})
	.await;
}

/// A scene only a thumbnail reaches keeps its texture, drawn once, between the
/// renders the thumbnail is due on, and lets it go with the thumbnail.
#[tokio::test]
async fn a_nested_scene_survives_between_thumbnails() {
	local(async {
		let mut studio = Studio::noop(nesting(vec![blurred("red scene")])).await;
		studio.off_air_scene("blue");
		studio.cut();
		let scene = Thumbnail::Scene(studio.scene("scene"));
		let source = Thumbnail::Source("blue scene".into());
		studio
			.compositor
			.set_thumbnails([scene, source].map(|thumbnail| (thumbnail, Detail::default())));
		let nested = |studio: &Studio| -> Vec<wgpu::Texture> {
			let scenes = ["red", "blue"].map(|name| studio.scene(name));
			let nested = &studio.compositor.view.nested;
			scenes.iter().map(|scene| nested[scene].texture.clone()).collect()
		};
		studio.render(Instant::now());
		let first = nested(&studio);
		let period = (studio.collection.canvas().framerate_value() / Detail::default().rate) as u8;
		for tick in 0..3 * period {
			// Only the program shows this, so every other target stays clean.
			studio.compositor.view.program.program.dirty = true;
			studio.render(Instant::now());
			assert_eq!(nested(&studio), first, "tick {tick}");
			assert_eq!(studio.compositor.effects.ran.0, 1, "the program alone on tick {tick}");
		}
		studio.compositor.set_thumbnails([]);
		studio.render(Instant::now());
		assert!(studio.compositor.view.nested.is_empty());
	})
	.await;
}

/// A transition redraws the program each render, and the thumbnail sampling
/// it, but not one of a scene it leaves alone.
#[tokio::test]
async fn a_transition_leaves_other_thumbnails_clean() {
	local(async {
		let mut studio = Studio::noop(nesting(vec![blurred("red")])).await;
		studio.off_air_scene("red");
		studio.cut();
		let program = Thumbnail::Scene(studio.scene("blue"));
		let other = Thumbnail::Scene(studio.scene("scene"));
		studio
			.compositor
			.set_thumbnails([&program, &other].map(|thumbnail| (thumbnail.clone(), live())));
		studio.off_air_scene("blue");
		let start = Instant::now();
		studio.transition(fade(), start);
		studio.render(start);
		let revisions = |studio: &Studio| [&program, &other].map(|shown| studio.compositor.thumbnail_revision(shown));
		let mut last = revisions(&studio);
		for step in 1..=5 {
			studio.render(start.saturating_add(Duration::from_millis(step * 250)));
			let next = revisions(&studio);
			if step <= 4 {
				assert!(next[0] > last[0], "the program moved at step {step}");
			} else {
				assert_eq!(next[0], last[0], "the program landed");
			}
			assert_eq!(next[1], last[1], "nothing it shows moved at step {step}");
			last = next;
		}
	})
	.await;
}

/// Whatever changed, and however many renders skipped it since, what is shown
/// is what drawing everything again shows.
#[tokio::test]
#[ignore = "needs a Vulkan device; run by just render-sw"]
async fn a_partial_redraw_matches_a_whole_one() {
	local(async {
		let mut studio = Studio::new(nesting(vec![blurred("red scene"), Item::new("blue", CORNER)])).await;
		let scenes = ["red", "blue", "scene"];
		let all = scenes
			.map(|name| Thumbnail::Scene(studio.scene(name)))
			.into_iter()
			.chain(["red", "blue", "red scene", "blue scene"].map(|name| Thumbnail::Source(name.into())))
			.collect::<Vec<_>>();
		let detail = Detail { side: 8, rate: 5 };
		studio
			.compositor
			.set_thumbnails(all.iter().map(|shown| (shown.clone(), detail)));
		let shown = |studio: &mut Studio| {
			let compositor = &studio.compositor;
			let mut textures = vec![Some(compositor.program_frame().texture().clone())];
			textures.push(compositor.preview().cloned());
			textures.extend(all.iter().map(|shown| compositor.thumbnail(shown).cloned()));
			textures
				.into_iter()
				.map(|texture| texture.map(|texture| studio.read(&texture)))
				.collect::<Vec<_>>()
		};

		// SplitMix64, so a failure replays.
		let mut state = 655u64;
		let mut random = |below: u64| {
			state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
			let mut z = state;
			z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
			z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
			(z ^ (z >> 31)) % below
		};
		let mut now = Instant::now();
		let mut looks = HashSet::new();
		for step in 0..300 {
			let scene = scenes[random(3) as usize];
			let source = ["red", "blue"][random(2) as usize];
			let action = random(9);
			match action {
				0 | 1 => show(&studio, source, Size::new(2, 2), random(256) as u8),
				2 => clear(studio.sources.get(source).unwrap()),
				3 => studio.off_air_scene(scene),
				4 => studio.cut(),
				5 => studio.transition(fade(), now),
				6 => studio.compositor.end_transition(),
				7 => {
					let index = random(3) as usize;
					studio
						.collection
						.edit_item(index, 0, |item| item.visible = !item.visible);
				}
				_ => studio.compositor.set_off_air(&studio.collection, None).unwrap(),
			}
			for _ in 0..random(3) {
				now = now.saturating_add(Duration::from_millis(random(400)));
				studio.render(now);
			}
			// Every thumbnail is due, but only what changed is dirty.
			for thumb in studio.compositor.thumbnails.values_mut() {
				thumb.drawn = false;
			}
			studio.render(now);
			let partial = shown(&mut studio);
			studio.compositor.invalidate();
			for thumb in studio.compositor.thumbnails.values_mut() {
				thumb.drawn = false;
			}
			studio.render(now);
			assert!(partial == shown(&mut studio), "step {step}, action {action}");
			looks.insert(partial);
		}
		assert!(looks.len() > 50, "only {} distinct frames", looks.len());
	})
	.await;
}

mod model;
