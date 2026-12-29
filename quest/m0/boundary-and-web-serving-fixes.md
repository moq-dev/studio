# [S] Fix web asset MIME types, path-confinement holes, WS header parsing, and canvas rate bounds

## Goal

Close the verified security, correctness, and compatibility gaps left by `#604`,
`#605`, and `#608`: broken `.wasm` serving under `nosniff`, `canonicalize_missing`
and `--room-key` confinement bypasses, split `Sec-WebSocket-Protocol` 401s,
host-path leaks in source errors, missing `FailureKind::Unsupported` reporting,
and unbounded `Canvas` framerate (`1,000,000` fps render-loop DoS).

Non-goals: adding CIDR allowlists to `moq-egress`, `cap-std`/`openat2`
descriptor confinement, `Origin` enforcement on `/api/v1/ws`, streaming/ETag
serving in `web_file`, arbitrary ungrounded item/name count caps, or
re-introducing `?token=` query auth.

## Plan

Decisions settled 2026-12-29 (24-hour PR audit `/quest-plan`):

- **Ground bounds in real encoder constraints:** ✅ cap `Canvas` framerate to
  `1..=240` (matching `Encode::validate` in `rs/moq-studio/src/sharing.rs:160`,
  preventing a `1,000,000` fps 1 µs render loop while matching every encoder
  the studio supports) rather than inventing ungrounded arbitrary filter/name
  constants on an already-authenticated `256 KiB`-capped control API.

Implementation steps:

1. **Fix static web serving (`rs/moq-studio/src/api.rs`)**:
   - Extend `web_file` (`api.rs:1690-1735`) MIME mapping with `.wasm`
     (`application/wasm`, required for `@moq/libav` under
     `X-Content-Type-Options: nosniff`), `.mjs` (`text/javascript`), `.png`,
     `.jpg`/`.jpeg`, `.webp`, `.ico`, `.woff2`, and `.map`.
   - Canonicalize `web_dir` once when building the router instead of on every
     request.
   - Add dedicated unit/integration tests for `web_file` covering normal asset
     serving (including `.wasm` with `nosniff`), `..`, percent-encoded
     `%2e%2e`, `\`, directories, and symlinks pointing outside `--web-dir`.
2. **Close path-confinement holes and host-path leaks (`rs/moq-scene/src/source.rs`, `media.rs`, `rs/moq-studio/src/main.rs`, `guests.rs`, `destinations/store.rs`, `engine.rs`)**:
   - Fix `canonicalize_missing` (`rs/moq-scene/src/source.rs:222-236`) to walk
     up ancestors until an existing directory canonicalizes (handling macOS
     `/tmp -> /private/tmp` and 2+ missing path components like
     `.moq-studio/<scene>`) and resolve dangling symlinks so sidecar/destination
     exclusions cannot be bypassed.
   - Fix `guests::Config::prepare` (`rs/moq-studio/src/guests.rs:143-185`) to
     check both the literal and canonical parent directories of `--room-key`
     (blocking symlinks inside `--web-dir` that would place `room.guests.toml`
     under `--web-dir`) and verify `.moq-studio` stays outside `--web-dir`
     *before* calling `DirBuilder::create`.
   - Consolidate `--web-dir` private-path checks into one helper with an
     explicit flag label so `--destinations`, `--tls-key`, `--room-key`, and
     `--recordings` are all checked and produce accurate error messages
     (fixing `main.rs:53` reporting `"destinations file"` for `--tls-key`).
   - Compute default `media_excluded` (`destinations` and `.moq-studio`) inside
     `Engine::start` (merging with caller-supplied `Launch.media_excluded`) so
     embedders/tests cannot accidentally omit exclusions.
   - Open local files inside `MediaRoot` (one blocking call + `file.metadata()`,
     replacing `MediaRoot::resolve` + second `spawn_blocking` `File::open`) and
     format `Error::Image`/`Error::Media` with `&AssetPath` rather than
     canonical host paths so host filesystem layout does not leak into
     `ApiSourceState.error`.
   - Update stale fixture `path: "/clip.mp4"` in `js/studio/src/api.test.ts:189`
     to `"clip.mp4"`.
3. **Fix WebSocket header parsing, egress `Unsupported` status, and canvas rate bounds (`rs/moq-studio/src/api.rs`, `engine/outputs.rs`, `rs/moq-scene/src/collection.rs`)**:
   - Update `websocket_protocol` (`api.rs:521-526`) to iterate
     `headers.get_all(header::SEC_WEBSOCKET_PROTOCOL)` and split comma-separated
     tokens across all header instances so HTTP/2 and reverse-proxy split
     headers do not 401.
   - Map `moq_egress::FailureKind::Unsupported` in
     `rs/moq-studio/src/engine/outputs.rs:370-382` to a distinct message (e.g.
     `"destination does not support the selected codec or renditions"`) instead
     of `"destination did not accept the stream"`.
   - Cap `Canvas` framerate at `1..=240` (`rs/moq-scene/src/collection.rs:642`, matching
     `Encode::validate`), validate `--cors-origin` is a concrete `http://` or
     `https://` origin (rejecting `*` or paths), and make `redact_text`
     (`rs/moq-studio/src/api.rs:1328`) match `"Bearer "` and secret query keys case-insensitively.

Validation: unit/integration tests for `web_file`, `canonicalize_missing` (multi-level missing paths + symlinks), `--room-key`/`--tls-key`/`--recordings` inside `--web-dir`, split `Sec-WebSocket-Protocol` headers, `FailureKind::Unsupported`, canvas framerate ceiling (`> 240` rejected), `--cors-origin` validation, case-insensitive redaction, and host-path non-disclosure; `just ci` and `just render-sw` pass.
