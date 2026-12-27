//! `--headless`: the whole studio with no window, drawn off-screen on the
//! compositor's GPU and driven only through its control socket.
//!
//! A frame is drawn whenever the studio asks for one, as a window's would be,
//! but no more often than a 60 Hz display draws them, and the picture only
//! when a screenshot asks for it. Animations are off, as in `just shots`, so
//! what a request changes is there on the next frame. The clipboard's text
//! is the run's own, so a run neither reads nor replaces the desktop's.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::Context;
use eframe::{App as _, egui_wgpu};
use egui::{ViewportCommand, ViewportId};
use moq_video::render::readback::Readback;

use super::{Reply, Socket};
use crate::{App, Window, hotkeys, kit, recent, show};

/// The window's size, its default on a desktop.
const SIZE: egui::Vec2 = egui::vec2(1440.0, 900.0);

/// The shortest time between frames.
const FRAME: Duration = Duration::from_micros(16_667);

/// Run the studio off-screen on the show at `scenes`, or else on the latest
/// show in app data or a new one, as a first launch would, serving `socket`
/// until it is told to close; then end the studio as quitting a window does.
pub fn run(scenes: Option<PathBuf>, mut opener: show::Opener, socket: Socket) -> anyhow::Result<()> {
	opener.windowed = false;
	let render = opener.runtime.block_on(opener.gpu.render_state())?;
	let runtime = opener.runtime.clone();
	let ctx = egui::Context::default();
	kit::install(&ctx);
	ctx.all_styles_mut(|style| {
		style.visuals.text_cursor.blink = false;
		style.scroll_animation = egui::style::ScrollAnimation::none();
		style.animation_time = 0.0;
	});
	let (wake, woken) = mpsc::channel();
	ctx.set_request_repaint_callback(move |info| {
		let _ = wake.send(info.delay);
	});
	let keyboard = hotkeys::Keyboard::default();
	// Serving enables AccessKit and installs the plugin that reads each pass.
	let control = socket.serve(&ctx, &runtime, keyboard.clone());
	// Empty, and never saved: a headless run neither reads the window's
	// recent shows nor changes them.
	let recent = recent::Recent::default();
	let shows = show::dir();
	let (target, instead) = crate::first(scenes, &recent, shows.as_deref());
	let mut window = Window {
		app: App::Moving,
		render,
		opener,
		started: Default::default(),
		recent,
		shows,
		aired: None,
		keyboard,
		notice: None,
		failed: Default::default(),
		closed: Default::default(),
		exiting: Default::default(),
		protected: false,
		control: Some(control),
	};
	window.open(target, instead, None);
	let result = drive(&mut window, ctx, woken);

	// A settings edit still being typed saves on the way out, as on quit.
	let flushed = match &mut window.app {
		App::Studio(studio) => studio.flush_settings(),
		_ => Ok(()),
	};
	let started = window.started.clone();
	let failed = window.failed.lock().unwrap().take();
	// Dropping Opening cancels a wait for another studio's show lock.
	drop(window);
	let saved = started.take().map(|engine| crate::quit(engine, &runtime));
	// As a window's exit does, so a rename under way lands before the
	// process ends, and none starts.
	show::settle();
	saved.transpose()?;
	if let Some(err) = failed {
		return Err(err);
	}
	flushed.context("cannot save the settings on quit")?;
	result
}

fn drive(window: &mut Window, ctx: egui::Context, woken: mpsc::Receiver<Duration>) -> anyhow::Result<()> {
	// The windowless frame has no native handles or persistent storage.
	// Workspace pastes use that absence to keep file and image reads off
	// the desktop, including when this run has no text to return.
	let mut frame = eframe::Frame::_new_kittest();
	frame.wgpu_render_state = Some(window.render.clone());
	let mut input = egui::RawInput {
		screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SIZE)),
		..Default::default()
	};
	input
		.viewports
		.entry(ViewportId::ROOT)
		.or_default()
		.native_pixels_per_point = Some(1.0);
	let begun = kio::clock::now();
	let mut clipboard = String::new();
	loop {
		let last = kio::clock::now();
		input.time = Some(last.saturating_duration_since(begun).as_secs_f64());
		let output = ctx.run_ui(input.take(), |ui| {
			window.logic(ui.ctx(), &mut frame);
			window.ui(ui, &mut frame);
		});
		let root = &output.viewport_output[&ViewportId::ROOT];
		for command in &output.platform_output.commands {
			if let egui::OutputCommand::CopyText(text) = command {
				// As egui-winit pastes it, with Windows line endings normalized.
				clipboard = text.replace("\r\n", "\n");
			}
		}
		if root.commands.contains(&ViewportCommand::RequestPaste) && !clipboard.is_empty() {
			input.events.push(egui::Event::Paste(clipboard.clone()));
		}

		let closing = root.commands.contains(&ViewportCommand::Close);
		let repaint = root.repaint_delay;
		paint(window, &ctx, output, &mut input);

		if window.closed.load(Ordering::Relaxed) {
			break;
		}
		// What the desktop answers a close asked for with.
		if closing {
			let root = input.viewports.entry(ViewportId::ROOT).or_default();
			root.events.push(egui::ViewportEvent::Close);
			continue;
		}
		// egui's "never" is a delay too long to add.
		let delay = if input.events.is_empty() {
			repaint
		} else {
			Duration::ZERO
		};
		let mut next = last
			.checked_add(delay)
			.unwrap_or(last.saturating_add(Duration::from_secs(3600)));
		// Until the frame due, or sooner if asked; never before the next
		// frame a display would draw.
		loop {
			let now = kio::clock::now();
			let due = next.max(last.saturating_add(FRAME));
			let Some(left) = due.checked_duration_since(now).filter(|left| !left.is_zero()) else {
				break;
			};
			match woken.recv_timeout(left) {
				Ok(delay) => next = next.min(now.saturating_add(delay)),
				Err(mpsc::RecvTimeoutError::Timeout) => break,
				Err(mpsc::RecvTimeoutError::Disconnected) => anyhow::bail!("the window's context is gone"),
			}
		}
	}
	Ok(())
}

/// Apply egui's texture changes every frame, drawing only for a screenshot.
fn paint(window: &Window, ctx: &egui::Context, output: egui::FullOutput, input: &mut egui::RawInput) {
	let root = &output.viewport_output[&ViewportId::ROOT];
	let requests = root.commands.iter().filter_map(|command| match command {
		ViewportCommand::Screenshot(tag) => Some(tag),
		_ => None,
	});
	let mut requests = requests.peekable();
	let render = &window.render;
	let mut delta = output.textures_delta;
	// Even a frame we don't paint can change the font atlas, icons or
	// other textures the next screenshot will use.
	let mut renderer = render.renderer.write();
	for (id, images) in delta.set.drain() {
		for image in images {
			renderer.update_texture(&render.device, &render.queue, id, &image);
		}
	}
	let texture = requests.peek().map(|_| {
		let jobs = ctx.tessellate(output.shapes, output.pixels_per_point);
		draw(render, &mut renderer, &jobs, output.pixels_per_point)
	});
	for id in delta.free.drain() {
		renderer.free_texture(&id);
	}
	drop(renderer);

	if let Some(texture) = texture {
		match screenshot(render, &texture) {
			Ok(image) => {
				let image = Arc::new(image);
				for tag in requests {
					input.events.push(egui::Event::Screenshot {
						viewport_id: ViewportId::ROOT,
						user_data: tag.clone(),
						image: image.clone(),
					});
				}
			}
			Err(err) => {
				// Only the control socket asks for screenshots, one at a time.
				// A failed readback mustn't end the show or strand the request.
				let control = window.control.as_ref().expect("headless always has a control socket");
				control.state.lock().unwrap().finish(Reply::error(format!("{err:#}")));
			}
		}
	}
}

/// Draw the window once for all the screenshot requests in this frame.
fn draw(
	render: &egui_wgpu::RenderState,
	renderer: &mut egui_wgpu::Renderer,
	jobs: &[egui::ClippedPrimitive],
	pixels_per_point: f32,
) -> wgpu::Texture {
	let (device, queue) = (&render.device, &render.queue);
	let (width, height) = (SIZE.x as u32, SIZE.y as u32);
	let screen = egui_wgpu::ScreenDescriptor {
		size_in_pixels: [width, height],
		pixels_per_point,
	};
	let texture = device.create_texture(&wgpu::TextureDescriptor {
		label: Some("headless window"),
		size: wgpu::Extent3d {
			width,
			height,
			depth_or_array_layers: 1,
		},
		mip_level_count: 1,
		sample_count: 1,
		dimension: wgpu::TextureDimension::D2,
		format: render.target_format,
		usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
		view_formats: &[],
	});
	let mut encoder = device.create_command_encoder(&Default::default());
	let view = texture.create_view(&Default::default());
	let callbacks = renderer.update_buffers(device, queue, &mut encoder, jobs, &screen);
	{
		let mut pass = encoder
			.begin_render_pass(&wgpu::RenderPassDescriptor {
				label: Some("headless window"),
				color_attachments: &[Some(wgpu::RenderPassColorAttachment {
					view: &view,
					resolve_target: None,
					ops: wgpu::Operations::default(),
					depth_slice: None,
				})],
				..Default::default()
			})
			.forget_lifetime();
		renderer.render(&mut pass, jobs, &screen);
	}
	queue.submit(callbacks.into_iter().chain([encoder.finish()]));

	texture
}

/// With no surface, egui chooses Rgba8Unorm, the format Readback accepts.
fn screenshot(render: &egui_wgpu::RenderState, texture: &wgpu::Texture) -> anyhow::Result<egui::ColorImage> {
	let (width, height) = (texture.width(), texture.height());
	let mut readback = Readback::new(&render.device, &render.queue, moq_video::Size::new(width, height))?;
	let rgba = readback.copy(texture)?.context("no screenshot buffer")?.wait()?;
	Ok(egui::ColorImage::from_rgba_premultiplied(
		[width as usize, height as usize],
		rgba.data(),
	))
}
