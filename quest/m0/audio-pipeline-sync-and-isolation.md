# [S] Sync guest return audio to ProgramClock, fix Slot generation race, and test live AAC retry

## Goal

Fix the verified `Slot::write` generation overwrite race in `engine/audio.rs`,
align guest return-feed audio (`mix.rs` / `feed.rs`) with `ProgramClock` /
`moq_mux::Clock` (moving Opus encoding off Tokio I/O workers with demand gating
and reusable buffers), allow off-air preview audio recovery, and close `#639`
with a live-destination AAC failure/retry test plus targeted clock-drift tests.

Non-goals: `LiveController` video/relay shutdown refactoring (handled in
[live-lifecycle-and-shutdown-hardening](/quest/m0/live-lifecycle-and-shutdown-hardening.md)),
guest invite/revocation control-plane fixes (handled in
[api-guests-security-and-lifecycle](/quest/m0/api-guests-security-and-lifecycle.md)),
or expanding `mix/model.rs` and `feed/video.rs` coverage (sequenced into `m1`
in [scene-and-engine-klaw-proptest-proofs](/quest/m1/scene-and-engine-klaw-proptest-proofs.md)).

## Plan

Decided 2026-12-31 (`Orchestrator:` bug-hunt `/quest-plan`): keep all audio
pipeline fixes and `#639` in one focused `[S]` quest touching `engine/audio.rs`,
`mix.rs`, `feed.rs`, `engine/guests.rs` (for passing `ProgramClock` to `Feeds`,
a minor seam shared with `api-guests-security-and-lifecycle`), and
`engine/program.rs` (if off-air audio recovery needs a program-side reopen
trigger, shared with `live-lifecycle-and-shutdown-hardening`) (rejected:
merging into the larger lifecycle quest; leaving `#639` as a separate
standalone test-only quest).

### Verified defects to fix

1. **`Slot::write()` unchecked generation overwrite (`rs/moq-studio/src/engine/audio.rs:201-210, 365-374`)**:
   - `Track::set()` bumps `state.generation` and sets `ready = true` before
     queuing `Command::Install`. If the old producer fails mid-`write()` on
     the encode thread before `Command::Install` runs, `Slot::write()`
     unconditionally overwrites `*self.state.lock().unwrap()` with
     `ready: false, error: Some(old_error), generation: self.generation`,
     clobbering the newly installed replacement and causing a relay-free
     AAC-only live session to abort immediately.
   - Guard the error write in `Slot::write()` under the mutex with
     `if state.generation == self.generation` before updating `State`.
2. **Guest return-feed audio bypasses `moq_mux::Clock`, blocks Tokio I/O, and encodes without demand (`rs/moq-studio/src/mix.rs:185-205`, `rs/moq-studio/src/feed.rs:146-168`, `rs/moq-studio/src/engine/guests.rs:41`)**:
   - `feed.rs` publishes guest return catalogs on the shared `moq_mux::Clock`
     (which advances `.program` video across host suspend and wall-clock drift),
     but `mix::encode` stamps audio as raw
     `epoch + block.position * 1_000_000 / rate` — causing permanent A/V desync
     for every guest after host suspend or clock drift.
   - `feed.rs:163` runs `mix::encode` directly on Tokio async worker threads,
     allocating a fresh `Vec<u8>` every 10 ms per guest and encoding Opus even
     when nobody subscribes to `.return`.
   - Stamp guest return audio through `ProgramClock` / `moq_mux::Clock::capture`
     (matching `engine/audio.rs`), gate encoding on `audio.demand().wanted()`
     with `reanchor()` on demand edges, reuse a scratch byte buffer, and run
     synchronous Opus encoding off Tokio I/O workers.
3. **Unrecoverable off-air preview audio (`rs/moq-studio/src/engine/audio.rs:365-374, 413-416`, `rs/moq-studio/src/engine/program.rs`)**:
   - A single `self.off_air.write()` error clears `self.off_air.producer = None`
     permanently. Expose off-air audio status/reopen (e.g. via a `Track` or
     program-side reopen trigger when off-air is active) so transient encoder
     errors do not permanently mute off-air MoQ preview.

### Verification

- **Close `#639`**: add a deterministic `kio::clock::Manual` integration test
  failing AAC mid-stream on a live AAC destination through `Outputs` /
  `Program`, asserting status reads `failed`, retrying it, and asserting audio
  resumes (verifying the test fails if `Track::error()` reporting or
  `retry_aac` is removed).
- **Generation-race regression test (`engine/audio/test.rs`)**: fail a
  superseded `gen = 1` producer concurrently with `Track::set(Ok(gen_2))` and
  assert `available()` stays `true` with `error() == None`.
- **`#[kio::test]` suspend/drift parity test (`mix.rs` / `feed.rs`)**: exercise
  `kio::clock::sim::suspend` and `set_drift` on guest return feeds, asserting
  return audio stays aligned with `.program` video timestamps and encodes zero
  frames while undemanded.

Validation: `just ci` and `just render-sw` pass cleanly.

## Closes

- [#639](https://github.com/moq-dev/studio/issues/639)

## Related

- [Fix LiveController video flush race, shutdown leaks, and render-loop bugs](/quest/m0/live-lifecycle-and-shutdown-hardening.md) - sibling engine lifecycle quest (minor overlap in `engine/program.rs`)
- [Harden control API limits, secret redaction, and guest lifecycle invariants](/quest/m0/api-guests-security-and-lifecycle.md) - sibling guest control-plane quest (minor overlap in `engine/guests.rs`)
- [Add klaw state-machine models and proptest suites for moq-scene and engine](/quest/m1/scene-and-engine-klaw-proptest-proofs.md) - `m1` expansion of `mix/model.rs` and `feed/video.rs` unit tests
