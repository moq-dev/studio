# [S] Bound test thread fan-out, shrink linked test binaries, and cut wall-clock test waits

## Goal

Eliminate `O(N²)` Tokio and Lavapipe thread oversubscription under `nextest`,
cut the 32 s single-test bottleneck in `just render-sw` (`room.rs`) to under
5 s, remove one redundant 110 MB `moq-egress` integration test binary and the
duplicate `mp4-atom 0.17` crate, and shorten real-clock stall waits in
`egress.rs` so multiple agents can run tests concurrently without RAM/CPU
thrashing.

Non-goals: modifying `rs/moq-egress/tests/stall.rs`'s heap assertion or moving
`stall.rs` out of its standalone binary (it requires `#[global_allocator]` and
its flake is owned by
[egress-stall-memory-flake](/quest/m0/egress-stall-memory-flake.md)), or
editing `probe.rs` / `uplink.rs` (deleted by
[delete-desktop-deadwood](/quest/m0/delete-desktop-deadwood.md)).

## Plan

Verified current evidence on `main` (`a8f97260`):

- **Uncapped `O(N²)` test threads**: `.config/nextest.toml` sets no
  `test-threads` limit or `test-groups`, while **35 tests** in
  `rs/moq-egress/tests/` (19) and `rs/moq-studio/src/` (16) use
  `#[tokio::test(flavor = "multi_thread")]` without `worker_threads`, spawning
  `num_cpus` Tokio workers inside each parallel `nextest` OS process. In
  `just render-sw` (`justfile:109-113`), Mesa Lavapipe also defaults
  `LP_NUM_THREADS` to `num_cpus` per process, multiplying LLVM shader-compiler
  threads and RSS across concurrent agents.
- **32.1 s single-test tail in `just render-sw`**: in Nightly run `52344616795`,
  70 of 72 tests finished in 10.5 s, while
  `rs/moq-studio/src/api/test/room.rs:152-387` (`guests_join_renew_mix_and_leave`)
  took **32.116 s** out of **37.920 s** (85% of total runtime) because it runs
  on `kio::clock::host_time()` with `guest_expiry: Some(MIN_EXPIRY.into())`
  (`MIN_EXPIRY = 60 s` at `rs/moq-studio/src/guests.rs:58`) and sleeps 30 real
  seconds for the half-expiry token renewal (`room.rs:330-335`).
- **Redundant 110 MB test binary and duplicate `mp4-atom` crate**:
  `rs/moq-egress/tests/log.rs` (1 test) links a standalone **110 MB** binary
  beside `egress` (113 MB) and `stall` (108 MB); `egress.rs` installs no
  tracing subscriber, and `nextest` isolates every test in its own process.
  Separately, `rs/moq-studio/Cargo.toml:61` pins `mp4-atom = "0.17.0"` while
  `moq-mux` uses `mp4-atom = "0.18.0"`, compiling and storing a duplicate
  17 MB `.rlib` + 15 MB `.rmeta`.
- **Long real-clock stall waits in `egress.rs`**:
  `rs/moq-egress/tests/egress.rs:28` sets `config.stall = Duration::from_secs(2)`,
  driving `a_stalled_server_is_redialed` to **5.10 s** and
  `a_stall_shows_on_a_renamed_track` to **3.11 s** in Queue run `52302154226`.

Implementation steps:

1. **Bound Tokio and Lavapipe thread fan-out**:
   - Update `#[tokio::test(flavor = "multi_thread")]` attributes in
     `rs/moq-egress/tests/egress.rs` and `rs/moq-studio/src/` to
     `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]` (skipping
     `probe.rs` and `uplink.rs` if already deleted, or updating them cleanly if
     still present; convert tests that do not need multi-threading to
     `#[tokio::test]`). **Leave `rs/moq-egress/tests/stall.rs` untouched** so
     its thread scheduling is not altered while
     [egress-stall-memory-flake](/quest/m0/egress-stall-memory-flake.md)
     diagnoses its heap-peak flake.
   - In `justfile` (`render-sw`), export `LP_NUM_THREADS="${LP_NUM_THREADS:-2}"`
     before `cargo nextest run`.
   - In `.config/nextest.toml`, define global `[test-groups]` entries (e.g.,
     `gpu-render = { max-threads = 4 }`) and assign the software-Vulkan
     `render-sw` tests via profile overrides so each `nextest` run bounds its
     own Lavapipe/OpenH264 parallelism (paired with `LP_NUM_THREADS=2` for
     lower per-process thread fan-out and `quest gate` for cross-agent
     admission).
2. **Eliminate the 30 s real-clock wait in `room.rs` without shortening token lifetimes**:
   - Add a `#[cfg(test)]` override for the renewal interval only (shortening
     `room.expiry / 2` in `Joining::connect` to e.g. `1 s`) while keeping
     signed token lifetimes at `MIN_EXPIRY = 60 s` so Bob's unrenewed invite
     token and Alice's initial invite never expire mid-test under load. Keep
     the existing `Room::new` minimum-expiry guard test
     (`refuses_an_expiry_too_short_to_renew` in `rs/moq-studio/src/guests.rs`)
     passing unchanged.
3. **Merge `rs/moq-egress/tests/log.rs` into `egress.rs` and scope stall overrides**:
   - Move `a_whip_key_is_never_logged` into `rs/moq-egress/tests/egress.rs`
     (using `try_init()` / a `OnceLock` subscriber guard so it passes both
     under `nextest`'s per-test processes and under `cargo test`) and delete
     `rs/moq-egress/tests/log.rs`.
   - Keep the shared `config()` helper's `config.stall = Duration::from_secs(2)`
     intact so `a_whip_endpoint_is_live_once_connected` (which sleeps 1500 ms
     expecting `State::Connecting`) never races `SAMPLE = 1 s`
     (`rs/moq-egress/src/destination.rs:15`). Override `config.stall` to
     `Duration::from_secs(1)` (or `500 ms`, which fires on the ~1–2 s `SAMPLE`
     tick) **only** inside `a_stalled_server_is_redialed` and
     `a_stall_shows_on_a_renamed_track`, targeting ~2 s instead of 3–5 s.
4. **Deduplicate `mp4-atom` in `rs/moq-studio/Cargo.toml`**:
   - Bump `rs/moq-studio/Cargo.toml:61` from `mp4-atom = "0.17.0"` to `"0.18"`
     (matching `moq-mux`), adjusting any changed test helper imports in
     `rs/moq-studio`, and refresh `Cargo.lock` so only one `mp4-atom` version
     remains.

Validation: `just ci` and `just render-sw` pass; verify `Cargo.lock` has a
single `mp4-atom` entry, `target/debug/deps` no longer links a standalone
`log-*` binary, and `guests_join_renew_mix_and_leave` finishes in < 6 s.

## Related

- [path-scoped-quest-ci](/quest/m0/ci-speed/path-scoped-quest-ci.md) - skips Rust test runs entirely when Rust inputs do not change
- [egress-stall-memory-flake](/quest/m0/egress-stall-memory-flake.md) - owns `rs/moq-egress/tests/stall.rs`'s heap-peak measurement fix
- [delete-desktop-deadwood](/quest/m0/delete-desktop-deadwood.md) - removes `probe::tests::times_every_canvas` (6.8 s in `render-sw`) and `uplink.rs` (4.1 s in `test-rust`)
