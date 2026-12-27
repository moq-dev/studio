# [S] Fix macOS Camera Extension Send soundness, 500 Hz idle polling storm, and stale sink callbacks

## Goal

Eliminate the unchecked `unsafe impl<T> Send for Queued<T>` soundness hole,
500 Hz continuous idle polling storm (`#507`), unguarded stale completion
callbacks (`#496`), multi-client sink hijack, and reopen race in
`moq-studio-camera`, and fix the two minor Linux virtual camera buffer/color
defects (`vcam/pipewire.rs` and `moq-studio-v4l2`).

Non-goals: Linux PipeWire DMA-BUF export, direct mapped MemFd staging, shared
program-tick submission, and removing the extra macOS snapshot submission.
The working macOS IOSurface handoff and Linux allocation improvements land in
[Studio PR #546](https://github.com/moq-dev/studio/pull/546). The remaining
work is tracked by [Export PipeWire camera frames and batch camera work with
the program](/quest/m1/perf/vcam-zero-copy-gpu.md).

## Plan

Implementation steps:

1. **Close `Queued<T>` `Send` soundness hole (`rs/moq-studio-camera/src/extension.rs:70-81,308-315`)**:
   - Remove the blanket `unsafe impl<T> Send for Queued<T> {}`.
   - Add `+ Send` to `Provider::later(&self, work: impl FnOnce(&Provider) + Send + 'static)`
     and wrap only the retained Objective-C object (`Retained<Provider>` /
     `Retained<Stream>`) in a dedicated `Send` newtype so safe Rust can never
     ship `!Send` captures across dispatch queues.
2. **Eliminate the 500 Hz idle polling storm (`rs/moq-studio-camera/src/extension.rs:589-591,720-795`)**:
   - When `!camera.reading()` (virtual camera enabled in Studio with zero apps
     reading it), pause/back off the sink `consume` loop instead of waking
     every 2 ms (`empty_wait = (frame / 4).min(2ms)` -> 500 Hz XPC/dispatch
     storm), and wake the sink loop immediately when `camera.read(true)` sees a
     reader attach.
3. **Guard stale completion callbacks & multi-client hijack (`rs/moq-studio-camera/src/extension.rs:682-696,758-785`)**:
   - Check `this.ivars().runs.current(run)` inside `Stream::consume`'s
     completion block *before* calling `this.forward(...)` or
     `this.consume_after(...)`, preventing late callbacks from forwarding stale
     frames or retaining `self` on dead timers after `stopStream`.
   - In `Stream::authorized`, refuse overwriting `self.ivars().client` while an
     active run is already feeding the sink (`runs.running()`), preventing a
     second Studio process from hijacking and breaking the active client slot.
   - Avoid dropping `ask(config)` silently during `Work::Reopen` when
     `camera.fed()` is still draining `stopStream` (retry or defer until
     `stopStream` finishes rather than stranding Studio for the 10 s `appear`
     timeout), and drop `OPENING.lock()` in `rs/moq-studio/src/vcam/macos.rs:94`
     once `*activated = true`.
4. **Fix minor Linux virtual camera defects (`rs/moq-studio/src/vcam/pipewire.rs`, `rs/moq-studio-v4l2/src/lib.rs`)**:
   - In `vcam/pipewire.rs:267-279`, zero `chunk.size` before returning early on
     an undersized buffer so dropping the buffer does not re-queue unwritten
     stale pixels into PipeWire.
   - In `moq-studio-v4l2/src/lib.rs:58,92-114`, align RGBA->I420 conversion and
     V4L2 color tags with `Color::BT709` + `V4L2_COLORSPACE_REC709` /
     `V4L2_YCBCR_ENC_709` / `V4L2_XFER_FUNC_SRGB` (matching simulcast `#513`
     and PipeWire/macOS vcam for canvases `<= 576` lines too).
5. **Validation**:
   - Add unit tests in `rs/moq-studio-camera/src/extension/test.rs` covering
     idle-reader pause + wake-on-reader-attach, stale-run callback rejection,
     and multi-client hijack refusal, plus `moq-studio-v4l2` BT.709 tagging.
   - Run `just ci`, `just test-rust` on macOS, and `just v4l2loopback` on Linux.

## Hosts

- macos - builds and tests `moq-studio-camera`
- linux - tests `moq-studio-v4l2` and PipeWire virtual camera

## Related

- [Export PipeWire camera frames and batch camera work with the program](/quest/m1/perf/vcam-zero-copy-gpu.md) - remaining `m1` GPU export and batching work on `vcam/`
- [The macOS virtual camera reaches apps on a Mac](/quest/m1/try-vcam-macos.md) - end-to-end signed macOS Camera Extension verification
