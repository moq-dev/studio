# [S] Fix CLI flag contradictions, upfront validation, and help clarity

## Goal

`moq-studio --help` accurately describes every flag and mentions the `ctl`
subcommand, CLI overrides can turn `on_demand` off as well as on, failover
relays accept a secret-safe `MOQ_FAILOVER_TOKEN` env var or
`--failover-token-file <path>` without leaking tokens into `argv`, invalid CLI
guest flags fail fast on self-contained errors and report pairing errors clearly
after merging with the opened show, and `MOQ_*` environment handling does not
trap users running `moq-relay` in the same shell.

Non-goals: removing `--watch` (handled by
[Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md)),
rewriting `moq-tokio`'s shared CLI types upstream, or rewriting `README.md`
(handled by
[Split monolithic README.md into doc/ and test-verify TOML and CLI flag docs](/quest/m0/dev-quality/docs-split-and-verification.md)).

## Plan

Decided 2026-12-26 (maintainer, `/quest-review`):
- ✅ Add `MOQ_FAILOVER_TOKEN` environment variable and
  `--failover-token-file <path>` with no literal secret CLI flag (rejected: a
  literal `--failover-token <jwt>` CLI flag that leaks secrets into `ps` and
  shell history; dropping scripted failover credential overrides entirely).
- ✅ Warn via `tracing::warn!` on unknown `MOQ_*` environment variables
  instead of refusing startup (rejected: hard refusal on unknown `MOQ_*` env
  vars, which breaks shells running `moq-relay` alongside `moq-studio`).

Why this matters (verified in code):

- **Wrong `--recordings` help text (`rs/moq-studio/src/main.rs:94-96`)**:
  Claims `"Defaults to the scene file's."`, contradicting `show.rs:226-231`
  where app-storage shows default to the user's Videos/Movies folder.
- **One-way `--on-demand` flag (`rs/moq-studio/src/main.rs:87-92`, `rs/moq-studio/src/stream.rs:422-424`)**:
  `on_demand` is a `bool` combined via `self.flags.on_demand || self.saved.on_demand`,
  so a user whose show saved `on_demand = true` cannot override it to `false`
  for one run from the CLI.
- **No secret-safe one-run failover credential override (`rs/moq-studio/src/main.rs:106-112`, `rs/moq-studio/src/stream.rs:410-445, 551`)**:
  While `Stream::dials` (`stream.rs:551`) already reads a saved failover token
  from the OS credential store for interactive use, `--connect-token` applies
  only to `--connect` (and takes a literal value or `MOQ_CONNECT_TOKEN`, not a
  file). Headless or scripted runs overriding `--failover` have no secret-safe
  way to supply a one-run failover token without embedding `?jwt=` in `argv`
  (exposing it in `ps` and shell history).
- **Unvalidated CLI guest flags (`rs/moq-studio/src/main.rs:208-221`, `rs/moq-studio/src/guests.rs:137-155`)**:
  `main()` validates `check_deprecated`, `check_watch`, and `check_control`,
  but never validates `config.guests`. Passing invalid self-contained values
  (`--join-page` with non-`https://`, `--guest-expiry < 1m`, nonexistent
  `--room-key`) or unpaired settings opens the full GUI window and silently
  buries the error inside Settings > Guests (or silently ignores
  `--guest-expiry`).
- **Hidden `ctl` subcommand and noisy `--help` (`rs/moq-studio/src/main.rs:201-206`)**:
  `ctl` is intercepted via `std::env::args_os().nth(1) == "ctl"` before
  `Config::parse()`, so `moq-studio --help` never mentions `ctl` at all, while
  flattening 30+ low-level `--connect-*` / `--quic-*` / `--websocket-*` flags
  directly into top-level help output.
- **Strict `MOQ_*` env trap (`rs/moq-studio/src/main.rs:58`)**:
  `#[usage(unknown_env(prefix = "MOQ_"))]` makes `moq-studio` refuse to launch
  whenever a developer or streamer has `MOQ_LISTEN_*`, `MOQ_AUTH_*`, or other
  `moq-relay` variables exported in the same shell.

Implementation steps:

1. **Fix `--recordings` help text (`rs/moq-studio/src/main.rs`)**:
   - Update `--recordings` doc comment to state accurately: defaults to the
     user's Videos/Movies folder for shows in app storage, or beside the scene
     file for standalone scene paths.
2. **Make `--on-demand` tri-state (`rs/moq-studio/src/main.rs`, `rs/moq-studio/src/stream.rs`)**:
   - Change `--on-demand` from `bool` to `Option<bool>` (preserving bare
     `--on-demand` as `Some(true)` while accepting `--on-demand=false` /
     `--on-demand=true` via `usage-rs`, or a matching explicit flag value), and
     update `Stream::on_demand()` to `self.flags.on_demand.unwrap_or(self.saved.on_demand)`
     and `overridden.on_demand` to `self.flags.on_demand.is_some()`.
3. **Add `MOQ_FAILOVER_TOKEN` and `--failover-token-file <path>` (`rs/moq-studio/src/main.rs`, `rs/moq-studio/src/stream.rs`, `rs/moq-studio/src/engine/air.rs`)**:
   - Support reading a one-run failover token from `--failover-token-file <path>`
     (reading and trimming the file contents, failing fast if the path is
     missing/unreadable or empty, and refusing if both `--failover-token-file`
     and `MOQ_FAILOVER_TOKEN` are set at once) or from the `MOQ_FAILOVER_TOKEN`
     environment variable (no literal `--failover-token` CLI flag so tokens
     never appear in `argv`/`ps`; pass `"MOQ_FAILOVER_TOKEN"` in
     `usage_rs::argv::env::unknown`'s ignore list so it never triggers an
     unknown-env warning). Pass the token exclusively to the failover relay
     connection, and document in `--failover` help that saved credentials from
     Settings > Destinations (OS credential store) are used by default.
   - Check pairing with an effective failover relay only *after* merging CLI
     flags with the opened show's saved settings (so passing
     `MOQ_FAILOVER_TOKEN` / `--failover-token-file` with a failover relay saved
     in `show.stream.toml` works cleanly; warn/error if no failover relay is
     configured in either CLI or show).
4. **Validate CLI guest flags in two phases (`rs/moq-studio/src/main.rs`, `rs/moq-studio/src/guests.rs`, `rs/moq-studio/src/stream.rs`)**:
   - **Phase 1 — Startup (`Config::check_guests` in `main()`)**: validate only
     self-contained flag invariants that are wrong regardless of what the show
     has saved:
     - Reject `--guest-expiry < 1m`.
     - Reject `--join-page` with non-`https://` scheme (matching `guests.rs`
       rules, allowing local dev addresses only if `guests.rs` does).
     - Reject `--room-key` pointing to a missing or unreadable file.
   - **Phase 2 — After merging with the opened show's saved settings**:
     validate effective pairings (e.g., `--room` without an effective room key,
     `--room-key` without an effective room, `--guest-expiry` without an
     effective room — allowing `moq-studio show.toml --guest-expiry 1h` when
     `show.toml` already saves a room and key!), and surface any resulting
     guest-config failure prominently on open (startup toast/notice in GUI,
     immediate error exit in `--headless`) rather than burying it silently in
     Settings > Guests.
5. **Surface `ctl` and group/trim `--help` (`rs/moq-studio/src/main.rs`)**:
   - Document `moq-studio ctl <command>` prominently in `Config`'s top-level
     help / `after_help` (or via a proper `usage-rs` subcommand if compatible
     with opening a positional `show.toml` file), and mark advanced transport
     flags under clear headings or concise descriptions so basic flags
     (`scenes`, `--connect`, `--broadcast`, `--recordings`, `--control`, `ctl`)
     are immediately scannable.
6. **Warn instead of refusing unknown `MOQ_*` env vars (`rs/moq-studio/src/main.rs`)**:
   - Remove `unknown_env(prefix = "MOQ_")` from `#[usage(...)]` on `Config`
     (`main.rs:57`). After `config.log.init()?`, scan `std::env::vars_os()` via
     `usage_rs::argv::env::unknown(Config::spec().root, "MOQ_", &[], ...)`
     (matching `moq/rs/moq-bench/src/config.rs:186`) and emit a `tracing::warn!`
     naming any unrecognized `MOQ_*` variables so typos remain visible in logs
     without preventing startup when `MOQ_LISTEN_*` / `MOQ_AUTH_*` are set for
     a local `moq-relay`.
7. **Tests**:
   - Add CLI parsing/validation tests in `rs/moq-studio/src/main.rs` covering
     `--on-demand=false` overriding saved `true`, `--failover-token-file` and
     `MOQ_FAILOVER_TOKEN` (both with `--failover` and with a show's saved
     failover), self-contained startup validation vs post-merge pairing checks
     (explicitly testing `show.toml --guest-expiry 1h` with a saved room/key
     succeeds), `ctl` presence in `--help`, and verifying unknown `MOQ_*` env
     vars do not abort parsing.

Validation: `just ci` passes; `moq-studio --help` documents `ctl` and accurate
`--recordings` defaults; invalid guest flags fail immediately with clear errors.

## Related

- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - removes `--watch` from `Config`
- [Split monolithic README.md into doc/ and test-verify TOML and CLI flag docs](/quest/m0/dev-quality/docs-split-and-verification.md) - enforces CLI flag docs match `Config` automatically
