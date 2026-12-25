# [S] Fix queue.yml mbx cache killers (rpath bypass, CC=gcc) and overlap non-Rust lints

## Goal

Cut warm [`.github/workflows/queue.yml`](/.github/workflows/queue.yml) compile
and lint overhead on `azure-x64` by eliminating `mbx`'s `unmodeled-link-argument`
bypass on `moq_studio`, unblocking `mbx` C/C++ caching inside `nix develop`,
and overlapping non-Rust lints/JS checks with Rust compilation in `just ci`.

Non-goals: changing what `just ci` checks, or altering `moq-studio`'s default
`$ORIGIN`/`$CEF_PATH` `RPATH` lookup for local dev or release builds when
`MOQ_STUDIO_NO_CEF_RPATH` is unset.

## Plan

Profiled local limiters (`quest gate` + `mbx analyze`/`mbx explain` on
`azure-x64`, corroborated by warm `queue.yml` run `51499523239`):

- `rs/moq-studio/build.rs:23,25` emits `-Wl,-rpath,$ORIGIN` and
  `-Wl,-rpath,$CEF_PATH` on all Linux `cef` builds (the only `rustc-link-arg`
  sites in the repo). `mbx` classifies both as `2 unmodeled-link-argument`,
  bypassing the cache on `moq_studio` every run (53.5s critical path / 68s
  total compile even on 100%-warm `51499523239` with 990 hits / 0 misses).
- `nix develop` exports `CC=gcc` and `CXX=g++`, triggering `mbx explain`'s
  warning (`CC is already set to gcc, so host C and C++ compilations do not
  pass through mbx`) and bypassing C/C++ caching for `openh264-sys2`,
  `cef-dll-sys`'s C++ wrapper, and `ring`.
- `flake.nix` omits `NIX_NO_SELF_RPATH = "1"` (present in `moq/flake.nix:766`
  and `kodecs/flake.nix:119`), letting checkout paths leak into RPATH.
- `just ci` runs ~20s of shell/format/bun/vite checks serially before starting
  Rust checks.

Implementation steps:

1. **Add an opt-out for Linux CEF `-Wl,-rpath` in CI (`rs/moq-studio/build.rs:19-26`, `flake.nix:302`, `queue-build.yml`, `software-render.yml`):**
   - Keep emitting both `-Wl,-rpath,$ORIGIN` and `-Wl,-rpath,$CEF_PATH` by
     default in `rs/moq-studio/build.rs` so developers building with `--features cef`
     outside Nix or launching `target/debug/moq-studio` after leaving
     `nix develop` retain the documented library lookup (`README.md:80-82`,
     `rs/moq-studio/Cargo.toml:40-42`, `rs/moq-studio/build.rs:5-7`).
   - Add `println!("cargo::rerun-if-env-changed=MOQ_STUDIO_NO_CEF_RPATH");` and
     skip the two `rustc-link-arg-bins=-Wl,-rpath,...` lines only when
     `MOQ_STUDIO_NO_CEF_RPATH=1` is set.
   - In `flake.nix:302`, append `${cef}` to `LD_LIBRARY_PATH` (alongside
     `runtimeLibs`) so binaries launched inside `nix develop` load `libcef.so`
     with zero linker-arg bypasses, and export `MOQ_STUDIO_NO_CEF_RPATH=1` in
     `.github/workflows/queue-build.yml` and `.github/workflows/software-render.yml`
     (which always run inside `nix develop`).
   - Verify via `readelf -d` on both a default Linux `--features cef` dev build
     and a Linux `--release --features release,cef` build (with
     `MOQ_STUDIO_NO_CEF_RPATH` unset) that `$ORIGIN` rpath is preserved, and on
     a `MOQ_STUDIO_NO_CEF_RPATH=1` build inside `nix develop` that `libcef.so`
     resolves via `LD_LIBRARY_PATH` with `0 bypassed` in `mbx`.
2. **Unblock `mbx` C/C++ shims and prevent checkout RPATH leaks (`flake.nix:250-265,299-303`):**
   - Inside `devShells.default`'s `shellHook`, once `mbx setup --status` finds
     the active shim directory and prepends it to `PATH`, `unset CC CXX` so
     `cc-rs`/CMake route through `mbx`'s C/C++ shims instead of raw `gcc`/`g++`.
   - Set `NIX_NO_SELF_RPATH = "1"` in `devShells.default`'s `env` on Linux.
3. **Overlap non-Rust checks with Rust checks in `just ci` (`justfile:13-59`):**
   - Keep `just check` and `just test` working standalone, and in `just ci` run
     the non-Rust lints + `bun` install/biome/typecheck/build/test in a
     background subshell (capturing output to a temp file and printing it in a
     grouped block, modeled on `t3code/.github/workflows/ci.yml:109-145`) while
     `just check-rust` and `just test-rust` run in the foreground, failing if
     either fails.

Validation: run `quest gate nix develop --command just ci` twice on `azure-x64`
(with an empty `target/` on the second run) and inspect `mbx analyze` +
`mbx explain --last` to confirm `0 bypassed` on `moq_studio`, zero
`CC is already set to gcc` warnings, passing CEF browser tests (`just render-sw`),
and warm wall time drop.

## Hosts

- linux - verifies `mbx analyze`/`mbx explain` and Linux `libcef.so` loading inside `nix develop`
- nix - needs Nix dev shell to verify `shellHook` and `LD_LIBRARY_PATH`

## Related

- [Fix Nix cache config, publish CEF/devShells to nix.kixel.quest, and speed up join.yml](/quest/m0/ci-speed/nix-and-join-cache.md) - removes the other 105s `cef` rebuild from `queue.yml`
