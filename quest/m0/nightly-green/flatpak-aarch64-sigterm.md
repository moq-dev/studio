# [M] The aarch64 Flatpak bundle compiles without being killed by SIGTERM

## Goal

`.github/workflows/flatpak.yml`'s `Bundle (aarch64)` job on `ubuntu-24.04-arm`
builds `moq-studio` in release mode and passes reliably in Nightly and release
runs. The root cause of `Error: module moq-studio: Child process killed by
signal 15` is identified and fixed, without adding retries or dropping the
`aarch64` Flatpak bundle.

Non-goals: moving release Flatpak builds to self-hosted runners or adding `mbx`
caching inside `flatpak-builder` (owned by
[fast release checks](/quest/m0/release-checks-fast.md)).

## Plan

Decided 2026-12-06 (maintainer, `/quest-import`):

- ✅ Find and fix the root cause so `Flatpak / Bundle (aarch64)` passes
  reliably on `ubuntu-24.04-arm` without retries or dropping `aarch64`
  (rejected: closing and leaving it to `release-checks-fast.md`).
- ✅ If diagnostics on `ubuntu-24.04-arm` confirm memory pressure (OOM or
  `systemd-oomd`) during `moq-studio`'s release compile (`Cargo.toml` sets
  `lto = "fat"` and `codegen-units = 1`), switching workspace
  `[profile.release]` (for example to `lto = "thin"`) is authorized (rejected:
  Flatpak-only `CARGO_PROFILE_RELEASE_*` override; pausing to ask after
  measuring).

Evidence:

- First seen on both attempts of
  [moq-dev/studio#333](https://github.com/moq-dev/studio/pull/333)
  ([run 47417136285](https://github.com/moq-dev/studio/actions/runs/47417136285)),
  about 20 to 21 minutes after `Compiling qrcodegen` (the last line before
  `moq-studio` itself).
- Reproducing on `main` in Nightly: failed with the exact same
  `Error: module moq-studio: Child process killed by signal 15` on 2026-12-05
  ([run 47538831443](https://github.com/moq-dev/studio/actions/runs/47538831443))
  and 2026-12-06
  ([run 47669871090](https://github.com/moq-dev/studio/actions/runs/47669871090),
  16 minutes after `Compiling qrcodegen`).
- `Bundle (x86_64)` on `ubuntu-24.04` passed in all of those runs. No single
  PR introduced the failure. Memory pressure during `moq-studio`'s release
  compile on `ubuntu-24.04-arm` (16 GiB RAM, 4 vCPU) is one hypothesis, but
  both the Linux OOM killer and `systemd-oomd` send `SIGKILL` (9) rather than
  `SIGTERM` (15), so diagnostics must confirm what actually sent signal 15
  (runner shutdown, sandbox/cgroup watchdog, or a memory daemon) before any
  profile change is justified.

Diagnose before changing build settings:

- Capture memory and kernel logs (`free -m`, `dmesg | tail`, `journalctl -u
  systemd-oomd` if present, or `/usr/bin/time -v` / `cargo --timings`) on a
  branch dispatch of `flatpak.yml` on `ubuntu-24.04-arm` so the fix targets
  the proven cause (memory limit vs silent-output watchdog vs runner timeout).
- If OOM / `systemd-oomd` during `lto = "fat"` + `codegen-units = 1` is
  confirmed, switch `[profile.release]` in root `Cargo.toml` (for example
  `lto = "thin"`) and record before/after peak RSS, compile time, and binary
  size (noting any runtime impact on `moq-studio`).
- Verify with a real `flatpak.yml` run on `ubuntu-24.04-arm` (both `x86_64`
  and `aarch64` legs green).

## Closes

- [#339](https://github.com/moq-dev/studio/issues/339)

## Related

- [Every studio release runs its release checks first](/quest/m0/release-checks.md) - `release.yml` ships the Flatpak bundles that `flatpak.yml` builds
- [Studio's release checks finish in about 20 minutes](/quest/m0/release-checks-fast.md) - owns moving release Flatpak builds to self-hosted runners and caching; PR and batch runs stay on `ubuntu-24.04-arm`
