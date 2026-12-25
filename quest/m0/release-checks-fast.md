# [L] Studio's release checks finish in about 20 minutes

## Goal

[`release-checks.yml`](/.github/workflows/release-checks.yml) finishes in about 20
minutes of wall time on a warm cache, measured on a real release dispatch.
This is a target, not a hard gate. The PR records each suite's job times
before and after.

## Plan

Decided 2026-12-01 (maintainer, the cross-repo release model in
[kixel-ai/quest#1154](https://github.com/kixel-ai/quest/pull/1154)):

- ✅ Aim the release checks at about 20 minutes, without a hard limit
  (rejected: a hard 20-minute gate; running the full nightly unchanged).
- ✅ Run them on our self-hosted `public` runner class, not GitHub-hosted.
- ✅ Cache aggressively: the shared `mbx` remote compile cache, Quest's
  task-result cache, and the Nix binary cache.
- ✅ Shard long suites.
- ✅ Keep slow signal-only work (mutants, miri, fuzz, benches, long
  measurements) out of the release checks.
- ✅ Avoid emulation: name each emulated leg and the native hardware that
  runs it, or move it to batch or weekly signal.
- ✅ Drop x86_64 macOS.

Measured job times (GitHub-hosted, cold caches; Nightly runs
[2026-11-22](https://github.com/moq-dev/studio/actions/runs/45035102924),
[11-28](https://github.com/moq-dev/studio/actions/runs/46161690592),
[11-29](https://github.com/moq-dev/studio/actions/runs/46280580333),
[11-30](https://github.com/moq-dev/studio/actions/runs/46497919536), and
release [2026-11-23](https://github.com/moq-dev/studio/actions/runs/45101688958)):

| Suite | Runner | Wall time | Where it goes |
| --- | --- | --- | --- |
| macOS app, Bundle (arm64) | `macos-15` | 60 to 73 min | Build (fat-LTO release, `packaging/macos/bundle.sh`) 57 min, Browser sources 14 min |
| macOS app, Bundle (x86_64) | `macos-15-intel` | 44 to 99 min | dropped |
| macOS `just ci` | `macos-latest` | 17 to 46 min | Check step, cold Nix and cargo |
| Software render | `ubuntu-24.04` | 27 min when green | `just render-sw` 16 min (5 nextest runs), `just shots` 12 min (98 tests) |
| Flatpak, Bundle (x86_64, aarch64) | `ubuntu-24.04`, `ubuntu-24.04-arm` | 22 to 28 min each | `flatpak-builder` 25 min, building everything from source in its sandbox |
| Windows build | `windows-latest` | 10 to 15 min | `cargo build --features release`, cold |
| v4l2loopback | `ubuntu-24.04` | 8 to 11 min | DKMS module build plus one test |
| macOS app, Sign (release only) | `macos-15` | 4 to 6 min | signing and notarization |

No leg is emulated: the aarch64 Flatpak builds on the native
`ubuntu-24.04-arm`, and the macOS legs run on Apple hardware. Keep it that
way.

The long pole is the arm64 macOS app. Plan for it:

- The release checks' macOS subset becomes `just ci` on macOS plus the
  browser source tests against a dev-profile bundle (the harness already
  builds dev and only drives a bundle). Both are `mbx`-cacheable. The
  fat-LTO release build produces the shipped artifact. `release.yml`
  builds it beside the checks through `macos.yml`'s `sign` call
  and publishes only when both pass. Moving the checks to a dev bundle
  removes the second fat-LTO build a release dispatch runs until then. The
  artifact build's own time is its to reduce — staying uncached on the public
  OIDC `mbx` cache, and only cacheable if moved onto a trusted-only `mbx`
  namespace — and stays off the checks' critical path.
- Quest's `setup-mbx` with `auth: oidc` now lets GitHub-hosted runners
  (including macOS) use the public remote `mbx` cache for non-shipping test
  and check builds ([nightly-cache](/quest/m0/nightly-cache.md)), while builds
  that produce shipped user artifacts — both the signed macOS images (`macos.yml`
  `ship` / `ship-dry-run`) and the release Flatpak bundles (`flatpak.yml` in
  `release` mode, which `release.yml` publishes) — stay uncached on that
  public cache because it is shared across public repositories. Moving the
  macOS release-check legs onto a self-hosted `public-macos` runner (below)
  still avoids cold Nix downloads and uses the local hardware and trusted
  runner cache.
- The Nix binary cache serves the dev shell `just ci` enters. On hosted
  runners every run downloads it cold from cache.nixos.org.

Other suites:

- Software render: shard `just shots` across runners with nextest's
  `--partition`. `render-sw`'s four nextest runs build `moq-studio` with
  three feature sets (`openh264`, `cef`, and `pipewire`). Merge the
  builds where the tests allow, but keep `binary(control)` on a build
  without `cef`, as the Flatpak ships, so a test drives a studio that
  cannot render web pages.
- Flatpak: measure what `flatpak-builder`'s state directory and an `mbx`
  wrapper inside its build sandbox save, before choosing one; for shipped
  `release` Flatpak bundles, limit any `mbx` wrapper to a trusted-only `mbx`
  namespace (never the shared public OIDC cache).
- Windows: the `windows` PC's `public-windows` runner gates release
  candidates' Windows legs (see Waiting).
- v4l2loopback loads a kernel module, which a container runner cannot do.
  It stays on a GitHub-hosted runner, which public repositories may use for
  release builds.
- Quest's task-result cache skips a suite whose inputs and dev shell match
  an earlier trusted pass, once `quest run` uploads remotely
  (kixel-ai/quest `quest/m0/ci/task-cache-remote.md`). A hit skips only
  tests. The jobs that build release artifacts (the Flatpak bundles and
  the signed macOS image) always run on a release dispatch, and Publish's
  asset check fails the release if any expected asset is missing.

Suite workflows pick the self-hosted runners only in the `release` and
`release-dry-run` modes, which run a trusted candidate. Their batch and
measurement runs stay on GitHub-hosted runners.

If a suite still cannot fit after this, moving it to `weekly` takes it out
of the release gate. Ask the maintainer, with the measured times.

## Waiting

- kixel-ai/dotfiles: allowlist studio's release-check workflows for the
  `public` runner group in `nixos/modules/ci-runner-list.nix`, and give
  public runners an `mbx` namespace that only trusted public jobs write
  (`mbx/README.md`, Shared cache, names this a later `public` namespace).
  Check: a `runs-on: {group: public, labels: public}` job from
  `release-checks.yml` starts, and its `mbx` stats show remote hits.
- kixel-ai/dotfiles: a `public-macos` runner on `mini`.
  `quest/m0/runner-classes/README.md` gives `mini` no public VM "until a
  public macOS job exists", and studio's macOS release check is that job.
  Check: a `release-checks.yml` macOS leg runs on `mini` and its `mbx`
  stats show remote hits.
- kixel-ai/dotfiles: the `public-windows` runner on the `windows` PC
  (`quest/m0/runner-classes/windows.md`). Check: a `release-checks.yml`
  Windows leg runs on it.
