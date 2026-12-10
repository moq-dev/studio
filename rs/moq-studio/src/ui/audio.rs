//! A layer's sound: its mute and its volume over its meter in the layer's
//! row, its settings in the inspector, and Listen, which plays the stream
//! to headphones from the Layers column's foot.

use egui::{Rect, Sense, Stroke, Vec2, pos2, vec2};

use super::*;

/// The decibels marked on a volume's scale, and where each sits on it, from
/// silence at the foot to the most boost at the head: finer near unity, where
/// a fader is ridden, as a desk's taper is.
const SCALE: [(f32, f32); 9] = [
	(MUTE_DB, 0.0),
	(-48.0, 0.1),
	(-36.0, 0.22),
	(-24.0, 0.38),
	(-12.0, 0.56),
	(-6.0, 0.68),
	(0.0, UNITY),
	(6.0, 0.9),
	(12.0, 1.0),
];

/// Where unity gain, and full scale on a meter, sit on a volume's scale.
pub(super) const UNITY: f32 = 0.8;

/// The room a volume's slider leaves its knob at each end.
const KNOB: f32 = 7.0;

/// How tall a layer row's sound strip is: its mute and its volume.
pub(super) const STRIP: f32 = 22.0;

/// Where `db` sits on a volume's scale, from 0 at its foot to 1 at its head.
pub(super) fn taper(db: f32) -> f32 {
	let db = db.clamp(SCALE[0].0, SCALE[SCALE.len() - 1].0);
	let next = SCALE
		.iter()
		.position(|&(mark, _)| mark >= db)
		.unwrap_or(SCALE.len() - 1);
	if next == 0 {
		return 0.0;
	}
	let ((low, from), (high, to)) = (SCALE[next - 1], SCALE[next]);
	egui::lerp(from..=to, (db - low) / (high - low))
}

/// The decibels at `at` on a volume's scale, the inverse of [`taper`].
pub(super) fn untaper(at: f32) -> f32 {
	let at = at.clamp(0.0, 1.0);
	let next = SCALE
		.iter()
		.position(|&(_, mark)| mark >= at)
		.unwrap_or(SCALE.len() - 1);
	if next == 0 {
		return MUTE_DB;
	}
	let ((low, from), (high, to)) = (SCALE[next - 1], SCALE[next]);
	egui::lerp(low..=high, (at - from) / (to - from))
}

/// Where a level of `amplitude` lights a volume's meter, which runs from
/// silence at the scale's foot to full scale at unity.
pub(super) fn lit(amplitude: f32) -> f32 {
	(taper(decibels(amplitude)) / UNITY).clamp(0.0, 1.0)
}

/// The latest step's RMS and peak where they light a volume's meter.
pub(super) fn reading(history: Option<&levels::History>) -> (f32, f32) {
	let level = levels::latest(history);
	(lit(level.rms()), lit(level.peak()))
}

/// Whether the pointer double-clicked on `response`, which senses drags
/// alone, so a press starts a drag at once.
pub(super) fn double_clicked(ui: &Ui, response: &egui::Response) -> bool {
	response.contains_pointer() && ui.input(|input| input.pointer.button_double_clicked(egui::PointerButton::Primary))
}

/// A pan as a person reads it: `Center`, `L50` halfway left, `R100` hard right.
pub(super) fn pan_words(pan: f32) -> String {
	match pan {
		0.0 => "Center".to_string(),
		pan if pan < 0.0 => format!("L{:.0}", -pan * 100.0),
		pan => format!("R{:.0}", pan * 100.0),
	}
}

/// A volume in decibels as its readout says it.
fn readout(db: f32) -> String {
	match db.round() {
		_ if db <= MUTE_DB => "-inf dB".to_string(),
		0.0 => "0 dB".to_string(),
		db if db > 0.0 => format!("+{db} dB"),
		db => format!("{db} dB"),
	}
}

/// An edit the sound's controls asked for this frame, made once they are
/// drawn.
pub(super) enum Change {
	/// One of the sound called `name`'s settings.
	Audio {
		name: String,
		set: Setting,
		label: String,
		gesture: Option<u64>,
	},
	/// Listen on this output, or the system default.
	Speaker(Option<String>),
	/// Hear the source called this alone in headphones, or stop.
	Solo(Option<String>),
}

/// One setting of a sound's audio, as one control changes it.
///
/// An edit carries only the setting its control changed, made on the sound's
/// audio as it is when applied: a whole copy from when the row was drawn
/// would undo an edit made in between, such as the panic key's mute from a
/// hotkey's thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Setting {
	Gain(f32),
	Muted(bool),
	Pan(f32),
	Delay(Duration),
}

impl Setting {
	/// Make it on `audio`.
	fn on(self, audio: &mut moq_scene::Audio) {
		match self {
			Self::Gain(gain) => audio.gain = gain,
			Self::Muted(muted) => audio.muted = muted,
			Self::Pan(pan) => audio.pan = pan,
			Self::Delay(delay) => audio.delay = delay,
		}
	}
}

/// A layer's sound as its row shows it.
pub(super) struct Sound {
	/// The source whose sound it is, through a copy or role.
	pub(super) name: String,
	pub(super) microphone: bool,
	pub(super) audio: moq_scene::Audio,
	/// Its meter's RMS and peak, placed by [`lit`].
	pub(super) level: (f32, f32),
}

impl Sound {
	/// The sound of the layer showing `item`, if its source has one.
	pub(super) fn of(collection: &Collection, item: &Item, levels: &levels::Levels) -> Option<Self> {
		let name = collection.capture(&item.source);
		let source = collection.sources.get(name).filter(|source| source.has_audio())?;
		Some(Self {
			name: name.to_string(),
			microphone: matches!(source, Source::Microphone { .. }),
			audio: collection.audio.get(name).cloned().unwrap_or_default(),
			level: reading(levels.sound(name)),
		})
	}

	/// The mute's icon: a microphone's or a speaker's, crossed out if muted.
	fn icon(&self) -> Icon {
		match (self.microphone, self.audio.muted) {
			(true, false) => Icon::Mic,
			(true, true) => Icon::MicMuted,
			(false, false) => Icon::Sound,
			(false, true) => Icon::Muted,
		}
	}

	/// Its mute and its volume over its meter in `rect`, under `id`; the
	/// setting they asked for and the control that asked, to tell its
	/// gesture by.
	pub(super) fn strip(&self, ui: &mut Ui, rect: Rect, id: egui::Id) -> Option<(Setting, String, egui::Response)> {
		let name = &self.name;
		let muted = self.audio.muted;
		let verb = if muted { "Unmute" } else { "Mute" };
		let button = IconButton::new(self.icon(), verb).lit(muted, kit::CUE).small();
		let mute = Rect::from_min_size(rect.min, Vec2::splat(rect.height()));
		let mut asked = None;
		let clicked = super::layers::put(ui, mute, id.with("mute"), button);
		let clicked = kit::named(clicked, &format!("{verb} {name}"));
		if clicked.clicked() {
			asked = Some((Setting::Muted(!muted), format!("{verb} `{name}`"), clicked));
		}

		let slider = rect.with_min_x(mute.right() + 6.0);
		// Keyed by the sound, so a drag stays on it while the rows reorder.
		let response = ui.interact(slider, id.with("volume"), Sense::drag());
		let response = kit::named(response, &format!("{name} volume"));
		let db = decibels(self.audio.gain);
		let track = egui::Rangef::new(slider.left() + KNOB, slider.right() - KNOB);
		let mut at = taper(db);
		let mut moved = false;
		if (response.dragged() || response.drag_stopped())
			&& let Some(pointer) = response.interact_pointer_pos()
		{
			at = ((pointer.x - track.min) / track.span()).clamp(0.0, 1.0);
			moved = true;
		}
		let reset = double_clicked(ui, &response);
		response.widget_info(|| egui::WidgetInfo::slider(true, f64::from(db), format!("{name} volume")));
		if ui.is_rect_visible(slider) {
			self.volume(ui, slider, track, at);
		}
		let response = response.on_hover_text(format!(
			"{}: drag to set its volume in every scene; double-click for 0 dB",
			readout(db)
		));
		if moved || reset {
			let db = if reset { 0.0 } else { untaper(at) };
			asked = Some((Setting::Gain(gain(db)), format!("Set `{name}` volume"), response));
		}
		asked
	}

	/// The volume slider in `rect`: the meter from silence to unity under a
	/// thin rail, and the knob at `at` on the taper.
	fn volume(&self, ui: &Ui, rect: Rect, track: egui::Rangef, at: f32) {
		let muted = self.audio.muted;
		let painter = ui.painter();
		let y = rect.center().y;
		let rail = Rect::from_min_max(pos2(track.min, y - 2.0), pos2(track.max, y + 2.0));
		painter.rect_filled(rail, 2, kit::P3);
		let (level, peak) = if muted { (0.0, 0.0) } else { self.level };
		// Full scale sits at unity, so a sound turned up past it reads hot.
		let unity = egui::lerp(track.min..=track.max, UNITY);
		let meter = Rect::from_min_max(pos2(track.min, y - 2.0), pos2(unity, y + 2.0));
		let painter = ui.painter_at(meter);
		let lit = |amount: f32| egui::lerp(meter.left()..=meter.right(), amount.clamp(0.0, 1.0));
		let hot = self::lit(gain(HOT_DB));
		let fill = |from: f32, to: f32, color| {
			if to > from {
				painter.rect_filled(
					Rect::from_min_max(pos2(lit(from), meter.top()), pos2(lit(to), meter.bottom())),
					2,
					color,
				);
			}
		};
		fill(0.0, level.min(hot), kit::OK);
		fill(hot, level, kit::CUE);
		if peak > 0.0 {
			let color = match peak >= 1.0 {
				true => kit::ERR,
				false if peak >= hot => kit::CUE,
				false => kit::OK,
			};
			painter.vline(lit(peak), meter.y_range(), Stroke::new(2.0, color));
		}
		let x = egui::lerp(track.min..=track.max, at);
		let knob = if muted { kit::DIM } else { egui::Color32::WHITE };
		ui.painter().circle_filled(pos2(x, y), 6.5, knob);
	}
}

impl Panels {
	/// Make the sound edits asked for this frame.
	pub(super) fn apply(&mut self, changes: Vec<Change>) {
		if changes.is_empty() {
			return;
		}
		let engine = self.engine.clone();
		let mut state = engine.state.lock().unwrap();
		let result = self.apply_locked(&mut state, changes);
		drop(state);
		self.check(result);
	}

	/// Make the sound edits asked for this frame, on `state` already locked.
	pub(super) fn apply_locked(&mut self, state: &mut State, changes: Vec<Change>) -> anyhow::Result<()> {
		let mut result = Ok(());
		for change in changes {
			let done = match change {
				Change::Audio {
					name,
					set,
					label,
					gesture,
				} => {
					let mut audio = state.collection().audio.get(&name).cloned().unwrap_or_default();
					set.on(&mut audio);
					edit(state, label, gesture, |draft| draft.set_audio(&name, Some(audio)))
				}
				Change::Speaker(speaker) => {
					self.speaker = speaker;
					// The monitor moves to the new output, still playing what it did.
					match (self.engine.listening(), self.engine.soloing()) {
						(Some(_), _) => self.listen(state, true),
						(None, Some((solo, _))) => {
							self.engine
								.monitor_source(state, &self.runtime, Some(&solo), self.speaker.as_deref())
						}
						(None, None) => Ok(()),
					}
				}
				Change::Solo(source) => {
					self.engine
						.monitor_source(state, &self.runtime, source.as_deref(), self.speaker.as_deref())
				}
			};
			result = result.and(done);
		}
		result
	}

	/// Play the stream to the speakers picked, or stop.
	pub(super) fn listen(&self, state: &mut State, on: bool) -> anyhow::Result<()> {
		let listen = on.then_some(mix::Listen {
			speaker: self.speaker.as_deref(),
		});
		self.engine.listen(state, &self.runtime, listen)
	}

	/// The Layers column's foot: the stream's meter, and Listen, which plays
	/// it to headphones, its output picked from a right click, in `rect`.
	pub(super) fn stream_meter(&mut self, ui: &mut Ui, rect: Rect) {
		let (level, peak) = reading(Some(self.levels.stream()));
		let listening = self.engine.listening();
		let heard = listening.is_some();
		let note = match (mix::MONITOR, listening.flatten()) {
			(false, _) => "Needs a build with the `capture` feature".to_string(),
			(true, Some(why)) => format!("Stopped: {why}"),
			(true, None) => "Play the stream's sound on headphones; right-click to pick the output".to_string(),
		};
		let name = if heard {
			"Stop listening"
		} else {
			"Listen to the stream"
		};
		let listen = IconButton::new(Icon::Listen, name)
			.lit(heard, kit::ACCENT)
			.small()
			.note(Some(&note));
		let caption = kit::caps_galley(ui.painter(), "Stream", kit::display(10.0), kit::DIM, None);
		let caption_at = pos2(rect.left(), rect.center().y - caption.size().y / 2.0);
		let meter_left = rect.left() + caption.size().x + 8.0;
		ui.painter().galley(caption_at, caption, kit::DIM);
		let meter = Rect::from_min_max(
			pos2(meter_left, rect.center().y - 4.0),
			pos2(rect.right() - 32.0, rect.center().y + 4.0),
		);
		let along = meter.width().max(16.0);
		let hot = lit(gain(HOT_DB));
		ui.put(meter, kit::Meter::new(level, peak).hot(hot).size(along, 8.0));
		let button = Rect::from_center_size(pos2(rect.right() - 12.0, rect.center().y), Vec2::splat(24.0));
		let clicked = ui.add_enabled_ui(mix::MONITOR, |ui| ui.put(button, listen)).inner;
		// Where it plays, picked before it plays so it never starts on the
		// speakers by mistake; picking moves what already plays.
		if clicked.secondary_clicked() {
			self.speakers.refresh(&self.runtime);
		}
		let mut speaker = self.speaker.clone();
		let mut picked = false;
		clicked.context_menu(|ui| picked = self.speakers.menu(ui, &mut speaker));
		let mut changes = Vec::new();
		if picked {
			changes.push(Change::Speaker(speaker));
		}
		if !clicked.clicked() && changes.is_empty() {
			return;
		}
		let engine = self.engine.clone();
		let mut state = engine.state.lock().unwrap();
		let mut result = self.apply_locked(&mut state, changes);
		if clicked.clicked() {
			result = result.and(self.listen(&mut state, !heard));
		}
		drop(state);
		self.check(result);
	}

	/// The inspector's Sound section for the layer showing `item` in
	/// `layer`: hearing its source alone in headphones, its delay and pan,
	/// which every layer of it shares, and, with the Separate recording mix
	/// mod, whether this layer plays in the stream and the recording. The
	/// sound's edits it asked for, made once the inspector is drawn, and the
	/// layer's, if any.
	pub(super) fn sound_section(
		&mut self,
		ui: &mut Ui,
		sound: &Sound,
		item: &Item,
		changes: &mut Vec<Change>,
	) -> Option<(Item, String)> {
		let name = &sound.name;
		let audio = &sound.audio;
		let soloing = self.engine.soloing();
		let mut heard = soloing.as_ref().is_some_and(|(solo, _)| solo == name);
		let note = match mix::MONITOR {
			true => "Hear it alone on the Listen output, in place of the stream",
			false => "Needs a build with the `capture` feature",
		};
		let toggle = ui
			.add_enabled(
				mix::MONITOR,
				kit::Toggle::new(&mut heard).label("Monitor in headphones"),
			)
			.on_hover_text(note)
			.on_disabled_hover_text(note);
		if let Some((solo, Some(why))) = &soloing
			&& solo == name
		{
			ui.label(egui::RichText::new(format!("Stopped: {why}")).color(kit::ERR));
		}
		// Where it plays, picked before it plays so it never starts on the
		// speakers by mistake; picking moves what already plays.
		if mix::MONITOR {
			let output = self.speakers.named(&self.runtime, self.speaker.as_deref());
			let header = egui::CollapsingHeader::new(format!("On {output}"))
				.id_salt(("sound output", name))
				.show(ui, |ui| {
					let mut speaker = self.speaker.clone();
					if self.speakers.menu(ui, &mut speaker) {
						changes.push(Change::Speaker(speaker));
					}
				});
			let header = kit::named(header.header_response, &format!("{name} output"));
			if header.clicked() {
				self.speakers.refresh(&self.runtime);
			}
		}
		if toggle.changed() {
			changes.push(Change::Solo(heard.then(|| name.clone())));
		}
		ui.add_space(4.0);
		let slider = (ui.available_width() - 120.0).max(80.0);
		egui::Grid::new(("sound settings", name))
			.num_columns(3)
			.spacing(vec2(10.0, 8.0))
			.show(ui, |ui| {
				ui.label("Delay");
				let max = moq_audio::bus::MAX_DELAY.as_millis() as u64;
				let mut at = audio.delay.as_millis() as f32 / max as f32;
				let slid = ui
					.add(kit::Slider::new(&mut at).width(slider))
					.on_hover_text("Hold the sound back to line it up with a camera that lags it");
				let slid = kit::named(slid, &format!("{name} delay"));
				let gesture = self.gestures.of(&slid);
				if slid.changed() {
					let millis = (at * max as f32).round() as u64;
					changes.push(Change::Audio {
						name: name.clone(),
						set: Setting::Delay(Duration::from_millis(millis)),
						label: format!("Set `{name}` delay"),
						gesture,
					});
				}
				let millis = audio.delay.as_millis();
				ui.label(
					egui::RichText::new(format!("{millis} ms"))
						.font(kit::mono(11.5))
						.color(kit::DIM),
				);
				ui.end_row();

				ui.label("Pan");
				let mut at = (audio.pan + 1.0) / 2.0;
				let slid = ui
					.add(kit::Slider::new(&mut at).width(slider))
					.on_hover_text("Place the sound between left and right; double-click to center");
				let slid = kit::named(slid, &format!("{name} pan"));
				let gesture = self.gestures.of(&slid);
				let reset = double_clicked(ui, &slid);
				if slid.changed() || reset {
					let pan = if reset { 0.0 } else { at * 2.0 - 1.0 };
					changes.push(Change::Audio {
						name: name.clone(),
						set: Setting::Pan(pan),
						label: format!("Set `{name}` pan"),
						gesture,
					});
				}
				ui.label(
					egui::RichText::new(pan_words(audio.pan))
						.font(kit::mono(11.5))
						.color(kit::DIM),
				);
				ui.end_row();
			});

		ui.add_space(6.0);
		self.mix_toggles(ui, item)
	}

	/// With the Separate recording mix mod, whether the layer showing `item`
	/// plays in the stream and the recording: its source's sound, or for a
	/// scene or the program drawn in it, every sound that plays. The edit
	/// asked for, if any.
	pub(super) fn mix_toggles(&self, ui: &mut Ui, item: &Item) -> Option<(Item, String)> {
		if !self.controls.mods.on(Mod::Mix) {
			return None;
		}
		let toggles = ui.scope(|ui| self.mix_toggle_rows(ui, item));
		super::settings::sought(ui, super::mods::MIX, toggles.response.rect);
		toggles.inner
	}

	/// The Stream and Recording toggles of [`Self::mix_toggles`].
	fn mix_toggle_rows(&self, ui: &mut Ui, item: &Item) -> Option<(Item, String)> {
		let mut asked = None;
		let mut stream = item.stream;
		let note = "Play this layer's sound in the stream; off keeps it out, as music the stream may not carry";
		if ui
			.add(kit::Toggle::new(&mut stream).label("Stream"))
			.on_hover_text(note)
			.changed()
		{
			let verb = if stream { "Stream" } else { "Keep out of the stream" };
			asked = Some((Item { stream, ..item.clone() }, format!("{verb} `{}`", item.source)));
		}
		let mut recording = item.recording;
		let note = "Play this layer's sound in recordings; off keeps it out of them alone";
		if ui
			.add(kit::Toggle::new(&mut recording).label("Recording"))
			.on_hover_text(note)
			.changed()
		{
			let verb = if recording {
				"Record"
			} else {
				"Keep out of the recording"
			};
			asked = Some((
				Item {
					recording,
					..item.clone()
				},
				format!("{verb} `{}`", item.source),
			));
		}
		asked
	}
}

/// How far the picker's popover reaches past its list: the caption over it
/// and the rows around it, so the whole stays in the window.
const OUTPUTS_AROUND: f32 = 120.0;

/// The least the list of outputs shows, a few rows, however short the window.
const OUTPUTS_LEAST: f32 = 96.0;

/// The audio outputs Listen can play on, listed when its header first names
/// a picked output or its menu opens, and again on asking.
#[derive(Default)]
pub(super) struct Speakers {
	listing: Option<Result<Vec<mix::Speaker>, String>>,
	pending: Option<std::sync::mpsc::Receiver<Result<Vec<mix::Speaker>, String>>>,
}

impl Speakers {
	/// List the outputs again, in the background.
	pub(super) fn refresh(&mut self, runtime: &tokio::runtime::Handle) {
		if self.pending.is_some() {
			return;
		}
		let (send, recv) = std::sync::mpsc::channel();
		runtime.spawn(async move {
			let _ = send.send(mix::speakers().await);
		});
		self.pending = Some(recv);
	}

	/// Take a listing that has come back.
	fn poll(&mut self) {
		if let Some(listing) = self.pending.as_ref().and_then(|pending| pending.try_recv().ok()) {
			self.listing = Some(listing);
			self.pending = None;
		}
	}

	/// The output `speaker` names, as the listing calls it, listing the
	/// outputs first if nothing has yet; marked if the listing lacks it,
	/// such as a headset since unplugged.
	pub(super) fn named(&mut self, runtime: &tokio::runtime::Handle, speaker: Option<&str>) -> String {
		self.poll();
		let Some(id) = speaker else {
			return "System default".to_string();
		};
		match &self.listing {
			Some(Ok(speakers)) => speakers
				.iter()
				.find(|found| found.id == id)
				.map_or_else(|| format!("{id} (not found)"), |found| found.name.clone()),
			Some(Err(_)) => id.to_string(),
			None => {
				self.refresh(runtime);
				id.to_string()
			}
		}
	}

	/// The outputs to pick `speaker` from, or the system default; whether
	/// the pick changed.
	pub(super) fn menu(&mut self, ui: &mut Ui, speaker: &mut Option<String>) -> bool {
		self.poll();
		let before = speaker.clone();
		ui.label(kit::caps("Listen on", kit::display(11.0)).color(kit::DIM));
		ui.selectable_value(speaker, None, "System default");
		match &self.listing {
			Some(Ok(speakers)) => {
				// A desktop can list dozens of outputs. Popovers flip to the
				// roomier side of their button, which has at least half the
				// window, so the list scrolls within that, less the rows around it.
				let room = (ui.ctx().content_rect().height() / 2.0 - OUTPUTS_AROUND).max(OUTPUTS_LEAST);
				egui::ScrollArea::vertical()
					.id_salt("outputs")
					.max_height(room)
					.auto_shrink([false, true])
					.show(ui, |ui| {
						for found in speakers {
							let row = ui.selectable_value(speaker, Some(found.id.clone()), &found.name);
							// egui leaves a row Tab focuses where it is, which may be
							// clipped, so Enter would pick an output out of sight.
							if row.gained_focus() {
								row.scroll_to_me(None);
							}
						}
					});
			}
			Some(Err(err)) => {
				ui.colored_label(kit::ERR, format!("Cannot list the outputs: {err}"));
			}
			None => {
				ui.spinner();
			}
		}
		*speaker != before
	}
}

#[cfg(test)]
mod tests {
	use egui_kittest::kittest::Queryable;

	use super::*;

	const WINDOW: Vec2 = vec2(800.0, 400.0);

	/// The output picker over 28 outputs, opened from a button at the foot of
	/// a short window; its state is the outputs, the pick, the popover's rect,
	/// and whether the kit's faces, which take effect a frame later, are
	/// installed.
	fn many_outputs() -> egui_kittest::Harness<'static, (Speakers, Option<String>, Rect, bool)> {
		let listing = (1..=28)
			.map(|at| mix::Speaker {
				id: format!("out{at}"),
				name: format!("Output {at}"),
			})
			.collect();
		let speakers = Speakers {
			listing: Some(Ok(listing)),
			pending: None,
		};
		egui_kittest::Harness::builder().with_size(WINDOW).build_ui_state(
			|ui, (speakers, speaker, popover, ready): &mut (Speakers, Option<String>, Rect, bool)| {
				if !std::mem::replace(ready, true) {
					kit::install(ui.ctx());
					return;
				}
				ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
					let response = ui.button("On System default");
					let shown = egui::Popup::from_response(&response)
						.open(true)
						.frame(kit::popover_frame())
						.align(egui::RectAlign::BOTTOM)
						.gap(6.0)
						.width(280.0)
						.show(|ui| {
							speakers.menu(ui, speaker);
							ui.add(kit::button(Icon::Reload, "Look for outputs again"));
						});
					*popover = shown.expect("the popover is open").response.rect;
				});
			},
			(speakers, None, Rect::NOTHING, false),
		)
	}

	/// However many outputs a desktop lists, the picker opened from a button
	/// at the foot of a short window stays in it, and the wheel scrolls to
	/// the last output to pick it.
	#[test]
	fn many_outputs_scroll_in_the_window() {
		let mut harness = many_outputs();
		harness.run();
		let window = Rect::from_min_size(pos2(0.0, 0.0), WINDOW);
		let popover = harness.state().2;
		assert!(window.contains_rect(popover), "{popover:?} in {window:?}");
		assert!(
			harness.get_by_label("Output 28").rect().top() > popover.bottom(),
			"the last output starts out of sight"
		);
		harness.get_by_label("Output 1").hover();
		harness.run();
		harness.event(egui::Event::MouseWheel {
			unit: egui::MouseWheelUnit::Point,
			delta: vec2(0.0, -2000.0),
			phase: egui::TouchPhase::Move,
			modifiers: egui::Modifiers::NONE,
		});
		// The wheel scrolls smoothly, a frame at a time.
		harness.run_steps(60);
		let last = harness.get_by_label("Output 28").rect();
		assert!(popover.contains_rect(last), "{last:?} in {popover:?}");
		assert!(
			popover.contains_rect(harness.get_by_label("System default").rect()),
			"the system default stays above the list"
		);
		harness.get_by_label("Output 28").click();
		harness.run();
		assert_eq!(harness.state().1.as_deref(), Some("out28"));
	}

	/// Tabbing to an output below the fold scrolls it into sight, so Enter
	/// never picks an output the list hides.
	#[test]
	fn a_tabbed_output_scrolls_into_sight() {
		let mut harness = many_outputs();
		harness.run();
		let popover = harness.state().2;
		for _ in 0..40 {
			if harness.get_by_label("Output 20").is_focused() {
				break;
			}
			harness.key_press(egui::Key::Tab);
			harness.run();
		}
		assert!(harness.get_by_label("Output 20").is_focused(), "Tab reaches Output 20");
		// The scroll animates, a frame at a time.
		harness.run_steps(60);
		let row = harness.get_by_label("Output 20").rect();
		assert!(popover.contains_rect(row), "{row:?} in {popover:?}");
		harness.key_press(egui::Key::Enter);
		harness.run();
		assert_eq!(harness.state().1.as_deref(), Some("out20"));
	}

	/// The taper runs from silence to the most boost, unity where the slider
	/// marks it, and back again.
	#[test]
	fn the_taper_runs_both_ways() {
		assert_eq!(taper(MUTE_DB), 0.0);
		assert_eq!(taper(-200.0), 0.0, "quieter than silence is silence");
		assert_eq!(taper(0.0), UNITY);
		assert_eq!(taper(12.0), 1.0);
		assert_eq!(taper(40.0), 1.0, "a scene file's bigger boost tops the slider out");
		let mut last = -1.0;
		for step in 0..=720 {
			let db = MUTE_DB + step as f32 * 0.1;
			let at = taper(db);
			assert!(at > last, "rises at {db} dB");
			last = at;
			assert!((untaper(at) - db).abs() < 1e-3, "{db} dB comes back");
		}
		assert_eq!(untaper(0.0), MUTE_DB);
	}

	/// A volume's meter turns hot at the same level as every other meter,
	/// which places levels evenly in decibels from silence and keeps the
	/// meter's own threshold.
	#[test]
	fn meters_agree_on_hot() {
		let hot = gain(HOT_DB);
		assert!((super::super::levels::position(hot) - kit::Meter::HOT).abs() < 1e-5);
		assert!((untaper(lit(hot) * UNITY) - HOT_DB).abs() < 1e-3);
		assert!(lit(gain(HOT_DB - 1.0)) < lit(hot) && lit(hot) < lit(gain(HOT_DB + 1.0)));
	}

	/// A meter lights to its top at full scale, which is unity on the scale.
	#[test]
	fn full_scale_lights_the_meter() {
		assert_eq!(lit(1.0), 1.0);
		assert_eq!(lit(0.0), 0.0);
		assert!((lit(0.5) - taper(-6.0206) / UNITY).abs() < 1e-3);
	}
}
