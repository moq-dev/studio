# [M] Speed up Software render: faster shots settle, parallel Render/Shots, and OIDC mbx

## Goal

Cut [`.github/workflows/software-render.yml`](/.github/workflows/software-render.yml)
wall time from ~32-44m to ~7-9m on hosted `ubuntu-24.04` (and ~2-3m once
[#395](https://github.com/moq-dev/studio/issues/395) moves it to `public-async`
on `azure-x64`) by reducing `just shots` software-Vulkan frames per view,
splitting `Render` and `Shots` into parallel jobs, exporting Mesa's Lavapipe
ICD from `flake.nix`, and enabling OIDC R2 `mbx-public` caching.

Non-goals: skipping double-render determinism verification on `Motion::Still`
views, changing `software-render.yml`'s runner class (owned by
[#395](https://github.com/moq-dev/studio/issues/395)), or merging `render-sw`'s
four nextest compiles / `--partition` sharding (owned by
[release-checks-fast](/quest/m0/release-checks-fast.md)).

## Plan

Decided 2026-12-24 (maintainer, `/quest-plan`):

- ✅ Reduce `settle()` from 30 frames to 7 frames and keep full 73-view
  double-render determinism verification everywhere (rejected: sampling
  double-renders in CI via `SHOTS_VERIFY_STILL=sample`, which saves ~2m hosted
  / ~30s self-hosted while dropping flake coverage on ~65 still views).
- ✅ Fold [#411](https://github.com/moq-dev/studio/issues/411)'s parallel
  `Render`/`Shots` split into this quest (rejected: leaving `#411` separate).

Empirical baseline (`quest gate` profiling on `azure-x64` + run `51602913141`):

- `Software render` spent 22m 12s in `Render` (19m 09s cold compile for 42.8s
  of tests) followed serially by 21m 15s in `Shots` (1,271s for 125 llvmpipe
  tests = 5,064 test-secs).
- Single-shot profile (`LP_NUM_THREADS=4`): `shots::settings_show_dual` took
  19.95s wall / 42.01s user CPU vs `shots::kit` (no engine) 2.16s wall / 2.22s
  user CPU. Controlled 5-trial 4-vCPU A/B (`taskset -c 0-3`, 4 parallel shots)
  showed `LP_NUM_THREADS=1` (47.78s med `[43.89..50.01s]`) is only 5.3% faster
  than `LP_NUM_THREADS=4` (50.47s med `[48.96..51.11s]`): thread
  oversubscription is minor; the true limiter is frame count.
- `rs/moq-studio/src/shots.rs:4634-4660` (`settle()`) waits
  `rendered >= since + framerate` (30 full 1080p / dual 1080p+1080x1920
  llvmpipe frames), even though the slowest thumbnail redraw period in
  `rs/moq-scene/src/compositor.rs:291,1104` is
  `framerate / Detail::default().rate = 30 / 5 = 6` frames (`multiview.rs:20`
  uses `REST = 10` Hz -> period 3).

Implementation steps:

1. **Shrink `settle()` frame count (`rs/moq-studio/src/shots.rs:4634-4660`):**
   - Replace `since + framerate` with
     `let period = (framerate / u64::from(moq_scene::Detail::default().rate.max(1))).max(1); rendered >= since + period + 1`
     (7 frames at 30 fps — covers every thumbnail phase plus 1 frame margin,
     4.3x fewer compositor frames per `shoot()`).
   - Also make `settle()` wait for (or trigger directly after sources start) a
     post-start health report from `Engine::grade` (`rs/moq-studio/src/engine.rs:1774-1782`,
     normally graded once per `health::INTERVAL` = 1s), so still views with
     failing sources like `mix.toml` never catch the title bar mid-transition
     (`No relay` -> `Unhealthy`) across the two `shot()` draws.
   - Keep `shot()` (`shots.rs:609-641`) double-rendering every `Motion::Still`
     view unchanged.
   - Verify all 125 `just shots` tests pass and compare generated PNGs against
     `origin/main` (pixel-identical or confirm any intentional difference is
     non-regressive, e.g. animated waveform/clock frame offset on `Live` views).
2. **Export `MESA_LVP_ICD` from `flake.nix` (`flake.nix:299-303`, `justfile:70,91`):**
   - Set `MESA_LVP_ICD` in `devShells.default` `env` on Linux (pointing to
     `${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.*.json` resolved at eval/build
     time via `pkgs.stdenv.hostPlatform.linuxArch` or a tiny `runCommand`
     symlink to avoid globbing), and have `just render-sw` and `just shots` use
     `${MESA_LVP_ICD:-...}` instead of spawning
     `nix build --inputs-from . --no-link --print-out-paths nixpkgs#mesa` on
     every invocation.
3. **Split `software-render.yml` into parallel `render` and `shots` jobs with OIDC `mbx`:**
   - Split `jobs.render` into two parallel jobs: `render` (AppArmor profile +
     `just render-sw`) and `shots` (`just shots`, which needs no AppArmor
     profile since it builds without `cef`).
   - Add job-level `permissions: { contents: read, id-token: write }` on both
     jobs AND on every caller job (`nightly.yml`'s `render`,
     `release-checks.yml`'s `render`, and `release.yml`'s `release-checks`;
     GitHub validates reusable-workflow permissions statically across caller
     chains). Set checkout `fetch-depth: 0` + `filter: blob:none` and add pinned
     `kixel-ai/quest/.github/actions/setup-mbx@30239851d8b882026a69ec22d2e0c68ed79b5d22 # v0.39.22`
     (`auth: oidc`) to both jobs (`software-render.yml` is `workflow_call` only
     from `nightly.yml` and `release-checks.yml`, never `pull_request`).

Validation: `quest gate nix develop --command just shots` (5-trial timing
comparison before/after on a representative subset + full 125-test pass and
before/after PNG check), `quest gate nix develop --command just render-sw`,
`just ci`, `actionlint`, `zizmor --offline .github`, and a `release.yml`
`dry_run=true` branch dispatch confirming static permission validation passes.

## Hosts

- linux - runs `just shots` and `just render-sw` on Mesa Lavapipe

## Related

- [#411](https://github.com/moq-dev/studio/issues/411) - closed by the epic README once both this quest and macOS `mbx` land
- [#395](https://github.com/moq-dev/studio/issues/395) - moves `software-render.yml` jobs onto self-hosted `public-async` on `azure-x64`
- [Studio's release checks finish in about 20 minutes](/quest/m0/release-checks-fast.md) - `render-sw` nextest build merging and `--partition` sharding
