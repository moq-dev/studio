# [S] Expose pinned swole CLI in flake.nix for benchmark runs

## Goal

Expose the pinned `swole` benchmark CLI through `flake.nix`
`legacyPackages.${system}.swole` (matching `moq/flake.nix:45-48, 708-710`
without expanding `devShells.default`'s closure) and update benchmark commands
in `rs/moq-studio/README.md` and bench headers so benchmark runs never hit
`swole: command not found`.

Non-goals: adding `swole` to `devShells.default` (keep the default Nix shell
slim), rewriting `rs/moq-studio/src/benchmark.rs` metrics or collecting the
hardware GPU baseline (tracked in
[benchmark-gpu-completion-and-baseline](/quest/m1/perf/benchmark-gpu-completion-and-baseline.md)),
or editing `moq/`.

## Plan

Decided 2026-12-31 with the maintainer (`/quest-plan` after the `AGENTS.md` /
context audit): split `swole` flake wiring into its own `[S]` `m0` quest so
`flake.lock` and Nix evaluation stay isolated from the context PR and from
[mechanical-context-and-contract-guards](/quest/m0/mechanical-context-and-contract-guards.md)
(rejected: bundling Nix edits into the context PR; adding `swole` to
`devShells.default`).

Verified current gaps on `main` (`ed43e542`):

- `Cargo.toml:55` depends on `swole = "0.4"` across three benches
  (`rs/moq-egress/benches/egress.rs:10`, `rs/moq-studio/benches/sharing.rs:9`,
  `rs/moq-studio/src/benchmark.rs:17`), and bench headers plus
  `quest/m1/perf/benchmark-gpu-completion-and-baseline.md:152` reference
  `swole bench`, but `flake.nix` provides no `swole` package—causing
  `swole: command not found` on `azure-arm`.
- `moq/flake.nix:45-48, 708-710` solves this cleanly via a `swole` flake input
  (`github:kixel-ai/swole`, `inputs.flake-utils.follows = "flake-utils"`, no
  `quest` follows) exposed as `legacyPackages.${system}.swole = swole.packages.${system}.default;`
  and invoked as `nix run .#swole -- bench ...`.

Implementation steps:

1. **Add `swole` flake input and `legacyPackages` output (`flake.nix`, `flake.lock`)**:
   - Add `swole` input pinned to match `Cargo.toml:55`'s `swole = "0.4"` (same
     follows pattern as `moq/flake.nix:45-48`) and expose
     `legacyPackages.${system}.swole = swole.packages.${system}.default;`.
   - Keep `devShells.default` unchanged so routine dev/CI shells do not grow.
2. **Update benchmark docs (`rs/moq-studio/README.md`, bench headers)**:
   - Update `rs/moq-studio/README.md:33-49` to document the full release-style
     mixer invocation
     `nix run .#swole -- bench -- --features moq-studio/mixer-bench,moq-studio/openh264 --bench mixer`
     (plus hardware-codec feature equivalents), and update
     `rs/moq-egress/benches/egress.rs:10` and
     `rs/moq-studio/benches/sharing.rs:9` to document `nix run .#swole -- bench ...`
     (or a thin `just` wrapper if cleaner).
3. **Verify**:
   - Confirm `nix run .#swole -- --version` succeeds and `nix flake check`
     passes cleanly.

Validation: `just ci` passes (including `render-sw` on Linux),
`nix flake check` passes, and `nix run .#swole -- --version` succeeds without
expanding `devShells.default`.

## Related

- [Split GPU completion from CPU submit in mixer benchmark and record hardware baseline](/quest/m1/perf/benchmark-gpu-completion-and-baseline.md) - runs `swole bench` for the hardware GPU baseline
- [Replace Rust and JS context prose with mechanical CI guards](/quest/m0/mechanical-context-and-contract-guards.md) - sibling tooling quest from the same context audit
