# [S] Warn in Health when bandwidth grants cannot fund program renditions

## Goal

Health reports a `Verdict::Degraded` problem naming the affected program
rendition whenever the uplink's bandwidth grant cannot fund a program rendition
(disabled by the ladder gate) or starves the sole remaining video rendition
below its needed rate, with zero false positives on healthy demand-capped links
where the congestion controller stops probing once track demand is satisfied.

Non-goals: adding an upstream headroom-ratio threshold in
`moq/rs/hang/src/health.rs` (explicitly rejected below); tuning `moq-mux`'s
`rate::Policy` hysteresis or ramp constants; or adding new UI panels or window
chrome (Health in `rs/moq-studio/src/ui/live.rs` and `ui/shell.rs` already
renders `Report::problems`).

## Plan

Decided 2026-12-26 (maintainer, `/quest-import` triage of `#466`): ✅ use a
grant-driven local signal in `rs/moq-studio/src/health.rs` (rejected: an
upstream headroom threshold in `moq/rs/hang/src/health.rs`, which requires
shaped-link measurement and still risks false positives because QUIC congestion
control only probes up to demand on healthy links; rejected: closing without a
slow-uplink warning).

Why Health currently misses slow uplinks:

- `health::Track` (`rs/moq-studio/src/health.rs:102-120`) already carries
  `granted: Option<Rate>` and `enabled: bool`, filled by `Sampler::sample`
  (`rs/moq-studio/src/health.rs:314-319`).
- `Facts` (`rs/moq-studio/src/health.rs:568-577`) and `problems()`
  (`rs/moq-studio/src/health.rs:625-781`) never receive `report.program`, so
  disabled or grant-starved renditions produce no `Problem`.
- On a two-rung ladder (canvas + half), low uplink bandwidth drives `Gate::step`
  (`rs/moq-studio/src/ladder.rs:118-129`) to `Step::Disabled`, and
  `Encoder::skip` (`rs/moq-studio/src/engine.rs:2747-2760`) calls
  `self.track.set_enabled(false)`, flipping `Track::enabled` to `false` in the
  catalog.
- On a single-rung ladder (small canvas, or after `remove()` calls
  `canvas.gate.alone()` at `rs/moq-studio/src/engine.rs:2546-2550` /
  `rs/moq-studio/src/ladder.rs:150-152`), `Policy::lower` is `None`, so the
  sole rendition stays `enabled: true` even when its grant drops below what it
  needs.

Implementation steps:

1. **Feed program tracks and sole-rendition floor/need into `problems()` (`rs/moq-studio/src/health.rs`, `rs/moq-studio/src/engine.rs`)**:
   - Add `program: &'a [Track]` to `Facts` (`health.rs:568-577`) and pass
     `&report.program` from `Sampler::sample` (`health.rs:355-362`).
   - **Disabled rendition (multi-rung ladder)**: when a relay is serving
     (`serving.is_some()`), that orientation's video is watched
     (`local.program.watched` for landscape; `local.portrait.as_ref().is_some_and(|v| v.watched)`
     for portrait — matching how `uplink()` already gates loss grading on
     `local.watched()`), and a program `Track` has `!track.enabled`, add a
     `Verdict::Degraded` `Problem` naming the dropped rendition (`track.label`,
     plus the granted rate via `health::rate(...)` when `track.granted` is
     `Some`) so the creator knows the uplink could not fund that quality rung.
   - **Starved sole rendition**: carry each published rendition's floor/need
     (from `Gate` / `moq_mux::rate::Policy::new(ceiling).min`, or a small
     struct alongside `Local::grants` in `engine.rs:686,816` and `health.rs:144`)
     so `problems()` does not guess bitrates from resolution strings. When a
     relay is serving, that orientation is watched, the track is the only video
     rendition in its orientation (never disabled by `Gate::alone()`), and
     `track.granted` is `Some(grant)` strictly below its needed floor, emit a
     `Verdict::Degraded` `Problem` naming the rendition and its current grant
     vs need.
   - **No false positives**: emit nothing when `serving.is_none()` (already
     reported as an `Unhealthy` relay outage), when the track's orientation is
     unwatched (`!watched` — note that `Allocator::reserve` reports the slice an
     unsubscribed track *would* get back as `Some(...)`, never `None`, so an
     unwatched stream with a low initial estimate must be filtered by `watched`
     rather than relying on `granted.is_none()`), when `track.granted` is `None`
     (connection has no estimate yet), or when all renditions are `enabled: true`
     and `granted >= need` (including healthy demand-capped links where
     `uplink.capacity == uplink.sent`).
2. **Add unit tests in colocated `health/test.rs` style**:
   - Follow the repo's colocated `*/test.rs` convention (as in
     `rs/moq-studio/src/kit/icon/test.rs` and `rs/moq-studio/src/ui/clicks/test.rs`;
     split `health.rs` into `health/mod.rs` + `health/test.rs` or attach
     `#[cfg(test)] mod test;` backed by `health/test.rs`) and cover:
     - Multi-rung ladder while watched with canvas disabled (`enabled: false`)
       -> `Verdict::Degraded` problem naming the disabled rendition.
     - Sole rendition while watched with `granted < need` ->
       `Verdict::Degraded` problem naming the starved rendition.
     - Unwatched stream (`watched: false`) with a low `Some(grant)` and/or
       `enabled: false` -> zero slow-uplink problems.
     - Healthy demand-capped link (`watched: true`, `enabled: true`,
       `granted >= need`, even with zero headroom between `uplink.capacity` and
       `uplink.sent`) -> no slow-uplink problem.
     - `granted: None` (no connection estimate yet) or no connected relay -> no
       spurious grant problem.
     - Recovery once `enabled` returns to `true` and `granted >= need` ->
       problem clears.
3. **Validate**: `just ci` passes.

## Closes

- [#466](https://github.com/moq-dev/studio/issues/466)

## Related

- [Follow all connected failover relays with Allocator::lowest](/quest/m0/resilience/failover-bandwidth-allocator.md) - keeps `Local::grants` bound to the serving failover relay's allocator
- [Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md) - keeps recording on the canvas encoder even when a low grant sets `enabled = false` in the live catalog, which still triggers this live-uplink warning
