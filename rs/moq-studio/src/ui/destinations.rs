//! The RTMP and WHIP servers a show goes out on beside its relay: their list in
//! Settings, Destinations, the form that adds or changes one, and their rows in
//! the Go live popover and under the health dot.

use egui::{Align, Layout, Rect, RichText, Sense, Stroke, vec2};
use moq_net::bandwidth::Rate;

use super::live::{Saving, Token};
use super::*;
use crate::destinations::{self, Protocol, Saved};
use crate::engine::AUDIO_BITRATE;
use crate::health::Sending;
use crate::sharing::{AudioCodec, Codec, Encode, MAX_KEYFRAME, PRESETS};
use crate::stream::Account;

/// The list's heading, which the palette finds it by.
pub(super) const LIST: &str = "More destinations";

/// How many rows the Go live popover shows before they scroll, so its button
/// stays on screen however many there are.
const SHOWN: f32 = 6.0;

/// The form adding a destination, or changing one, kept until it saves or is
/// cancelled, even while Settings is closed.
pub(super) struct Editing {
	/// The one it changes, as it was when the form opened, or `None` to add
	/// one.
	saved: Option<Saved>,
	protocol: Protocol,
	name: String,
	/// As typed. A WHIP server's opens as the part of it that is not secret.
	address: String,
	/// The stream key typed, empty to keep the one saved.
	key: String,
	encode: Encode,
	audio: AudioCodec,
	/// Why it was not saved.
	pub(super) error: Option<String>,
	/// Whether its save is under way, which closes it once done.
	pub(super) saving: bool,
	/// Whether it just opened, to scroll to.
	opened: bool,
}

/// What was pressed in the form.
enum Press {
	Save,
	Cancel,
	Remove,
}

/// What was pressed in the list.
enum Pick {
	Add(Protocol),
	Edit(Saved),
	/// Whether going live sends to the destination.
	Switch(destinations::Id, bool),
}

/// How a destination is doing, in a word or two.
struct Standing {
	/// `None` for a hollow dot, one not in use.
	dot: Option<Color32>,
	said: String,
	/// The color it is said in.
	ink: Color32,
	/// Why, while something is wrong.
	why: Option<String>,
}

/// What a show without a portrait picture says of a destination that takes it.
const NO_PORTRAIT: &str = "It takes the portrait picture, which this show does not have";

/// How `saved` is doing: as `sending` says on air, or off air, whether going
/// live can send to it in a show with a `tall` picture or none.
fn standing(saved: &Saved, on_air: bool, sending: Option<&health::Destination>, tall: bool) -> Standing {
	let wrong = |said: &str, why: &str, ink: Color32| Standing {
		dot: Some(ink),
		said: said.into(),
		ink,
		why: Some(why.into()),
	};
	if !saved.on {
		return Standing {
			dot: None,
			said: "Off".into(),
			ink: kit::DIM,
			why: None,
		};
	}
	if !on_air {
		if let Some(why) = saved.audio.unavailable() {
			return wrong("AAC unavailable", why, kit::ERR);
		}
		return match takes(saved, tall) {
			true => Standing {
				dot: Some(kit::DIM),
				said: match saved.audio {
					AudioCodec::Opus => summary(&saved.encode),
					AudioCodec::Aac => format!("{}, AAC", summary(&saved.encode)),
				},
				ink: kit::DIM,
				why: None,
			},
			false => wrong("No portrait picture", NO_PORTRAIT, kit::CUE),
		};
	}
	match sending.map(|sending| (&sending.state, sending.sent)) {
		// Not graded yet, as just after it is added.
		None | Some((Sending::Connecting, _)) => Standing {
			dot: Some(kit::DIM),
			said: "Connecting".into(),
			ink: kit::DIM,
			why: None,
		},
		Some((Sending::Live, sent)) => Standing {
			dot: Some(kit::OK),
			said: match sent {
				Some(sent) => format!("Live, {}", health::rate(sent)),
				None => "Live".into(),
			},
			ink: kit::DIM,
			why: None,
		},
		Some((Sending::Retrying(why), _)) => wrong("Reconnecting", why, kit::CUE),
		Some((Sending::Failed(why), _)) => wrong("Stopped", why, kit::ERR),
		Some((Sending::Waiting, _)) => wrong("No portrait picture", NO_PORTRAIT, kit::CUE),
	}
}

/// Whether this machine can send the sound and the show has the picture.
fn takes(saved: &Saved, tall: bool) -> bool {
	saved.audio.unavailable().is_none() && (saved.encode.format == Format::Landscape || tall)
}

/// What a canvas drawn `to` times a second rather than `from` does on air to
/// `servers`, if anything, in a show with a `tall` picture or none: each whose
/// own rate changes with it is dialed again.
pub(super) fn reconnects(servers: &[Saved], tall: bool, from: u32, to: u32) -> Option<String> {
	let changed = |saved: &&Saved| saved.on && takes(saved, tall) && saved.encode.at(from) != saved.encode.at(to);
	match servers.iter().filter(changed).count() {
		0 => None,
		1 => Some("One RTMP or WHIP server reconnects at the new frame rate.".into()),
		count => Some(format!("{count} RTMP or WHIP servers reconnect at the new frame rate.")),
	}
}

/// What each of `servers` the show goes live to is uploaded, sound and all, in
/// a show with a `tall` picture or none.
pub(super) fn uploads(servers: &[Saved], tall: bool) -> Vec<Rate> {
	servers
		.iter()
		.filter(|server| server.on && takes(server, tall))
		.map(|server| Rate::from_bps(server.encode.rate().as_bps() + AUDIO_BITRATE.as_bps()))
		.collect()
}

/// `encode` in a few words, such as `1080p60 portrait HEVC, 6.0 Mb/s`.
fn summary(encode: &Encode) -> String {
	let mut said = format!("{}p{}", encode.lines, encode.framerate);
	if encode.format == Format::Portrait {
		said += " portrait";
	}
	if encode.codec != Codec::H264 {
		said = format!("{said} {}", encode.codec.name());
	}
	format!("{said}, {}", health::rate(encode.rate()))
}

/// Draw a status dot, hollow without a color.
fn dot(ui: &mut Ui, color: Option<Color32>) {
	let (at, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
	match color {
		Some(color) => ui.painter().circle_filled(at.center(), 4.0, color),
		None => ui
			.painter()
			.circle_stroke(at.center(), 3.5, Stroke::new(1.0, kit::FAINT)),
	};
}

/// A line across the card, between two of its rows.
fn rule(ui: &mut Ui) {
	let y = ui.cursor().top() - ui.spacing().item_spacing.y / 2.0;
	ui.painter()
		.hline(ui.max_rect().x_range(), y, Stroke::new(1.0, kit::LINE));
}

/// Text of `size` in `ink` that wraps.
fn words(ui: &mut Ui, text: &str, size: f32, ink: Color32) {
	ui.add(egui::Label::new(RichText::new(text).font(kit::ui(size)).color(ink)).wrap());
}

/// A line of `text` to type, as wide as it can be, with a `hint` while empty.
fn line<'a>(text: &'a mut String, hint: &'a str) -> egui::TextEdit<'a> {
	egui::TextEdit::singleline(text)
		.hint_text(hint)
		.desired_width(f32::INFINITY)
}

/// A field under its label.
fn field(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> egui::Response) -> egui::Response {
	ui.label(RichText::new(label).font(kit::ui(12.0)).color(kit::DIM));
	kit::named(add(ui), label)
}

impl Editing {
	/// To add a `protocol` destination.
	pub(super) fn add(protocol: Protocol, taken: &[Saved]) -> Self {
		Self {
			saved: None,
			protocol,
			name: destinations::name(protocol, taken),
			address: String::new(),
			key: String::new(),
			encode: Encode::default(),
			audio: AudioCodec::default(),
			error: None,
			saving: false,
			opened: true,
		}
	}

	/// To change `saved`, unless it is at an address of neither protocol,
	/// which no stream file loads with.
	pub(super) fn change(saved: Saved) -> Option<Self> {
		Some(Self {
			protocol: saved.protocol()?,
			name: saved.name.clone(),
			address: saved.url.to_string(),
			key: String::new(),
			encode: saved.encode,
			audio: saved.audio,
			error: None,
			saving: false,
			opened: true,
			saved: Some(saved),
		})
	}

	/// The destination as typed among those `listed`, and its secret to keep,
	/// or why it is not one.
	fn read(&self, listed: &[Saved]) -> Result<(Saved, Option<Token>), String> {
		let typed = destinations::typed(self.protocol, &self.address, &self.key, self.saved.as_ref())?;
		self.encode
			.validate()
			.map_err(|err| format!("This cannot be sent: {err}."))?;
		let id = match &self.saved {
			Some(saved) => saved.id.clone(),
			None => destinations::Id::fresh(),
		};
		let saved = Saved {
			// Its switch stays usable beside the form.
			on: listed.iter().find(|other| other.id == id).is_none_or(|now| now.on),
			name: match self.name.trim() {
				"" => destinations::name(self.protocol, listed),
				name => name.to_string(),
			},
			url: typed.url,
			encode: self.encode,
			audio: self.audio,
			id: id.clone(),
		};
		Ok((saved, typed.secret.map(|key| (Account::Destination(id), Some(key)))))
	}

	/// Draw the form, its buttons off while any save is `busy`. `portrait` is
	/// whether to offer the portrait picture, which the show has if `tall`.
	fn show(&mut self, ui: &mut Ui, owner: InputOwner, busy: bool, portrait: bool, tall: bool) -> Option<Press> {
		let mut press = None;
		ui.spacing_mut().item_spacing.y = 6.0;
		// Enter in any of them saves.
		let mut entered = false;
		let mut typed = |response: egui::Response| {
			entered |= owner.entered(&response);
		};
		match self.protocol {
			Protocol::Rtmp => {
				typed(field(ui, "Server address", |ui| {
					ui.add(line(&mut self.address, "rtmps://live.example.com/app"))
				}));
				let hint = match self.saved {
					Some(_) => "Leave empty to keep the saved one",
					None => "From the server's dashboard",
				};
				ui.columns(2, |columns| {
					typed(field(&mut columns[0], "Stream key", |ui| {
						ui.add(line(&mut self.key, hint).password(true))
					}));
					typed(field(&mut columns[1], "Name", |ui| ui.add(line(&mut self.name, ""))));
				});
			}
			Protocol::Whip => {
				ui.columns(2, |columns| {
					typed(field(&mut columns[0], "Address", |ui| {
						ui.add(line(&mut self.address, "https://whip.example.com/in/key"))
					}));
					typed(field(&mut columns[1], "Name", |ui| ui.add(line(&mut self.name, ""))));
				});
				let kept = match self.saved {
					Some(_) => "The whole address is kept as a secret, so only its server shows. Leave it to keep it.",
					None => {
						"The whole address is kept as a secret, since anyone with it can stream there. A server that wants a token beside it does not work yet."
					}
				};
				words(ui, kept, 11.5, kit::DIM);
			}
		}
		ui.add_space(4.0);
		ui.horizontal_wrapped(|ui| {
			ui.spacing_mut().item_spacing.x = 24.0;
			ui.vertical(|ui| {
				ui.label(RichText::new("Quality").font(kit::ui(12.0)).color(kit::DIM));
				let current = match self.encode.preset() {
					Some(_) => summary(&Encode {
						format: Format::Landscape,
						..self.encode
					}),
					None => "Custom".into(),
				};
				let picker = egui::ComboBox::from_id_salt("destination quality")
					.width(190.0)
					.selected_text(current)
					.show_ui(ui, |ui| {
						for (_, preset) in PRESETS {
							let name = summary(&preset);
							let preset = Encode {
								format: self.encode.format,
								..preset
							};
							ui.selectable_value(&mut self.encode, preset, name);
						}
					});
				kit::named(picker.response, "Quality");
			});
			if self.protocol == Protocol::Rtmp {
				ui.vertical(|ui| {
					ui.label(RichText::new("Audio").font(kit::ui(12.0)).color(kit::DIM));
					let options = AudioCodec::ALL.map(|codec| (codec, codec.name()));
					ui.add(kit::Segmented::new(&mut self.audio, &options));
				});
			}
			if portrait {
				ui.vertical(|ui| {
					ui.label(RichText::new("Picture").font(kit::ui(12.0)).color(kit::DIM));
					let options = [(Format::Landscape, "Landscape"), (Format::Portrait, "Portrait")];
					ui.add(kit::Segmented::new(&mut self.encode.format, &options));
				});
			}
		});
		let unavailable = self.audio.unavailable();
		if let Some(why) = unavailable {
			words(ui, &sentence(why), 12.0, kit::ERR);
		}
		if self.encode.format == Format::Portrait && !tall {
			super::settings::cue_note(
				ui,
				"This show has no portrait picture yet: turn on Both at once in Settings, Show.",
			);
		}
		egui::CollapsingHeader::new(RichText::new("Adjust").font(kit::ui_strong(12.5)))
			.id_salt("destination adjust")
			.default_open(self.encode.preset().is_none())
			.show(ui, |ui| self.adjust(ui));
		if let Some(error) = &self.error {
			words(ui, error, 12.0, kit::ERR);
		}
		ui.add_space(4.0);
		ui.horizontal(|ui| {
			let save = match self.saved {
				Some(_) => "Save",
				None => "Add",
			};
			let save = egui::Button::new(RichText::new(save).font(kit::ui_strong(13.0)).color(kit::BG)).fill(kit::TEXT);
			let can_save = !busy && unavailable.is_none();
			if ui.add_enabled(can_save, save).clicked() || (entered && can_save) {
				press = Some(Press::Save);
			}
			if ui.add_enabled(!self.saving, egui::Button::new("Cancel")).clicked() {
				press = Some(Press::Cancel);
			}
			if self.saving {
				ui.spinner();
			}
			if self.saved.is_some() {
				ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
					let remove = egui::Button::new(RichText::new("Remove").color(kit::ERR));
					let remove = ui.add_enabled(!busy, remove);
					if kit::tip(remove, "Remove it, and forget its key", None).clicked() {
						press = Some(Press::Remove);
					}
				});
			}
		});
		press
	}

	/// Each part of the quality on its own.
	fn adjust(&mut self, ui: &mut Ui) {
		let encode = &mut self.encode;
		let codecs = Codec::ALL.map(|codec| (codec, codec.name()));
		ui.add(kit::Segmented::new(&mut encode.codec, &codecs));
		if encode.codec != Codec::H264 {
			super::settings::cue_note(
				ui,
				&format!(
					"Only if the server says it takes {} over {}; H.264 works everywhere.",
					encode.codec.name(),
					self.protocol.name()
				),
			);
		}
		ui.horizontal_wrapped(|ui| {
			let lines = egui::DragValue::new(&mut encode.lines).range(144..=2160).speed(2);
			kit::named(ui.add(kit::Number::new(lines).unit("lines").width(104.0)), "Lines");
			// Even, since the encoder halves the color's.
			encode.lines &= !1;
			let framerate = egui::DragValue::new(&mut encode.framerate).range(1..=240).speed(0.2);
			kit::named(ui.add(kit::Number::new(framerate).unit("fps")), "Frame rate");
			let bitrate = egui::DragValue::new(&mut encode.bitrate).range(100..=100_000).speed(20);
			kit::named(ui.add(kit::Number::new(bitrate).unit("kb/s").width(104.0)), "Bitrate");
			let mut seconds = encode.keyframe.as_secs_f64();
			let keyframe = egui::DragValue::new(&mut seconds)
				.range(1.0..=MAX_KEYFRAME.as_secs_f64())
				.speed(0.02)
				.max_decimals(1);
			let keyframe = kit::Number::new(keyframe).unit("s keyframes").width(116.0);
			if kit::named(ui.add(keyframe), "Seconds from one keyframe to the next").changed() {
				encode.keyframe = Duration::from_millis((seconds * 10.0).round() as u64 * 100);
			}
		});
		ui.add(kit::Toggle::new(&mut encode.constant).label("Constant bitrate"));
	}
}

impl Panels {
	/// How each server is doing on air, by the last grading.
	fn sending(&self) -> Vec<health::Destination> {
		self.engine.health.lock().unwrap().destinations.clone()
	}

	/// The servers beside the relay, each with its switch, how it is doing,
	/// and a form to change it, and a way to add one.
	pub(super) fn servers_list(&mut self, ui: &mut Ui) {
		let servers = self.controls.stream.lock().unwrap().saved().destinations.clone();
		let tall = self.engine.state.lock().unwrap().collection().is_tall();
		let on_air = self.engine.on_air().live().is_some();
		let sending = self.sending();
		let busy = self.saving.is_some();
		let mut editing = self.destination.take();
		// One removed from under the form, as by an undone save, is no longer
		// one to change.
		editing = editing.filter(|editing| match &editing.saved {
			Some(saved) => servers.iter().any(|server| server.id == saved.id),
			None => true,
		});
		let mut pick = None;
		let mut press = None;
		let top = ui.cursor().top();
		ui.horizontal(|ui| {
			ui.label(kit::caps(LIST, kit::display_bold(12.0)).color(kit::DIM));
			ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
				let cost = "Each one is another upload of the whole stream.";
				ui.add(egui::Label::new(RichText::new(cost).font(kit::ui(12.0)).color(kit::DIM)).truncate());
			});
		});
		ui.add_space(4.0);
		egui::Frame::new()
			.fill(kit::P2)
			.stroke(Stroke::new(1.0, kit::LINE))
			.corner_radius(10)
			.inner_margin(egui::Margin::symmetric(12, 6))
			.show(ui, |ui| {
				ui.set_width(ui.available_width());
				// Named as the palette lists it, not in the capitals drawn above.
				ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
					node.set_role(egui::accesskit::Role::Group);
					node.set_label(LIST);
				});
				let mut form = |ui: &mut Ui, editing: &mut Editing| {
					// The Formats mod keeps the portrait picture to those who
					// use it.
					let portrait =
						tall || editing.encode.format == Format::Portrait || self.controls.mods.on(Mod::Formats);
					egui::Frame::new()
						.inner_margin(egui::Margin::symmetric(20, 8))
						.show(ui, |ui| {
							ui.set_width(ui.available_width());
							press = editing.show(ui, self.input_owner, busy, portrait, tall);
							// Opened near the foot of the pane, it comes into view whole.
							if std::mem::take(&mut editing.opened) {
								ui.scroll_to_rect(ui.min_rect().expand(12.0), None);
							}
						});
				};
				for (index, server) in servers.iter().enumerate() {
					if index > 0 {
						rule(ui);
					}
					let now = sending.iter().find(|each| each.id == server.id);
					let standing = standing(server, on_air, now, tall);
					let opened = editing
						.as_mut()
						.filter(|editing| editing.saved.as_ref().is_some_and(|saved| saved.id == server.id));
					ui.push_id(server.id.as_str(), |ui| {
						kit::popover_row(ui, true, |ui| {
							dot(ui, standing.dot);
							let ink = if server.on { kit::TEXT } else { kit::DIM };
							ui.label(RichText::new(&server.name).font(kit::ui_strong(13.0)).color(ink));
							ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
								let mut on = server.on;
								let name = format!("Go live to {}", server.name);
								let switch = kit::Toggle::new(&mut on).named(&name);
								if ui.add_enabled(!busy, switch).changed() {
									pick = Some(Pick::Switch(server.id.clone(), on));
								}
								if opened.is_none() {
									let edit = match standing.why {
										Some(_) => "Fix",
										None => "Edit",
									};
									let button = ui.add(egui::Button::new(edit).small());
									if kit::named(button, &format!("{edit} {}", server.name)).clicked() {
										pick = Some(Pick::Edit(server.clone()));
									}
								}
								ui.label(RichText::new(&standing.said).font(kit::ui(12.5)).color(standing.ink));
								ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
									let url = RichText::new(server.url.as_str()).font(kit::mono(12.0));
									ui.add(egui::Label::new(url.color(kit::DIM)).truncate());
								});
							});
						});
						if let Some(why) = &standing.why {
							words(ui, &sentence(why), 12.0, standing.ink);
							ui.add_space(6.0);
						}
						if let Some(editing) = opened {
							form(ui, editing);
						}
					});
				}
				if !servers.is_empty() {
					rule(ui);
				}
				match editing.as_mut().filter(|editing| editing.saved.is_none()) {
					Some(editing) => {
						kit::popover_row(ui, true, |ui| {
							let title = format!("New {} destination", editing.protocol.name());
							ui.label(RichText::new(title).font(kit::ui_strong(13.0)).color(kit::TEXT));
						});
						form(ui, editing);
					}
					None => kit::popover_row(ui, true, |ui| {
						ui.add(Icon::Add.image(ui.ctx(), 12.0, kit::DIM));
						let empty = match servers.is_empty() {
							true => "Also go live to a server that takes RTMP or WHIP",
							false => "Add a destination",
						};
						ui.label(RichText::new(empty).font(kit::ui(13.0)).color(kit::DIM));
						ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
							for protocol in [Protocol::Whip, Protocol::Rtmp] {
								let button = ui.add(egui::Button::new(protocol.name()).small());
								let name = format!("Add {} destination", protocol.name());
								if kit::named(button, &name).clicked() {
									pick = Some(Pick::Add(protocol));
								}
							}
						});
					}),
				}
			});
		let rect = Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=ui.cursor().top());
		super::settings::sought(ui, LIST, rect);
		self.destination = editing;
		match pick {
			Some(Pick::Add(protocol)) => self.destination = Some(Editing::add(protocol, &servers)),
			Some(Pick::Edit(server)) => self.destination = Editing::change(server),
			Some(Pick::Switch(id, on)) => self.switch_server(ui.ctx(), &id, on),
			None => {}
		}
		match press {
			Some(Press::Cancel) => self.destination = None,
			Some(Press::Save) => self.save_server(ui.ctx()),
			Some(Press::Remove) => self.remove_server(ui.ctx()),
			None => {}
		}
	}

	/// Save the form's destination, which closes it once the save lands.
	fn save_server(&mut self, ctx: &egui::Context) {
		let listed = self.controls.stream.lock().unwrap().saved().destinations.clone();
		let Some(mut editing) = self.destination.take() else {
			return;
		};
		editing.error = None;
		match editing.read(&listed) {
			Ok((server, token)) => {
				editing.saving = self.save_servers(ctx, token.into_iter().collect(), move |servers| {
					match servers.iter_mut().find(|other| other.id == server.id) {
						Some(before) => *before = server,
						None => servers.push(server),
					}
				});
			}
			Err(err) => editing.error = Some(err),
		}
		self.destination = Some(editing);
	}

	/// Remove the form's destination, whose key the save forgets, which closes
	/// the form once it lands.
	fn remove_server(&mut self, ctx: &egui::Context) {
		let Some(mut editing) = self.destination.take() else {
			return;
		};
		if let Some(gone) = editing.saved.as_ref().map(|saved| saved.id.clone()) {
			editing.error = None;
			editing.saving =
				self.save_servers(ctx, Vec::new(), move |servers| servers.retain(|other| other.id != gone));
		}
		self.destination = Some(editing);
	}

	/// Set whether going live sends to the destination `id`, on air at once.
	pub(super) fn switch_server(&mut self, ctx: &egui::Context, id: &destinations::Id, on: bool) {
		self.save_servers(ctx, Vec::new(), |servers| {
			if let Some(server) = servers.iter_mut().find(|server| server.id == *id) {
				server.on = on;
			}
		});
	}

	/// Save the show's destinations as `change` leaves them, and `tokens` in
	/// the credential store, unless another save is running, which it says.
	fn save_servers(&mut self, ctx: &egui::Context, tokens: Vec<Token>, change: impl FnOnce(&mut Vec<Saved>)) -> bool {
		if self.refuse_overlap(Setting::Destinations) {
			return false;
		}
		let stream = self.controls.stream.lock().unwrap().clone();
		let mut saved = stream.saved().clone();
		change(&mut saved.destinations);
		self.saved = None;
		let mut saving = Saving::start(Setting::Destinations, stream, saved, tokens, &self.engine, ctx);
		saving.servers = true;
		self.saving = Some(saving);
		// So a go-live pressed before the next frame waits for it.
		self.publish_unsaved();
		true
	}
}

/// A row for each of `servers` in the Go live popover, with a switch unless a
/// save is `busy`: the one switched, if any, and to what.
pub(super) fn switches(ui: &mut Ui, servers: &[Saved], tall: bool, busy: bool) -> Option<(destinations::Id, bool)> {
	let mut switched = None;
	let height = SHOWN * (32.0 + ui.spacing().item_spacing.y);
	egui::ScrollArea::vertical()
		.id_salt("go live destinations")
		.max_height(height)
		.show(ui, |ui| {
			for server in servers {
				let standing = standing(server, false, None, tall);
				ui.push_id(server.id.as_str(), |ui| {
					kit::popover_row(ui, false, |ui| {
						dot(ui, standing.dot);
						let ink = if server.on { kit::TEXT } else { kit::DIM };
						ui.label(RichText::new(&server.name).font(kit::ui_strong(13.0)).color(ink))
							.on_hover_text(server.url.as_str());
						ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
							let mut on = server.on;
							let name = format!("Go live to {}", server.name);
							let switch = kit::Toggle::new(&mut on).named(&name);
							if ui.add_enabled(!busy, switch).changed() {
								switched = Some((server.id.clone(), on));
							}
							let said =
								ui.add(egui::Label::new(RichText::new(&standing.said).color(standing.ink)).truncate());
							if let Some(why) = &standing.why {
								said.on_hover_text(sentence(why));
							}
						});
					});
				});
			}
		});
	switched
}

/// A row for each of `servers` that is on under the health dot, on air as
/// `sending` says: whether to open Settings to fix one was pressed.
pub(super) fn healths(
	ui: &mut Ui,
	servers: &[Saved],
	on_air: bool,
	sending: &[health::Destination],
	tall: bool,
) -> bool {
	let mut fix = false;
	for server in servers.iter().filter(|server| server.on) {
		let now = sending.iter().find(|each| each.id == server.id);
		let standing = standing(server, on_air, now, tall);
		ui.push_id(server.id.as_str(), |ui| {
			kit::popover_row(ui, false, |ui| {
				dot(ui, standing.dot);
				ui.label(RichText::new(&server.name).color(kit::TEXT));
				ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
					if standing.why.is_some() {
						let button = ui.add(egui::Button::new("Fix").small());
						fix |= kit::named(button, &format!("Fix {}", server.name)).clicked();
					}
					ui.add(egui::Label::new(RichText::new(&standing.said).color(standing.ink)).truncate());
				});
			});
		});
	}
	fix
}

/// `why`, which follows a colon elsewhere, as a sentence of its own.
fn sentence(why: &str) -> String {
	let mut rest = why.chars();
	match rest.next() {
		Some(first) => format!("{}{}.", first.to_uppercase(), rest.as_str()),
		None => String::new(),
	}
}

#[cfg(test)]
mod test;
