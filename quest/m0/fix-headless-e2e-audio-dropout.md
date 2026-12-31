# [M] Isolate and fix headless_show_end_to_end audio dropout on x86_64 Lavapipe

## Goal

Reproduce and instrument the `headless_show_end_to_end` `room::check_mix` audio
dropout failing `main` Nightly on x86_64 Lavapipe (run `52985189271` at
`8f3e322c`), pinpoint the exact failing hop (playout underrun/stretch, Tokio
I/O starvation from synchronous guest return encoding or video tasks, or
bus/encoder `reanchor` discontinuity), make `room::check_mix` fail loud on
`Read::Gap`/`Read::End`, fix the underlying root cause, and prove stability
across repeated x86_64 `just render-sw` runs without weakening tone thresholds.

Non-goals: weakening `room::matches()` thresholds (`LEVEL / 2`, `LEVEL / 10`),
switching `e2e.rs:230` to `check_mix_settles` to mask an early dropout, adding
retries or sleeps, or loading host CPUs (`stress-ng`) / emulating x86_64 to
reproduce flakes.

## Hosts

- linux - runs headless Lavapipe and OpenH264 via `just render-sw`
- x86_64 - reproduces the Nightly software-render failure natively without emulation

## Plan

Settled 2026-12-31 (orchestrator triage of `#642`):

- **Track in `m0` and isolate before patching:** ✅ `headless_show_end_to_end`
  is an `m0` end-to-end verification gate and `main` Nightly is red (run
  `52985189271` at `8f3e322cd97e32b96f52274d9fb74dc15a95be6a`, batch
  `5d33c845..8f3e322c`). This is the 3rd alike `room::check_mix` failure
  (`#606` -> `#620` / run `52772109873` at `5d33c845` -> `#642` / run
  `52985189271` at `8f3e322c`, spanning PRs `#627` `b36381b9`, `#636`
  `3cef7371`, and `#637` `02022e4d`), so per `quest context` we must test the
  shared premise and isolate the deterministic cause on x86_64 before patching
  (rejected: blind immediate patch without reproducing the failing hop; closing
  as a transient flake while `main` Nightly is red and `room::check_mix` has
  failed 3 times).
- **Keep tone assertions strict and fail loud on discontinuities:** ✅ preserve
  `room::matches()` (`LEVEL / 2`, `LEVEL / 10`) and `e2e.rs:230`'s immediate
  `check_mix` check, and make `room::check_mix` fail loud on `Read::Gap` and
  `Read::End` rather than silently concatenating across discontinuities.

Verified failure signature and codebase evidence on `main` (`8f3e322c`):

- **Exact failure:** Nightly run `52985189271` panicked at
  `rs/moq-studio/src/api/test/room.rs:130:5` with
  `expected [true, true, false], decoded [0.026498294, 0.016568815, 0.0016271564]`
  during `rs/moq-studio/src/api/test/e2e.rs:230` (`on_air`), **before**
  `check_mix_settles` started. Both routed tones (400 Hz Alice and 700 Hz Bob,
  expected `> 0.1`) collapsed simultaneously to ~10% while unrouted 1100 Hz
  jumped ~100x — the signature of a shared mid-window dropout, playout
  underrun / WSOLA time-stretch, or bus/encoder `reanchor` discontinuity rather
  than a single unrouted strip.
- **Silent discontinuity masking and Opus loss concealment in test reader (`rs/moq-studio/src/api/test/room.rs:75-131`, `moq/rs/moq-audio/src/decode/consumer.rs:46-48`):**
  - `check_mix` (`room.rs:117-131`) ignores `moq_audio::decode::Read::Gap` and
    `Read::End`, concatenating post-gap samples into the same 100 ms DFT window
    and breaking phase coherence across all tones without reporting the gap.
  - Furthermore, `moq_audio::decode::Consumer` conceals up to the first 100 ms
    of Opus packet loss as ordinary contiguous `Read::Frame`s (`consumer.rs:46-48`,
    also noted in `room.rs:87-89`), so a 20–100 ms decoder-side loss fades both
    tones like `[0.026, 0.017, 0.0016]` while emitting **zero** `Read::Gap`
    events. Checking `Read::Gap` alone cannot rule out short decoder-side loss.
- **Synchronous guest return Opus encoding still on Tokio I/O (`rs/moq-studio/src/feed.rs:163-168`, `rs/moq-studio/src/mix.rs:181-200`):**
  PR `#636` (`3cef7371`) moved program Opus/AAC encoding onto a dedicated
  `"program-audio-encode"` OS thread, but `guests::Feeds` (`feed.rs:163-168`)
  still spawns `Running::run` -> `mix::encode` (`mix.rs:181-200`) directly on
  Tokio I/O workers, running synchronous Opus encoding and per-block `Vec<u8>`
  allocation on the shared async runtime.
- **Audio mixer tick shares Tokio I/O with decode and encoder-open burst:**
  - `audio::Worker::task` (`rs/moq-studio/src/engine/audio.rs:102-177`) drives
    `mixer.advance_to(tick)` (`rs/moq-scene/src/source.rs:439-467`) on
    `io.spawn(...)` (lines 166-175), where stalls past `bus::REACH` skip audio
    and trigger `reanchor` in `Output::encode` (`audio.rs:426-478`).
  - `source_tasks` (`rs/moq-studio/src/engine/program.rs:198, 1492`) run on the
    same Tokio I/O runtime, including 2x `play_audio` playout loops
    (`rs/moq-scene/src/source.rs:1130-1165`) configured with
    `moq/rs/moq-audio/src/playout.rs:69-125` (`MIN_LATENCY = 50ms`,
    `DEFAULT_STRETCH = 200ms`).
  - `headless_show_end_to_end` (`rs/moq-studio/src/api/test/e2e.rs:88-89`) uses
    `worker_threads = 2` while also spawning 2x synchronous OpenH264
    `publish_video` tasks (`room.rs:42-67`), 2x Opus `tone` tasks
    (`room.rs:16-39`), and the `POST /recording/start` + `POST /live/start`
    encoder-open burst (`e2e.rs:219-231`), all inside nextest's
    `gpu-render = { max-threads = 4 }` group (`.config/nextest.toml:3-5`).

Implementation steps:

1. **Instrument and fail loud in `room::check_mix` (`rs/moq-studio/src/api/test/room.rs:117-131`, `rs/moq-studio/src/api/test/e2e.rs:226-231`)**:
   - Log any `Read::Gap` / `Read::End` encountered while draining pre-window
     audio before `after + 100_000` (tests such as
     `guests_join_renew_mix_and_leave` leave `on_air` unread across token
     renewals and undo/redo before re-entering `check_mix`, so older dropped
     groups before `after` can legitimately surface while draining).
   - Fail loud on any `Read::Gap` or `Read::End` overlapping or occurring inside
     the measured window starting at `after + 100_000` (as well as unexpected
     stream EOF before the window completes), instead of silently skipping
     non-frame reads and concatenating across a discontinuity.
   - Include decoder name (e.g. `"alice_mix"` vs `"on_air"`), `after`, frame
     timestamps, frame sample counts, and pre-window vs in-window gap/end counts
     in the failure diagnostic. Because Opus conceals losses `<= 100 ms` as
     contiguous `Read::Frame`s (`moq/rs/moq-audio/src/decode/consumer.rs:46-48`),
     `gaps == 0` does **not** rule out decoder-side packet loss; also inspect
     the encoded audio track's packet timestamps/groups for holes when
     diagnosing a failure.
2. **Reproduce natively on x86_64 Linux with direct hop instrumentation**:
   - Pick an x86_64 Linux host (`host-load pick`, never `stress-ng` or
     `qemu-user`/binfmt emulation) and pin the local reproduction runs to match
     GitHub's `ubuntu-24.04` runner CPU count (`.github/workflows/software-render.yml:20`,
     e.g. via `taskset` to 4 cores) while running `headless_show_end_to_end`
     and the full `just render-sw` suite repeatedly under `.config/nextest.toml`'s
     `gpu-render` concurrency (`max-threads = 4`).
   - Install a test tracing subscriber (no `moq-studio` test installs one by
     default) covering `moq_scene::source`, `moq_studio::engine::audio`,
     `moq_studio::feed`, and `moq_studio::mix` (`mix.rs:110` logs output audio
     skips), AND add direct hop instrumentation where `tracing` is otherwise
     silent:
     - Read `playout.observe()` (or wire `Config::report`) in `play_audio`
       (`rs/moq-scene/src/source.rs:1130-1165`) since `moq/rs/moq-audio/src/playout.rs`
       has no `tracing::` calls and only exposes underruns/stretches via its
       `Observer`/`report` counters.
     - Log every `reanchor` in `Output::encode`
       (`rs/moq-studio/src/engine/audio.rs:439-478`) with block position and
       timestamp delta (currently silent).
   - Record which hop drops, conceals, or stretches first:
     - test-decoder Opus loss concealment (`<= 100 ms` holes in the encoded
       program/return track's groups or packet timestamps),
     - `room::tone` / `room::publish_video` starvation on `e2e.rs`'s 2-worker
       Tokio runtime during `recording/start` + `live/start`,
     - `play_audio` playout underrun / WSOLA time-stretch (`MIN_LATENCY = 50ms`,
       `DEFAULT_STRETCH = 200ms`),
     - `Mixer::advance_to` clock stall (`"skipped audio after the audio clock stalled"`)
       or `Output::encode` `reanchor`, or
     - `guests::Feeds` synchronous Opus encoding blocking Tokio I/O workers.
3. **Fix the verified root cause cleanly**:
   - Fix the production cause revealed by step 2 without patches, sleeps, or
     looser assertions — including moving synchronous guest return Opus
     encoding (`rs/moq-studio/src/feed.rs:163-168`, `rs/moq-studio/src/mix.rs:181-200`)
     off Tokio I/O workers if it contributes to runtime starvation (matching
     `engine/audio.rs`'s dedicated encoder thread design) and fixing any
     `audio::Worker` / `source_tasks` / `play_audio` / `fresh_mix`
     synchronization or scheduling defect identified in reproduction.
   - If the test harness's own in-process `room::tone` / `room::publish_video`
     tasks (`room.rs:16-67`) or `worker_threads = 2` (`e2e.rs:88`) starve the
     mixer under `gpu-render` load, decouple the test's synthetic encoders from
     the mixer's I/O pool cleanly without hiding production stalls.
   - Do **not** weaken `room::matches()` (`LEVEL / 2`, `LEVEL / 10`) or replace
     `e2e.rs:230`'s `check_mix` with `check_mix_settles`.
4. **Add regression coverage and verify stability on x86_64 and Nightly**:
   - Keep the fail-loud in-window `Read::Gap`/`Read::End` check (and encoded-track
     continuity / diagnostics) in `room::check_mix` and add a deterministic
     regression test covering the isolated root cause.
   - Run `just ci`, repeated native x86_64 `just render-sw` runs pinned to the
     runner's CPU count (both full suite runs and repeated
     `headless_show_end_to_end` iterations), and repeated
     `gh workflow run nightly.yml --ref <branch> -f measure=render` runs on the
     fix branch (documented in `CONTRIBUTING.md:75-77`, does not update the
     scheduled checkpoint) to prove zero dropouts on the real `ubuntu-24.04`
     Nightly runner.

Validation: `just ci` passes, CPU-pinned native x86_64 `just render-sw` and
repeated `nightly.yml -f measure=render` runs on the fix branch pass cleanly
(including `headless_show_end_to_end` and `guests_join_renew_mix_and_leave`),
and `room::check_mix` fails loud on in-window `Read::Gap`/`Read::End`
discontinuities with full per-window diagnostics.

## Closes

- [#642](https://github.com/moq-dev/studio/issues/642)
