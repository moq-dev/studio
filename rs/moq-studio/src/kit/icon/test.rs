use super::Icon;

#[test]
fn changing_scale_reuses_the_texture_and_selects_a_new_sprite() {
	let ctx = egui::Context::default();
	let mut atlas = None;
	for (scale, points, pixels) in [
		(1.0, 10.0, 10.0),
		(1.5, 13.0, 20.0),
		(2.0, 18.0, 36.0),
		(3.0, 36.0, 108.0),
		(4.0, 36.0, 108.0),
	] {
		ctx.set_pixels_per_point(scale);
		let mut output = ctx.run_ui(Default::default(), |ui| {
			let image = Icon::Mic.image(ui.ctx(), points, egui::Color32::WHITE);
			let egui::ImageSource::Texture(texture) = image.source(ui.ctx()) else {
				panic!("expected a baked texture");
			};
			assert_eq!(texture.id, *atlas.get_or_insert(texture.id));
			assert_eq!(texture.size, egui::Vec2::splat(points));
			let [w, h] = ctx.tex_manager().read().meta(texture.id).unwrap().size;
			let size = image.image_options().uv.size() * egui::vec2(w as f32, h as f32);
			assert_eq!(size.round(), egui::Vec2::splat(pixels));
		});
		output.textures_delta.clear();
	}
}
