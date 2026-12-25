# [S] Tag virtual camera color metadata, fix sent/dropped accounting, and remove macOS CMIO sleep judder

## Goal

Virtual camera outputs on Linux (`v4l2loopback` and PipeWire) and macOS
(CoreMediaIO Camera Extension) carry explicit sRGB/BT.709 color metadata so
conferencing apps and browsers do not misinterpret colors; `vcam::Stats::sent`
counts only frames actually delivered (never silently dropped or overwritten
frames); and `moq-studio-camera`'s `Stream::consume` wakes promptly on frame
arrival instead of sleeping a full frame interval when the sink queue is
momentarily empty.

Non-goals: zero-copy GPU pixel transport for virtual cameras (owned by
[Zero-copy GPU virtual camera sinks on macOS and Linux](/quest/m1/perf/vcam-zero-copy-gpu.md)),
removing per-scene virtual cameras (owned by
[Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md)),
or macOS CoreMediaIO listener/generation FFI safety (owned by
[Fix macOS virtual camera FFI safety and camera extension concurrency](/quest/m0/resilience/macos-vcam-ffi-and-extension-safety.md)).

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`): ✅ fix color
tagging, accurate `sent`/`dropped` accounting, and `extension.rs` empty-queue
pacing directly in `m0` across all existing vcam backends (rejected: waiting
for `m1/perf/vcam-zero-copy-gpu.md`, which leaves macOS virtual camera judder
and mis-tagged colors shipping in `m0`).

Why this matters:

- `rs/moq-studio/src/vcam/v4l2.rs:81,113-135` converts RGBA to `Color::infer`
  I420 (`BT.709` limited at >=720p) but leaves `v4l2_pix_format` colorspace,
  `ycbcr_enc`, and `quantization` at `V4L2_COLORSPACE_DEFAULT`, causing
  consumers to guess BT.601 vs BT.709.
- `rs/moq-studio/src/vcam/pipewire.rs:334-354` offers `VideoFormat::RGBA`
  without `SPA_FORMAT_VIDEO_colorRange`, `colorPrimaries`, or
  `transferFunction` properties.
- `rs/moq-studio/src/vcam/macos.rs:178-193` and
  `rs/moq-studio-camera/src/extension.rs:523-536` create 32BGRA
  `CVPixelBuffer`s and `CMVideoFormatDescription` with no CoreVideo color
  attachments (`ColorPrimaries` / `TransferFunction`), leaving ColorSync
  consumers to guess between sRGB, Rec.709, and Display P3.
- `rs/moq-studio/src/vcam.rs:381` unconditionally increments `shared.sent`
  after `sink.write(rgba)`, even when `vcam/macos.rs:163` dropped the frame
  into a full `CMSimpleQueue` (double-counting it as both `dropped` and
  `sent`) or `vcam/pipewire.rs:284` overwrote an unread `slot.picture`.
- `rs/moq-studio-camera/src/extension.rs:733-753` sleeps a full
  `1_000_000_000 / framerate` (e.g. 33.3 ms at 30 fps) whenever
  `consumeSampleBufferFromClient` sees a momentarily empty queue. When Studio
  delivers a frame 1 ms after an empty poll, the extension holds the old
  frame for an extra frame period and then plays two frames back-to-back
  (periodic beat-frequency judder).

Implementation steps:

1. **Explicit color metadata on all virtual camera outputs**:
   - `rs/moq-studio/src/vcam/v4l2.rs`: set `colorspace`, `ycbcr_enc`, and
     `quantization` on the V4L2 output format matching `I420::color()`
     (`V4L2_COLORSPACE_REC709` + `V4L2_QUANTIZATION_LIM_RANGE` for BT.709
     limited; `V4L2_COLORSPACE_SMPTE170M` + limited for BT.601).
   - `rs/moq-studio/src/vcam/pipewire.rs`: include
     `FormatProperties::VideoColorRange` (Full), `VideoColorPrimaries`
     (BT.709), and `VideoTransferFunction` (sRGB) in `format(...)`.
   - `rs/moq-studio/src/vcam/macos.rs` and
     `rs/moq-studio-camera/src/extension.rs`: attach
     `kCVImageBufferColorPrimaries_ITU_R_709_2` and
     `kCVImageBufferTransferFunction_sRGB` on exported `CVPixelBuffer`s and
     the extension's `CMVideoFormatDescription` extensions.
2. **Accurate `sent` / `dropped` accounting (`rs/moq-studio/src/vcam.rs` and backends)**:
   - Change `Sink::write(&mut self, rgba: &[u8]) -> anyhow::Result<bool>`
     (returning `true` when delivered/queued, `false` when dropped due to a
     full queue). Increment `shared.sent` only on `Ok(true)`.
   - In `vcam/pipewire.rs`, track whether the previous `slot.picture` was
     consumed by `process` before overwriting it; increment `shared.dropped`
     on unread overwrite instead of silently inflating `shared.sent`.
3. **Sub-frame empty-queue wake in `moq-studio-camera` (`rs/moq-studio-camera/src/extension.rs:744`)**:
   - Replace the full-frame `1_000_000_000 / framerate` sleep on `None` with
     a short sub-frame backoff (e.g. 2 ms capped at `frame_period / 4`, or
     wake directly on sink-client buffer notification if CoreMediaIO exposes
     it), eliminating beat-frequency 2-frame hold + catch-up judder while
     avoiding busy-spin.
4. **Tests**:
   - Add unit tests verifying `Sink::write` returning `false` does not
     increment `shared.sent`, PipeWire `format()` pod includes explicit
     color range/primaries/transfer properties, V4L2 `configure` sets
     matching colorspace/quantization fields, and (on macOS)
     `CMFormatDescription` carries sRGB/BT.709 extensions and empty-queue
     backoff is strictly sub-frame (`<= frame_period / 4`).

Validation: `just ci` passes on Linux and macOS (including `moq-studio-camera`).

## Related

- [Fix macOS virtual camera FFI safety and camera extension concurrency](/quest/m0/resilience/macos-vcam-ffi-and-extension-safety.md) - also modifies `vcam/macos.rs` and `extension.rs`
- [Zero-copy GPU virtual camera sinks on macOS and Linux](/quest/m1/perf/vcam-zero-copy-gpu.md) - preserves these color tags and stats semantics on the GPU paths
- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - removes per-scene virtual cameras
- [Extract rs/moq-studio-v4l2 crate and run v4l2loopback.yml without Nix or CEF](/quest/m0/ci-speed/v4l2-crate-and-ci.md) - may move `vcam/v4l2.rs` into `rs/moq-studio-v4l2`
