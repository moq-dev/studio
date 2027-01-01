# [M] Fix studio guest retries, blocking feed drop, API redaction/status, autosave churn, and live model invariants

## Goal

Fix the production regressions and weakened invariants introduced in
`rs/moq-studio` during the 2026-12-31–2027-01-01 hardening wave (`#636`,
`#653`, `#654`, `#657`, `#660`, `#672`):

- Persistent guest renewal or return-feed failures never amplify into
  exponential retry task storms or 1 Hz OS-thread respawn loops, and dropping a
  guest `Feed` never blocks the `Program` actor thread on `thread.join()`.
- Control API redaction no longer censors ordinary English words like
  `"basic"`/`"bearer"`, stopped-engine destination requests return `500`
  (`internal`), and query-parameter rejection is consistent and accurate across
  command routes.
- `ShowDoc::flush_autosave` stops re-serializing the entire `Collection` to
  TOML on every `Take`/`Cut`/`SetOffAir`, and externally modified read-only
  `destinations.toml` files report `DestinationError::External` rather than
  `PermissionDenied`.
- `Thumbnails::fail`, `encoder_load`, `export::capacity`, `engine/audio.rs`,
  and `LiveController`'s `klaw` invariants are all sound and free of dead/leaky
  state.

Non-goals: splitting `engine/program.rs` or `api.rs` into new files for their
own sake, changing the control API's public JSON schema beyond accurate
status/error consistency, or reworking `rs/moq-egress` / `rs/moq-scene` (owned
by their sibling `m0` quests).

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` 35-hour audit):

- **Bounded guest retries & non-blocking `Feed::drop`
  (`rs/moq-studio/src/guests.rs`, `rs/moq-studio/src/feed.rs`,
  `rs/moq-studio/src/engine/program.rs`)**:
  - Replace the per-guest untracked `tokio::spawn(sleep(1s) -> wake.send(()))`
    calls in `Renewals::sync` (`guests.rs:1227-1237`) and `Renewals::renew`
    (`guests.rs:1269-1276`) with a single deduplicated, cancellable retry timer
    backed by `crate::retry::Retry` (so `K >= 2` failing guests cannot trigger
    `K -> K^2 -> ...` task amplification).
  - Apply the same deduplicated `crate::retry::Retry` wake in `Feeds`
    (`feed.rs:108-114, 176-188`), including when `Feeds::open` fails
    synchronously in `Feeds::sync` so transient `open` errors still retry with
    backoff instead of wedging silently or respawning an OS thread every 1 s.
  - Remove synchronous `task.join()` from `Drop for Feed` (`feed.rs:212-220`)
    and retire stopped guest-audio threads off the `Program` actor thread
    (tracking handles alongside `video_stops` so shutdown still joins cleanly
    without stalling live ticks).
- **Control API redaction, stopped-engine status, and query consistency
  (`rs/moq-studio/src/api.rs`, `README.md`, `doc/api.md`)**:
  - Fix `redact_text` / `auth_scheme` (`api.rs:1451-1540`) without weakening
    credential masking: keep `Bearer`/`Basic` masking on by default (preserving
    existing required tests at `api/test.rs:689` (`bEaReR three`) and `:706`
    (`"Bearer": secret`) and `doc/api.md:242-244`) and exempt only a narrow,
    explicit set of harmless diagnostic phrases such as `basic profile` so
    errors like `"H.264 basic profile unsupported"` remain readable while
    word-shaped secrets like `rejected Bearer hunter` stay redacted.
  - Check `error.chain()` for `crate::engine::ProgramStopped` in
    `ApiError::destination` (`api.rs:2125-2142`) so destination routes return
    `500 internal` when the mixer stops, matching `ApiError::guest` and
    `doc/api.md:57`.
  - Tighten `reject_query` (`api.rs:542-550`) and route query checks
    (`api.rs:164-196, 334`): reject bare trailing `?` consistently (matching
    `/api/v1/moq`), make the error message accurate when a caller passes
    non-`expected_revision` query params (e.g. `?foo=bar`), and reject
    unexpected query parameters on all read/upgrade routes that accept none
    (`/state`, `/ws`, `/preview`, `/preview/frame`, `/scenes/{id}/frame`,
    `/sources/{id}/frame`, `/health`). Update `README.md` and `doc/api.md` in
    lockstep.
  - Clean up minor `api.rs` sloppiness from `#653`: open once in `web_file`
    (`api.rs:1985-1995`) and read `handle.metadata().await` instead of calling
    `tokio::fs::metadata` twice before opening; look up preview tickets once in
    `moq_handler` (`api.rs:444-470`); remove remaining `.to_string()`
    round-trips in `ws_command` (`api.rs:942-996`).
- **Autosave dirty tracking & CAS pre-check (`rs/moq-studio/src/engine/program.rs`,
  `rs/moq-studio/src/autosave.rs`)**:
  - Stop `ShowDoc::flush_autosave` (`program.rs:1901-1922`) from serializing
    `Collection::to_toml()` on every `Take`/`Cut`/`SetOffAir` when the durable
    document has not changed since the last queued/completed save (track
    document version/revision against last queued and last saved bytes while
    keeping shutdown re-checks intact on failed retries).
  - In `autosave::write_private` (`autosave.rs:77-118`), compare current file
    contents against `held` before opening `&path` with `write(true)` so
    `Store::changed` reports `DestinationError::External` instead of
    `PermissionDenied` on an externally modified `0o444` `destinations.toml`.
- **Program render, thumbnails, audio worker & `LiveController` `klaw` invariants
  (`rs/moq-studio/src/engine/{program.rs,thumbnails.rs,audio.rs,live.rs,live/model.rs,outputs.rs}`)**:
  - Fix `Thumbnails::fail` (`thumbnails.rs:46-50`) so render errors do not clear
    `inflight` entries for still-running background JPEG tasks (use generation
    or preserve `inflight` until `JpegReady` completes).
  - Fix `encoder_load` sliding-window math (`program.rs:1767-1787`) so elapsed
    time reflects the actual active window instead of `.max(ENCODER_WINDOW)`
    making the lookup dead code and under-reporting the first second.
  - Reuse `export::capacity(...)` at `program.rs:1737-1748` instead of
    duplicating its 11-line formula inline, and remove tautological stale
    `VideoReady` guards (`program.rs:955-974`).
  - Restore the three strict `klaw` assertions weakened in `#654`
    (`engine/live/model.rs:118-126, 231-233` — `StopVideo`, `OpenVideo`, and
    opener state equality) by fixing the `LiveController`/`Program` video
    opener ownership seam (`live.rs:341-352`, `program.rs:887-891`).
  - In `engine/audio.rs`: replace `Arc<Mutex<Option<Instant>>>` (`audio.rs:112`)
    with `AtomicBool`, restore skip-and-warn on single-block
    `frames.frame(&block)` timestamp capture errors (`audio.rs:439`) instead of
    failing the live show, initialize `recover_preview` backoff cleanly
    (`audio.rs:200-217`), and add a deterministic paused-clock test for
    `recover_preview` backoff.
- **Verification**: Add deterministic `Manual`/paused-clock tests covering
  multi-guest renewal failure (bounded wake count, no exponential task storm),
  `Feeds::open` retry backoff, non-blocking `Feed` retirement, `"H.264 basic
  profile"` non-redaction, stopped-engine `500` on destination routes,
  `0o444` external `destinations.toml` CAS, `Thumbnails::fail` in-flight
  preservation, `encoder_load` warm-up window, and strict `live/model.rs`
  `klaw` invariants. Run `just ci` (including `render-sw`).

## Related

- [fix-egress-stall-redaction-and-model-parity](/quest/m0/fix-egress-stall-redaction-and-model-parity.md) - sibling `m0` regression fixes in `moq-egress`
- [fix-scene-cache-and-loop-regressions](/quest/m0/fix-scene-cache-and-loop-regressions.md) - sibling `m0` regression fixes in `moq-scene`
- [rework-heavy-models-and-prune-tautologies](/quest/m1/rework-heavy-models-and-prune-tautologies.md) - removes `feed.rs::exit_worker` busy-wait test hook
