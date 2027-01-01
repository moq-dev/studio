//! The pixel oracle in targets.rs exercises much longer histories. Here
//! check every pair of changes, with and without an intervening render,
//! observing the actual textures written, even on a no-op device.
use super::*;
use std::cell::RefCell;

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum Action {
	Visual,
	Audio,
	Resize,
	Cut,
	Fade,
	Stage,
	Thumbnail,
	Age(bool),
	Picture,
	Clear,
	Tick,
}

struct Targets(RefCell<Studio>);

fn render(studio: &mut Studio, now: Instant, changed: bool, cx: &mut klaw::ReplayCx) {
	let before = &studio.compositor;
	let generation = before.generation();
	let submitted = before.submission_count();
	let program = before.program_frame().revision();
	let preview = before.preview_revision();
	let thumb = Thumbnail::Scene(studio.scene("blue"));
	let thumbnail = before.thumbnail_revision(&thumb);
	let moving = before.transitioning();
	studio.render(now);
	let c = &studio.compositor;
	let written = &c.effects.written;
	let drew = !written.is_empty();
	cx.require(
		c.generation() == if drew { c.revision } else { generation },
		"generation follows writes",
	);
	cx.require(
		c.submission_count() == submitted + u64::from(drew),
		"one submit for all dirty targets",
	);
	let check = |target: &Target, previous: Option<u64>, required: bool| {
		let redrawn = written.contains(&target.texture);
		assert_eq!(Some(target.revision), if redrawn { Some(c.revision) } else { previous });
		assert!(!required || redrawn, "stale target");
		if redrawn {
			assert_ne!(Some(target.revision), previous, "redraw must advance the revision");
		}
	};
	check(&c.view.program.program, Some(program), changed || moving);
	cx.require(c.preview().is_some() == c.off_air().is_some(), "stage lifetime");
	if let Some(stage) = &c.view.preview {
		check(stage, preview, changed);
	}
	if let Some(shown) = c.thumbnails.get(&thumb) {
		check(shown.target.as_ref().unwrap(), thumbnail, changed);
	}
	cx.require(c.canvas() == studio.collection.canvas(), "fitted");
}

// Feed just one scene for longer than an idle raster lives. Only red
// has a blurred overlay. Depending on the preceding take and stage changes
// it can be on program, in preview, or absent while blue alone redraws.
fn age(s: &mut Studio, now: Instant, redraw_red: bool, cx: &mut klaw::ReplayCx) {
	let red = s.scene("red");
	let active = s.compositor.program_scene() == Some(red) || s.compositor.off_air() == Some(red);
	let initial = s.compositor.effects.rasters();
	let source = if redraw_red { "red" } else { "stage" };
	for tick in 0..=crate::effect::RASTER_IDLE_FRAMES {
		show(s, source, Size::new(2, 2), tick);
		s.render(now);
		let effects = &s.compositor.effects;
		cx.require(
			!effects.rasters().iter().any(|r| effects.written.contains(r)),
			"never recompute a static blur while drawing its target",
		);
	}
	let kept = s.compositor.effects.rasters();
	cx.require(
		kept.len() == usize::from(active && redraw_red),
		"only the sampled raster survives",
	);
	cx.require(kept.iter().all(|r| initial.contains(r)), "reuse the original texture");
}

impl klaw::History for Targets {
	type Event = Action;
	type Observation = ();
	fn events(&self, h: &[Action], _: &(), out: &mut Vec<Action>) {
		use Action::*;
		if matches!(h.last(), Some(Age(_))) {
			return;
		}
		if h.len() <= 1 || matches!(h, [Cut | Fade, Stage]) {
			out.extend([Age(true), Age(false)]);
		}
		if h.iter().filter(|a| **a != Tick).count() < 2 {
			out.extend([Visual, Audio, Resize, Cut, Fade, Stage, Thumbnail, Picture, Clear]);
		}
		if !h.contains(&Tick) {
			out.push(Tick);
		}
	}
	fn quiet(&self, _: &()) -> Result<(), &'static str> {
		Ok(())
	}
	fn replay(&self, h: &[Action], cx: &mut klaw::ReplayCx) -> Result<(), klaw::Disabled> {
		// Reuse only the device and pools. Fresh scene identities and fresh
		// pictures put every target back on the same known starting frame.
		let s = &mut *self.0.borrow_mut();
		s.sources.stop();
		s.collection = collection();
		let mut setup = s.collection.draft("static overlay and independent scene updates");
		for name in ["overlay", "stage"] {
			setup
				.set_source(name, Some(Source::Color { color: Rgba(GREEN) }))
				.unwrap();
		}
		setup
			.insert_item(&crate::Layer::scene("red"), 2, blurred("overlay"))
			.unwrap();
		setup
			.insert_item(
				&crate::Layer::scene("blue"),
				1,
				Item::new("stage", Rect::fill(&s.collection.canvas())),
			)
			.unwrap();
		s.collection.apply(&setup.finish().unwrap()).unwrap();
		assert!(s.sources.sync(&s.collection).is_empty());
		s.collection.put_source(
			"mic",
			Source::Broadcast {
				path: "mic".parse().unwrap(),
			},
		);
		let blue = s.scene("blue");
		let red = s.scene("red");
		s.compositor.fit(&s.collection).unwrap();
		s.compositor.invalidate();
		s.compositor.cut(&s.collection, Some(red)).unwrap();
		s.off_air_scene("blue");
		let thumb = Thumbnail::Scene(blue);
		s.compositor.set_thumbnails([(thumb.clone(), live())]);
		let mut now = Instant::now();
		s.render(now);
		let mut changed = false;
		let mut clean = true;
		for action in h.iter().chain([&Action::Tick]) {
			use Action::*;
			match action {
				Visual => {
					s.collection.edit_item(0, 0, |item| item.rect.x += 1.);
					s.compositor.retain(&s.collection);
					changed = true;
				}
				Audio => {
					let mut edit = s.collection.draft("mute");
					edit.set_audio("mic", Some(crate::Audio::default().with_muted(true)))
						.unwrap();
					s.collection.apply(&edit.finish().unwrap()).unwrap();
					s.compositor.retain(&s.collection);
				}
				Resize => {
					let mut edit = s.collection.draft("resize");
					edit.set_canvas(Canvas::new(s.collection.canvas().width() + 2, 8, 30).unwrap())
						.unwrap();
					s.collection.apply(&edit.finish().unwrap()).unwrap();
					s.compositor.fit(&s.collection).unwrap();
					changed = true;
				}
				Cut | Fade => {
					let next = if s.compositor.program_scene() == Some(red) {
						blue
					} else {
						red
					};
					s.compositor.set_off_air(&s.collection, Some(next)).unwrap();
					if *action == Cut {
						s.cut();
					} else {
						s.transition(fade(), now);
					}
					changed = true;
				}
				Stage => {
					let other = if s.compositor.program_scene() == Some(red) {
						blue
					} else {
						red
					};
					let stage = s.compositor.off_air().is_none().then_some(other);
					s.compositor.set_off_air(&s.collection, stage).unwrap();
				}
				Thumbnail => {
					let show = (!s.compositor.thumbnails.contains_key(&thumb)).then(|| (thumb.clone(), live()));
					s.compositor.set_thumbnails(show);
				}
				Picture | Clear => {
					// Blue is visible in both scenes and in the thumbnail.
					if *action == Picture {
						show(s, "blue", Size::new(2, 2), 128);
					} else {
						clear(s.sources.get("blue").unwrap());
					}
					changed = true;
				}
				Age(redraw_red) => {
					now = now.saturating_add(fade().duration());
					render(s, now, changed, cx);
					age(s, now, *redraw_red, cx);
					break;
				}
				Tick => {
					now = now.saturating_add(Duration::from_millis(500));
					let before = s.compositor.submission_count();
					render(s, now, changed, cx);
					if clean {
						cx.require(
							before == s.compositor.submission_count(),
							"clean and audio edits submit nothing",
						);
					}
					changed = false;
					clean = !s.compositor.transitioning();
					continue;
				}
			}
			clean &= *action == Audio;
		}
		Ok(())
	}
}

#[tokio::test]
async fn target_histories() {
	local(async {
		let mut s = Studio::noop(collection()).await;
		s.compositor = Compositor::with_submission_counter(
			&s.device,
			&s.queue,
			s.collection.canvas(),
			Some(SubmissionCounter::default()),
		)
		.unwrap();
		klaw::history(Targets(RefCell::new(s)))
			.max_depth(3)
			.audit()
			.check()
			.unwrap();
	})
	.await;
}
