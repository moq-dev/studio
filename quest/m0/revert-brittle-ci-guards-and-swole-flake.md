# [S] Revert brittle CI source-scrapers, timers.rs AST lint, fake contract tests, and swole flake input

## Goal

Remove low-leverage, easily bypassed, or redundant CI/flake machinery added in
`#632`, `#658`, and `#659` while preserving the genuinely valuable mechanical
checks (`contract.rs` + `contract.ts`, `sh/check-dependencies.sh`,
`just _check-features`, CLI `--help` vs `README.md`, and real Markdown link
validation):

- `rs/moq-studio/tests/support/timers.rs` and its `syn` / `proc-macro2`
  dev-dependencies are removed.
- The two fake Rust-only "contract" tests in `rs/moq-studio/src/api/test.rs`
  (`canonical_wire_samples_have_client_message_shapes` and
  `typescript_command_payload_shapes_deserialize_with_server_types`, superseded
  by `contract.rs`) are deleted while preserving `mod contract;`.
- `rs/moq-studio/tests/docs.rs` drops fragile source-string scraping
  (`ws_command..WsState`, `fake.ts` `switch`, and hardcoded `clip.mp4`
  assertions), deduplicates CLI `--help` tests, keeps `contract.rs`'s WS
  completeness check intact, updates `REVIEW.md` (and `rs/AGENTS.md` if
  needed) for any removed guard, and narrows `[tests.rust-docs]` paths in
  `quest.toml` without dropping `rs/moq-scene/` coverage.
- `#659`'s `swole` flake input and `legacyPackages.swole` are reverted, dropping
  the 7 duplicated lock nodes (+159 lines) from `flake.lock`.

Non-goals: removing `sh/check-dependencies.sh`, `just _check-features`, or the
real Rust↔TS `api::test::contract::producer_wire_contract` test; slimming
`smokeShell` in `flake.nix` (owned by
[slim-browser-smoke-shell-and-harness](/quest/m1/slim-browser-smoke-shell-and-harness.md)).

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` 35-hour audit):

- ✅ **Revert `timers.rs` (+ `syn`/`proc-macro2`), delete fake Rust-only
  contract tests in `api/test.rs`, simplify `tests/docs.rs` scrapers, and
  revert `#659`'s `swole` flake input** (rejected: keeping `#659`'s `swole`
  flake input with fixed `follows`; fixing only `flake.lock` while keeping
  `timers.rs`/`docs.rs` as-is).

Implementation steps:

1. **Revert `#659` (`flake.nix`, `flake.lock`, `rs/moq-studio/README.md`,
   `rs/moq-egress/benches/egress.rs`, `rs/moq-studio/benches/sharing.rs`)**:
   - Remove the `swole` input and `legacyPackages.swole` from `flake.nix` and
     update `flake.lock` so the 7 duplicated lock nodes (`quest_2`,
     `nixpkgs_3`, `nixpkgs-bun_2`, `rust-overlay_2`, `token-max_2`,
     `treefmt-nix_2`, `swole`) are gone.
   - Update `rs/moq-studio/README.md`, `rs/moq-egress/benches/egress.rs`, and
     `rs/moq-studio/benches/sharing.rs`: for Swole-measured microbenchmarks
     (`egress`, `sharing`), document installing the matching Swole CLI version
     from `Cargo.lock` (e.g., `cargo install --locked cargo-swole --version ...`)
     since plain `cargo bench` only runs Swole cases once as a check; keep the
     mixer benchmark command aligned with `cargo bench`.
2. **Delete `tests/support/timers.rs` & drop `syn`/`proc-macro2` dev-deps
   (`rs/moq-studio/Cargo.toml`, `Cargo.lock`, `rs/moq-studio/tests/docs.rs`)**:
   - Delete `rs/moq-studio/tests/support/timers.rs` and `mod timers;` in
     `tests/docs.rs` (trivially bypassed by `if cfg!(test)`, `const`, and split
     functions; breaks on `#[cfg(all(test, ...))]`; false-positives on
     `.clamp()`).
   - Remove `syn` and `proc-macro2` from `[dev-dependencies]` in
     `rs/moq-studio/Cargo.toml` and refresh `Cargo.lock`.
3. **Delete fake Rust-only contract tests (`rs/moq-studio/src/api/test.rs`)**:
   - Delete only `canonical_wire_samples_have_client_message_shapes` and
     `typescript_command_payload_shapes_deserialize_with_server_types`
     (hardcoded Rust `json!({...})` literals including WS ops `api.ts` never
     sends over WS, completely superseded by
     `api::test::contract::producer_wire_contract`), leaving `mod contract;`
     and preceding tests untouched.
4. **Simplify `rs/moq-studio/tests/docs.rs`, update `REVIEW.md` / `rs/AGENTS.md`,
   and narrow `quest.toml`**:
   - Keep `rs/moq-studio/tests/support/commands.rs` (or move it under
     `src/api/test/`) for `rs/moq-studio/src/api/test/contract.rs:2` so
     `producer_wire_contract` continues verifying that `contract.ts` exercises
     every WebSocket op in `api.ts` — remove only its use from `tests/docs.rs`.
   - Delete the brittle source-string scrapers in `tests/docs.rs` (`api.rs`
     `"async fn ws_command".."#[derive(Debug, Serialize)]\nstruct WsState"`,
     `fake.ts` `switch (op)`, and hardcoded `"clip.mp4"` assertions).
   - Update `REVIEW.md:7` so it accurately reflects what `tests/docs.rs` still
     checks (CLI flags, routes, and docs links, not WS commands via source
     scraping), and restore a one-line rule in `rs/AGENTS.md` for avoiding
     `#[cfg(test)]` timer overrides in production code now that `timers.rs` is
     removed.
   - Deduplicate CLI `--help` tests across `tests/docs.rs`, `src/test.rs`, and
     `tests/cli.rs` so `tests/docs.rs` stays the authoritative README ↔ `--help`
     check (checking `--help` flags against `README.md`'s `Startup options`
     section specifically rather than matching any `--word` anywhere in
     `README.md`), while `src/test.rs` keeps only the parser spec ↔
     `help_text()` check.
   - Narrow `[tests.rust-docs]` `paths` in `quest.toml:60-82` by removing
     unrelated entries (`.github/workflows/`, `deny.toml`, `js/studio/src/api.ts`,
     `js/studio/src/producer/fake.ts`), while **keeping `rs/moq-scene/`** (for
     `rs/moq-scene/tests/docs.rs` TOML example parsing) and the `rs/moq-studio`
     sources behind `--help` and routes.
5. **Verification**: Run `just ci` (`_check-tooling`, `rust-docs`, `rust-wire`,
   `rust-test`, `rust-deny`, and the feature checks active on `quest.toml`).

## Related

- [cleanup-mixer-benchmark](/quest/m1/perf/cleanup-mixer-benchmark.md) - decouples `benchmark.rs` from `swole` and `src/lib.rs`
- [slim-browser-smoke-shell-and-harness](/quest/m1/slim-browser-smoke-shell-and-harness.md) - slims `smokeShell` in `flake.nix`
- [offload-rust-matrix-and-smoke-to-nightly](/quest/m0/offload-rust-matrix-and-smoke-to-nightly.md) - sibling `m0` CI offload touching `quest.toml`
- [unify-rust-gate-build](/quest/m0/unify-rust-gate-build.md) - follows this quest to unify the Rust gate build graph
