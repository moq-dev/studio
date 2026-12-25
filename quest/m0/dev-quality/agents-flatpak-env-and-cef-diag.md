# [S] Truth-sync AGENTS.md/REVIEW.md, add Flatpak env-leak check, and log CEF GPU preflight

## Goal

[`AGENTS.md`](/AGENTS.md) and [`REVIEW.md`](/REVIEW.md) drop stale/false
claims without adding prose bloat, `just check` enforces via
`sh/check-flatpak-env.sh` that every non-NixOS graphics env var exported in
[`flake.nix`](/flake.nix) is handled in
[`packaging/flatpak/live.kixel.studio.yml`](/packaging/flatpak/live.kixel.studio.yml),
and `moq_scene::browser` emits one structured GPU/display/sandbox preflight
log line on startup and failure.

Non-goals: adding platform/test trivia bullets to `AGENTS.md` (zero-exception
invariants belong in checks and code per `quest guide prompting`), or rewriting
CEF texture sharing (owned by
[Zero-copy CEF browser texture rings without GPU stalls](/quest/m0/perf/browser-zero-copy-ring.md)).

## Plan

Decided 2026-12-25 (maintainer, `/quest-plan`):

- ✅ Keep `AGENTS.md`/`REVIEW.md` truth-sync minimal per `quest guide prompting`
  (no platform-trivia bloat) and bundle it with `sh/check-flatpak-env.sh` +
  single-line CEF preflight logging in this quest (rejected: adding a platform
  invariants bullet to `AGENTS.md`; skipping `AGENTS.md`/`REVIEW.md` fixes).

Why this matters:

- `AGENTS.md:6` still cites `"and wasm"` (dropped 2026-12-10; `quest/m0/README.md:50`),
  `REVIEW.md:6` still names `Settings > Mods` (moved to the `MODS` title-bar
  page in `#360`), and `AGENTS.md:19` says `Run just ci before pushing` without
  noting that `just ci` skips `#[ignore]` GPU/shots/browser/PipeWire tests,
  macOS/Windows, and packaging.
- Adding Mesa driver exports in `flake.nix` (`#263`) silently leaked
  `LIBVA_DRIVERS_PATH` into `flatpak run` until `#419` broke hardware encoding
  and added `--unset-env=` to the Flatpak manifest; only a prose comment in
  `flake.nix:277` guards against repeating this.
- `rs/moq-scene/src/browser/host.rs` has the highest fix ratio in the repo
  (8/15 = 53% fix commits; 11 browser/GPU fix PRs `#49`–`#169`, `#263`, `#419`),
  in part because GPU/display/ANGLE/Vulkan/sandbox decisions are scattered
  across helper/host paths with no single startup diagnostic record.

Implementation steps:

1. **Minimal truth-sync of `AGENTS.md` and `REVIEW.md` (`AGENTS.md`, `REVIEW.md`)**:
   - `AGENTS.md:6`: drop `"and wasm"` so it states `Keep moq-scene UI-free (no egui types) so headless compositors can reuse it.`
   - `AGENTS.md:19`: tighten to note `just ci` skips `#[ignore]` GPU/shots/browser/PipeWire suites (`just render-sw`, `just shots`), macOS/Windows, and packaging workflows (kept to one short clause, no checklist bloat).
   - `REVIEW.md:6`: update `Settings > Mods` to the title bar's `MODS` page (unless [drop-mods-page](/quest/m0/prune/drop-mods-page.md) has already removed `MODS` from `AGENTS.md` and `REVIEW.md`).
   - Follow `quest guide prompting` strictly: keep both files as short as or
     shorter than today.
2. **Add `sh/check-flatpak-env.sh` to `just check` (`sh/check-flatpak-env.sh`, `justfile`)**:
   - Parse every `export <VAR>=...` inside `flake.nix`'s non-NixOS graphics
     shellHook block (`VK_DRIVER_FILES`, `VK_IMPLICIT_LAYER_PATH`,
     `LIBVA_DRIVERS_PATH`, `GBM_BACKENDS_PATH`,
     `__EGL_VENDOR_LIBRARY_FILENAMES`, and any future export added there).
   - Verify each exported variable is either explicitly listed as
     `--unset-env=<VAR>` in `packaging/flatpak/live.kixel.studio.yml` or named
     in an explicit, commented allowlist inside the script for vars Flatpak
     itself strips (`VK_DRIVER_FILES`, `__EGL_VENDOR_LIBRARY_FILENAMES` —
     confirming against Flatpak's own environment filter or unsetting them
     explicitly too).
   - Wire `sh/check-flatpak-env.sh` into `just check` (and ensure `shellcheck`
     and `shfmt` cover it automatically via `sh/*.sh`).
3. **Structured CEF GPU/display/sandbox preflight log (`rs/moq-scene/src/browser/mod.rs`, `rs/moq-scene/src/browser/host.rs`)**:
   - Emit one structured `tracing::info!` (or `tracing::warn!` on CPU fallback
     / failure) event during browser helper startup reporting the resolved
     raster mode (`gpu` vs `cpu` + fallback reason), display backend
     (`wayland` / `x11` / `none`), adapter name and PCI bus ID, resolved DRM
     render node, ANGLE/EGL selection, and sandbox preflight result.
   - Add a unit test covering formatting/selection of the preflight summary
     record on Linux/macOS without needing CEF running.

Validation: `just ci` passes (including `sh/check-flatpak-env.sh`, `shellcheck`,
`shfmt`); temporarily removing `--unset-env=LIBVA_DRIVERS_PATH` from the
Flatpak manifest causes `just check` to fail cleanly.

## Related

- [Close feature-matrix, Windows CI, and ignored-test filter blind spots](/quest/m0/dev-quality/ci-feature-and-windows-checks.md) - aligns `justfile` `vaapi` coverage and `AGENTS.md:7` atomically
- [Delete the MODS page and move Guest rooms and Both formats into Settings](/quest/m0/prune/drop-mods-page.md) - later removes `MODS` references from `AGENTS.md` and `REVIEW.md`
- [Zero-copy CEF browser texture rings without GPU stalls](/quest/m0/perf/browser-zero-copy-ring.md) - builds on browser startup observability
