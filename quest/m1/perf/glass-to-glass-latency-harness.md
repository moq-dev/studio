# [M] Measure and validate sub-200 ms glass-to-glass producer and guest latency

## Goal

Build a repeatable glass-to-glass latency measurement harness covering both
`VISION.md` real-time feedback loops — (1) remote MoQ broadcast ingest →
`moq-scene` compose → H.264 encode → `/api/v1/moq` producer preview decode, and
(2) guest mic ingest → `AudioBus` mix-minus → Opus encode → `.return` feed
decode — reporting p50/p95/max stage breakdowns against the **sub-200 ms
glass-to-glass** North Star target and fixing any unjustified buffering found
in the mixer path.

Non-goals: flaky wall-clock CI threshold gates on shared runners (record
repeatable baselines and stage budgets just like `m1/perf/README.md`, with
deterministic buffering-invariant tests in `just ci`), or rewriting `moq-video`
/ `moq-audio` codec internals locally (file upstream issues in `moq-dev/moq` if
codec buffering dominates).

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` backlog vision audit):
✅ add a dedicated glass-to-glass latency measurement harness and baseline to
`m1/perf/` so `VISION.md`'s sub-200 ms producer and guest feedback target is
mechanically measured instead of assumed.

Implementation steps:

1. **Deterministic & real-codec latency probe (`rs/moq-studio/benches/` or
   `tests/` harness)**:
   - **Producer preview video path**: publish a local MoQ video broadcast whose
     frames encode a monotonically increasing frame/timestamp marker (e.g. a
     small high-contrast binary/color barcode in the top-left pixels), compose
     it through `Engine` onto program, subscribe via the real `/api/v1/moq`
     WebSocket endpoint, decode with `moq-video`, read the marker back, and
     measure end-to-end wall latency + per-stage timestamps (ingest arrival →
     compositor pick → GPU submit/complete → encoder emit → `/api/v1/moq`
     delivery → decode).
   - **Guest mix-minus audio path**: publish a guest camera/mic broadcast
     carrying periodic impulsive/frequency-tagged audio bursts into a local
     in-process `moq-relay`, subscribe to a second guest's `.return` mix-minus
     broadcast, decode Opus, detect burst arrival, and measure end-to-end
     audio glass-to-glass latency + stage breakdown (`playout::WRITE_LEAD`,
     `AudioBus` 10 ms tick, Opus frame framing, return feed transport).
2. **Audit & trim unjustified mixer latency**:
   - Inspect dominant stages exposed by the breakdown (e.g., `export::QUEUED`,
     `playout` jitter/lead defaults, `VideoOutput` channel buffering, preview
     encoder bitrate/GOP/low-latency config). Apply clean, low-risk mixer-side
     latency wins discovered directly from the data, and file targeted
     `moq-dev/moq` issues for any upstream codec/transport buffering floor.
3. **Record baseline & deterministic regression checks**:
   - Record the measured hardware-GPU / Lavapipe stage breakdown and p50/p95
     totals in `quest/m1/perf/README.md` (and `rs/moq-studio/README.md` run
     instructions).
   - Add a fast deterministic `just render-sw` check asserting bounded internal
     queue/buffering delay (no unbounded frame queue growth under steady-state
     load) so latency regressions cannot creep in silently.

Validation: `just ci` passes (including `render-sw` on Linux), and the latency
harness runs cleanly and reports per-stage p50/p95/max breakdowns.

## Related

- [Single-submit fused compositor, downscale, and simulcast export pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - removes host `device.poll(Wait)` and submit latency from the video path
- [Report non-blocking GPU frame time and submit count in live health telemetry](/quest/m1/perf/live-gpu-health-telemetry.md) - exposes GPU frame time live in `/api/v1/ws`
