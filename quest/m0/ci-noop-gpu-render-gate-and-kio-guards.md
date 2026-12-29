# [M] Move non-pixel tests to noop GPU, gate render-sw in the merge queue, and enforce kio and UI bans

## Goal

Close the 24-hour verification blind spot where 76 GPU/API/egress/room tests
run only in Nightly (`06:37 UTC`), `kio` host-clock and lock-order runtime
guards are disabled, and UI-free `moq-scene` is enforced only by prose. After
this quest lands, non-pixel `moq-studio` API/WS/auth/undo/guest/policy tests
run in milliseconds on `wgpu::Device::noop` during default `just ci` on every
host, pixel and OpenH264 `render-sw` tests gate merges on affected paths in
`quest.toml` / `queue-build.yml`, `KIO_DENY_HOST_TIMERS=1 KIO_DENY_HOST_WALL=1
KIO_LOCK_ORDER=1` are enforced on every Rust test run, and `deny.toml` bans
desktop/UI crates mechanically.

Non-goals: porting pixel-exact compositor or OpenH264 encode tests off software
Vulkan, changing `moq-studio`'s production `Gpu::new()` adapter selection, or
removing `.github/workflows/nightly.yml`'s `x86_64` scheduled `render` safety
net.

## Plan

Decided 2026-12-29 with the maintainer (`VISION.md` / `AGENTS.md` audit
`/quest-plan`):

- **Merge-queue & test gating:** ✅ move non-pixel `moq-studio` tests onto
  `wgpu::Device::noop` in fast `just ci`, gate pixel/encoder `render-sw` in the
  merge queue on affected paths, and turn on `KIO_DENY_HOST_*` /
  `KIO_LOCK_ORDER=1` + `deny.toml` UI bans (rejected: keeping `render-sw`
  nightly-only; skipping `noop` decoupling).

Implementation steps:

1. **Decouple non-pixel `moq-studio` tests onto `wgpu::Device::noop` (`rs/moq-studio/Cargo.toml`, `engine.rs`, `api/test.rs`, `api/test/outputs.rs`, `api/test/room.rs`, `justfile`)**:
   - Enable `wgpu = { workspace = true, features = ["noop"] }` in
     `rs/moq-studio/Cargo.toml` `[dev-dependencies]` (matching
     `rs/moq-scene/Cargo.toml:41` and `rs/moq-scene/src/effect/test.rs:47`) and
     add a `#[cfg(test)] pub(crate) fn noop() -> Self` constructor on `Gpu` in
     `rs/moq-studio/src/engine.rs` wrapping
     `wgpu::Device::noop(&Default::default())`.
   - Migrate every test in `rs/moq-studio/src/api/test.rs`, `engine.rs`,
     `api/test/outputs.rs`, and `api/test/room.rs` that does not assert
     rendered GPU pixels, JPEG readbacks, or `moq-video` OpenH264 encode output
     from `Gpu::new()` to `Gpu::noop()`, removing `#[ignore]` so they execute
     in default `just ci` on both Linux and macOS.
   - Tighten `render_sw_studio` / `render_sw_outputs` in `justfile` to match
     the remaining pixel/encoder/CLI ignored tests (`sh/check-ignored-tests.sh`
     verifies exact coverage).
2. **Gate `render-sw` on affected paths in `quest.toml` (`quest.toml`, `.github/workflows/queue-build.yml`, `.config/nextest.toml`, `justfile`)**:
   - Add a path-scoped `[tests.render-sw]` `tier = "gate"` task in `quest.toml`
     scoped to `Cargo.toml`, `Cargo.lock`, `moq`, `rs/`, `rust-toolchain.toml`,
     `justfile`, `.config/nextest.toml`, `flake.nix`, and `flake.lock` that
     runs `just render-sw` on Linux (`[[ $(uname -s) == Linux ]]` so macOS
     checkouts without Mesa Lavapipe skip cleanly while Linux dev hosts and
     `queue-build.yml`'s `public-linux-arm64` runner always execute it — note
     `flake.nix`'s default devShell already provides `lavapipeIcd`,
     `MESA_LVP_ICD`, `vulkan-loader`, `cmake`, and `nasm` on `aarch64-linux`
     and `x86_64-linux`).
   - Keep `.github/workflows/nightly.yml`'s `software-render.yml` on
     `ubuntu-24.04` (`x86_64`) as the scheduled cross-arch check.
   - Delete stale `probe::tests::` from `.config/nextest.toml:17` (`probe.rs`
     was removed in `#598`).
3. **Turn on `kio` runtime clock/lock-order guards and `deny.toml` UI bans (`justfile`, `quest.toml`, `deny.toml`, `rs/`)**:
   - Set `KIO_DENY_HOST_TIMERS=1 KIO_DENY_HOST_WALL=1 KIO_LOCK_ORDER=1` in
     `justfile`'s `test-rust` and `quest.toml`'s `[tests.rust-test]` (mirroring
     `moq/rs/justfile`), keeping `just render-sw` (which runs real-socket/GPU
     integration tests) with `KIO_LOCK_ORDER=1` only unless every real-I/O test
     explicitly calls `kio::clock::host_time()`.
   - Fix any unit test tripped by `KIO_DENY_HOST_TIMERS=1` /
     `KIO_DENY_HOST_WALL=1` to use `kio::clock::Manual` / paused tokio (or
     `kio::clock::host_time()` strictly when real socket I/O is required).
   - Add explicit `[bans] deny` entries in `deny.toml` for desktop/UI crates
     (`egui`, `eframe`, `egui_wgpu`, `winit`, `cef`, `tauri`, `wry`, `tao`) so
     `moq-scene` and `studio` staying UI-free is mechanically enforced by
     `cargo deny`.

Validation: `just ci --all`, `just render-sw`, `quest test --tier gate --json`
on synthetic Rust-only / JS-only / doc-only diffs, and `cargo deny --locked
check licenses bans sources` all pass cleanly.

## Related

- [ci-shell-and-path-filter-fixes](/quest/m0/ci-shell-and-path-filter-fixes.md) - also edits `quest.toml`, `justfile`, and `flake.nix`
- [audio-starvation-and-room-flake](/quest/m0/audio-starvation-and-room-flake.md) - also touches `api/test/room.rs` and `engine.rs`
- [same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md) - also edits `api/test.rs` and `justfile`
