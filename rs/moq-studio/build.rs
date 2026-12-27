//! Rasterizes the app icon, `packaging/live.kixel.studio.svg`, into the RGBA
//! pixels the window's icon takes, and for a macOS target into the `.icns`
//! the app bundle names. Packs the kit's Lucide icons into a texture atlas.
//!
//! For a Windows target, it draws the icon into `moq-studio.ico`, which the
//! installer takes too, and embeds it with the version and
//! `moq-studio.manifest`.
//!
//! With `cef` on Linux, the binary loads `libcef.so` when it starts: from
//! beside itself, where a package installs the CEF runtime, or else from
//! `CEF_PATH` when the build has one, as the dev shell does. mbx cannot cache a
//! link given those rpaths, so `STUDIO_NO_CEF_RPATH=1` leaves them out in
//! the dev shell, whose linker already adds one for each Nix store library.
//!
//! With `cef` on Windows, it stages CEF's sandbox bootstrap beside the studio.

use std::path::{Path, PathBuf};

/// The icon's edge in pixels: what a title bar, task switcher, or Dock draws
/// at most, scaled down from there.
const ICON_SIZE: u32 = 256;

fn main() {
	icon();
	manifest();
	atlas();

	println!("cargo::rerun-if-env-changed=CEF_PATH");
	if std::env::var_os("CARGO_FEATURE_CEF").is_none() {
		return;
	}
	match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
		Ok("linux") => {}
		#[cfg(all(windows, feature = "cef"))]
		Ok("windows") => {
			bootstrap();
			return;
		}
		#[cfg(not(all(windows, feature = "cef")))]
		Ok("windows") => panic!("building the CEF sandbox helper requires the Windows MSVC tools"),
		_ => return,
	}
	println!("cargo::rerun-if-env-changed=STUDIO_NO_CEF_RPATH");
	if std::env::var_os("STUDIO_NO_CEF_RPATH").is_some_and(|value| value == "1") {
		return;
	}
	println!("cargo::rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
	if let Some(dir) = std::env::var_os("CEF_PATH").filter(|dir| Path::new(dir).join("libcef.so").exists()) {
		println!("cargo::rustc-link-arg-bins=-Wl,-rpath,{}", Path::new(&dir).display());
	}
}

/// CEF loads the DLL with the same stem as its executable. Use the bootstrap
/// from the same distribution as libcef.dll, beside the runtime files that
/// cef-dll-sys copies into the profile directory.
#[cfg(all(windows, feature = "cef"))]
fn bootstrap() {
	let cef = PathBuf::from(std::env::var_os("DEP_CEF_DLL_WRAPPER_CEF_DIR").expect("cef-dll-sys's CEF_DIR"));
	let source = cef.join("bootstrap.exe");
	println!("cargo::rerun-if-changed={}", source.display());
	let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
	let profile = out.ancestors().nth(3).expect("Cargo's <profile>/build/<package>/out");
	let helper = profile.join("moq_browser_helper.exe");
	std::fs::copy(&source, &helper).expect("cannot stage CEF's sandbox bootstrap");

	// CEF 156's bootstrap reserves only 1 MiB. With that stack the renderer
	// overflows on a page of 500 nested elements. Give its executable the
	// 8 MiB CEF specifies in cmake/cef_variables.cmake.
	let status = find_msvc_tools::find(&std::env::var("TARGET").unwrap(), "editbin.exe")
		.expect("cannot find Visual Studio's editbin")
		.arg("/STACK:8388608")
		.arg(&helper)
		.status()
		.expect("cannot run editbin on CEF's sandbox bootstrap");
	assert!(status.success(), "editbin failed on {}: {status}", helper.display());

	// The copy is outside OUT_DIR, so Cargo does not miss it and a build cache
	// replays this script without it. Naming it as an input restages it when it
	// is gone. It keeps the source's time, or every build would find it newer
	// than this run.
	println!("cargo::rerun-if-changed={}", helper.display());
	let modified = std::fs::metadata(&source).and_then(|meta| meta.modified());
	let modified = modified.expect("cannot read the bootstrap's time");
	std::fs::File::options()
		.write(true)
		.open(&helper)
		.and_then(|file| file.set_modified(modified))
		.expect("cannot set the staged bootstrap's time");
}

/// Pack a strip of rows per size. egui has no mipmaps, so match the common
/// small controls exactly and cover the largest (36 points) through 3×.
fn atlas() {
	use std::fmt::Write;

	const TIERS: [usize; 14] = [10, 12, 13, 14, 16, 18, 20, 24, 28, 32, 36, 48, 72, 108];

	let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
	let dir = manifest.join("assets/icons");
	println!("cargo::rerun-if-changed={}", dir.display());
	let mut icons = std::fs::read_dir(dir)
		.expect("cannot list Lucide icons")
		.map(|entry| entry.unwrap().path())
		.filter(|path| path.extension().is_some_and(|ext| ext == "svg"))
		.collect::<Vec<_>>();
	icons.sort();
	assert!(!icons.is_empty(), "no Lucide icons");

	// A transparent texel on every side keeps linear filtering inside the cell.
	const COLUMNS: usize = 16;
	let width = COLUMNS * (TIERS[TIERS.len() - 1] + 2);
	let mut height = 0;
	let rows = TIERS.map(|size| {
		let stride = size + 2;
		let columns = width / stride;
		let top = height;
		height += icons.len().div_ceil(columns) * stride;
		(top, columns)
	});
	// egui's InputState defaults to a maximum texture side of 2048 pixels.
	assert!(width.max(height) <= 2048, "Lucide atlas too large: {width}×{height}");
	let mut alpha = vec![0; width * height];
	let mut table =
		format!("pub const SIZE: [usize; 2] = [{width}, {height}];\npub const TIERS: &[usize] = &{TIERS:?};\n");
	for (index, path) in icons.iter().enumerate() {
		println!("cargo::rerun-if-changed={}", path.display());
		let tree = svg(path);
		let name = path
			.file_stem()
			.unwrap()
			.to_str()
			.unwrap()
			.replace('-', "_")
			.to_ascii_uppercase();
		writeln!(table, "pub static ICON_{name}: [egui::Rect; TIERS.len()] = [").unwrap();
		for (size, (top, columns)) in TIERS.into_iter().zip(rows) {
			let x = index % columns * (size + 2) + 1;
			let y = top + index / columns * (size + 2) + 1;
			let icon = render(&tree, size as u32);
			for (row, pixels) in icon.pixels().chunks_exact(size).enumerate() {
				let start = (y + row) * width + x;
				for (dst, pixel) in alpha[start..start + size].iter_mut().zip(pixels) {
					*dst = pixel.alpha();
				}
			}
			writeln!(table, "uv({x}, {y}, {size}),").unwrap();
		}
		table.push_str("];\n");
	}

	// Only coverage varies. Store it as a single grayscale channel.
	let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
	std::fs::write(out.join("icons.rs"), table).unwrap();
	let file = std::fs::File::create(out.join("icons.png")).unwrap();
	let mut encoder = png::Encoder::new(file, width as u32, height as u32);
	encoder.set_color(png::ColorType::Grayscale);
	encoder.set_depth(png::BitDepth::Eight);
	let mut writer = encoder.write_header().unwrap();
	writer.write_image_data(&alpha).unwrap();
	writer.finish().unwrap();
}

fn svg(path: &Path) -> resvg::usvg::Tree {
	let data = std::fs::read(path).unwrap_or_else(|err| panic!("cannot read {}: {err}", path.display()));
	resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default())
		.unwrap_or_else(|err| panic!("invalid SVG {}: {err}", path.display()))
}

fn icon() {
	let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
	let source = manifest.join("../../packaging/live.kixel.studio.svg");
	println!("cargo::rerun-if-changed={}", source.display());

	let tree = svg(&source);
	let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());

	// tiny-skia keeps premultiplied alpha; the window takes it straight.
	let rgba: Vec<u8> = render(&tree, ICON_SIZE)
		.pixels()
		.iter()
		.flat_map(|pixel| {
			let color = pixel.demultiply();
			[color.red(), color.green(), color.blue(), color.alpha()]
		})
		.collect();
	std::fs::write(out.join("icon.rgba"), rgba).expect("cannot write the icon");
	println!("cargo::rustc-env=ICON_SIZE={ICON_SIZE}");

	match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
		Ok("macos") => {
			std::fs::write(out.join("live.kixel.studio.icns"), icns(&tree)).expect("cannot write the bundle icon");
		}
		Ok("windows") => {
			let path = out.join("moq-studio.ico");
			std::fs::write(&path, ico(&tree)).expect("cannot write the executable's icon");
			#[cfg(windows)]
			resources(&path);
		}
		_ => {}
	}
}

/// Embeds the icon Explorer and the taskbar show, and the name and version
/// Task Manager and the volume mixer do. It takes the Windows SDK's resource
/// compiler on MSVC and windres on GNU.
#[cfg(windows)]
fn resources(icon: &Path) {
	let mut resources = winresource::WindowsResource::new();
	// GNU's linker lacks /MANIFEST. Embed it with the icon instead.
	if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
		resources.set_manifest_file("moq-studio.manifest");
	}
	resources
		.set_icon(icon.to_str().expect("OUT_DIR is not UTF-8"))
		.set("ProductName", "kixel.live Studio")
		.set("FileDescription", "kixel.live Studio")
		.compile_for("moq-studio")
		.expect("cannot compile the executable's icon and version");
}

/// Ask the MSVC linker to embed the manifest, even when cross-compiling.
fn manifest() {
	if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
		return;
	}
	let source = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("moq-studio.manifest");
	println!("cargo::rerun-if-changed={}", source.display());
	if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
		println!("cargo::rustc-link-arg-bins=/MANIFEST:EMBED");
		println!("cargo::rustc-link-arg-bins=/MANIFESTINPUT:{}", source.display());
	}
}

/// The icon drawn into a square `size` pixels on an edge.
fn render(tree: &resvg::usvg::Tree, size: u32) -> resvg::tiny_skia::Pixmap {
	let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size).unwrap();
	let scale = size as f32 / tree.size().width().max(tree.size().height());
	resvg::render(
		tree,
		resvg::tiny_skia::Transform::from_scale(scale, scale),
		&mut pixmap.as_mut(),
	);
	pixmap
}

/// The `.icns` Finder and the Dock show: every size macOS asks for, 16 to 512
/// points at 1x and 2x, each a PNG under its type code.
fn icns(tree: &resvg::usvg::Tree) -> Vec<u8> {
	const ENTRIES: [(&[u8; 4], u32); 10] = [
		(b"icp4", 16),
		(b"ic11", 32),
		(b"icp5", 32),
		(b"ic12", 64),
		(b"ic07", 128),
		(b"ic13", 256),
		(b"ic08", 256),
		(b"ic14", 512),
		(b"ic09", 512),
		(b"ic10", 1024),
	];

	// Every length is big-endian and counts its own 8-byte header.
	let mut file = b"icns\0\0\0\0".to_vec();
	for (kind, size) in ENTRIES {
		let png = render(tree, size).encode_png().expect("cannot encode the icon");
		file.extend_from_slice(kind);
		file.extend_from_slice(&(png.len() as u32 + 8).to_be_bytes());
		file.extend_from_slice(&png);
	}
	let len = (file.len() as u32).to_be_bytes();
	file[4..8].copy_from_slice(&len);
	file
}

/// The `.ico` Windows shows: the sizes it draws small and large icons at from
/// 100% to 200% scaling, and the 256 it scales larger ones from, each a PNG.
fn ico(tree: &resvg::usvg::Tree) -> Vec<u8> {
	const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 96, 256];

	let pngs = SIZES.map(|size| render(tree, size).encode_png().expect("cannot encode the icon"));
	// Every number is little-endian: a 6-byte header, a 16-byte entry for each
	// picture, then the pictures.
	let mut file = Vec::new();
	for field in [0, 1, SIZES.len() as u16] {
		file.extend_from_slice(&field.to_le_bytes());
	}
	let mut offset = 6 + 16 * SIZES.len() as u32;
	for (size, png) in SIZES.into_iter().zip(&pngs) {
		// An edge of 256 is written as 0.
		file.extend_from_slice(&[size as u8, size as u8, 0, 0]);
		file.extend_from_slice(&1u16.to_le_bytes());
		file.extend_from_slice(&32u16.to_le_bytes());
		file.extend_from_slice(&(png.len() as u32).to_le_bytes());
		file.extend_from_slice(&offset.to_le_bytes());
		offset += png.len() as u32;
	}
	file.extend(pngs.into_iter().flatten());
	file
}
