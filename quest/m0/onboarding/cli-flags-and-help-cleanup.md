# [S] Fix CLI flag contradictions, upfront validation, and help clarity

## Goal

`moq-studio --help` accurately describes `--recordings` and mentions the `ctl`
subcommand, CLI overrides can turn `on_demand` off as well as on, failover
relays accept `MOQ_FAILOVER_TOKEN` without leaking tokens into `argv`, invalid
CLI guest flags fail fast at startup, and unknown `MOQ_*` environment variables
warn instead of refusing startup when `moq-relay` shares the same shell.

Non-goals: rewriting `moq-tokio`'s shared CLI types upstream, adding
`--failover-token-file` or a two-phase post-merge guest pairing state machine
(dropped as over-hardening), or rewriting `README.md` (handled by
[Split monolithic README.md into doc/ and verify TOML scene examples](/quest/m0/dev-quality/docs-split-and-verification.md)).

## Plan

Decided 2026-12-26 (maintainer `/quest-review`, trimmed in pruning pass):

- ✅ Support `MOQ_FAILOVER_TOKEN` env var (no literal `--failover-token` CLI
  flag in `argv`, and no extra `--failover-token-file` / conflict-check flag)
  (rejected: literal CLI token flag leaking into `ps`; adding a second
  token-file flag).
- ✅ Warn via `tracing::warn!` on unknown `MOQ_*` environment variables
  instead of refusing startup (rejected: hard refusal on unknown `MOQ_*` env
  vars, which breaks shells running `moq-relay` alongside `moq-studio`).

Why this matters (verified in code):

- **Wrong `--recordings` help text (`rs/moq-studio/src/main.rs:94-96`)**:
  Claims `"Defaults to the scene file's."`, contradicting `show.rs:226-231`
  where app-storage shows default to the user's Videos/Movies folder.
- **One-way `--on-demand` flag (`rs/moq-studio/src/main.rs:87-92`, `rs/moq-studio/src/stream.rs:422-424`)**:
  `on_demand` is a `bool` combined via `self.flags.on_demand || self.saved.on_demand`,
  so a user cannot override saved `on_demand = true` to `false` from CLI.
- **No secret-safe one-run failover token (`rs/moq-studio/src/main.rs:106-112`, `rs/moq-studio/src/stream.rs:410-445`)**:
  Headless runs overriding `--failover` have no env var equivalent to
  `MOQ_CONNECT_TOKEN` without embedding `?jwt=` in `argv`.
- **Unvalidated CLI guest flags (`rs/moq-studio/src/main.rs:208-221`)**:
  Passing obviously invalid values (`--join-page` with non-`https://`,
  `--guest-expiry < 1m`, nonexistent `--room-key`) opens the full GUI window
  and buries the error inside Settings > Guests.
- **Hidden `ctl` subcommand (`rs/moq-studio/src/main.rs:201-206`)**:
  `ctl` is intercepted before `Config::parse()`, so `moq-studio --help` never
  mentions it.
- **Strict `MOQ_*` env trap (`rs/moq-studio/src/main.rs:58`)**:
  `#[usage(unknown_env(prefix = "MOQ_"))]` refuses to launch whenever
  `MOQ_LISTEN_*` or `MOQ_AUTH_*` is exported in the same shell.

Implementation steps:

1. **Fix `--recordings` help text and mention `ctl` in `--help` (`rs/moq-studio/src/main.rs`)**:
   - Update `--recordings` doc comment to match `show.rs` (Videos/Movies folder
     for app-storage shows, beside the scene file for standalone paths).
   - Document `moq-studio ctl <command>` prominently in `Config`'s top-level
     help / `after_help`.
2. **Make `--on-demand` tri-state (`rs/moq-studio/src/main.rs`, `rs/moq-studio/src/stream.rs`)**:
   - Change `--on-demand` from `bool` to `Option<bool>` (preserving bare
     `--on-demand` as `Some(true)` while accepting `--on-demand=false`), and
     update `Stream::on_demand()` to `self.flags.on_demand.unwrap_or(self.saved.on_demand)`.
3. **Add `MOQ_FAILOVER_TOKEN` env var (`rs/moq-studio/src/main.rs`, `rs/moq-studio/src/stream.rs`)**:
   - Read optional `MOQ_FAILOVER_TOKEN` (ignoring it in the unknown-`MOQ_*`
     env check) and supply it to the failover relay connection when set.
4. **Validate self-contained CLI guest flags at startup (`rs/moq-studio/src/main.rs`)**:
   - Add `Config::check_guests()` in `main()` rejecting `--guest-expiry < 1m`,
     non-`https://` `--join-page` (matching `guests.rs` local-dev rules), and
     missing/unreadable `--room-key` paths before opening the window.
5. **Warn instead of refusing unknown `MOQ_*` env vars (`rs/moq-studio/src/main.rs`)**:
   - Remove `unknown_env(prefix = "MOQ_")` from `#[usage(...)]` on `Config`
     (`main.rs:57`). After `config.log.init()?`, scan `std::env::vars_os()` via
     `usage_rs::argv::env::unknown(...)` (ignoring `MOQ_FAILOVER_TOKEN`) and
     log unrecognized `MOQ_*` vars via `tracing::warn!`.
6. **Tests**:
   - Add CLI parsing/validation tests in `rs/moq-studio/src/main.rs` covering
     `--on-demand=false` overriding saved `true`, `MOQ_FAILOVER_TOKEN`,
     `check_guests()` startup errors, `ctl` in `--help`, and unknown `MOQ_*`
     env vars not aborting startup.

Validation: `just ci` passes; `moq-studio --help` documents `ctl` and accurate
`--recordings` defaults.

## Related

- [Split monolithic README.md into doc/ and verify TOML scene examples](/quest/m0/dev-quality/docs-split-and-verification.md) - updates CLI documentation alongside the `README.md` split
