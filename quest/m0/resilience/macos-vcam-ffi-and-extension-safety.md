# [S] Fix macOS virtual camera FFI safety and camera extension concurrency

## Goal

`rs/moq-studio/src/vcam/macos.rs` unregisters its CoreMediaIO property
listener deterministically on every error path via an RAII guard and stops
leaking Objective-C activation delegates, and `rs/moq-studio-camera`
eliminates concurrent `consume()` loop multiplication, logs CoreMediaIO sink
errors, verifies `studio(pid)` on `CONFIG` updates, and creates replacement
cameras before removing the program camera.

Non-goals: zero-copy Metal-to-IOSurface pixel delivery (owned by
[Zero-copy GPU virtual camera sinks on macOS and Linux](/quest/m1/perf/vcam-zero-copy-gpu.md)),
removing per-scene virtual cameras (owned by
[Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md)),
or cross-platform `vcam` teardown drain (owned by
[Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md)).

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`): ✅ fix every macOS
CoreMediaIO FFI safety and extension concurrency bug in one macOS-targeted
quest so Linux quests stay unblocked while macOS hardware verifies the
extension cleanly (rejected: folding into `m1/perf/vcam-zero-copy-gpu.md`,
which leaves UAF and extension bricking bugs unfixed through `m0`).

Why this matters:

- In `rs/moq-studio/src/vcam/macos.rs:133-150`,
  `CMIOObjectAddPropertyListenerBlock` registers `reading` (`RcBlock`) on
  `listening` (`DispatchQueue`) before `CMIOStreamCopyBufferQueue` and
  `pool(size)`. Any early `?` return drops `reading` and `listening` without
  calling `CMIOObjectRemovePropertyListenerBlock`, leaving CoreMediaIO with
  a dangling callback (use-after-free).
- `rs/moq-studio/src/vcam/macos.rs:347` calls `std::mem::forget(delegate)`,
  permanently leaking an Objective-C `Activation` object on every activation
  attempt.
- In `rs/moq-studio-camera/src/extension.rs:542-627`:
  1. Stopping and restarting the sink within one frame interval lets an
     in-flight `DispatchQueue::global_queue().after(...)` retry fire into
     the new run while `running == true`, multiplying concurrent `consume()`
     loops with no generation token.
  2. `consumeSampleBufferFromClient_completionHandler` ignores `_error: *mut NSError`
     (`extension.rs:599-623`), silently spinning forever on CoreMediaIO
     errors.
  3. `set_device_properties` (`extension.rs:344-367`) accepts `CONFIG`
     writes without validating caller identity, and `Provider::ask`
     (`extension.rs:281-287`) removes the existing camera **before** calling
     `self.add(config)`: if `add` fails while replacing the program camera,
     the program camera is permanently removed and the extension can no
     longer receive `CONFIG` writes until restarted.

Implementation steps:

1. **RAII CoreMediaIO listener & owned activation delegate (`rs/moq-studio/src/vcam/macos.rs`)**:
   - Wrap `(device, address, listening, reading)` in a `ListenerGuard` struct
     immediately upon `CMIOObjectAddPropertyListenerBlock` succeeding, so
     `Drop` unconditionally calls `CMIOObjectRemovePropertyListenerBlock`
     before dropping the queue and block on every early-error and normal
     teardown path.
   - Retain the `Activation` delegate in a completed/active slot (releasing
     it when the delegate completion callback fires or when the request ends)
     instead of `std::mem::forget(delegate)`.
2. **Generation-guarded `consume()` and error logging (`rs/moq-studio-camera/src/extension.rs`)**:
   - Add `generation: AtomicU64` to `StreamIvars`, incremented on every
     `start_stream` and `stop_stream`. Pass the started `gen` into
     `consume(gen)` and its delayed `after(...)` retry; bail immediately if
     `self.ivars().generation.load(Ordering::Acquire) != gen`.
   - Inspect `error: *mut NSError` in `consumeSampleBufferFromClient` and
     log non-null errors via `log(...)` with backoff/stop on terminal errors
     instead of silently spinning.
3. **Atomic program-camera replacement (`rs/moq-studio-camera/src/extension.rs`)**:
   - Construct and validate the new `Camera` (`Camera::new(config, self)`)
     before removing any existing device; if removing the old program camera
     and calling `provider.addDevice_error(new_device)` fails, restore the
     previous program camera so the extension never loses its control device.
   - Where CoreMediaIO exposes client context (or once
     `drop-compose-and-published` simplifies `CONFIG` to program geometry
     only), restrict/rate-limit unauthenticated `CONFIG` churn so non-studio
     processes cannot repeatedly cycle the program camera while the studio
     is resizing.
4. **Tests**:
   - Add unit tests in `moq-studio-camera` for generation-token invalidation
     preventing duplicate `consume` scheduling, and run macOS `cargo test`
     covering `moq-studio-camera` and `vcam::macos`.

Validation: `just ci` on macOS (including `moq-studio-camera` and
`moq-studio`) passes.

## Hosts

- macos - CoreMediaIO hardware API and `moq-studio-camera` extension only build and test on macOS

## Related

- [Virtual camera](/quest/m0/vcam/README.md) - shared virtual camera design
- [Zero-copy GPU virtual camera sinks on macOS and Linux](/quest/m1/perf/vcam-zero-copy-gpu.md) - replaces pixel copy path in `vcam/macos.rs`
- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - removes per-scene virtual cameras from `extension.rs` and `vcam/macos.rs`
- [Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md) - drains `vcam` threads on shutdown and tears down failed nodes
