# [S] Replace blocking Rung channel with coalescing mailbox and surface render failures

## Goal

`Rung::feed` on the `program` thread is strictly non-blocking under any
encoder stall or gate oscillation (`Idle` <-> `Disabled`), preserves FIFO
frame/gap ordering and exact consumer-exit detection so dead renditions are
removed and remaining renditions call `gate.alone()`, and surfaces
`Compositor::render` failures through `stats.video` and local `health`
(clearing once rendering succeeds again) instead of silently freezing live
video while audio continues.

Non-goals: changing encoder selection or adding silent runtime fallback
codecs, or refactoring `Engine::state` locking (owned by
[Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md)).

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`, refined in `/quest-review`):
✅ replace `Rung`'s bounded `mpsc::sync_channel` with a paired
`(MailboxSender, MailboxReceiver)` backed by a single ordered `VecDeque<Video>`
where pushing `Video::Skip` replaces only a trailing `Video::Skip` and
`MailboxReceiver::drop` marks `consumer_gone = true`, plus wire
`compositor.render` errors into `stats.video` / `health::Local` (rejected:
enlarging the channel capacity, which still blocks `program` under sustained
gate oscillation; separating `frames` and `skip` slots, which would erase a
gap/discontinuity marker between two queued frames).

Why this matters:

- `Rung` sends `Video::{Frame, Skip, Failed}` over
  `mpsc::sync_channel(Exporter::DEPTH + 1)` (`rs/moq-studio/src/engine.rs:2556`).
  `Rung::feed` (`engine.rs:3179-3198`) assumes the exporter frame pool bounds
  in-flight messages, but `Video::Skip(Step)` and `Video::Failed` do not
  borrow pool slots. If an encode thread stalls (during hardware encoder init
  or session reclaim) while the gate toggles `Idle` <-> `Disabled`, the
  channel fills and `self.frames.send(...)` blocks the `program` thread —
  freezing preview, all other renditions, recordings, and virtual cameras.
- `Line::feed` (`engine.rs:2861-2876`) relies on `Rung::feed` returning `None`
  when an encode thread exits so it removes the failed rendition via
  `Ladder::remove` (`engine.rs:3130-3142`), drops its bandwidth reservation,
  and calls `gate.alone()` on the surviving full-size rendition.
- Preserving FIFO order between `Video::Frame` and `Video::Skip` ensures that
  an `Encode -> Idle -> Encode` sequence while the encode thread lags still
  delivers `Encoder::skip` (`engine.rs:3334-3351`) between the two frames so
  the track records its `pause()`/`discontinuity()`.
- In `Engine::run_program` (`engine.rs:2128-2131`), an `Err(err)` from
  `state.compositor.render(...)` logs and `continue`s without recording any
  health fault, leaving the broadcast silently showing a frozen video frame
  while audio keeps running.

Implementation steps:

1. **Ordered coalescing `(MailboxSender, MailboxReceiver)` (`rs/moq-studio/src/engine.rs`)**:
   - Replace `(mpsc::SyncSender<Video>, mpsc::Receiver<Video>)` with a paired
     `MailboxSender` (owned by `Rung`) and `MailboxReceiver` (owned by the
     encode thread) sharing `Arc<(Mutex<Mailbox>, Condvar)>`:
     - `queue: VecDeque<Video>`: pushing `Video::Skip(step)` overwrites
       `queue.back_mut()` in place if the trailing entry is already
       `Video::Skip(_)`, otherwise pushes to the back. Because at most
       `Exporter::DEPTH` frames can be in flight and consecutive skips
       coalesce into one entry (with at most one trailing `Video::Failed`),
       the queue stays strictly bounded and never blocks `Rung::feed` while
       preserving exact FIFO order between frames and gap markers.
     - `sender_closed: bool` (set in `MailboxSender::drop`),
     - `consumer_gone: bool` (set in `MailboxReceiver::drop`, guaranteeing
       detection however the encode thread exits).
   - Have `MailboxSender::send` lock briefly, return `Err(())` immediately if
     `consumer_gone` is true (so `Rung::feed` returns `None` and `Line::feed`
     runs `Ladder::remove` and `gate.alone()`), otherwise push/coalesce and
     `notify_one()` without ever blocking.
   - Update the encode thread loop to pop from `queue` in FIFO order until
     `queue.is_empty() && sender_closed`, preserving exact drain/finish
     semantics when `Rung` drops.
2. **Surface `compositor.render` failures (`rs/moq-studio/src/engine.rs`, `rs/moq-studio/src/health.rs`)**:
   - Track the latest render error on `Stats` (e.g. `render_error: Mutex<Option<String>>`,
     set on `compositor.render` `Err` and cleared on the next `Ok`).
   - Include `render_error` in `health::Local` and emit a `Verdict::Unhealthy`
     `Problem` in `health::problems()` so the Health dot and popover flag a
     frozen compositor immediately.
3. **Tests**:
   - Add unit tests verifying that:
     - pushing repeated `Video::Skip(Idle)` / `Video::Skip(Disabled)` toggles
       (well past `Exporter::DEPTH + 1`) while the consumer thread is parked
       never blocks `Rung::feed` and coalesces into a single trailing skip;
     - pushing `Frame(A) -> Skip(Idle) -> Skip(Disabled) -> Frame(B)`
       delivers `[Frame(A), Skip(Disabled), Frame(B)]` in order so the gap
       marker between A and B is preserved;
     - dropping `MailboxReceiver` (simulating a half-size encode thread
       exiting mid-stream) causes the next `Rung::feed` call to return `None`
       so `Line::feed` removes the dead rung, releases its grant, and calls
       `gate.alone()` on the full-size rendition.
   - Add a unit test in `health::tests` verifying a non-empty `render_error`
     produces a `Verdict::Unhealthy` problem and clears when resolved.

Validation: `just ci` and `just render-sw` pass.

## Related

- [Simplify Health to local stream health only](/quest/m0/prune/simplify-health.md) - also trims `rs/moq-studio/src/health.rs`
- [Add bounded local pipeline diagnostics and frame-budget telemetry](/quest/m0/resilience/local-pipeline-diagnostics.md) - records render errors in the diagnostic ring buffer too
