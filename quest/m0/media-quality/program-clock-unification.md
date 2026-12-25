# [S] Unify program video and audio timestamps onto moq_mux::Clock via Clock::Host

## Goal

`Engine::run_program` and program/recording audio encoding stamp outgoing
media directly onto `moq_mux::Clock` (using `moq_audio::encode::Clock::Host`)
instead of advancing from a one-shot startup `epoch` on raw monotonic
`Instant`, keeping program video PTS, program audio PTS, and
`catalog.sync.clock` (UTC wall mapping) locked together across multi-hour
host clock slew and host suspend while keeping `bus::Driver` sample-exact on
`start: Instant` for `moq_audio::playout::Mix` and media clips.

Non-goals: per-source track encoding or viewer-side composition offsets
(removed by
[Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md)
and
[Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md)),
or changing `bus::Driver`'s monotonic sample-exact contract required by
`moq_audio::playout::Mix`.

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`): ✅ keep
`bus::Driver` sample-exact on `start: Instant` and stamp outgoing video and
Opus audio onto `moq_mux::Clock` using upstream `moq_audio::encode::Clock::Host`
(rejected: slewing `bus::Driver` onto `moq_mux::Clock`, which breaks
`moq_audio::playout::Mix`'s `bus_pos == (t - start) * rate` contract; keeping
raw `Instant` PTS, which drifts `catalog.sync.clock` off UTC by 0.36–3.6 s
over 2 hours and permanently desynchronizes wall time after host suspend).

Why this matters:

- `publish()` (`rs/moq-studio/src/engine.rs:2352`) reads
  `epoch = Duration::try_from(clock.capture(start)?)?` once at startup.
- `run_program` (`rs/moq-studio/src/engine.rs:2029`) stamps program video at
  `at = epoch + tick.saturating_duration_since(start)`, and audio encoding
  (`rs/moq-studio/src/engine.rs:2225`, `rs/moq-studio/src/mix.rs:201`) stamps
  blocks at `epoch + block.position / rate` with `Producer::new` (sample-count
  mode).
- Meanwhile `moq_mux::Clock` (`moq/rs/moq-mux/src/clock.rs:149-168`) slews
  toward UTC at up to 500 ppm and jumps across host suspend (`suspended()`),
  and `catalog.sync.clock` advertises its UTC wall mapping. Over a 2-hour
  stream on macOS/Windows (or across NTP slew / laptop sleep), `wall + pts`
  drifts silently away from real UTC wall time.
- Upstream `moq-dev/moq` `main` exposes `moq_audio::encode::Clock::Host` on
  `moq_audio::encode::Options`, which smoothly resamples audio by up to
  2,000 ppm (4x `moq_mux::Clock`'s 500 ppm slew cap) and automatically
  re-anchors across suspend jumps.

Implementation steps:

1. **Stamp program video from `moq_mux::Clock` (`rs/moq-studio/src/engine.rs`)**:
   - In `run_program`, compute each tick's `Timestamp` from
     `self.program.clock.capture(tick)` (falling back to
     `self.program.clock.now()` if `tick` is slightly ahead of the clock's
     read), flooring strictly above the previous frame's timestamp so frame
     PTS never rewinds or repeats.
2. **Encode program/recording audio with `Clock::Host` (`rs/moq-studio/src/engine.rs`, `rs/moq-studio/src/mix.rs`)**:
   - Set `options.clock = moq_audio::encode::Clock::Host` in `audio_options()`
     (or wherever program/recording Opus producers are constructed).
   - Pass `start: Instant` and `clock: moq_mux::Clock` into `mix::encode` and
     `Engine::encode_audio` instead of a frozen `epoch: Duration`.
   - For each bus block at `block.position`, map
     `block_at = start + Duration::from_nanos(block.position * 1_000_000_000 / rate)`
     onto `clock.capture(block_at)` (falling back to `clock.now()` when
     `block_at > now`) and pass that timestamp to `audio.write(...)`.
   - Keep `bus::Driver` advancing sample-exact from `start` so
     `Mixed::start()` and `moq_audio::playout::Mix` stay aligned.
3. **Tests**:
   - Add a deterministic `kio::clock` test with a +100 ppm wall skew over 2
     simulated hours and a 10 s host suspend asserting that (a) emitted
     program video and audio PTS stay within 1 frame of each other throughout,
     (b) `clock.wall_clock(pts)` stays within 20 ms of host wall time, and
     (c) post-suspend video and audio jump forward together cleanly.

Validation: `just ci` passes.

## Required

- [Pin current moq](/quest/m0/pin-moq.md) - brings in `moq_audio::encode::Clock::Host`

## Related

- [Bound audio bus advance per tick and skip cleanly across host sleep jumps](/quest/m0/resilience/bounded-audio-clock-advance.md) - skips `bus::Driver` cleanly across suspend jumps
- [Play broadcast audio through moq_audio::playout](/quest/m0/audio-playout.md) - relies on `bus::Driver` staying sample-exact from `start: Instant`
- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - removes viewer composition's `offset: 0` path
