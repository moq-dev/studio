# [S] Pace unevenly interleaved media tracks without starving audio

## Goal

Local media files with coarse or uneven track interleaving (MKV/WebM, MPEG-TS,
and FLV — video-before-audio or audio-before-video, for interleave chunks up to
`10s` whose unplayed payload fits within the `64 MiB` cache budget `CACHE`)
play through `moq-scene` with bounded A/V skew and zero late-cut audio frames
in `playout::Writer`, while sparse, cover-art, or declared-but-empty
(never-started) tracks stay bounded well inside `CACHE` (during both startup
priming and playback) and played audio groups still reclaim cleanly.

Non-goals: replacing `Import::Indexed`'s DTS-ordered MP4 reading, disabling
`AHEAD`, adding MKV-only special cases, supporting interleave gaps longer than
`MAX_LOOKAHEAD` or raising `CACHE` above `64 MiB` for single chunks larger than
`64 MiB`, or moving playback-clock pacing into `moq-dev/moq` (`moq-mux`
demuxers are push-fed byte parsers; playback pacing and local cache retention
belong in `moq-scene`).

## Plan

Settled 2027-01-01 (`Orchestrator:`):

- ✅ **Per-track watermarks + bounded slowest-active-track pacing
  (`MAX_LOOKAHEAD = 12s`) + bounded startup priming**: track per-track buffered
  `latest: Option<Duration>` (and first-seen `origin: Option<Duration>` for
  mixed timestamp origins) on the exact `video`/`audio` tracks picked by
  `source::pick` in `Input::start` (`rs/moq-scene/src/media.rs:231-254`), plus
  per-output watermarks and finished state in `Import::Indexed`. Replace
  `Window::through`'s single-max pacing (`rs/moq-scene/src/media.rs:445-460`)
  with the slowest active track's elapsed wait clamped from below by a
  per-track origin-normalized `MAX_LOOKAHEAD` cap, defer `budget / 4`
  byte-pressure sleep/pin rotation on coarsely skewed tracks while
  `pool.used() < budget` whenever `previous > through` (so the `AHEAD = 2s`
  margin is never discarded), and bound `Stream::prime` by `MAX_LOOKAHEAD` for
  a track that has received zero packets while another track is already
  `>= MAX_LOOKAHEAD` ahead.
- Rejected:
  - *Pure demand-waking via `Progress` alone*: a cover-art or slide video
    decoder awaits `consumer.next()` immediately after frame 0, which would
    keep the reader awake scanning up to the `64 MiB` cache (~16+ minutes of
    high-bitrate Opus or hours of 128 kbps Opus).
  - *Globally sleeping less or disabling `AHEAD = 2s`*: removes normal read-ahead
    pacing without solving 4–10 s coarse interleave chunks.
  - *MKV-only special cases*: MPEG-TS and FLV also run through `Import::Stream`
    in file order and hit the same starvation.
  - *Moving pacing into `moq-dev/moq`*: breaks the boundary between `moq-mux`
    demuxers and `moq-scene`'s playback clock and cache pool.

Why `MAX_LOOKAHEAD = Duration::from_secs(12)`:

- Existing constants (`rs/moq-scene/src/media.rs:24-35`): `AUDIO_GROUP = 1s`,
  `AHEAD = 2s`, `CACHE = 64 MiB` (matching `moq-mux`'s staging budget; live
  group rolling tail is `32 MiB` with `budget / 4 = 16 MiB` rotation).
- `12s` (`AHEAD + 10s`) covers `uneven(60, 4)`'s 4 s chunks and standard coarse
  muxer GOP/cluster interleaves up to `10s` (such as FFmpeg's default `-g 250`
  at 25–30 fps) while preserving the full `AHEAD = 2s` buffer on the lagging
  track (and positive lead ahead of `playout::WRITE_LEAD = 50ms` up to `< 12s`).
- For a cover-art or slide track, `12s` caps buffered `128 kbps` stereo Opus at
  `~192 KiB` (~0.3% of `CACHE`) and continuous `20 Mbps` H.264 video with
  sparse audio at `~30 MiB` (below the `32 MiB` live tail and half of `CACHE`);
  byte-pressure eviction (`pool.used() >= budget`) continues to cap higher
  bitrates at `CACHE = 64 MiB`.

Implementation steps:

1. **Watch the exact picked tracks and store per-track watermarks
   (`rs/moq-scene/src/media.rs`)**:
   - Remove the ad-hoc `listed.video.enabled().next()` /
     `listed.audio.enabled().next()` header registration inside `Import::read`
     (`media.rs:485-499`), which can disagree with `source::pick`
     (`media.rs:231-232`).
   - In `Input::start` (`media.rs:231-254`), right after `source::pick` selects
     `video` and `audio`, attach `Headers` for those exact track names on
     `Import::Stream` (subscribing from `Start::Oldest` and immediately
     scanning startup headers so post-`Clip::open` watermarks are populated).
   - Track per-played-track state: buffered `origin: Option<Duration>`,
     `latest: Option<Duration>`, `swept: Option<Duration>`, `read: Progress`,
     and demuxer-finished state (set when `Import::Indexed` moves a completed
     output to `done` at `media.rs:540-544`, or observed via
     `Progress::finished()` returning `Duration::MAX` from
     `rs/moq-scene/src/source.rs:1423,1445`).
   - Replace scalar `Stream::latest` (`media.rs:84`) with per-track watermarks
     plus helper accessors (`max_latest()` for existing inspection assertions
     and pacing helpers for `read_ahead`).
2. **Bound startup priming for declared-but-empty tracks
   (`rs/moq-scene/src/media.rs:281-294`, `rs/moq-scene/src/source.rs:1368-1450`)**:
   - Add a track-aware priming bound (used by `play_clip` for `Pictures::first`
     and initial audio priming): after polling `read` first (so packets already
     buffered while priming the earlier track are always consumed), if track
     `X` still has **zero packets** (`latest_X.is_none()`) and another played
     track `Y` has already buffered `>= MAX_LOOKAHEAD` past its own origin
     (`latest_Y - origin_Y >= MAX_LOOKAHEAD`), stop priming `X` and return
     `(stream, None)` rather than reading `64 MiB` and failing startup.
   - Keep `X`'s consumer alive into `play_clip`'s `pictures` / `sounds` tasks
     (starting from `consumer.next().await?` / `next_samples(consumer).await?`
     when its initial frame is `None` while `consumer` has not ended) so a
     truly empty track drains cleanly at EOF while a track that starts after
     `MAX_LOOKAHEAD` still joins playback on schedule.
   - Existing startup behavior for single-track files, tracks that *do* have
     packets (`latest_X.is_some()`, e.g., B-frame reordering or slow decoders),
     and files with zero packets on all tracks (`check_startup` at `64 MiB`)
     remains unchanged.
3. **Bounded slowest-active-track pacing and cache-headroom byte pressure in
   `Window::through` and `Stream::read_ahead`
   (`rs/moq-scene/src/media.rs:300-311,445-460`)**:
   - Exclude finished tracks (demuxer-finished or `read.get() == Duration::MAX`)
     from the active set.
   - Work in playback-relative durations (elapsed since `first`) and have
     `read_ahead` sleep until `begin.saturating_add(through)` (dropping the old
     `through.saturating_sub(first)` subtraction at `media.rs:305` so `first`
     is never subtracted twice):
     - `min_active_end = active.map(|t| t.latest.unwrap_or(Duration::ZERO).saturating_sub(first)).min().unwrap_or(Duration::ZERO)`
     - `min_active = min_active_end.saturating_sub(AHEAD)` (an unseen active
       track yields `Duration::ZERO`, so the reader advances without sleeping
       until that track arrives or hits `MAX_LOOKAHEAD`).
     - Define each track's buffered advance past its own origin as
       `span(t) = l.saturating_sub(t.origin.unwrap_or(l).max(first))`, and
       `max_span = tracks.filter_map(|t| t.latest.map(|l| span(t))).max().unwrap_or(Duration::ZERO)`.
     - `cap = max_span.saturating_sub(MAX_LOOKAHEAD)`. When tracks share origin
       `first`, `cap` equals `max_latest.saturating_sub(first).saturating_sub(MAX_LOOKAHEAD)`;
       when timestamp origins are mixed (e.g., audio at `0s`, video at `100s`),
       video's `100s` offset cannot starve audio or inflate `Window::previous`.
     - `through = min_active.max(cap)`.
   - In `Window::through`, store `previous_uneven: bool` alongside `previous`
     and pass `(through, max_span, charged, used, budget, uneven)` where
     `used = pool.used()` and
     `uneven = max_span.saturating_sub(min_active_end) > AUDIO_GROUP`:
     - When `charged - self.charged < budget / 4`: no rotation; return
       `(through, false)`.
     - When `charged - self.charged >= budget / 4`: if
       `(uneven || self.previous_uneven)` **and** `self.previous > through`
       **and** `used < budget` (either the tracks are currently coarsely skewed
       or `self.previous` was saved while coarsely skewed, e.g., a `20 Mbps`
       `10s` video-before-audio chunk or a `21 Mbps` `10s` audio-before-video
       chunk whose rotation lands in the last second of video as skew drops
       below `1s` while `self.previous` still sits ahead of `through`), do
       **not** clamp `through` up to `self.previous` and do **not** rotate
       `keep` pins yet — return `(through, false)` so the full `AHEAD = 2s`
       margin is preserved. Otherwise (single-track or always well-interleaved
       files where neither `uneven` nor `self.previous_uneven` is set,
       preserving `moq-net`'s `32 MiB` single-group rolling tail and
       `a_fast_reader_waits_for_playback_by_time_and_bytes`, OR
       `self.previous <= through`, OR `used >= budget`, enforcing the hard
       `CACHE = 64 MiB` ceiling), rotate normally: update
       `self.charged = charged`, replace `self.previous` with `max_span`, set
       `self.previous_uneven = uneven`, and return
       `(through.max(previous), true)`.
4. **Per-track sweep safety in `Stream::reclaim`
   (`rs/moq-scene/src/media.rs:313-341`)**:
   - Replace scalar `Stream::swept` and `min(self.reads)` with per-track
     `swept: Option<Duration>`.
   - A track is sweep-ready when it is finished (`Progress::finished()`), has
     `swept.is_none()`, has `read > swept.saturating_add(AUDIO_GROUP)`, or has
     caught up with all packets currently buffered for it
     (`latest.is_some_and(|l| read >= l)` — handling both cover-art tracks and
     short tracks whose final packet arrives `< 1s` after a prior sweep, where
     `moq-net`'s idle expiry already spares a live track's latest group).
   - Call `pool.poll(kio::clock::now(), &kio::Waiter::noop())` and update each
     track's `swept = latest` whenever every played track is sweep-ready and at
     least one track has `read > swept.saturating_add(AUDIO_GROUP)`.
   - Verify both regimes: stalled decoders still protect unread packets (since
     `read < latest` and `read <= swept + AUDIO_GROUP`), while cover-art,
     slide, and short-intro tracks no longer block played audio groups from
     expiring. Keep `budget / 4` pinning (`track.pin(*from..)` + `pool.resize`)
     unchanged.
5. **Deterministic tests (`rs/moq-scene/src/media/test.rs` and
   `rs/moq-scene/src/playout.rs` / `source.rs`)**:
   - Use `#[tokio::test(start_paused = true)]` throughout (no host timers or
     wall reads).
   - Cover uneven MKV/WebM (video-before-audio and audio-before-video, 4 s
     `uneven(60, 4)` and 8 s chunks), uneven MPEG-TS, and uneven FLV, asserting
     bounded A/V skew and timely packet delivery.
   - Cover high-bitrate uneven files whose video chunks exceed `budget / 4`
     (both `10s` video-before-audio and `10s` audio-before-video at ~20 Mbps —
     or scaled `budget` — including a rotation boundary landing in the last
     second of a video chunk as skew drops below `AUDIO_GROUP` while
     `pool.used() < budget`), asserting that below `budget` the reader never
     sleeps past `min_active_end.saturating_sub(AHEAD)` unless `cap` requires
     it, keeping the full `AHEAD` margin rather than waking just before either
     track runs dry.
   - Cover sparse/cover-art video (frame 0 only, 30 s slides, and a short intro
     ending `< 1s` after a sweep) plus a declared-but-empty track driven
     through `play_clip` (large enough to exceed `CACHE` if primed unboundedly,
     or with scaled startup budget): assert playback starts, buffered bytes
     stay bounded near `MAX_LOOKAHEAD` (well below `64 MiB`), and played audio
     groups reclaim.
   - Cover early track end / EOF (both `Import::Indexed` shorter track and
     `Import::Stream` `Progress::finished()`), cancellation during pacing sleep,
     non-zero shared timestamp origin (asserting `first` is subtracted once),
     and mixed timestamp origins (e.g., audio at `0s`, video at `100s`).
   - Preserve and verify `64 MiB` cache budget and stalled-decoder tests
     (`a_fast_reader_waits_for_playback_by_time_and_bytes`,
     `cache_pressure_keeps_every_unplayed_frame`,
     `an_uneven_file_keeps_what_a_late_reader_has_yet_to_read`).
   - Add an end-to-end playback test driving `uneven(60, 4)` through
     `playout::Writer` (`rs/moq-scene/src/playout.rs:116-129`) asserting zero
     late-cut audio frames.

Validation: `just ci` passes (including `render-sw` on Linux).

## Closes

- [#665](https://github.com/moq-dev/studio/issues/665)
