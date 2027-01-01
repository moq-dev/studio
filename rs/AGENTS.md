# Rust (`rs/`)

- Use `Gpu::noop()` for non-pixel tests; thread `kio::clock::Manual` into
  spawned OS threads as well as async tasks.
- Media/GPU tests must assert real non-blank video and expected audio (never
  silently skipping `Read::Gap`/`Read::End`) and verify a negative control
  fails.
- GPU benchmarks must measure GPU completion on warm, changing frames rather
  than CPU submit alone.
