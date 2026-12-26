# [M] Align Linux hybrid-GPU adapter/encoder selection and harden PipeWire vcam and Flatpak sandbox

## Goal

On Linux hybrid-GPU laptops (and multi-GPU hosts), Studio supports explicit
GPU adapter selection (per the maintainer's selector-interface choice), aligns
VA-API encoder render-node selection with `wgpu`'s chosen adapter instead of
letting VA-API open a different `/dev/dri/renderD*` node, and logs clear
diagnostics when the render GPU differs from the X11 DRI3 / encoder GPU;
PipeWire virtual camera nodes advertise a framerate range accepted by strict
WebRTC/portal camera consumers and automatically recover from PipeWire /
WirePlumber daemon restarts; and the Flatpak manifest closes remaining
graphics env-unset, audio-fallback, and virtual-camera smoke coverage gaps.

Non-goals: building the initial `vcam::run` wakeup mechanism or `Engine::stop`
vcam thread draining (owned by
[Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md),
which this quest builds on),
tagging PipeWire virtual camera color properties or fixing unread-frame drop
accounting (owned by
[Tag virtual camera color metadata, fix sent/dropped accounting, and remove macOS CMIO sleep judder](/quest/m0/media-quality/vcam-color-metadata-and-pacing.md)),
adding `sh/check-flatpak-env.sh` or single-line CEF preflight logging (owned
by [Truth-sync AGENTS.md/REVIEW.md, add Flatpak env-leak check, and log CEF GPU preflight](/quest/m0/dev-quality/agents-flatpak-env-and-cef-diag.md)),
enabling AMD Vulkan Video encode (owned by
[moq's AMD Vulkan encoder is pinned](/quest/m0/pin-amd-encode.md)),
or removing the Flatpak `--recordings` desktop wrapper (planned in
[moq-dev/studio#465](https://github.com/moq-dev/studio/pull/465)).

## Plan

Why this matters (verified in code):

- **Hybrid-GPU adapter, VA-API render-node, and CEF DRI3 mismatches (`rs/moq-studio/src/engine.rs:75-96, 2635`, `rs/moq-studio/src/probe.rs:135`, `rs/moq-scene/src/browser/mod.rs:240-260, 320-360`)**:
  - `Gpu::new()` (`engine.rs:75-96`) constructs
    `wgpu::Instance::new_without_display_handle()` and always calls
    `request_adapter(PowerPreference::HighPerformance, compatible_surface: None)`
    with no CLI/env adapter override (`--gpu`, `DRI_PRIME`, or
    `WGPU_ADAPTER_NAME`).
  - On hybrid-GPU laptops (Intel/AMD iGPU driving the display + NVIDIA/AMD
    dGPU), `HighPerformance` picks the dGPU even when the compositor and X11
    DRI3 run on the iGPU. That causes three failures at once:
    1. `engine.rs:2635` and `probe.rs:135` leave `moq_video::encode::Config.device`
       unset, so `moq-video`'s `frame/vaapi.rs::shared()` independently picks
       the first `/dev/dri/renderD*` node (often the iGPU) even when `wgpu`
       composited on another GPU (e.g. AMD dGPU on `renderD129`), forcing
       cross-GPU mismatch or selecting a GPU with different codec support.
    2. Under X11, `rs/moq-scene/src/browser/mod.rs:320-360` (`x11_gpu`)
       rejects CEF GPU texture sharing whenever `wgpu`'s PCI bus differs from
       the X server's DRI3 GPU (`"wgpu is on another GPU than the X server"`),
       silently degrading every browser source to CPU uploads.
    3. Users have no way to pin Studio onto their preferred GPU (e.g. Intel
       Quick Sync / AMD iGPU on battery vs NVIDIA NVENC plugged in) without
       manually editing Vulkan ICD JSON paths.
- **PipeWire virtual camera fixed-framerate rejection and daemon-restart fragility (`rs/moq-studio/src/vcam/pipewire.rs:166-240, 326-345`)**:
  - `vcam/pipewire.rs:326-345` (`format()`) advertises a single fixed
    `VideoFramerate` `Fraction { num: framerate, denom: 1 }` instead of a SPA
    `ChoiceEnum::Range { default, min: 0/1, max: framerate/1 }`. Strict
    PipeWire/portal camera consumers (such as Chromium/Firefox WebRTC
    constraints requesting 30 fps from a 60 fps canvas, or variable-fps
    consumers) can fail format negotiation against a single fixed fraction.
  - `vcam/pipewire.rs:166` attaches no `core.add_listener_local().error(...)`
    callback and `vcam.rs` has no PipeWire/WirePlumber daemon-restart
    handling: restarting PipeWire (`systemctl --user restart pipewire`) leaves
    the virtual camera permanently dead without clear recovery or
    re-registration.
- **Flatpak manifest audio fallback and graphics env hardening (`packaging/flatpak/live.kixel.studio.yml`, `packaging/flatpak/smoke.sh`)**:
  - `live.kixel.studio.yml:22` grants `--filesystem=xdg-run/pipewire-0` but
    omits `--socket=pulseaudio`, so audio capture/playback fails completely
    on Linux systems running PulseAudio rather than PipeWire.
  - `live.kixel.studio.yml:30-32` unsets `GBM_BACKENDS_PATH`,
    `LIBVA_DRIVERS_PATH`, and `VK_IMPLICIT_LAYER_PATH`, but omits
    `VK_DRIVER_FILES`, `__EGL_VENDOR_LIBRARY_FILENAMES`, and `VDPAU_DRIVER`
    (which host Nix/hybrid-GPU environments commonly export and can break
    Vulkan/VA-API inside the Flatpak runtime).
  - `packaging/flatpak/smoke.sh` verifies camera/audio listing and recording,
    but never verifies that the PipeWire virtual camera node registers
    cleanly inside the sandbox.

Implementation steps:

1. **Add explicit GPU selection and align VA-API render nodes (`rs/moq-studio/src/main.rs`, `rs/moq-studio/src/engine.rs`, `rs/moq-studio/src/probe.rs`)**:
   - Implement the adapter-selection interface chosen under `## Waiting` below
     alongside the default hybrid-GPU policy under `## Waiting`.
   - Extract the adapter -> `/dev/dri/renderD*` PCI-bus lookup (already used
     in `rs/moq-scene/src/browser/mod.rs:252`) into a shared Linux helper.
   - When `Probe::open` (`engine.rs:2635`) and `probe::first_canvas`
     (`probe.rs:135`) build `moq_video::encode::Config`, pass the render
     adapter's DRM render node when targeting VA-API (while keeping automatic
     fallback to NVENC / other render nodes when the chosen render adapter
     exposes NVENC or has no VA-API encoder, logging the selected render GPU
     and encode GPU in one clear startup record).
2. **Harden PipeWire virtual camera negotiation and daemon-restart recovery (`rs/moq-studio/src/vcam/pipewire.rs`, `rs/moq-studio/src/vcam.rs`)**:
   - Update `vcam/pipewire.rs::format` to advertise `VideoFramerate` as a SPA
     `ChoiceEnum::Range` (`default: framerate/1`, `min: 0/1`, `max: framerate/1`)
     so consumers requesting lower or variable framerates negotiate cleanly
     without rejecting the node.
   - Register a `core.add_listener_local().error(...)` handler in
     `vcam/pipewire.rs:166` to observe PipeWire core disconnects and quit the
     mainloop deterministically.
   - Building on the `vcam::run` wakeup path from
     [Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md),
     distinguish a transient PipeWire daemon disconnect (`StreamState::Unconnected`
     or `core` disconnect after startup) from a terminal failure: instead of
     setting permanent `Shared::failed` (which causes `vcam::run` to exit and
     never clear `failed`), record a transient `reconnecting` signal on
     `Shared` and wake `vcam::run`.
   - Inside `vcam::run`, when woken for a PipeWire disconnect:
     - Drop the dead `Node` (joining its exited PipeWire thread), set
       `shared.reading = false`, and set a transient status in `shared.error`
       (leaving `shared.failed == false`).
     - Retry `pipewire::Node::open(scene, size(canvas), canvas.framerate, shared.clone())`
       in a bounded exponential backoff loop using `pending.recv_timeout(delay)`
       so `Camera::drop` (channel disconnect) exits the thread immediately
       and any incoming `Work::Reopen(new_canvas)` updates `canvas` before the
       next attempt.
     - On successful reopen, clear `*shared.error.lock().unwrap() = None`,
       update `shared.opened`, and resume normal frame delivery; if retries
       exhaust, call `shared.fail(...)` and exit the thread cleanly.
3. **Close Flatpak sandbox gaps and add vcam smoke check (`packaging/flatpak/live.kixel.studio.yml`, `packaging/flatpak/smoke.sh`)**:
   - Add `--unset-env=VK_DRIVER_FILES`, `--unset-env=__EGL_VENDOR_LIBRARY_FILENAMES`,
     and `--unset-env=VDPAU_DRIVER` to `packaging/flatpak/live.kixel.studio.yml`
     (staying aligned with `sh/check-flatpak-env.sh`), and apply the
     PulseAudio sandbox decision under `## Waiting` below.
   - Extend `packaging/flatpak/smoke.sh` to confirm the sandboxed PipeWire
     virtual camera node can be toggled on and appears on the private test
     PipeWire session (using `pw-dump` / `pw-cli ls Node` or `--control`).
4. **Tests**:
   - Add unit tests for GPU adapter selector matching, PipeWire `format()` pod
     advertising a framerate `Range` (`0/1..=framerate/1`), and `vcam::run`
     transient-disconnect recovery (verifying `Shared::error` clears on
     reconnect, `Camera::drop` cancels backoff immediately, and exhausted
     retries call `shared.fail` and exit); verify `just ci`, `just render-sw`,
     and `flatpak.yml`.

No new persistent window chrome is added.

Validation: `just ci`, `just render-sw`, and `flatpak.yml` pass; manual test
on a hybrid-GPU Linux laptop confirms `--gpu` selects the chosen adapter and
aligns VA-API/NVENC/CEF, and restarting PipeWire recovers the virtual camera.

## Hosts

- linux - exercises DRM render nodes, hybrid-GPU Vulkan/VA-API/NVENC alignment, PipeWire virtual camera, and Flatpak sandbox

## Required

- [Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md) - introduces the backend wakeup path out of `vcam::run`'s `pending.recv()` that PipeWire disconnect recovery builds on

## Waiting

- Maintainer: On Linux hybrid-GPU laptops when no override is set, which GPU
  should `Gpu::new()` prefer by default?
  - Prefer the display/compositor GPU when identifiable (e.g., X11 DRI3 GPU or integrated GPU unless `DRI_PRIME=1` or an explicit override asks for the discrete GPU) (Recommended) - avoids cross-GPU PRIME copies every frame, prevents waking the dGPU on battery, and keeps X11 CEF browser sources on the zero-copy GPU path
  - Keep `PowerPreference::HighPerformance` as default and let users opt into the iGPU via an override - maximizes raw shader/NVENC throughput on plugged-in laptops at the cost of dGPU wakeups and X11 CEF DRI3 fallback
- Maintainer: What interface should expose GPU adapter override on multi-GPU
  hosts?
  - Add `--gpu <selector>` / `MOQ_GPU` (matching adapter index, name substring, PCI bus ID, or DRM render node) with `DRI_PRIME` / `WGPU_ADAPTER_NAME` fallback (Recommended) - agent- and script-friendly, works uniformly across Linux and Windows, and needs no new Settings UI chrome
  - Honor only existing `DRI_PRIME` and `WGPU_ADAPTER_NAME` environment variables with no new CLI flag - avoids adding a public CLI flag, at the cost of weaker discoverability and no render-node path matching
  - Add a GPU dropdown in Settings (requiring restart) alongside env overrides - discoverable for GUI-only users, at the cost of new Settings UI for a minority hybrid-GPU case
- Maintainer: Should the Flatpak manifest grant `--socket=pulseaudio` to
  support hosts without PipeWire?
  - Grant `--socket=pulseaudio` in `packaging/flatpak/live.kixel.studio.yml` (Recommended) - restores microphone and playback audio on PulseAudio-only Linux desktops while PipeWire hosts continue preferring `pipewire-0`
  - Keep the sandbox PipeWire-only and surface a clear plain-English error when `pipewire-0` is unavailable - keeps sandbox permissions narrower, at the cost of zero audio on PulseAudio-only hosts

## Related

- [moq's AMD Vulkan encoder is pinned](/quest/m0/pin-amd-encode.md) - enables AMD RADV zero-copy Vulkan Video encode alongside VA-API/NVENC (and should also be enabled in `live.kixel.studio.yml`)
- [Truth-sync AGENTS.md/REVIEW.md, add Flatpak env-leak check, and log CEF GPU preflight](/quest/m0/dev-quality/agents-flatpak-env-and-cef-diag.md) - enforces `flake.nix` graphics env vars stay synced with `live.kixel.studio.yml`
- [Tag virtual camera color metadata, fix sent/dropped accounting, and remove macOS CMIO sleep judder](/quest/m0/media-quality/vcam-color-metadata-and-pacing.md) - adds SPA color metadata to the same `vcam/pipewire.rs::format` pod
