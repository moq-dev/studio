# [S] Trim manifest features, CEF gating, zbus runtime, rolldown, and flake dev tools

## Goal

Eliminate unconditional CEF-only dependencies from non-CEF `moq-scene` builds,
unify Linux D-Bus on `zbus`'s single `async-io` backend, disable
`default-features` on Studio's macOS `objc2-*` crates, drop redundant direct
dependencies (`png`, `pollster`, `js/join`'s `rolldown`) and overbroad
`tokio`/`futures-util` features, and remove unused Cargo tools from
`flake.nix`'s `devShells.default`.

## Plan

Decided 2026-12-25 (maintainer, /quest-plan):
- ✅ Remove `cargo-deny`, `cargo-sort`, and `cargo-shear` from
  `flake.nix`'s `devShells.default` (rejected: keeping for ad-hoc local use;
  wiring them into `just check`).
- ✅ Keep `eframe`'s `default_fonts` feature (1.41 MB) for emoji/Unicode
  fallback in user-typed scene and guest names (rejected: dropping
  `default_fonts` completely; bundling a custom fallback font).

Changes (all independently verifiable in one clean PR):

1. **Gate CEF-only dependencies in `rs/moq-scene/Cargo.toml:104-125`:**
   - Make `postcard`, `wayland-client`, `x11rb` (`dri3`), `mach2`,
     `objc2-core-foundation`, and `objc2-io-surface` `optional = true` and
     enable them from the `cef` feature (leaving non-CEF and Flatpak builds
     without them).
   - Gate `browser/{layers,outbox,protocol,run,import,mach}` and
     `wayland_output` / `x11_gpu` in `rs/moq-scene/src/browser/mod.rs` behind
     `#[cfg(feature = "cef")]` (keeping `browser::Helper`, `Page`, `Input`,
     `Paint`, `MISSING`, `page_size`, and `child` API-compatible when `cef` is
     off). Move `test(/^browser::layers::tests::/)` in `justfile:76`
     (`render-sw`) to a `cargo nextest run --locked -p moq-scene --lib --features cef --run-ignored only -E 'test(/^browser::layers::tests::/)'`
     step so popup compositing GPU tests keep running in `render-sw` instead of
     silently matching zero tests.
   - Make `rustix` `optional = true` in `[dependencies]` and enable it from
     `cef` (all non-test callers — `browser/host.rs`, `browser/mod.rs::x11_gpu`,
     `browser/protocol.rs`, `browser/run.rs` — are CEF-only), keeping
     `rustix = { version = "1", features = ["fs"] }` in `[dev-dependencies]`
     for `rs/moq-scene/src/file.rs:225`'s `mknodat` test.
2. **Unify Linux D-Bus on `zbus/async-io` (`rs/moq-studio/Cargo.toml:152`):**
   - Switch `zbus-secret-service-keyring-store` from
     `features = ["rt-tokio-crypto-rust"]` to
     `features = ["rt-async-io-crypto-rust"]`, dropping `zbus/tokio` so
     `accesskit_unix`, `ashpd`, and `zbus-secret-service-keyring-store` all
     share `zbus`'s single `async-io` backend. Update the comment above line
     152 and verify `cargo tree --locked -p moq-studio -e normal,features -i zbus`
     no longer lists `zbus feature "tokio"`.
3. **Disable `default-features` on macOS `objc2-*` crates (`rs/moq-studio/Cargo.toml:184-189`, `rs/moq-studio-camera/Cargo.toml:25-29`):**
   - Set `default-features = false` with explicit used class features on
     `objc2-core-foundation`, `objc2-core-media`, `objc2-core-media-io`,
     `objc2-core-video`, `objc2-foundation`, and `objc2-system-extensions`
     (immediately trims `objc2-core-media-io`'s 23 default features; the
     remaining shared `objc2-*` crates also wait on
     [moq-dev/moq#14049](https://github.com/moq-dev/moq/issues/14049)).
   - Dispatch `nightly.yml` on the PR branch (`macos-check.yml` is
     `workflow_call`-only) to verify macOS compilation.
4. **Trim redundant direct Rust dependencies and features:**
   - Remove direct `png = "0.18"` (`rs/moq-studio/Cargo.toml:100`); add `"png"`
     to `[dependencies]` `image` (`rs/moq-studio/Cargo.toml:76`), drop the
     now-redundant `[dev-dependencies]` `image` entry (`:212`), and use
     `image::codecs::png::PngEncoder` at `rs/moq-studio/src/ui/drop.rs:497` and
     `rs/moq-studio/src/control.rs:1498`.
   - Remove direct `pollster` (`Cargo.toml:48`, `rs/moq-studio/Cargo.toml:101`)
     and replace the 5 call sites without triggering Tokio's nested-runtime
     panic: call `runtime.block_on(...)` before `runtime.enter()` at
     `main.rs:238` and `watch.rs:68` (if still present), call
     `runtime.block_on(...)` at `shots.rs:660`, make `Gpu::render_state`
     (`engine.rs:122`) async or call it outside `runtime.enter()`, and pass a
     `tokio::runtime::Handle` into the dedicated encoder OS thread for
     `engine.rs:3284` (`reclaim.closed()`).
   - Set `futures-util = { version = "0.3", default-features = false }`
     (`rs/moq-studio/Cargo.toml:139`) so Studio stops enabling `std`, `alloc`
     (`slab`), and `async-await-macro` (`futures-macro`) on `futures-util`
     (`StreamExt::next` needs none of them).
   - Replace `tokio` `features = ["full"]` (`rs/moq-studio/Cargo.toml:121`)
     with explicit `["fs", "io-util", "macros", "net", "rt-multi-thread",
     "sync", "time"]` (dropping unused `signal`, `process`, `io-std`).
   - Align `usage-rs` floor in `Cargo.toml:60` from `"7.1.0"` to `"7.3.0"` to
     match `moq/Cargo.toml:251`.
5. **Drop duplicate `rolldown` in `js/join/package.json:25-28`:**
   - Remove `"rolldown": "^1.2.15"` (unused by `js/join`;
     `moq/js/common/vite-plugin-worklet.ts` resolves `moq/js/common`'s hoisted
     `rolldown`), align `"vite": "^8.3.8"` and `"@types/bun": "^1.4.5"`, and
     refresh `bun.lock` (`bun install`) so the 3rd `rolldown` copy and 15
     duplicate native binding entries drop out of `bun.lock`.
6. **Clean `flake.nix:203,210-212`:**
   - Remove `cargo-deny`, `cargo-sort`, and `cargo-shear` from
     `devShells.default`, and update the stale comment on `flake.nix:203`
     (`rustPlatform.bindgenHook` is needed only for `pipewire`, since
     `kodecs-vaapi` checks in its bindings).

Validation: `just ci`, `just render-sw` (confirming `browser::layers::tests`
runs under `--features cef`), `cargo tree` checks confirming no
`postcard`/`wayland-client` in default `moq-scene` and no `zbus/tokio` in
`moq-studio`, `nix flake check`, and a branch dispatch of `nightly.yml`
(running `macos-check.yml`) for the macOS `objc2-*` feature lists.

## Hosts

- linux - verifies Linux `zbus`/`cef`-gating/`just ci`
- nix - verifies `flake.nix` evaluation after devShell trim

## Related

- [Fix Nix cache config, publish CEF/devShells to nix.kixel.quest, and speed up join.yml](/quest/m0/ci-speed/nix-and-join-cache.md) - sibling `flake.nix` cleanup (`rust-overlay.follows` and slim devShells)
- [Replace full-frame postcard pixel copies with shared memory](/quest/m0/perf/browser-zero-copy-ring.md) - once pixel payloads leave the browser socket, `postcard` can also be reconsidered
