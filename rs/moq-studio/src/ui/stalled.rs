//! A camera or broadcast that stopped sending pictures. Mark its row,
//! picture and scene pads, and offer to open it again from the row.

use egui::{Rect, Sense, Stroke, Vec2, pos2, vec2};

use super::*;

/// What a lost picture's popover says and offers, by its kind.
struct Advice {
	title: &'static str,
	/// What may have happened, and what viewers see.
	cause: String,
	/// What the streamer must do where the studio cannot, and where.
	hint: Option<String>,
	/// Label for reopening the camera or resubscribing to the broadcast.
	action: &'static str,
}

/// What to say when `source`, called `name`, stopped sending pictures.
fn advice(name: &str, source: &Source) -> Option<Advice> {
	let advice = match source {
		Source::Camera { .. } => Advice {
			title: "This camera stopped sending pictures.",
			cause: format!(
				"`{name}` may have been unplugged, or another app may have taken it. Viewers see its last picture, frozen."
			),
			hint: Some("If it stays frozen, check its cable, and quit any other app using the camera.".into()),
			action: "Open it again",
		},
		Source::Broadcast { path } => Advice {
			title: "This broadcast stopped sending pictures.",
			cause: format!(
				"`{name}`'s sender may have stopped, or lost its connection to the relay. Viewers see its last picture, frozen."
			),
			hint: Some(format!(
				"If it stays frozen, whoever sends `{path}` should check that it is still live and its connection keeps up."
			)),
			action: "Subscribe again",
		},
		Source::Layer { path, .. } => Advice {
			title: "This layer stopped sending pictures.",
			cause: format!(
				"`{name}` comes from the broadcast `{path}`, whose sender may have stopped or lost its connection. Viewers see its last picture, frozen."
			),
			hint: None,
			action: "Subscribe again",
		},
		_ => return None,
	};
	Some(advice)
}

/// What the layer's row says under its name.
pub(super) fn words(since: Duration) -> String {
	format!("No new picture for {:.0} s", since.as_secs_f64())
}

/// Count stalled layers beside the health dot.
pub(super) fn counted(count: usize) -> Option<String> {
	match count {
		0 => None,
		1 => Some("1 layer stalled".into()),
		n => Some(format!("{n} layers stalled")),
	}
}

/// Check both formats, nested scenes and masks for a stalled picture.
pub(super) fn draws(collection: &Collection, scene: &str, stalled: impl Fn(&str) -> bool) -> bool {
	let formats = moq_scene::Format::ALL.into_iter();
	let mut drawn = formats.flat_map(|format| collection.drawn([Layer::scene(scene)], format));
	drawn.any(|item| {
		let masks = collection.filters(item).filter_map(|filter| match filter {
			Filter::Mask { source, .. } => Some(source.as_str()),
			_ => None,
		});
		std::iter::once(item.source.as_str()).chain(masks).any(&stalled)
	})
}

/// The amber badge in `rect`: a warning sign on amber.
pub(super) fn badge(ui: &Ui, rect: Rect) {
	let painter = ui.painter();
	painter.circle_filled(rect.center(), rect.width() / 2.0, kit::CUE);
	Icon::Warning.paint(ui, rect, rect.width() * 0.6, kit::ON_CUE);
}

/// Show the badge and its popover. Return whether to reopen the source.
pub(super) fn badge_button(ui: &mut Ui, rect: Rect, id: egui::Id, name: &str, source: &Source) -> bool {
	let response = ui.interact(rect, id, Sense::click());
	let label = format!("What happened to {name}");
	response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label));
	badge(ui, rect);
	let Some(advice) = advice(name, source) else {
		return false;
	};
	kit::popover(&response)
		.width(300.0)
		.show(|ui| popover(ui, &advice))
		.is_some_and(|response| response.inner)
}

fn popover(ui: &mut Ui, advice: &Advice) -> bool {
	ui.add_space(6.0);
	ui.horizontal_top(|ui| {
		ui.add(Icon::Warning.image(18.0, kit::CUE));
		ui.vertical(|ui| {
			ui.add(
				egui::Label::new(
					egui::RichText::new(advice.title)
						.font(kit::ui_strong(14.0))
						.color(kit::TEXT),
				)
				.wrap(),
			);
			ui.add(egui::Label::new(egui::RichText::new(&advice.cause).color(kit::DIM)).wrap());
		});
	});
	ui.add_space(8.0);
	let wide = vec2(ui.available_width(), 30.0);
	let button = egui::Button::new(egui::RichText::new(advice.action).color(kit::BG)).fill(kit::TEXT);
	let reopen = ui.add(button.min_size(wide)).clicked();
	if let Some(hint) = &advice.hint {
		ui.add_space(4.0);
		ui.add(egui::Label::new(egui::RichText::new(hint).font(kit::ui(11.0)).color(kit::DIM)).wrap());
	}
	reopen
}

/// Mark a stalled picture with an amber dashed outline and a pill.
pub(super) fn on_picture(ui: &Ui, at: Rect, name: &str) {
	// Nothing spills onto what is beside it, such as a narrow multiview tile's
	// neighbors.
	let painter = ui.painter().with_clip_rect(at.intersect(ui.clip_rect()));
	super::dashed(&painter, at.shrink(1.5), Stroke::new(2.0, kit::CUE));

	let what = "no new picture";
	// Its name goes first where the pill would not fit, then the pill.
	let pill = |text: String| {
		let galley = painter.layout_no_wrap(text.to_uppercase(), kit::display(13.0), kit::ON_CUE);
		let size = galley.size() + vec2(44.0, 14.0);
		(size.x <= at.width() - 8.0 && size.y <= at.height() - 8.0).then_some((galley, size))
	};
	let Some((galley, size)) = pill(format!("{name} · {what}")).or_else(|| pill(what.to_string())) else {
		return;
	};
	let pill = Rect::from_center_size(at.center(), size);
	painter.rect_filled(pill, size.y / 2.0, kit::CUE);
	let icon = Rect::from_center_size(pos2(pill.left() + 18.0, pill.center().y), Vec2::splat(18.0));
	painter.circle_filled(icon.center(), 9.0, kit::ON_CUE);
	Icon::Warning.paint(ui, icon, 11.0, kit::CUE);
	painter.galley(
		pos2(icon.right() + 6.0, pill.center().y - galley.size().y / 2.0),
		galley,
		kit::ON_CUE,
	);
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Each kind whose picture can stall offers to open or subscribe again.
	#[test]
	fn every_stalling_kind_has_advice() {
		let kinds = [
			Source::Camera { id: None },
			Source::Broadcast { path: "guest".into() },
			Source::Layer {
				clock: "guest".into(),
				path: "remote/cam".into(),
				instance: None,
				offset: 0,
				priority: 0,
			},
		];
		for source in kinds {
			let advice = advice("cam", &source).expect("advice");
			assert!(advice.cause.contains("`cam`"), "{source:?}");
			assert!(advice.cause.contains("frozen"), "{source:?}");
			let action = match source {
				Source::Camera { .. } => "Open it again",
				_ => "Subscribe again",
			};
			assert_eq!(advice.action, action, "{source:?}");
		}
		let broadcast = advice("cam", &Source::Broadcast { path: "guest".into() }).unwrap();
		assert!(broadcast.hint.unwrap().contains("`guest`"));
		// A window that stands still is not stalled.
		assert!(advice("game", &Source::PickedWindow).is_none());
	}

	#[test]
	fn rows_say_how_long() {
		assert_eq!(words(Duration::from_secs(3)), "No new picture for 3 s");
	}

	/// A scene pad is marked for a lost picture it draws, nested in a scene
	/// it shows, but not for one it hides.
	#[test]
	fn a_pad_marks_what_it_draws() {
		let fill = moq_scene::Rect::fill(&Canvas::default());
		let mut collection = Collection::new();
		collection.sources.insert("cam".into(), Source::Camera { id: None });
		collection
			.sources
			.insert("inner".into(), Source::Scene { scene: "Inner".into() });
		let mut inner = Scene::new("Inner");
		inner.items.push(Item::new("cam", fill));
		collection.scenes.push(inner);
		let mut hidden = Scene::new("Hidden");
		hidden.items.push(Item {
			visible: false,
			..Item::new("cam", fill)
		});
		collection.scenes.push(hidden);
		collection.scenes[0].items.push(Item::new("inner", fill));
		// A color cut to the camera's shape reads the camera's picture.
		collection.sources.insert(
			"red".into(),
			Source::Color {
				color: moq_scene::Rgba([255, 0, 0, 255]),
			},
		);
		let mut masked = Scene::new("Masked");
		masked.items.push(Item {
			filters: vec![Filter::Mask {
				source: "cam".into(),
				mode: MaskMode::default(),
			}],
			..Item::new("red", fill)
		});
		collection.scenes.push(masked);
		let outer = collection.scenes[0].name.clone();
		collection.validate().unwrap();
		let stalled = |name: &str| name == "cam";
		assert!(draws(&collection, "Inner", stalled));
		assert!(draws(&collection, &outer, stalled), "through the scene it nests");
		assert!(!draws(&collection, "Hidden", stalled), "not what it hides");
		assert!(draws(&collection, "Masked", stalled), "through the mask it reads");
	}

	/// The health dot names what the layers lost, and counts them.
	#[test]
	fn the_dot_counts_layers_without_a_picture() {
		assert_eq!(counted(0), None);
		assert_eq!(counted(1).as_deref(), Some("1 layer stalled"));
		assert_eq!(counted(2).as_deref(), Some("2 layers stalled"));
	}
}
