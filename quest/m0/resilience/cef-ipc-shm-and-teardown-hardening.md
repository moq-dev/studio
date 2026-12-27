# [M] Harden CEF IPC, shared-memory uploads, DMA-BUF validation, and panic teardown

## Goal

Eliminate all verified soundness, security, hang, and frame-tearing bugs in
`moq-scene`'s CEF browser engine: verify Linux `memfd` seals and remove `&[u8]`
aliasing UB + torn multi-rect frames on CPU fallback (`#488`), validate Linux
Vulkan DMA-BUF metadata and `plane.fd >= 0`, make `browser-events` panic-safe
and `EINTR`-safe without leaking GPU loans (`#515`), enforce single in-flight
`Event::Texture` protocol safety, check null audio plane pointers (`#502`),
clamp `playout::Writer::offer` (`#514`), and fix Windows `moq_browser_helper.dll`
staging (`#504`).

Non-goals: changing `outbox.rs`'s interruptible 1 ms `PollType::Poll` wait into
blocking `PollType::Wait` (settled in `#488`: `wgpu-core 30`'s `PollType::Wait`
holds `snatchable_lock` across the fence wait and stalls UI `present`/`submit`),
or redesigning browser visibility protocols (tracked in
[Lazy source pull and dirty cache](/quest/m1/perf/lazy-source-pull-and-dirty-cache.md)).

## Plan

Decided 2026-12-27 (maintainer delegated all decisions during `/quest-plan`):
✅ verify `SealFlags::SHRINK` on Linux, copy CPU-fallback dirty rects via
volatile/byte reads into a reusable host-private staging buffer, and upload all
dirty rects in a single `CommandEncoder` (rejected: keeping direct `&[u8]` over
peer-writable shm with a double-buffered CPU texture).

Implementation steps:

1. **Harden shared memory & eliminate CPU-fallback torn frames (`rs/moq-scene/src/browser/pixels.rs`, `pixels/unix.rs`, `layers.rs`)**:
   - On Linux (`pixels/unix.rs::open`), verify `fcntl_get_seals(fd)` contains
     `SealFlags::SHRINK` before mapping so a compromised helper cannot
     `ftruncate` the mapping and trigger `SIGBUS`.
   - On macOS (`pixels/unix.rs::allocate`), include an `AtomicU64` counter in
     the `shm_open` name (within macOS's 31-char `PSHMNAMLEN`) and retry on
     `EEXIST` instead of a static `/moq-browser-<pid>`.
   - In `Reader::upload` (`pixels.rs`), do not forge `&[u8]` via
     `slice::from_raw_parts` over peer-writable memory; copy dirty rects via
     volatile byte reads into a reusable host-private staging buffer and upload
     all dirty rects atomically in one `CommandEncoder` so concurrent
     `Compositor::render()` never flushes partial rects and composites torn
     frames.
   - In `host.rs` / `Writer::write`, guard signed CEF `rect.width <= 0 || rect.height <= 0`
     and fall back to `vec![full(width, height)]` if CEF emits overlapping or
     slightly out-of-bounds `dirty_rects`, rather than permanently killing the
     browser source (keep strict `pixels.validate()` on the Studio reader).
2. **Validate Linux Vulkan DMA-BUF imports & helper descriptors (`rs/moq-scene/src/browser/import/vulkan.rs`, `host.rs`)**:
   - In `host.rs:1055`, verify `plane.fd >= 0` before `BorrowedFd::borrow_raw`
     (preventing niche UB on `-1`).
   - In `import/vulkan.rs`, verify `(stat.st_size as u64) >= needs.size`,
     overflow-check `plane.offset` and `plane.stride >= texture.width * 4`
     against `stat.st_size`, and query `get_physical_device_format_properties2`
     (`VkDrmFormatModifierPropertiesListEXT`) to validate `(format, modifier)`
     and `drmFormatModifierPlaneCount == fds.len()` before `create_image` /
     `allocate_memory`.
3. **Make `browser-events` unwind-safe, `EINTR`-safe, and protocol-strict (`rs/moq-scene/src/browser/run.rs`, `outbox.rs`)**:
   - Wrap `commands.stop()` and `routes` teardown (`routes.ended = Some(...)`,
     `routes.pages.drain()`, recovering poisoned mutexes) in a RAII drop guard
     inside `read()` so a GPU device-loss panic in `paint()` never hangs open
     browser sources or permanently wedges `Helper::instance()`.
   - In `Process::exited()`, loop `rustix::process::waitid` while
     `Err(Errno::INTR)` instead of bailing to `SIGKILL`.
   - In `Process::stop()`, poll any in-flight `group.copy` before dropping it
     so abrupt helper exits or protocol errors never leak native GPU `Loan`s.
   - Track in-flight GPU loans strictly on the host side; fail the helper with
     a protocol error if a second `Event::Texture` arrives before the current
     loan retires instead of `debug_assert!(outbox.poll.is_none())` panicking
     in debug or overwriting `outbox.poll` in release.
4. **Fix CEF audio plane null check & `playout::Writer::offer` (`rs/moq-scene/src/browser/host.rs`, `rs/moq-scene/src/playout.rs`)**:
   - In `AudioStream::packet`, check each `(*data.add(channel)).is_null()`,
     bound `frames * channels * 4` against `MAX_MESSAGE` before allocating, and
     handle send failure.
   - In `playout::Writer::offer` (`playout.rs:270-284`), clamp
     `let position = self.position(sounds).max(0);` before computing `room`.
5. **Fix Windows `moq_browser_helper.dll` build/staging (`rs/moq-studio/Cargo.toml`, `rs/moq-studio/build.rs`, `rs/moq-studio/src/browser_helper.rs`)**:
   - Eliminate the empty cross-platform `cdylib` and ensure `cargo run` /
     `cargo build --bin moq-studio --features cef` on Windows cannot stage
     `moq_browser_helper.exe` beside a missing or stale `moq_browser_helper.dll`
     (e.g. dedicated Windows-only helper DLL crate or explicit build-graph/atomic
     staging without mutating output mtimes outside `OUT_DIR`).
6. **Validation**:
   - Add unit/integration tests for unsealed Linux `memfd` rejection, invalid
     DMA-BUF size/offset/stride rejection, concurrent `Event::Texture` protocol
     rejection, `browser-events` panic recovery unwedging `Helper::instance()`,
     overlapping CEF `dirty_rects` full-frame fallback, `playout::Writer::offer`
     with `sounds < mixed.start`, and multi-rect CPU-fallback upload atomicity.
   - Run `just ci`, `just render-sw`, and dispatch `windows.yml` / `macos.yml`
     (for `build.rs` changes per `CONTRIBUTING.md`).

## Hosts

- linux - `memfd` seals, Vulkan DMA-BUF, and `just render-sw` browser suite
- macos - `shm_open` allocation and Metal browser tests
- windows - `moq_browser_helper.dll` staging and Windows browser sandbox tests

## Related

- [Lazy source pull and dirty cache](/quest/m1/perf/lazy-source-pull-and-dirty-cache.md) - touches `rs/moq-scene/src/browser/` for visibility gating
