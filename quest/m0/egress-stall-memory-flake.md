# [S] Attribute and fix intermittent heap peak in stalled RTMP egress test

## Goal

Attribute the intermittent `+5.88 MB` heap peak (`33,744,484` to `39,624,003`
bytes against the `5,000,000`-byte limit) in
`rs/moq-egress/tests/stall.rs` (`a_stalled_server_costs_no_memory`) under
parallel load and eliminate the root cause so the stalled-RTMP bounded-memory
invariant is deterministic without loosening the assertion, adding retries, or
serializing the test.

Non-goals: raising the `5_000_000`-byte threshold, serializing `stall.rs` to
mask the signal, or relaxing `retries = 0` in `.config/nextest.toml`.

## Plan

Verified current evidence:

- `rs/moq-egress/tests/stall.rs:17-37`: global allocator `Counting` tracks
  process-wide `LIVE` allocations across all tasks.
- `rs/moq-egress/tests/stall.rs:53`: origin `cache::Pool` uses a `500 ms`
  expiry window.
- `rs/moq-egress/tests/stall.rs:88-113`: sampling loop (`settle = 3000 ms`,
  `total = 6 s`) calls `show.advance(elapsed)` using wall-clock
  `start.elapsed()`, immediately reads `LIVE`, and asserts
  `peak < settled + 5_000_000` (line 108).
- `rs/moq-egress/tests/support/mod.rs:12-34`, `45-49`, `69-90`: `HEAVY` emits
  `500_000`-byte frames at `30 fps` (`15 MB/s`) with `GOP = 15` (`7.5 MB` per
  GOP) and `import.ingest.max_age = Some(Duration::from_secs(1))`;
  `Show::advance` catches up all frames due before `elapsed` in one burst.
- `moq/rs/moq-net/src/model/cache.rs:28-39`, `147-155`, `618-622`, `717-760`:
  `Pool::poll` runs on `window / 2` (`250 ms` for `500 ms` expiry), allows up
  to `2×` retention (`1000 ms`) on schedule, and delayed polls extend
  retention.
- `moq/rs/moq-rtmp/src/dial.rs:368-401`: `FlvExport` publish loop flushes each
  chunk with `wire.flush(remote.io()).await?`; wrapped by
  `rs/moq-egress/src/dialer.rs:124-141` (`publish_rtmp`) and
  `rs/moq-egress/src/destination.rs:373-415` (`Destination::session`).
- `.config/nextest.toml:9-15` and `justfile:66-70`: `retries = 0` in both
  `default` and `ci` profiles. `stall.rs` was added in PR `#532` (`0c9a5bab`);
  the flake occurred on aarch64 Linux parallel `just ci` during PR `#586`
  (`b7b70c0c`), which did not touch `rs/moq-egress` or `moq`.

Implementation steps:

1. **Reproduce and attribute the extra bytes locally without loading the host CPU**:
   - Do not use `stress-ng` or load the host CPU (shared hosts). Slow only the
     process under test, e.g. single-core pinning (`taskset`) or injected
     scheduling delays in a temporary instrumented run.
   - Log per-tick `LIVE`, frames published per `show.advance()`, `cache::Pool`
     live bytes and evictions, and `fine`/`stuck` bytes and queue depth across
     `settled` and `peak`.
2. **Determine the root cause**:
   - **(a) Test-harness non-leak mechanisms**: `7.5 MB` GOP (`HEAVY`) vs
     `500 ms` cache expiry (`2×` retention window = `1000 ms`, `250 ms` sweep,
     delayed polls extending retention), wall-clock burst publishing via
     `show.advance(start.elapsed())` immediately before sampling `LIVE`, or
     process-wide `LIVE` conflating healthy `fine` path buffers/lag with
     stalled `stuck` retention.
   - **(b) Actual media retained by the stalled destination** in `moq-net` or
     `moq-rtmp`.
3. **Fix the confirmed root cause**:
   - If **(a)**: fix `rs/moq-egress/tests/stall.rs` so it deterministically
     measures bounded stalled-subscriber memory without wall-clock burst,
     cache-sweep jitter, or healthy-path buffer noise, while preserving strict
     bounded-memory and healthy-destination assertions (without raising the
     threshold or serializing `stall.rs`).
   - If **(b)**: per `AGENTS.md`, land the fix and a regression test in
     `moq-dev/moq` first (never edit `moq/` directly here), then bump the `moq`
     submodule pin via `just upgrade-moq`.
4. **Verify**:
   - Confirm `rs/moq-egress/tests/stall.rs` passes deterministically under the
     reproduced slow-process condition and that `just ci` passes cleanly.

## Closes

- [#587](https://github.com/moq-dev/studio/issues/587)
