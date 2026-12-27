//! Browser sources against the real helper: the studio's binary, built with
//! `cef`, that `MOQ_STUDIO_BIN` names by its absolute path, rendering `data:`
//! pages, or pages served on loopback, with nothing fetched from the network.
//! `just render-sw` builds and names it on Linux; the README has the commands
//! for Windows. On macOS the binary is the one in the app bundle
//! `MOQ_STUDIO_APP` names, since CEF runs only from there.

#![cfg(all(any(target_os = "linux", target_os = "macos", windows), feature = "cef"))]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kio::clock::Instant;
use moq_scene::browser::{Button, Helper, Input, Modifiers};
use moq_scene::source::{Context, Sources, Status};
use moq_scene::{Canvas, Collection, Compositor, Detail, Item, Rect, Rgba, Scene, Source, Thumbnail};

/// Bounds each wait: CEF's first start on a cold disk takes seconds.
const TIMEOUT: Duration = Duration::from_secs(20);

const BLUE: [u8; 4] = [0, 0, 255, 255];

/// The studio's executable, which becomes the helper.
#[cfg(any(target_os = "linux", windows))]
fn program() -> PathBuf {
	let program = std::env::var_os("MOQ_STUDIO_BIN");
	PathBuf::from(program.expect("MOQ_STUDIO_BIN names the studio built with cef; the README has the commands"))
}

/// The studio's executable in the app bundle `MOQ_STUDIO_APP` names, as
/// `packaging/macos/bundle.sh` lays it out with CEF.
#[cfg(target_os = "macos")]
fn program() -> PathBuf {
	let app = std::env::var_os("MOQ_STUDIO_APP").expect("MOQ_STUDIO_APP names the app bundle to run CEF from");
	std::fs::canonicalize(app)
		.expect("the app bundle")
		.join("Contents/MacOS/moq-studio")
}

/// The backends the studio draws with: on Windows Direct3D 12 alone, which a
/// page's texture reaches there.
fn instance() -> wgpu::Instance {
	wgpu::Instance::new(wgpu::InstanceDescriptor {
		backends: match cfg!(windows) {
			true => wgpu::Backends::DX12,
			false => wgpu::Backends::all(),
		},
		..wgpu::InstanceDescriptor::new_without_display_handle()
	})
}

/// A studio of one scene, "Main", drawing `sources` back to front over the
/// whole of a small canvas. Dropping it stops its helper.
struct Studio {
	collection: Collection,
	sources: Sources,
	compositor: Compositor,
	device: wgpu::Device,
	queue: wgpu::Queue,
	/// Advances the bus, which meters each source's strip.
	mixer: moq_scene::source::Mixer,
	/// How far it has.
	mixed: u64,
	/// When the bus mixes its first frame.
	start: Instant,
	helper: Helper,
	_origin: moq_net::origin::Producer,
	_dir: tempfile::TempDir,
	_profile: Option<tempfile::TempDir>,
}

impl Studio {
	/// A studio with a fresh browser profile.
	async fn new(sources: &[(&str, Source)]) -> Self {
		let profile = tempfile::tempdir().unwrap();
		let mut studio = Self::on(profile.path(), sources).await;
		studio._profile = Some(profile);
		studio
	}

	/// A studio whose pages keep their cookies in `profile`.
	async fn on(profile: &Path, sources: &[(&str, Source)]) -> Self {
		Self::start(&program(), profile, sources).await
	}

	/// A studio whose helper is `program`, with its pages' cookies in
	/// `profile`.
	async fn start(program: &Path, profile: &Path, sources: &[(&str, Source)]) -> Self {
		let adapter = instance()
			.request_adapter(&wgpu::RequestAdapterOptions::default())
			.await
			.expect("a GPU adapter");
		Self::on_adapter(&adapter, program, profile, sources).await
	}

	/// The same, drawing on `adapter`.
	async fn on_adapter(adapter: &wgpu::Adapter, program: &Path, profile: &Path, sources: &[(&str, Source)]) -> Self {
		let (device, queue) = moq_video::render::request_device(adapter, &Default::default())
			.await
			.expect("a GPU device");

		let mut collection = Collection::new();
		collection.canvas = Canvas {
			width: 64,
			height: 64,
			framerate: 30,
		};
		let fill = Rect::fill(&collection.canvas);
		collection.scenes = vec![Scene {
			items: sources.iter().map(|(name, _)| Item::new(*name, fill)).collect(),
			..Scene::new("Main")
		}];
		for (name, source) in sources {
			collection.sources.insert(name.to_string(), source.clone());
		}
		collection.validate().unwrap();

		let dir = tempfile::tempdir().unwrap();
		let (origin, driver) = moq_net::origin::Producer::new(Default::default());
		tokio::spawn(moq_net::clock::run(driver));
		let (bus, driver) = moq_audio::bus::Bus::new(Default::default()).unwrap();
		let start = kio::clock::now();
		let (mixer, mixed) = moq_scene::source::Mixer::new(driver, start);
		let helper = Helper::new(program, profile, adapter, &device, &queue);
		let mut sources = Sources::new(Context {
			bus,
			mixed,
			origin: origin.consume(),
			dir: dir.path().to_path_buf(),
			output: moq_video::render::output(&device),
			publish: None,
			grants: None,
			browser: Some(helper.clone()),
		});
		for driver in sources.sync(&collection) {
			tokio::task::spawn_local(driver.run());
		}
		let mut compositor = Compositor::new(&device, &queue, collection.canvas).unwrap();
		compositor.set_off_air(collection.scene_id("Main"));
		compositor.cut(&collection, collection.scene_id("Main")).unwrap();
		Self {
			collection,
			sources,
			compositor,
			device,
			queue,
			mixer,
			mixed: 0,
			start,
			helper,
			_origin: origin,
			_dir: dir,
			_profile: None,
		}
	}

	/// Mix the bus up to now, as the studio's audio clock does.
	fn mix(&mut self) {
		let due = self.start.elapsed().as_millis() as u64 * 48;
		self.mixer.advance((due - self.mixed) as usize);
		self.mixed = due;
	}

	/// Restart the source `name`, as its Reload button does.
	fn reload(&mut self, name: &str) {
		self.sources.restart(name);
		for driver in self.sources.sync(&self.collection) {
			tokio::task::spawn_local(driver.run());
		}
	}

	/// The program's center pixel, freshly drawn.
	fn center(&mut self) -> [u8; 4] {
		let canvas = self.collection.canvas;
		self.frame()[(canvas.height / 2 * canvas.width + canvas.width / 2) as usize]
	}

	/// The program's pixels, row by row, freshly drawn.
	fn frame(&mut self) -> Vec<[u8; 4]> {
		self.compositor
			.render(&self.collection, &self.sources, Instant::now())
			.unwrap();
		self.pixels(self.compositor.program())
	}

	fn pixels(&self, texture: &wgpu::Texture) -> Vec<[u8; 4]> {
		let row = (texture.width() * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
		let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
			label: None,
			size: u64::from(row * texture.height()),
			usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
			mapped_at_creation: false,
		});
		let mut encoder = self.device.create_command_encoder(&Default::default());
		encoder.copy_texture_to_buffer(
			texture.as_image_copy(),
			wgpu::TexelCopyBufferInfo {
				buffer: &buffer,
				layout: wgpu::TexelCopyBufferLayout {
					offset: 0,
					bytes_per_row: Some(row),
					rows_per_image: None,
				},
			},
			texture.size(),
		);
		self.queue.submit([encoder.finish()]);
		buffer.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
		self.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
		let mapped = buffer.slice(..).get_mapped_range().unwrap();
		mapped
			.chunks(row as usize)
			.flat_map(|line| line[..(texture.width() * 4) as usize].chunks(4))
			.map(|pixel| pixel.try_into().unwrap())
			.collect()
	}

	/// Redraw until the center pixel is within a step of `expected`.
	/// Fails at once if a source other than `crashing` ones fails.
	async fn until_center(&mut self, expected: [u8; 4], crashing: &[&str]) {
		let deadline = Instant::now().saturating_add(TIMEOUT);
		loop {
			for (name, feed) in self.sources.iter() {
				if let Status::Failed(reason) = feed.status()
					&& !crashing.contains(&name)
				{
					panic!("{name} failed: {reason}");
				}
			}
			let actual = self.center();
			if near(actual, expected) {
				return;
			}
			assert!(
				Instant::now() < deadline,
				"the center stayed {actual:?}, not {expected:?}"
			);
			kio::clock::sleep(Duration::from_millis(30)).await;
		}
	}

	/// Wait until `name` leaves `Starting` and `Live` for good, and say why.
	async fn until_failed(&self, name: &str) -> String {
		let deadline = Instant::now().saturating_add(TIMEOUT);
		loop {
			if let Status::Failed(reason) = self.sources.get(name).unwrap().status() {
				return reason;
			}
			assert!(Instant::now() < deadline, "{name} never failed");
			kio::clock::sleep(Duration::from_millis(30)).await;
		}
	}
}

impl Drop for Studio {
	fn drop(&mut self) {
		self.helper.stop();
	}
}

fn near(actual: [u8; 4], expected: [u8; 4]) -> bool {
	actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 2)
}

fn page(html: &str) -> Source {
	Source::Browser {
		url: format!("data:text/html,{html}"),
		width: 320,
		height: 240,
	}
}

fn blue() -> Source {
	Source::Color { color: Rgba(BLUE) }
}

/// Run `f` on a local task set, as drivers need.
async fn local<F: Future>(f: F) -> F::Output {
	tokio::task::LocalSet::new().run_until(f).await
}

/// A page draws over what is under it with its own alpha, and its sound
/// joins the bus.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_page_draws_and_plays() {
	local(async {
		// Half-transparent red over blue, and a tone.
		let html = "<body style='margin:0;background:rgba(255,0,0,0.5)'><script>\
			const audio = new AudioContext();\
			const tone = audio.createOscillator();\
			tone.connect(audio.destination);\
			tone.start();\
			</script></body>";
		let mut studio = Studio::new(&[("blue", blue()), ("page", page(html))]).await;
		studio.until_center([128, 0, 127, 255], &[]).await;
		let feed = studio.sources.get("page").unwrap();
		assert_eq!(feed.status(), Status::Live);
		let paint = feed.page().unwrap().paint();
		assert!(paint.is_some(), "the paint path shows");
		// Every Mac draws with Metal, which imports the page's IOSurface, and
		// Windows with Direct3D 12, which imports its D3D11 texture.
		#[cfg(any(target_os = "macos", windows))]
		assert_eq!(
			paint,
			Some(moq_scene::browser::Paint::Gpu),
			"the page is copied on the GPU"
		);

		let strip = feed.strip().unwrap().clone();
		let deadline = Instant::now().saturating_add(TIMEOUT);
		while strip.level().peak() <= 0.0 {
			assert!(Instant::now() < deadline, "the page's tone never reached the bus");
			studio.mix();
			kio::clock::sleep(Duration::from_millis(10)).await;
		}
	})
	.await;
}

/// A page arrives laid out as it painted, not only in the right colors: a
/// shared texture from a GPU whose tiling the studio's cannot read scrambles
/// its rows.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_page_keeps_its_layout() {
	local(async {
		const RED: [u8; 4] = [255, 0, 0, 255];
		const GREEN: [u8; 4] = [0, 255, 0, 255];
		// A red strip down the left fifth of the top half, over green.
		let html = "<body style='margin:0;background:rgb(0,255,0)'>\
			<div style='width:64px;height:120px;background:rgb(255,0,0)'></div></body>";
		let mut studio = Studio::new(&[("page", page(html))]).await;
		studio.until_center(GREEN, &[]).await;
		let width = studio.collection.canvas.width as usize;
		for (at, pixel) in studio.frame().into_iter().enumerate() {
			let (x, y) = (at % width, at / width);
			// The strip ends at 12.8 across and 32 down, where scaling blends
			// the two.
			let expected = match (x, y) {
				(..11, ..30) => RED,
				(15.., _) | (_, 34..) => GREEN,
				_ => continue,
			};
			assert!(near(pixel, expected), "({x}, {y}) is {pixel:?}, not {expected:?}");
		}
	})
	.await;
}

/// A page paints on whichever GPU the studio draws on, the only one that can
/// import its texture, and into memory for the software one every Windows
/// machine has.
#[tokio::test(flavor = "multi_thread")]
#[cfg(windows)]
#[ignore = "needs CEF and a GPU"]
async fn a_page_paints_on_the_studio_s_gpu() {
	use moq_scene::browser::Paint;

	local(async {
		for adapter in instance().enumerate_adapters(wgpu::Backends::DX12).await {
			let info = adapter.get_info();
			let profile = tempfile::tempdir().unwrap();
			let red = page("<body style='background:red'></body>");
			let mut studio = Studio::on_adapter(&adapter, &program(), profile.path(), &[("page", red)]).await;
			studio.until_center([255, 0, 0, 255], &[]).await;
			let paint = studio.sources.get("page").unwrap().page().unwrap().paint();
			println!("{}: {paint:?}", info.name);
			match info.device_type {
				wgpu::DeviceType::Cpu => assert!(matches!(paint, Some(Paint::Cpu(_))), "{}: {paint:?}", info.name),
				_ => assert_eq!(paint, Some(Paint::Gpu), "{}", info.name),
			}
		}
	})
	.await;
}

/// A page gets WebGL and WebGL2 contexts, and what it draws with them shows.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_webgl_page_draws() {
	local(async {
		// Red unless both contexts exist, and then green from WebGL2.
		let html = "<body style='margin:0;background:red'>\
			<canvas id=c width=320 height=240 style='display:block'></canvas><script>\
			const gl = document.getElementById('c').getContext('webgl2');\
			const gl1 = document.createElement('canvas').getContext('webgl');\
			if (gl && gl1) { gl.clearColor(0, 1, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); }\
			</script></body>";
		let mut studio = Studio::new(&[("page", page(html))]).await;
		studio.until_center(GREEN, &[]).await;
	})
	.await;
}

/// A page of deeply nested elements draws: Chromium lays them out recursively,
/// so its renderer needs the 8 MiB stack CEF asks for.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_deeply_nested_page_draws() {
	local(async {
		// Built by script, since the HTML parser stops nesting at 512.
		let html = "<body style='background:red'><script>\
			let inner = document.body;\
			for (let depth = 0; depth < 500; depth++)\
				inner = inner.appendChild(document.createElement('div'));\
			inner.textContent = 'x';\
			document.body.style.background = 'lime';\
			</script></body>";
		let mut studio = Studio::new(&[("page", page(html))]).await;
		studio.until_center(GREEN, &[]).await;
	})
	.await;
}

/// Program waits for the current paint, but a scene pad that samples for
/// just one tick can show the completed sample while asking for another.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn restoring_a_page_on_program_and_in_a_thumbnail() {
	local(async {
		let red = [255, 0, 0, 255];
		let mut studio = Studio::new(&[("back", blue()), ("page", page("<body style='background:red'>"))]).await;
		studio.until_center(red, &[]).await;
		studio.collection.scenes[0].items[1].visible = false;
		assert_eq!(studio.center(), BLUE);
		studio.collection.scenes[0].items[1].visible = true;
		assert_eq!(studio.center(), BLUE, "a retained alert must not flash on program");
		studio.until_center(red, &[]).await;

		studio.compositor.cut(&studio.collection, None).unwrap();
		studio.frame();
		let pad = Thumbnail::Scene(studio.collection.scene_id("Main").unwrap());
		studio.compositor.set_thumbnails([(pad.clone(), Detail::default())]);
		studio.frame();
		let texture = studio.compositor.thumbnail(&pad).unwrap();
		let center = (texture.height() / 2 * texture.width() + texture.width() / 2) as usize;
		assert_eq!(studio.pixels(texture)[center], red);
	})
	.await;
}

/// A click reaches the page where the preview put it, and a popup it asks for
/// opens nothing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_click_reaches_the_page() {
	local(async {
		let html = "<body style='margin:0;height:100vh;background:red' onclick=\"\
			const popup = window.open('about:blank');\
			document.body.style.background = popup ? 'green' : 'blue'\"></body>";
		let mut studio = Studio::new(&[("page", page(html))]).await;
		studio.until_center([255, 0, 0, 255], &[]).await;

		let page = studio.sources.get("page").unwrap().page().unwrap().clone();
		for down in [true, false] {
			page.send(Input::Button {
				x: 160,
				y: 120,
				button: Button::Left,
				down,
				clicks: 1,
				modifiers: Modifiers::default(),
			});
		}
		studio.until_center(BLUE, &[]).await;
		assert_eq!(studio.sources.get("page").unwrap().status(), Status::Live);
	})
	.await;
}

/// A `<select>`'s list, which CEF paints apart from the page, draws over the
/// page, and a click on it picks an option like a click on the page would.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_dropdown_draws_and_takes_clicks() {
	local(async {
		// A select across the top, whose list of lime options covers the
		// center once open; picking one turns the page blue.
		let options = "<option style='background:lime'>option</option>".repeat(12);
		let html = format!(
			"<body style='margin:0;height:100vh;background:red'>\
			<select style='width:320px;font-size:24px' onchange=\"document.body.style.background='blue'\">\
			{options}</select></body>"
		);
		let mut studio = Studio::new(&[("page", page(&html))]).await;
		studio.until_center([255, 0, 0, 255], &[]).await;

		let page = studio.sources.get("page").unwrap().page().unwrap().clone();
		let click = |x, y| {
			for down in [true, false] {
				page.send(Input::Button {
					x,
					y,
					button: Button::Left,
					down,
					clicks: 1,
					modifiers: Modifiers::default(),
				});
			}
		};
		page.send(Input::Focus(true));
		click(160, 10);
		studio.until_center(GREEN, &[]).await;
		click(160, 120);
		studio.until_center(BLUE, &[]).await;
	})
	.await;
}

/// A page's own handler takes Undo's shortcut before the browser's command,
/// as an editor with its own history needs.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_page_takes_its_own_shortcuts() {
	local(async {
		let html = "<body style='margin:0;height:100vh;background:red' tabindex=0 onkeydown=\"\
			if (event.keyCode == 90 && (event.metaKey || event.ctrlKey)) {\
			event.preventDefault(); document.body.style.background = 'blue' }\"></body>";
		let mut studio = Studio::new(&[("page", page(html))]).await;
		studio.until_center([255, 0, 0, 255], &[]).await;

		let page = studio.sources.get("page").unwrap().page().unwrap().clone();
		page.send(Input::Focus(true));
		for down in [true, false] {
			page.send(Input::Button {
				x: 160,
				y: 120,
				button: Button::Left,
				down,
				clicks: 1,
				modifiers: Modifiers::default(),
			});
		}
		// Undo: Command-Z on a Mac.
		let modifiers = Modifiers {
			ctrl: cfg!(not(target_os = "macos")),
			meta: cfg!(target_os = "macos"),
			..Default::default()
		};
		for down in [true, false] {
			page.send(Input::Key {
				code: b'Z'.into(),
				down,
				modifiers,
			});
		}
		studio.until_center(BLUE, &[]).await;
	})
	.await;
}

/// A shifted key reaches the page's keydown as the character it types, as a
/// `?` shortcut needs.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_shifted_key_is_its_character() {
	local(async {
		// Green once `?` is pressed, then blue once `!` is.
		let html = "<body style='margin:0;height:100vh;background:red' tabindex=0 onkeydown=\"\
			if (event.key == '?') document.body.style.background = 'lime';\
			if (event.key == '!' && document.body.style.background == 'lime') \
			document.body.style.background = 'blue'\"></body>";
		let mut studio = Studio::new(&[("page", page(html))]).await;
		studio.until_center([255, 0, 0, 255], &[]).await;

		let page = studio.sources.get("page").unwrap().page().unwrap().clone();
		page.send(Input::Focus(true));
		for down in [true, false] {
			page.send(Input::Button {
				x: 160,
				y: 120,
				button: Button::Left,
				down,
				clicks: 1,
				modifiers: Modifiers::default(),
			});
		}
		let shift = Modifiers {
			shift: true,
			..Default::default()
		};
		let key = |code: u8| {
			for down in [true, false] {
				page.send(Input::Key {
					code: code.into(),
					down,
					modifiers: shift,
				});
			}
		};
		// The US layout's `/` key, then `1`.
		key(0xbf);
		studio.until_center(GREEN, &[]).await;
		key(b'1');
		studio.until_center(BLUE, &[]).await;
	})
	.await;
}

/// Copy and Cut put the page's selection on the clipboard, and Cut deletes it
/// from the page. A password field's text is never taken.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn copy_and_cut_reach_the_clipboard() {
	local(async {
		// A text box over the whole page, then a password field and a second
		// text box below it. The page turns yellow once the first is
		// selected, blue and white once the password is selected and typed
		// in, and aqua and lime for the same on the second. This process's id
		// tells its copies from whatever the X clipboard held before.
		let id = std::process::id();
		let html = format!(
			"<body style='margin:0;background:red'>\
			<input value='copy {id}' style='width:100vw;height:100vh;background:transparent' \
			onselect=\"document.body.style.background = 'yellow'\">\
			<input type=password value='hunter2' \
			onselect=\"document.body.style.background = 'blue'\" \
			oninput=\"document.body.style.background = 'white'\">\
			<input value='cut {id}' \
			onselect=\"document.body.style.background = 'aqua'\" \
			oninput=\"document.body.style.background = 'lime'\"></body>"
		);
		let mut studio = Studio::new(&[("page", page(&html))]).await;
		studio.until_center([255, 0, 0, 255], &[]).await;

		let page = studio.sources.get("page").unwrap().page().unwrap().clone();
		let key = |code: u8, modifiers: Modifiers| {
			for down in [true, false] {
				page.send(Input::Key {
					code: code.into(),
					down,
					modifiers,
				});
			}
		};
		// Select All: Command-A on a Mac.
		let ctrl = Modifiers {
			ctrl: cfg!(not(target_os = "macos")),
			meta: cfg!(target_os = "macos"),
			..Default::default()
		};
		let mut clipboard = Clipboard::new(studio.helper.clone());

		page.send(Input::Focus(true));
		for down in [true, false] {
			page.send(Input::Button {
				x: 160,
				y: 120,
				button: Button::Left,
				down,
				clicks: 1,
				modifiers: Modifiers::default(),
			});
		}
		// Copy is asked of the page only once it shows the selection, which
		// the renderer then has.
		key(b'A', ctrl);
		studio.until_center(YELLOW, &[]).await;
		page.send(Input::Copy);
		assert_eq!(clipboard.next().await, format!("copy {id}"));

		// Text typed after the copy shows only once the copy has come back.
		key(b'\t', Modifiers::default());
		key(b'A', ctrl);
		studio.until_center(BLUE, &[]).await;
		page.send(Input::Copy);
		page.send(Input::Text("x".into()));
		studio.until_center([255, 255, 255, 255], &[]).await;
		assert_eq!(clipboard.take(), None, "a password was copied");

		key(b'\t', Modifiers::default());
		key(b'A', ctrl);
		studio.until_center([0, 255, 255, 255], &[]).await;
		page.send(Input::Cut);
		studio.until_center(GREEN, &[]).await;
		assert_eq!(clipboard.next().await, format!("cut {id}"));
	})
	.await;
}

/// Where a page's copies land: the desktop's clipboard, where CEF copies
/// itself on macOS, on Windows, and through an X display, or else the
/// studio's, through the helper.
enum Clipboard {
	Relay(Helper),
	/// With the text it held when last read.
	Desktop(Option<String>),
}

impl Clipboard {
	fn new(helper: Helper) -> Self {
		match helper.relays_copies() {
			true => Self::Relay(helper),
			false => Self::Desktop(desktop_clipboard()),
		}
	}

	/// What a page copied since this was last asked, if anything.
	fn take(&mut self) -> Option<String> {
		match self {
			Self::Relay(helper) => helper.copied(),
			Self::Desktop(held) => {
				let text = desktop_clipboard();
				if text == *held {
					return None;
				}
				held.clone_from(&text);
				text
			}
		}
	}

	/// Wait for a page's next copy.
	async fn next(&mut self) -> String {
		let deadline = Instant::now().saturating_add(TIMEOUT);
		loop {
			if let Some(text) = self.take() {
				return text;
			}
			assert!(Instant::now() < deadline, "the copy never landed");
			kio::clock::sleep(Duration::from_millis(30)).await;
		}
	}
}

/// The pasteboard's text, as a paste takes it: none when it holds no text.
#[cfg(target_os = "macos")]
fn desktop_clipboard() -> Option<String> {
	let pasted = std::process::Command::new("pbpaste").output().unwrap();
	assert!(pasted.status.success());
	Some(String::from_utf8(pasted.stdout).unwrap()).filter(|text| !text.is_empty())
}

/// The clipboard's text, as a paste takes it: none when it holds no text.
#[cfg(windows)]
fn desktop_clipboard() -> Option<String> {
	let deadline = Instant::now().saturating_add(TIMEOUT);
	loop {
		match arboard::Clipboard::new().unwrap().get_text() {
			Ok(text) => return Some(text),
			Err(arboard::Error::ContentNotAvailable) => return None,
			// The page is copying to it, or another program is. Each read
			// already waits a while for it.
			Err(arboard::Error::ClipboardOccupied) => {
				assert!(
					Instant::now() < deadline,
					"another program, or a locked desktop, holds the clipboard"
				);
			}
			Err(err) => panic!("cannot read the clipboard: {err}"),
		}
	}
}

/// The X clipboard's text, as a paste takes it: none with no owner, or one
/// offering no text.
#[cfg(target_os = "linux")]
fn desktop_clipboard() -> Option<String> {
	use x11rb::connection::Connection;
	use x11rb::protocol::Event;
	use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, CreateWindowAux, WindowClass};

	let (connection, screen) = x11rb::connect(None).expect("the X display");
	let root = connection.setup().roots[screen].root;
	let window = connection.generate_id().unwrap();
	connection
		.create_window(
			0,
			window,
			root,
			0,
			0,
			1,
			1,
			0,
			WindowClass::INPUT_ONLY,
			0,
			&CreateWindowAux::new(),
		)
		.unwrap();
	let atom = |name: &[u8]| connection.intern_atom(false, name).unwrap().reply().unwrap().atom;
	let (selection, text, property) = (atom(b"CLIPBOARD"), atom(b"UTF8_STRING"), atom(b"MOQ_STUDIO_PASTE"));
	connection
		.convert_selection(window, selection, text, property, x11rb::CURRENT_TIME)
		.unwrap();
	connection.flush().unwrap();
	loop {
		if let Event::SelectionNotify(notify) = connection.wait_for_event().unwrap()
			&& notify.requestor == window
		{
			if notify.property == x11rb::NONE {
				return None;
			}
			let value = connection
				.get_property(true, window, property, AtomEnum::ANY, 0, u32::MAX)
				.unwrap()
				.reply()
				.unwrap()
				.value;
			return Some(String::from_utf8(value).unwrap());
		}
	}
}

/// A page that closes itself fails its own source and leaves the canvas,
/// while the page beside it in the same helper keeps drawing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_page_that_closes_itself_fails_alone() {
	local(async {
		let closer = page("<body><script>addEventListener('load', () => window.close())</script></body>");
		let red = page("<body style='background:red'></body>");
		let mut studio = Studio::new(&[("red", red), ("closer", closer)]).await;
		let reason = studio.until_failed("closer").await;
		assert!(reason.contains("closed itself"), "{reason}");
		studio.until_center([255, 0, 0, 255], &["closer"]).await;
	})
	.await;
}

/// A page whose renderer crashes on its first navigation fails its own
/// source, while everything else keeps drawing. A crash of the helper every
/// page shares fails them all and nothing else, and a reload starts a new one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_crash_while_loading_drops_only_its_source() {
	local(async {
		let crash = Source::Browser {
			url: "chrome://crash".into(),
			width: 320,
			height: 240,
		};
		let red = page("<body style='background:red'></body>");
		let mut studio = Studio::new(&[("blue", blue()), ("browser", red), ("renderer", crash)]).await;

		let reason = studio.until_failed("renderer").await;
		assert!(reason.contains("renderer"), "{reason}");

		studio.until_center([255, 0, 0, 255], &["renderer"]).await;
		let helper = helper(std::process::id()).expect("the page's helper is running");
		kill(helper, "-KILL");
		let reason = studio.until_failed("browser").await;
		assert!(reason.contains("browser process exited"), "{reason}");

		assert_eq!(studio.sources.get("blue").unwrap().status(), Status::Live);
		studio.until_center(BLUE, &["renderer", "browser"]).await;

		studio.reload("browser");
		studio.until_center([255, 0, 0, 255], &["renderer"]).await;
	})
	.await;
}

/// A page whose renderer crashes after it has drawn fails its source,
/// leaves the canvas, and no longer reports a paint path, and a reload draws
/// it again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_crash_after_drawing_leaves_the_canvas() {
	local(async {
		// Red once all its workers run, which mark its renderer.
		let red = page(&format!(
			"<body><script>let left = {WORKERS};\
			for (let i = left; i > 0; i--) new Worker('data:text/javascript,postMessage(0)').onmessage = () => {{\
				if (--left == 0) document.body.style.background = 'red';\
			}};</script></body>"
		));
		let mut studio = Studio::new(&[("blue", blue()), ("page", red)]).await;
		studio.until_center([255, 0, 0, 255], &[]).await;

		// Abort the page's renderer as a failed assertion would: a crash that
		// dumps core. (V8 takes a SIGSEGV that no fault raised and carries on.)
		// Leave alone the spare one CEF keeps ready, which the reload may get:
		// were it aborted too, the new page would fail with that crash.
		let helper = helper(std::process::id()).expect("the page's helper is running");
		kill(crowded(helper), "-ABRT");
		let reason = studio.until_failed("page").await;
		assert!(reason.contains("renderer"), "{reason}");
		studio.until_center(BLUE, &["page"]).await;
		let page = studio.sources.get("page").unwrap().page().unwrap();
		assert_eq!(page.paint(), None, "a stopped page paints nothing");

		studio.reload("page");
		studio.until_center([255, 0, 0, 255], &[]).await;
	})
	.await;
}

/// How many workers a page starts for [`crowded`] to find its renderer, more
/// than the threads a renderer runs by itself.
const WORKERS: usize = 32;

/// The renderer under `helper` of the page that started [`WORKERS`], each a
/// thread of its own.
fn crowded(helper: u32) -> u32 {
	let renderers = renderers(helper).into_iter().map(|pid| (threads(pid), pid));
	let (threads, pid) = renderers.max().expect("the page has a renderer");
	assert!(threads > WORKERS, "renderer {pid} runs only {threads} threads");
	pid
}

/// How many threads process `pid` runs.
#[cfg(target_os = "linux")]
fn threads(pid: u32) -> usize {
	std::fs::read_dir(format!("/proc/{pid}/task")).map_or(0, Iterator::count)
}

/// How many threads process `pid` runs.
#[cfg(target_os = "macos")]
fn threads(pid: u32) -> usize {
	// A line for each thread, after the header.
	let listed = std::process::Command::new("ps")
		.args(["-M", "-p", &pid.to_string()])
		.output()
		.unwrap();
	String::from_utf8_lossy(&listed.stdout).lines().skip(1).count()
}

/// How many threads process `pid` runs.
#[cfg(windows)]
fn threads(pid: u32) -> usize {
	let script = format!("(Get-Process -Id {pid}).Threads.Count");
	let listed = std::process::Command::new("powershell")
		.args(["-NoProfile", "-NonInteractive", "-Command", &script])
		.output()
		.unwrap();
	String::from_utf8_lossy(&listed.stdout).trim().parse().unwrap_or(0)
}

/// Send process `pid` `signal`.
#[cfg(unix)]
fn kill(pid: u32, signal: &str) {
	let killed = std::process::Command::new("kill")
		.args([signal, &pid.to_string()])
		.status();
	assert!(killed.unwrap().success());
}

/// End process `pid` at once, there being no signals.
#[cfg(windows)]
fn kill(pid: u32, _: &str) {
	let killed = std::process::Command::new("taskkill")
		.args(["/F", "/PID", &pid.to_string()])
		.stdout(std::process::Stdio::null())
		.status();
	assert!(killed.unwrap().success());
}

/// A page's renderer runs in Chromium's sandbox, so a page that exploits it
/// still cannot read a file of the studio's user, which the helper can.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_renderer_cannot_read_the_user_s_files() {
	local(async {
		let dir = tempfile::tempdir().unwrap();
		let secret = std::fs::canonicalize(dir.path()).unwrap().join("stream-key");
		std::fs::write(&secret, "hunter2").unwrap();
		let red = page("<body style='background:red'></body>");
		let mut studio = Studio::new(&[("page", red)]).await;
		studio.until_center([255, 0, 0, 255], &[]).await;

		let helper = helper(std::process::id()).expect("the page's helper is running");
		assert!(can_read(helper, &secret), "the helper reads the user's files");
		let renderers = renderers(helper);
		assert!(!renderers.is_empty(), "the page has a renderer");
		for renderer in renderers {
			#[cfg(windows)]
			until_untrusted(renderer).await;
			assert!(
				!can_read(renderer, &secret),
				"renderer {renderer} reads {}",
				secret.display()
			);
		}
	})
	.await;
}

/// Wait until renderer `pid` has dropped to untrusted integrity. Chromium
/// starts a spare renderer once a page is up, and each gives up the integrity
/// it starts with only when it is ready to run a page.
#[cfg(windows)]
async fn until_untrusted(pid: u32) {
	let token = token(pid);
	let deadline = Instant::now().saturating_add(TIMEOUT);
	while !untrusted(&token) {
		assert!(Instant::now() < deadline, "renderer {pid} never became untrusted");
		kio::clock::sleep(Duration::from_millis(30)).await;
	}
}

/// Process `pid`'s primary token.
#[cfg(windows)]
fn token(pid: u32) -> std::os::windows::io::OwnedHandle {
	use std::io;
	use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

	use windows_sys::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
	use windows_sys::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};

	// SAFETY: both calls give us new handles on success.
	unsafe {
		let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
		assert!(!process.is_null(), "process {pid}: {}", io::Error::last_os_error());
		let process = OwnedHandle::from_raw_handle(process);
		let mut token = std::ptr::null_mut();
		let opened = OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut token);
		assert_ne!(opened, 0, "token of {pid}: {}", io::Error::last_os_error());
		OwnedHandle::from_raw_handle(token)
	}
}

/// Whether `token` has untrusted integrity.
#[cfg(windows)]
fn untrusted(token: &std::os::windows::io::OwnedHandle) -> bool {
	use std::os::windows::io::AsRawHandle;

	use windows_sys::Win32::Security::{
		GetTokenInformation, IsWellKnownSid, SECURITY_MAX_SID_SIZE, TOKEN_MANDATORY_LABEL, TokenIntegrityLevel,
		WinUntrustedLabelSid,
	};

	#[repr(C)]
	struct Integrity {
		label: TOKEN_MANDATORY_LABEL,
		sid: [u8; SECURITY_MAX_SID_SIZE as usize],
	}
	let mut integrity = std::mem::MaybeUninit::<Integrity>::uninit();
	// SAFETY: the output holds the label and its variable-length SID. Only
	// read the label after success, with the SID still in place.
	unsafe {
		let got = GetTokenInformation(
			token.as_raw_handle(),
			TokenIntegrityLevel,
			integrity.as_mut_ptr().cast(),
			size_of::<Integrity>() as u32,
			&mut 0,
		);
		assert_ne!(got, 0, "{}", std::io::Error::last_os_error());
		let sid = (*integrity.as_ptr()).label.Label.Sid;
		IsWellKnownSid(sid, WinUntrustedLabelSid) != 0
	}
}

/// Open the test file with the process's primary token. Only access denied
/// counts as a blocked read, and only with Chromium's locked-down token.
#[cfg(windows)]
fn can_read(pid: u32, path: &Path) -> bool {
	use std::io;
	use std::os::windows::io::AsRawHandle;

	use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
	use windows_sys::Win32::Security::{ImpersonateLoggedOnUser, IsTokenRestricted, RevertToSelf};

	let token = token(pid);
	// SAFETY: the primary token is live. Only this thread changes identity,
	// synchronously for one open, reverting before checking the result.
	let opened = unsafe {
		assert_ne!(
			ImpersonateLoggedOnUser(token.as_raw_handle()),
			0,
			"{}",
			io::Error::last_os_error()
		);
		let opened = std::fs::File::open(path);
		assert_ne!(RevertToSelf(), 0, "{}", io::Error::last_os_error());
		opened
	};
	let Err(err) = opened else { return true };
	assert_eq!(err.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32), "{err}");
	// SAFETY: the token is live.
	let restricted = unsafe { IsTokenRestricted(token.as_raw_handle()) };
	assert_ne!(restricted, 0, "unrestricted token of {pid}");
	assert!(untrusted(&token), "expected untrusted integrity for {pid}");
	false
}

/// Whether process `pid` can reach the file at `path`: whether it is there
/// under the process's root, looked through from `/proc`. Chromium's
/// namespace sandbox moves a renderer's root to the `fdinfo` directory of a
/// thread that has since exited, where every lookup finds no such process.
#[cfg(target_os = "linux")]
fn can_read(pid: u32, path: &Path) -> bool {
	let under = Path::new("/proc")
		.join(pid.to_string())
		.join("root")
		.join(path.strip_prefix("/").unwrap());
	match std::fs::metadata(&under) {
		Ok(_) => true,
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
		Err(err) if err.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error()) => false,
		Err(err) => panic!("cannot look through {}: {err}", under.display()),
	}
}

/// Whether process `pid` may read the file at `path`, as its Seatbelt
/// sandbox, if any, decides.
#[cfg(target_os = "macos")]
fn can_read(pid: u32, path: &Path) -> bool {
	use std::ffi::{CString, c_char, c_int};
	use std::os::unix::ffi::OsStrExt;

	unsafe extern "C" {
		/// libsystem_sandbox's query of a process's sandbox: 0 if it allows
		/// the operation, 1 if it denies it, -1 on failure.
		fn sandbox_check(pid: c_int, operation: *const c_char, filter: c_int, ...) -> c_int;
	}
	const SANDBOX_FILTER_PATH: c_int = 1;
	// Asked, not attempted, so nothing is logged as a violation.
	const SANDBOX_CHECK_NO_REPORT: c_int = 0x4000_0000;

	let path = CString::new(path.as_os_str().as_bytes()).unwrap();
	// SAFETY: a path filter takes one C string, which outlives the call.
	let denied = unsafe {
		sandbox_check(
			pid as c_int,
			c"file-read-data".as_ptr(),
			SANDBOX_FILTER_PATH | SANDBOX_CHECK_NO_REPORT,
			path.as_ptr(),
		)
	};
	assert!(denied >= 0, "cannot ask process {pid}'s sandbox");
	denied == 0
}

/// Cookies, even one without an expiry, survive a reload of the page and a
/// restart of the studio, since every page keeps them in one profile on disk.
/// A second studio on the profile while it is in use fails its pages saying
/// why, and leaves the first one's drawing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn cookies_survive_a_restart() {
	local(async {
		// Red until it has seen its cookie, then green.
		let url = serve(
			"<body style='margin:0'><script>\
			document.body.style.background = document.cookie.includes('login=1') ? 'lime' : 'red';\
			document.cookie = 'login=1';\
			</script></body>",
		)
		.await;
		let page = Source::Browser {
			url,
			width: 320,
			height: 240,
		};
		let profile = tempfile::tempdir().unwrap();
		let mut studio = Studio::on(profile.path(), &[("page", page.clone())]).await;
		studio.until_center([255, 0, 0, 255], &[]).await;
		studio.reload("page");
		studio.until_center(GREEN, &[]).await;

		let second = Studio::on(profile.path(), &[("page", page.clone())]).await;
		let reason = second.until_failed("page").await;
		assert!(reason.contains("another studio"), "{reason}");
		drop(second);
		studio.until_center(GREEN, &[]).await;
		studio.helper.stop();
		studio.reload("page");
		studio.until_center(GREEN, &[]).await;
		studio.helper.close();
		studio.reload("page");
		assert!(studio.until_failed("page").await.contains("the studio is stopping"));
		drop(studio);

		let mut studio = Studio::on(profile.path(), &[("page", page)]).await;
		studio.until_center(GREEN, &[]).await;
	})
	.await;
}

const GREEN: [u8; 4] = [0, 255, 0, 255];
const YELLOW: [u8; 4] = [255, 255, 0, 255];

/// Serve `html` over HTTP on loopback to every request, returning its URL,
/// since a cookie needs an origin a `data:` page lacks.
async fn serve(html: &'static str) -> String {
	use tokio::io::{AsyncReadExt, AsyncWriteExt};

	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let url = format!("http://{}/", listener.local_addr().unwrap());
	tokio::spawn(async move {
		loop {
			let Ok((mut stream, _)) = listener.accept().await else {
				return;
			};
			tokio::spawn(async move {
				// The request, up to the blank line that ends its headers.
				let mut request = Vec::new();
				let mut buffer = [0; 1024];
				while !request.ends_with(b"\r\n\r\n") {
					match stream.read(&mut buffer).await {
						Ok(0) | Err(_) => return,
						Ok(read) => request.extend_from_slice(&buffer[..read]),
					}
				}
				let response = format!(
					"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
					html.len()
				);
				let _ = stream.write_all(response.as_bytes()).await;
			});
		}
	});
	url
}

/// The helper requests only what its pages load: nothing of its own, such as
/// component updates, a spellcheck dictionary, the network time, or
/// autofill's guesses at a page's text field.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn the_helper_requests_only_its_pages() {
	use tokio::io::AsyncBufReadExt;

	// Everything off loopback goes through this proxy, which answers nothing
	// and keeps each request's first line: `CONNECT host:443` for HTTPS, or
	// the method and URL. Chromium sends loopback past a proxy, so the page
	// still loads.
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let proxy = listener.local_addr().unwrap();
	let requests = Arc::new(Mutex::new(Vec::new()));
	tokio::spawn({
		let requests = requests.clone();
		async move {
			while let Ok((stream, _)) = listener.accept().await {
				// Chromium opens connections before it needs them, so one that
				// says nothing must not hold up the next.
				let requests = requests.clone();
				tokio::spawn(async move {
					let mut line = String::new();
					if tokio::io::BufReader::new(stream).read_line(&mut line).await.is_ok() {
						requests.lock().unwrap().push(line.trim_end().to_string());
					}
				});
			}
		}
	});
	let dir = tempfile::tempdir().unwrap();
	let profile = dir.path().join("profile");
	let program = proxied(&proxy.to_string(), dir.path(), &profile);

	local(async {
		let url = serve("<body style='margin:0;background:lime'><textarea autofocus></textarea></body>").await;
		let page = Source::Browser {
			url,
			width: 320,
			height: 240,
		};
		let mut studio = Studio::start(&program, &profile, &[("page", page)]).await;
		studio.until_center(GREEN, &[]).await;
		// The browser asks for what it wants as it starts and as the page
		// loads, so every request seen had begun by the time the page drew.
		kio::clock::sleep(Duration::from_secs(2)).await;
	})
	.await;
	assert_eq!(std::mem::take(&mut *requests.lock().unwrap()), Vec::<String>::new());

	// A page off loopback does reach the proxy, so silence means something.
	local(async {
		let page = Source::Browser {
			url: "http://moq.invalid/".into(),
			width: 320,
			height: 240,
		};
		let studio = Studio::start(&program, &profile, &[("page", page)]).await;
		studio.until_failed("page").await;
	})
	.await;
	let requests = requests.lock().unwrap();
	assert!(
		requests.iter().any(|request| request.contains("moq.invalid")),
		"the helper passed the proxy by: {requests:?}"
	);
}

/// A helper on `profile` that sends its requests to `proxy`: a script in
/// `dir` that adds the switch.
#[cfg(unix)]
fn proxied(proxy: &str, dir: &Path, _: &Path) -> PathBuf {
	use std::os::unix::fs::PermissionsExt;

	let wrapper = dir.join("helper");
	let script = format!(
		"#!/bin/sh\nexec '{}' \"$@\" --proxy-server=http://{proxy}\n",
		program().display()
	);
	std::fs::write(&wrapper, script).unwrap();
	std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
	wrapper
}

/// A helper on `profile` that sends its requests to `proxy`, by the profile's
/// own setting: a script between the two would be the process the studio
/// takes textures from.
#[cfg(windows)]
fn proxied(proxy: &str, _: &Path, profile: &Path) -> PathBuf {
	let preferences = profile.join("Default");
	std::fs::create_dir_all(&preferences).unwrap();
	std::fs::write(
		preferences.join("Preferences"),
		format!(r#"{{"proxy":{{"mode":"fixed_servers","server":"{proxy}"}}}}"#),
	)
	.unwrap();
	program()
}

/// Where [`a_studio_that_dies`] keeps its pages' profile, which also tells it
/// to run.
const DYING: &str = "MOQ_STUDIO_TEST_DYING_PROFILE";

/// A helper exits, with every process CEF started, once its studio dies
/// without stopping it, as a crashed studio or a timed-out test does. That
/// holds even while CEF is still starting, which can last for good, as on a
/// display that never answers.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_helper_exits_with_its_studio() {
	let profile = tempfile::tempdir().unwrap();
	let stall = stall(profile.path());
	let studio = Dying::start(profile.path());
	let helper = until_stalled(&stall, studio.0.id(), profile.path()).await;
	drop(studio);
	until_gone(helper).await;
}

/// The same once a page is up, when CEF has started every process it does.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_helper_exits_with_its_studio_and_its_pages() {
	let profile = tempfile::tempdir().unwrap();
	let studio = Dying::start(profile.path());
	let deadline = Instant::now().saturating_add(TIMEOUT);
	let helper = loop {
		if let Some(helper) = helper(studio.0.id())
			&& !renderers(helper).is_empty()
		{
			break helper;
		}
		assert!(Instant::now() < deadline, "the page never got a renderer");
		kio::clock::sleep(Duration::from_millis(30)).await;
	};
	assert!(group(helper).len() > 1, "the helper leads CEF's processes");
	drop(studio);
	until_gone(helper).await;
}

/// A studio of its own process, running [`a_studio_that_dies`]. Killed and
/// reaped once dropped, so a failing test leaves none waiting forever.
struct Dying(std::process::Child);

impl Dying {
	fn start(profile: &Path) -> Self {
		Self(
			std::process::Command::new(std::env::current_exe().unwrap())
				.args(["--exact", "a_studio_that_dies", "--ignored"])
				.env(DYING, profile)
				.stdout(std::process::Stdio::null())
				.spawn()
				.unwrap(),
		)
	}
}

impl Drop for Dying {
	fn drop(&mut self) {
		let _ = self.0.kill();
		let _ = self.0.wait();
	}
}

/// Wait until `helper` and every process CEF started for it are gone.
async fn until_gone(helper: u32) {
	let deadline = Instant::now().saturating_add(TIMEOUT);
	loop {
		let left = group(helper);
		if left.is_empty() {
			return;
		}
		assert!(Instant::now() < deadline, "{left:?} outlived the studio");
		kio::clock::sleep(Duration::from_millis(30)).await;
	}
}

/// Not a test alone: the studio [`a_helper_exits_with_its_studio`] starts and
/// kills, which opens a page and waits.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by a_helper_exits_with_its_studio"]
async fn a_studio_that_dies() {
	let Some(profile) = std::env::var_os(DYING) else {
		return;
	};
	local(async {
		let _studio = Studio::on(Path::new(&profile), &[("page", page("<body></body>"))]).await;
		std::future::pending::<()>().await;
	})
	.await;
}

/// A studio stops a helper still starting CEF without waiting for it to
/// finish starting, which can take forever.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs CEF and a GPU; run by just render-sw, and on macOS by macos.yml"]
async fn a_helper_stops_while_starting() {
	local(async {
		let profile = tempfile::tempdir().unwrap();
		let stall = stall(profile.path());
		let studio = Studio::on(profile.path(), &[("page", page("<body></body>"))]).await;
		until_stalled(&stall, std::process::id(), profile.path()).await;
		drop(studio);
	})
	.await;
}

/// Leave CEF stuck starting on `profile` while the returned file is open: it
/// reads the profile's `Local State` before `initialize` returns, and a FIFO
/// with a writer and nothing written blocks that read.
#[cfg(unix)]
fn stall(profile: &Path) -> std::fs::File {
	let state = profile.join("Local State");
	let made = std::process::Command::new("mkfifo").arg(&state).status().unwrap();
	assert!(made.success());
	// Read and write, which Linux opens without waiting for a reader.
	std::fs::OpenOptions::new().read(true).write(true).open(state).unwrap()
}

/// Wait until `studio`'s helper is stuck reading [`stall`]'s FIFO in
/// `profile`, and return the helper.
#[cfg(unix)]
async fn until_stalled(_: &std::fs::File, studio: u32, profile: &Path) -> u32 {
	let state = std::fs::canonicalize(profile).unwrap().join("Local State");
	let deadline = Instant::now().saturating_add(TIMEOUT);
	loop {
		if let Some(helper) = helper(studio)
			&& open_files(helper).contains(&state)
		{
			return helper;
		}
		assert!(Instant::now() < deadline, "no helper reads {}", state.display());
		kio::clock::sleep(Duration::from_millis(30)).await;
	}
}

/// How many readers a pipe standing in for the profile's `Local State` holds.
#[cfg(windows)]
type Stall = Arc<std::sync::atomic::AtomicUsize>;

/// Leave CEF stuck starting on `profile` for this test: it reads the
/// profile's `Local State` before `initialize` returns, and a link to a pipe
/// nothing is written to blocks that read.
#[cfg(windows)]
fn stall(profile: &Path) -> Stall {
	use std::sync::atomic::Ordering;

	use tokio::io::AsyncReadExt;
	use tokio::net::windows::named_pipe::ServerOptions;

	static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
	let name = format!(
		r"\\.\pipe\moq-studio-stall-{}-{}",
		std::process::id(),
		NEXT.fetch_add(1, Ordering::Relaxed)
	);
	let held = Stall::default();
	// CEF opens the file more than once, first to see that it is there.
	for _ in 0..8 {
		let mut pipe = ServerOptions::new().create(&name).unwrap();
		let held = held.clone();
		tokio::spawn(async move {
			while pipe.connect().await.is_ok() {
				held.fetch_add(1, Ordering::Relaxed);
				// Ends once the reader closes its end.
				let _ = pipe.read(&mut [0]).await;
				held.fetch_sub(1, Ordering::Relaxed);
				pipe.disconnect().unwrap();
			}
		});
	}
	std::os::windows::fs::symlink_file(&name, profile.join("Local State")).unwrap();
	held
}

/// Wait until `studio`'s helper is stuck reading [`stall`]'s pipe, and return
/// the helper.
#[cfg(windows)]
async fn until_stalled(stall: &Stall, studio: u32, _: &Path) -> u32 {
	let held = || stall.load(std::sync::atomic::Ordering::Relaxed) > 0;
	let deadline = Instant::now().saturating_add(TIMEOUT);
	loop {
		// Held across the listing, not only opened to see that it is there.
		if held()
			&& let Some(helper) = helper(studio)
			&& held()
		{
			return helper;
		}
		assert!(Instant::now() < deadline, "no helper reads the profile's Local State");
		kio::clock::sleep(Duration::from_millis(30)).await;
	}
}

/// The files process `pid` holds open.
#[cfg(target_os = "linux")]
fn open_files(pid: u32) -> Vec<PathBuf> {
	let fds = std::fs::read_dir(format!("/proc/{pid}/fd"))
		.into_iter()
		.flatten()
		.flatten();
	fds.filter_map(|fd| std::fs::read_link(fd.path()).ok()).collect()
}

/// The files process `pid` holds open.
#[cfg(target_os = "macos")]
fn open_files(pid: u32) -> Vec<PathBuf> {
	// One field per line, each a letter and its value: `n` is a file's name.
	let listed = std::process::Command::new("lsof")
		.args(["-n", "-Fn", "-p", &pid.to_string()])
		.output()
		.unwrap();
	String::from_utf8_lossy(&listed.stdout)
		.lines()
		.filter_map(|line| line.strip_prefix('n'))
		.map(PathBuf::from)
		.collect()
}

/// The one helper `studio` still runs: a child started with the helper's
/// argument.
fn helper(studio: u32) -> Option<u32> {
	processes()
		.into_iter()
		.find(|process| process.parent == studio && process.args.iter().any(|arg| arg == b"--moq-browser-helper"))
		.map(|process| process.pid)
}

/// The renderers under `helper`.
fn renderers(helper: u32) -> Vec<u32> {
	let processes = processes();
	family(helper, &processes)
		.into_iter()
		.filter(|&pid| is_renderer(pid, &processes))
		.collect()
}

/// `helper` and every process under it that still runs: its process group,
/// which CEF's processes join.
#[cfg(unix)]
fn group(helper: u32) -> Vec<u32> {
	let processes = processes().into_iter();
	processes
		.filter(|process| process.group == helper)
		.map(|process| process.pid)
		.collect()
}

/// `helper` and every process under it that still runs. A process on Windows
/// keeps its parent's ID once the parent is gone.
#[cfg(windows)]
fn group(helper: u32) -> Vec<u32> {
	let processes = processes();
	let mut family = family(helper, &processes);
	family.retain(|pid| processes.iter().any(|process| process.pid == *pid));
	family
}

/// `helper`, then every process under it.
fn family(helper: u32, processes: &[Process]) -> Vec<u32> {
	let mut family = vec![helper];
	let mut at = 0;
	while let Some(&parent) = family.get(at) {
		family.extend(
			processes
				.iter()
				.filter(|process| process.parent == parent)
				.map(|process| process.pid),
		);
		at += 1;
	}
	family
}

/// Whether `pid` is a renderer. CEF forks them from its zygote, whose
/// arguments they keep, so they are told apart by the compositor thread every
/// renderer runs.
#[cfg(target_os = "linux")]
fn is_renderer(pid: u32, _: &[Process]) -> bool {
	let threads = std::fs::read_dir(format!("/proc/{pid}/task"))
		.into_iter()
		.flatten()
		.flatten();
	threads
		.filter_map(|thread| std::fs::read_to_string(thread.path().join("comm")).ok())
		.any(|name| name.trim_end() == "Compositor")
}

/// Whether `pid` is a renderer, which macOS and Windows start with its type in
/// its arguments, having no zygote.
#[cfg(any(target_os = "macos", windows))]
fn is_renderer(pid: u32, processes: &[Process]) -> bool {
	processes
		.iter()
		.any(|process| process.pid == pid && process.args.iter().any(|arg| arg == b"--type=renderer"))
}

struct Process {
	pid: u32,
	parent: u32,
	#[cfg(unix)]
	group: u32,
	args: Vec<Vec<u8>>,
}

/// Every process running, leaving out the dead ones waiting to be reaped. A
/// path with a space splits into several arguments, which no test looks at.
#[cfg(target_os = "macos")]
fn processes() -> Vec<Process> {
	let listed = std::process::Command::new("ps")
		.args(["-axww", "-o", "pid=,ppid=,pgid=,stat=,command="])
		.output()
		.unwrap();
	String::from_utf8_lossy(&listed.stdout)
		.lines()
		.filter_map(|line| {
			let mut fields = line.split_whitespace();
			let pid = fields.next()?.parse().ok()?;
			let parent = fields.next()?.parse().ok()?;
			let group = fields.next()?.parse().ok()?;
			if fields.next()?.starts_with('Z') {
				return None;
			}
			let args = fields.map(|arg| arg.as_bytes().to_vec()).collect();
			Some(Process {
				pid,
				parent,
				group,
				args,
			})
		})
		.collect()
}

/// Every process running. A path with a space splits into several arguments,
/// which no test looks at.
#[cfg(windows)]
fn processes() -> Vec<Process> {
	let script = "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) $($_.ParentProcessId) $($_.CommandLine)\" }";
	let listed = std::process::Command::new("powershell")
		.args(["-NoProfile", "-NonInteractive", "-Command", script])
		.output()
		.unwrap();
	assert!(listed.status.success());
	String::from_utf8_lossy(&listed.stdout)
		.lines()
		.filter_map(|line| {
			let mut fields = line.split_whitespace();
			Some(Process {
				pid: fields.next()?.parse().ok()?,
				parent: fields.next()?.parse().ok()?,
				args: fields.map(|arg| arg.as_bytes().to_vec()).collect(),
			})
		})
		.collect()
}

/// Every process running, leaving out the dead ones waiting to be reaped.
#[cfg(target_os = "linux")]
fn processes() -> Vec<Process> {
	let Ok(entries) = std::fs::read_dir("/proc") else {
		return Vec::new();
	};
	entries
		.flatten()
		.filter_map(|entry| {
			let pid = entry.file_name().to_str()?.parse().ok()?;
			let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
			// The state, parent, and group follow the parenthesized command.
			let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
			if fields.next()? == "Z" {
				return None;
			}
			let parent = fields.next()?.parse().ok()?;
			let group = fields.next()?.parse().ok()?;
			let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
			let args = cmdline.split(|byte| *byte == 0).map(<[u8]>::to_vec).collect();
			Some(Process {
				pid,
				parent,
				group,
				args,
			})
		})
		.collect()
}
