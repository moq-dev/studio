# m0: headless MoQ Studio

## Goal

A lean, headless GPU live mixer (`rs/moq-studio`) and thin web producer and
guest studio (`js/studio`) built on UI-free `rs/moq-scene` and
`rs/moq-egress`. One `moq-studio` process runs one show locally or in a cloud
container. It composites MoQ broadcasts, media files, images, text, solid
colors and nested scenes on the GPU. It publishes the program to a MoQ
relay (simulcast H.264 + Opus) with per-guest mix-minus return feeds,
pushes RTMP, RTMPS and WHIP ingests via `moq-egress` (Opus on all three,
optional AAC for RTMP/RTMPS) and writes crash-safe single-program fMP4
recordings. Producers, scripts and AI agents control the mixer over an
authenticated HTTP + WebSocket JSON API. The API can also serve JPEG
previews when private MoQ preview is unavailable.

Non-goals: a native desktop GUI (`egui`), OS device capture (`camera`,
`display`, `window`, `microphone`, `system_audio`, PipeWire, ALSA, portals),
CEF browser sources, virtual cameras, global OS hotkeys, desktop installers
(Flatpak, macOS DMG, Windows Inno Setup), dual-format (`portrait = true`)
compositing, failover relays, multi-bus `AudioScene` DAG routing, per-source
ISO tracks, and multi-tenant multi-show processes. Native desktop capture
belongs in `moq-dev/obs` and `moq-cli`.

End-to-end verification of the headless show loop lands directly in
`rs/moq-studio` without blocking behind `media-quality/`'s upstream
`moq-dev/moq` waits.

## Plan

Decided 2026-12-27 with the maintainer (`/quest-plan` first-principles pivot):

- **Direction:** ✅ pivot to a headless MoQ Live Mixer (`moq-scene` +
  `moq-egress`) + thin Web Producer & Guest UI, retiring the native `egui`
  desktop app and 3-OS desktop plumbing and delegating native desktop capture
  to `moq-dev/obs` and `moq-cli` (rejected: keeping a native `egui` desktop
  app as a MoQ-native multi-guest studio; staying the current desktop OBS
  competitor course).
- **Control plane:** ✅ HTTP + WebSocket JSON API on the mixer with
  bearer-token auth for state, commands and preview access. MoQ carries
  guests, program, private preview and mix-minus (rejected: MoQ-native control
  tracks over the relay).
- **`moq-scene` sources:** ✅ pure headless sources only (`broadcast`,
  `image`, `media`, `color`, `text`, and nested `scene`); delete OS device
  `capture`, `pipewire`, portal `grant`, `publish` source tracks, and `cef`
  browser sources (rejected: keeping CEF optional; keeping both OS capture
  and CEF optional).
- **Migration:** ✅ clean break now in `moq-dev/studio` — delete
  `rs/moq-studio`'s desktop UI, vcam crates, `packaging/`, desktop CI
  workflows, and obsolete desktop quests first, closing superseded
  desktop-only PRs (`#533`, `#546`, `#564`) and salvaging reusable fixes
  (`#565`, `#519`'s `publish.rs` cut). `#562` already landed as `203a4d1e`.
  Its `stream.rs` goes with the desktop app (rejected: parallel buildout
  alongside the 71k-LOC desktop app, archiving this repo and moving to a
  fresh repo or `moq-dev/moq`).
- **Outputs & features:** ✅ MoQ program (simulcast H.264 + Opus) + per-guest
  mix-minus return feeds + `moq-egress` (RTMP/RTMPS with Opus or AAC,
  WHIP with Opus) + simple single-program fMP4 recording. Drop dual-format
  (`portrait = true`) and failover relays from `m0` (rejected: strict
  MoQ-only `m0`, keeping dual-format in `m0`).

Settled 2026-12-27 (delegated by the maintainer with "you decide"):

- **Linux AAC:** ✅ replace the platform-encoders-only decision from `#563`,
  which enabled RTMP/RTMPS AAC only on macOS and Windows. Allow the pinned
  `moq-audio` software encoder (`oxideav-aac`) on Linux so headless servers
  can reach AAC-only ingests. Keep Opus as the default.
- **Process model:** ✅ single-show daemon per process (`moq-studio
  show.toml --listen ...`), optionally serving the built static web UI
  (rejected: multi-tenant multi-room server in one process). One process per
  show isolates GPU/encoder failures and scales horizontally in containers.
- **Crate & package layout:** ✅ keep `rs/moq-studio` as the headless daemon
  binary, `rs/moq-scene` and `rs/moq-egress` as reusable libraries, and
  build `js/studio` serving both `/` (producer) and `/join`
  (guest) using TypeScript + `@moq/signals` + Vite, matching `moq/js/*`
  (rejected: renaming the daemon `moq-mixer`; adopting React/Solid).
- **Audio model:** ✅ collapse multi-bus `[[audio_scenes]]` DAG routing and
  capture-only `AudioFilter` chains into simple per-source `Audio` (`heard`,
  `gain`, `muted`, `pan`, `delay`) mixed into the program bus when `heard` is
  true and unmuted. Guests stay at `heard = false` through off-air placement
  until taken to program or explicitly enabled with **Hear**. Keep
  automatic per-guest mix-minus in the mixer (rejected: keeping multi-bus
  `AudioScene` routing).
- **Drop patched `wgpu` fork:** ✅ without `wgpu::Surface::configure` window
  resizes, remove the 10-crate `moq-dev/wgpu` `[patch.crates-io]` override
  and use crates.io `wgpu`.
- **Relay-optional direct egress/recording:** ✅ `moq-egress` and local fMP4
  recording read the mixer's local `moq_net::origin::Consumer`, so recording
  and direct RTMP/WHIP work even without an external MoQ relay configured.

Refined 2026-12-28 with the maintainer (`/quest-plan` rewrite-spike audit):

- **Control plane & state/telemetry split:** ✅ keep HTTP REST routes for
  scripts/`curl` and add bidirectional WebSocket commands, structured redacted
  `{ code, message }` errors, atomic compound ops (such as duplicate scene),
  split `ShowState` vs `TelemetrySnapshot`, and ID-addressed edits evaluated
  inside the actor (rejected: replacing REST with one `/api/v1/rpc` endpoint;
  keeping one-way WS and fixing internals only).
- **Same-origin producer preview:** ✅ replace `--preview-relay` and
  `--preview-token` with an authenticated same-origin MoQ-over-WebSocket
  endpoint (`/api/v1/moq`) serving both `program` and on-demand `off-air`
  broadcasts, keeping `/api/v1/preview/frame` JPEG for agents/fallback
  (rejected: keeping both `/api/v1/moq` and `--preview-relay`; keeping
  `--preview-relay` as-is).
- **Post-pivot cleanup & `show.toml`:** ✅ delete unwired desktop modules
  (`health.rs`, `probe.rs`, `uplink.rs`, `clip.rs`, `file.rs`,
  `Compositor::outputs`, `Sources::solo`), remove `#![expect(dead_code)]`,
  drop uneditable `Collection::video`, refresh `VISION.md`, and extract an
  explicit `LiveController` state machine from `Program`. Defer local
  `media.rs` simplification to upstream `moq-dev/moq#14602` (seekable MP4
  importer).

Refined 2026-12-29 (24-hour PR audit `/quest-plan`, prioritizing compounding
long-term library & mixer quality over pruning for its own sake):

- **Audit follow-up scope:** ✅ plan targeted `m0` fix quests covering CI/Nix
  shell & path-filter integrity (`mkShellNoCC`, `quest.toml` `moq` gitlink &
  `docs.rs` Clippy, `sh/install-js.sh`), boundary/web-serving holes
  (`.wasm` MIME under `nosniff`, `canonicalize_missing`, `--room-key` symlink,
  split WS headers, `Canvas` framerate `1..=240`), `moq-scene` invariants,
  `Text` readability & GPU thrashing, `LiveController`/`ReadCache`/shared scale
  pipeline, CAS `revision` vs `ops_revision` & JS reactivity, `moq-egress`
  stall monitor & secret retention, audio decode/mixer thread isolation,
  and factual docs / `jpeg-encoder` IJG license notice accuracy (`moq-dev/moq#14954`
  was later closed upstream as refuted after verifying IANA RFC 6890 and
  `str0m`'s single-space SDP parser).
- **`moq-scene` public surface:** ✅ keep and fix `Crop::then` /
  `Crop::covering` (reusable geometry primitives for future client stages),
  add `Text` getters + infallible style setters and `Transition::is_fade()`,
  keep `FilterKind`/`TransitionKind` `pub(crate)` until a second consumer
  needs variant matching, and remove only unsound/misleading items (panicking
  `AssetPath::From` and `Text::new`, dead `checked()`, copy-pasted
  `RawTransition`/`RawFilter`, pass-through `Collection::filters`/`crop`,
  unused `pollster`) (rejected: deleting `Crop::then`/`covering`; exposing
  internal `FilterKind`/`TransitionKind` prematurely; pruning harmless internal
  helpers).
- **`LiveController` & scale pipeline:** ✅ keep partial survival for relay /
  program-video failures, stop `Session::Local` cleanly when all destinations
  fail, keep `State::Connecting` as `LiveState::Starting` until an output is
  `Live`, retain terminal destination errors in a separate map while still
  dropping failed pushes/encoders so `GoLive` redials, queue `GoLive` received
  during `Session::Ending`, queue dirty `/preview/frame` requests until after
  the next render, truncate live `Scale` slots alongside `Pool.slots`, and
  share one compiled scale `RenderPipeline` across slots/sizes (compounding
  directly into `m1`'s single-submit export pipeline) (rejected: keeping
  `State::Connecting` as `LiveState::Live`; switching to fail-whole; deferring
  shader duplication to `m1`).
- **Control API revision contract:** ✅ decouple durable show CAS `revision`
  from operational `ops_revision` (`destinations`/`guests`/`recording` via a
  dedicated watch channel and `"ops"` WS message) so async status changes push
  reliably without bumping `?expected_revision=` or resending `collection`
  (rejected: keeping combined revision or keeping operational status inside
  `ShowState`).
- **Audio thread isolation:** ✅ decouple both `source_tasks`
  decoding and the 10 ms `Mixer::advance_to`/`encode_audio` loop from
  `Program`'s synchronous Lavapipe render thread, and replace `guests.rs`'s
  `#[cfg(test)]` 1s renewal clamp with a test-only knob on `Joining` /
  `Renewal::connect` plus a `Manual` clock test of `room.expiry / 2` (note:
  `#606` was already closed by `#612`'s `room.rs` reader fix, while production
  audio thread isolation remains tracked in `m0`).

Refined 2026-12-29 with the maintainer (`VISION.md` / `AGENTS.md` audit `/quest-plan`):

- **Ambition & anti-goals (`VISION.md`, `AGENTS.md`, `REVIEW.md`):** ✅ raise
  `VISION.md` to explicit performance and collaboration targets (`10+` sources at
  `60–120 fps`, single-submit GPU export, sub-200 ms glass-to-glass,
  multiplayer + AI co-directors), move simultaneous multi-format (`16:9` +
  `9:16`) and hitless failover from permanent Anti-Goals to post-`m0` bets,
  replace closed `#591` with client-side WebGPU/WebCodecs stage rendering, add
  provable correctness and ruthless pruning to `VISION.md` and `AGENTS.md`, and
  align `REVIEW.md` with pre-1.0 clean breaks (rejected: keeping `m0`
  anti-goals as permanent ceilings; leaving `VISION.md`/`AGENTS.md` unchanged).
- **`moq-scene` WASM portability:** ✅ keep `moq-scene` native-only for now,
  remove the unverified `wasm` claim from `AGENTS.md`, and split a
  `wasm32`-checked scene/shader core only when building post-`m0` client-side
  WebGPU stage rendering (rejected: splitting a `wasm32` core in `m1` ahead of
  a consumer).
- **Merge-queue & deploy gating:** ✅ move non-pixel `moq-studio` API/WS/room/
  egress tests onto `wgpu::Device::noop` inside fast `just ci`, gate pixel/
  encoder `render-sw` in the merge queue on affected paths, turn on
  `KIO_DENY_HOST_TIMERS=1 KIO_DENY_HOST_WALL=1 KIO_LOCK_ORDER=1` and UI-crate
  `deny.toml` bans, add `klaw` models + `proptest` suites, mechanically check
  Rust ↔ TypeScript API + doc contracts, gate GitHub Pages deploys in
  `join.yml` on a real-browser smoke check, and prune the pre-1.0 `routing.ts`
  redirect shim alongside the engine decomposition (rejected: keeping
  `render-sw` nightly-only; skipping browser smoke before Pages deploy).

Refined 2026-12-30 with the maintainer (24-hour audit & `m0` pruning `/quest-plan`):

- **Consolidate & prune `m0` backlog:** ✅ tighten `m0` around shipping a
  verified headless mixer without audit-quest sprawl — fold `#613`'s unaudited
  API/WS fixes into the state-revision work, merge the
  `routing.ts`/`JOIN_PAGE` pre-1.0 shim cleanup into
  `docs-and-license-notice-accuracy.md`, drop stale `#606` / `#14954`
  references, and keep `ci-shell-and-path-filter-fixes.md` and
  `ci-noop-gpu-render-gate-and-kio-guards.md` cleanly separated (rejected:
  keeping all 12 quests as-is in `m0`; merging the two CI quests into one `[L]`
  quest; dropping the cleanup).
- **Pre-1.0 `#613` WS/API tightening (state-revision work):**
  ✅ break cleanly before 1.0 by deleting `#[serde(alias = ...)]` shims on
  brand-new WS command structs and the dead never-set `ApiErrorBody.field`,
  standardizing audio/source WS params on `name`, failing closed on invalid WS
  `id`, mutually-exclusive `add_item` `{ top, scene }`, unsupported
  `expected_revision`, and ignored `?gesture=` query params, routing
  `duplicate_scene` through `Input`, replacing string-matching `ApiError`
  classifiers with typed errors, and deleting `js/studio`'s `#rpcPath` URL
  re-parser and duplicated WS fallback blocks (rejected: fixing only fail-closed
  bugs while leaving aliases/`#rpcPath`; leaving `#613` unchanged).
- **`m0` vs `m1` verification & structural boundary:** ✅ keep fast, high-ROI
  gates in `m0` (`Gpu::noop` CI, path-scoped `render-sw` gate, `KIO_DENY_HOST_*`
  / `KIO_LOCK_ORDER` / `deny.toml` UI bans, and fast Rust↔TS & CLI/doc contract
  tests in the API contract quest) while moving heavy `klaw` +
  `proptest` suites (landed in PR #634), Nix
  Playwright/Chromium `join.yml` smoke gating (completed in PR #633), and the structural `engine.rs`
  monolith split to `m1` so `m0` finished cleanly without 6-way `engine.rs`
  merge conflicts. The split is complete in PR #628 (rejected: gating `m0` on
  all `#618` heavy verification and splitting `engine.rs` concurrently with
  `m0` engine fixes).

Refined 2026-12-31 with the maintainer (24-hour PR audit `/quest-plan`):

- **Audit follow-up scope (targeted fixes & real verification, no pure file-split churn):**
  ✅ plan four targeted quests from the audit —
  browser-moq-preview-smoke, and
  the mixer performance harness — and skip
  standalone monolith file-split refactors for `engine/program.rs` / `api.rs`
  (rejected: planning only the two `m0` quests; adding a standalone ownership
  split of `engine/program.rs` and `api.rs`; brainstorming first; dropping).
- **`m0` E2E sequencing vs `media-quality/`:** ✅ land the headless-show E2E
  verification while keeping `media-quality/` (`video-rotation.md`,
  `pin-hdr-tonemapping.md`) in `m0`.
- **Upstream `moq-tokio` WebSocket upgrade helper:** ✅ file
  [moq-dev/moq#15068](https://github.com/moq-dev/moq/issues/15068) to expose
  HTTP/1.1 WebSocket-to-MoQ upgrade and ALPN subprotocol negotiation in
  `moq-tokio` and track adoption in
  [adopt-moq-tokio-ws-upgrade](/quest/m1/adopt-moq-tokio-ws-upgrade.md) to
  delete `rs/moq-studio/src/api.rs:275-357` once upstream lands (rejected:
  filing upstream without a Studio follow-up quest; keeping the ~80-line
  upgrade helpers local to `moq-studio`).

Refined 2026-12-31 with the maintainer (`AGENTS.md` / context audit `/quest-plan`):

- **Trim root `AGENTS.md`, minimize nested prose, and prefer mechanical guards:**
  ✅ cut root `AGENTS.md` to core boundaries and lasting rules (dropping the
  redundant separate `just render-sw` mandate, `Follow moq/rs/AGENTS.md`,
  duplicate `klaw`/`proptest` rules, and temporary/stateful parentheticals
  while keeping the Quest flake-bump footer verbatim), add a minimal
  `rs/AGENTS.md` for only the two non-mechanizable Rust rules (dropping
  `js/studio/AGENTS.md` entirely once its contract rule moves to a CI guard),
  tighten `REVIEW.md` against hollow media/GPU tests and CPU-only GPU timings,
  dedupe `CONTRIBUTING.md` benchmark docs, and update stale `just render-sw`
  lines in open quests inline (rejected: keeping guardable rules as prose in
  `AGENTS.md` / `rs/AGENTS.md` / `js/studio/AGENTS.md`; leaving
  `AGENTS.md`/`REVIEW.md` unchanged; dropping `"and bump the flake input"`).
- **Separate mechanical guard and `swole` flake quests:** ✅ plan
  [the CI guards](https://github.com/moq-dev/studio/pull/658)
  (feature-matrix `--tests`, crate-boundary/no-system-lib default guard,
  production `#[cfg(test)]` timer ban, and dynamic `contract.ts` WS-command
  completeness) and
  [the pinned Swole CLI](https://github.com/moq-dev/studio/pull/659)
  (`legacyPackages.${system}.swole` without expanding `devShells.default`)
  (rejected: bundling Nix/CI edits into the context PR; deferring the context
  edits into a quest).

Refined 2027-01-01 with the maintainer (35-hour PR audit `/quest-plan`):

- **Full audit follow-ups across parallel `[S]`/`[M]` quests:** ✅ plan
  independently landable quests covering production regressions introduced in
  `#636`–`#672` (`moq-studio`, `moq-egress`, `moq-scene`, `js/studio`), brittle
  guard/flake reverts (`#632`, `#658`, `#659`), mixer benchmark cleanup
  (`#638`, `#663`), and heavy-test/smoke-infra tightening (`#633`, `#668`,
  `#669`) (rejected: production regressions + reverts only; brainstorming
  first; dropping).
- **Revert low-leverage CI guards & `swole` flake input (`#632`, `#658`,
  `#659`):** ✅ revert `tests/support/timers.rs` (+ `syn`/`proc-macro2`
  dev-deps), delete the two fake Rust-only contract tests in `api/test.rs`
  (`canonical_wire_samples_have_client_message_shapes` and
  `typescript_command_payload_shapes_deserialize_with_server_types`), simplify
  `tests/docs.rs` source-string scrapers and narrow `[tests.rust-docs]` paths,
  and revert `#659`'s `swole` flake input (dropping 7 duplicated `flake.lock`
  nodes) in
  [revert-brittle-ci-guards-and-swole-flake](/quest/m0/revert-brittle-ci-guards-and-swole-flake.md)
  (rejected: keeping `#659`'s `swole` input with fixed `follows`; only fixing
  `flake.lock` while keeping `timers.rs`/`docs.rs` as-is).
- **Upstream `moq-audio` PLC concealment counter (`#662`):** ✅ file
  [moq-dev/moq#15160](https://github.com/moq-dev/moq/issues/15160) to expose
  `concealed` in `moq_audio::decode::Stats` rather than keeping fragile 20 ms
  packet-spacing heuristics in `studio` long-term.

Refined 2027-01-01 with the maintainer (backlog vision audit `/quest-plan`):

- **Unblock `m0` exit and phone-broadcast rotation:** ✅ split
  `video-rotation.md` into an unblocked `m0` quest
  ([honor-catalog-video-rotation](/quest/m0/media-quality/honor-catalog-video-rotation.md))
  covering `Source::Broadcast` (turning phone cameras) and streaming MKV/WebM/TS/FLV
  clips via existing `catalog.video.rotation`, and move the two `moq` `0.24`
  upstream waits ([pin-hdr-tonemapping](/quest/m1/media-quality/pin-hdr-tonemapping.md)
  and [pin-mp4-rotation](/quest/m1/media-quality/pin-mp4-rotation.md)) out of
  `m0` into `m1/media-quality/` so `m0` has a clean, unblocked ship line
  (rejected: moving both rotation and HDR unchanged to `m1`; keeping `moq`
  `0.24` waits inside `m0`).
- **Split oversized `moq-studio` regression quest:** ✅ split
  `fix-studio-guests-api-and-lifecycle-regressions.md` into parallel
  [fix-studio-runtime-and-live-invariants](/quest/m0/fix-studio-runtime-and-live-invariants.md)
  and
  [fix-studio-api-and-autosave-regressions](/quest/m0/fix-studio-api-and-autosave-regressions.md)
  (rejected: keeping all ~12 fixes across 9 Rust files + 2 docs in one PR).

## Related

- [OBS native codecs](https://github.com/moq-dev/obs/blob/main/quest/m1/obs-moq-video/README.md) - native desktop capture path for creators on OBS
- [m1](/quest/m1/README.md) - GPU performance, telemetry, multiplayer/AI control plane, container packaging, and multi-relay failover after headless `m0` ships
- [m2](/quest/m2/README.md) - post-`m1` broadcast superpowers (simultaneous 16:9+9:16 and client-side WebGPU stage rendering)
