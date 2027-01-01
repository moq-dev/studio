# [M] Fix studio guest retries, blocking feed drop, audio worker, thumbnails, and live model invariants

## Goal

Fix the runtime-stability regressions and weakened invariants introduced in
`rs/moq-studio` during the 2026-12-31–2027-01-01 hardening wave (`#636`,
`#653`, `#654`, `#660`):

- Persistent guest renewal or return-feed failures never amplify into
  exponential retry task storms or 1 Hz OS-thread respawn loops, and dropping a
  guest `Feed` never blocks the `Program` actor thread on `thread.join()`.
- Single-block audio timestamp capture errors warn and skip instead of failing
  a live show, `engine/audio.rs` uses `AtomicBool` instead of a mutexed
  timestamp, and `recover_preview` backoff is tested deterministically.
- `Thumbnails::fail` preserves in-flight background JPEG tasks, `encoder_load`
  measures its active sliding window accurately, `export::capacity` is reused,
  and `LiveController`'s weakened `klaw` invariants are restored.

Non-goals: control API redaction/status/query fixes and autosave dirty-tracking
(owned by
[fix-studio-api-and-autosave-regressions](/quest/m0/fix-studio-api-and-autosave-regressions.md)),
splitting `engine/program.rs`, or reworking `rs/moq-egress` / `rs/moq-scene`.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` 35-hour audit; split from
control API & autosave hardening in the 2027-01-01 vision audit so runtime
stability and HTTP/persistence fixes land in parallel):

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
  `Feeds::open` retry backoff, non-blocking `Feed` retirement, `Thumbnails::fail`
  in-flight preservation, `encoder_load` warm-up window, `recover_preview`
  backoff, and strict `live/model.rs` `klaw` invariants. Run `just ci`
  (including `render-sw`).

## Related

- [fix-studio-api-and-autosave-regressions](/quest/m0/fix-studio-api-and-autosave-regressions.md) - sibling `m0` control API and autosave hardening in `moq-studio`
- [fix-egress-stall-redaction-and-model-parity](/quest/m0/fix-egress-stall-redaction-and-model-parity.md) - sibling `m0` regression fixes in `moq-egress`
- [fix-scene-cache-and-loop-regressions](/quest/m0/fix-scene-cache-and-loop-regressions.md) - sibling `m0` regression fixes in `moq-scene`
- [rework-heavy-models-and-prune-tautologies](/quest/m1/rework-heavy-models-and-prune-tautologies.md) - removes `feed.rs::exit_worker` busy-wait test hook
