# [M] Shared source Tokio runtime and streaming bounded media playback

## Goal

`moq-studio` stops spawning a dedicated OS thread and `tokio::runtime::Runtime`
for every source in a show — handling static `Color`/`Image` sources inline
with zero threads and multiplexing `Send` async sources onto the shared Tokio
runtime — and `moq-scene`'s `Source::Media` streams from disk with a bounded
read-ahead buffer instead of reading and pinning whole media files in RAM.

## Plan

Today `engine::spawn` / `clocked` (`rs/moq-studio/src/engine.rs:3558-3595`)
spawns one OS thread and one dedicated `tokio::runtime::Runtime` (epoll
reactor, timer wheel, blocking pool) for *every* source, including static
`Source::Color` and `Source::Image` that emit one picture and park forever on
`std::future::pending().await` (`rs/moq-scene/src/source.rs:1091-1105`). At
10x sources (60+), Studio spawns dozens of idle runtimes competing for
scheduler wakeups. Meanwhile `Clip::open` (`rs/moq-scene/src/media.rs:33-46`)
loads entire media files via `std::fs::read(path)` and demuxes every packet
into an in-memory `moq_net::broadcast::Producer` with `with_max_age(None)`,
pinning gigabytes of RAM permanently for large B-roll clips.

- **Static sources with zero threads (`rs/moq-scene/src/source.rs`, `rs/moq-studio/src/engine.rs`)**:
  Load `Source::Color` and `Source::Image` (via a short blocking pool task for
  disk image decode) directly into their feed without parking a long-lived OS
  thread or Tokio runtime.
- **Multiplex `Send` async sources (`engine.rs`)**: Spawn `Send` async source
  drivers (`Broadcast`, `Browser`, `Media`) as tasks on `Engine`'s existing
  shared multi-thread Tokio runtime, keeping dedicated OS threads strictly for
  `!Send` or blocking OS capture APIs (camera/display/window/audio capture).
- **Bounded streaming `Source::Media` (`rs/moq-scene/src/media.rs`)**: Replace
  `std::fs::read` + `with_max_age(None)` full-file retention with incremental
  demuxing from a seekable `std::fs::File` (or memory-bounded reader) feeding
  a small read-ahead window (e.g. a few seconds of packets, paced to playback
  consumption and reset cleanly on loop/cue/stop), keeping `moq-scene`
  strictly UI-free.
- **Verification**: Tests confirm (a) a show with 40+ static/media/broadcast
  sources spawns no per-source Tokio runtimes, (b) media play/loop/stop/cue
  semantics remain identical while memory stays bounded independently of file
  size.

## Related

- [moq-mux's non-fragmented MP4 import is pinned](/quest/m0/pin-mp4-import.md) - also updates `rs/moq-scene/src/media.rs`
- [Simplify local recording and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md) - trims per-source publishing paths in `rs/moq-scene/src/source.rs`
