# [M] Clean up mixer benchmark crate pollution, binary fixture, and measurement bugs

## Goal

Keep the repeatable 1/4/12-source headless mixer benchmark needed to validate
[single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md),
while removing the production-crate pollution, binary bloat, and measurement
bugs introduced in `#638` and `#663`:

- `rs/moq-studio/src/summary.rs` + `src/summary/test.rs` (228 LOC) and
  `#[cfg(test)] mod summary;` in `rs/moq-studio/src/main.rs` are deleted.
- Production `rs/moq-studio/src/engine/export.rs` no longer clones or updates
  unread `Arc<ExportMetrics>` atomics (or carries `#[allow(dead_code)]`) in
  normal non-benchmark builds.
- `rs/moq-studio/benches/data/mixer-720p60.mp4` (238 KB) is replaced by a
  compact or setup-generated synthetic clip.
- Benchmark timings measure GPU completion accurately without 7×
  `runtime.block_on` overhead inside timed spans, without post-work
  `sleep(FRAME_PERIOD)` corrupting `encoder_load`, and without a broken
  multi-second `#[swole::bench]` outer wrapper.

Non-goals: implementing the single-submit GPU export pipeline itself (owned by
[single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md)),
or adding CI performance gates.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` 35-hour audit):

- ✅ **Keep the benchmark for `m1/perf`, collapse `summary.rs`, gate
  `ExportMetrics` out of production builds, fix `block_on` / `sleep`-corrupted
  `encoder_load` & the Swole outer loop, and shrink/generate the 238 KB MP4**
  (rejected: reverting `#638`/`#663` completely and rebuilding inside
  `single-submit-export-pipeline`; keeping the current structure and only fixing
  the timing/pacing bugs).

Implementation steps:

1. **Collapse `summary.rs` & stop polluting `src/main.rs` and `export.rs`
   (`rs/moq-studio/src/{main.rs,lib.rs,summary.rs,benchmark.rs,engine/export.rs,engine/render.rs}`)**:
   - Delete `rs/moq-studio/src/summary.rs`, `rs/moq-studio/src/summary/test.rs`,
     and `#[cfg(test)] mod summary;` from `rs/moq-studio/src/main.rs:16-17`.
     Keep the ~30 lines of warmup, nearest-rank percentile (`p50`/`p95`/`p99`/`max`),
     and formatting directly inside the benchmark harness.
   - Gate `ExportMetrics` in `rs/moq-studio/src/engine/export.rs:43-59, 78, 164,
     209-231, 275, 289, 316` and `render.rs:365` behind
     `#[cfg(feature = "mixer-bench")]` (or count studio/exporter/readback
     submits directly in the benchmark harness) so normal binary builds do not
     clone an `Arc<ExportMetrics>` on every frame or carry
     `#[allow(dead_code, reason = "used by the mixer benchmark library target")]`.
   - Drop `swole` from normal optional `[dependencies]` in
     `rs/moq-studio/Cargo.toml:69` (keep `mixer-bench` minimal, or run
     `benches/mixer.rs` as a plain `harness = false` benchmark printing the
     structured report directly since `#663` already ran `cargo bench` directly
     and `#659`'s `swole` flake CLI is reverted).
2. **Fix measurement methodology (`rs/moq-studio/src/benchmark.rs`)**:
   - Replace the 7× `self._runtime.block_on(async { kio::clock::now() })` calls
     inside `since()` and `tick()` (`benchmark.rs:233-332`) with direct
     `std::time::Instant::now()` (or `kio::clock::host_time()` read without
     entering `block_on` across every timed boundary).
   - Replace the unconditional post-work `sleep(FRAME_PERIOD)` (`benchmark.rs:242-245`)
     with deadline-based pacing (or separate throughput vs paced modes) and
     compute `encoder_load` from actual encode/active time rather than dividing
     by sleep-padded `elapsed_ns`.
   - Remove the broken `#[swole::bench]` wrapper (`benchmark.rs:343-358`) that
     ran 300 ticks × sleeps inside one Swole iteration and stuffed a `p50` into
     a per-iteration counter; drive the 1/4/12-source cases cleanly from
     `benches/mixer.rs` (`harness = false`).
3. **Replace the 238 KB checked-in MP4 fixture
   (`rs/moq-studio/benches/data/mixer-720p60.mp4`)**:
   - Remove the 238,467-byte binary from git and either generate the synthetic
     720p60 H.264/fMP4 clip in `setup()` (using `moq-video` + `fmp4`, cached in
     the temp dir) or commit a minimal synthetic clip (~15–30 KiB) so git stays
     lean.
4. **Update docs & baseline (`rs/moq-studio/README.md`, `quest/m1/perf/README.md`)**:
   - Update `rs/moq-studio/README.md` for the cleaned-up command/metrics, and
     note or refresh the hardware GPU baseline in `quest/m1/perf/README.md` if
     `encoder_load` or `cpu_submit_ns` shifts after removing `block_on` and
     sleep distortion.
5. **Verification**: Run `just ci` (ensuring `[tests.rust-benches]` /
   `just _check-benches` — or `cargo check --workspace --benches --features
   ...,moq-studio/mixer-bench` — and `just render-sw` pass, and update
   `[tests.rust-benches]` `paths` in `quest.toml` when deleting `summary.rs`)
   and run a quick Lavapipe benchmark check (`VK_DRIVER_FILES=... cargo bench
   --locked -p moq-studio --features moq-studio/mixer-bench,moq-studio/openh264
   --bench mixer`).

## Related

- [single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - primary consumer of the mixer benchmark
- [revert-brittle-ci-guards-and-swole-flake](/quest/m0/revert-brittle-ci-guards-and-swole-flake.md) - reverts `#659`'s `swole` flake input
