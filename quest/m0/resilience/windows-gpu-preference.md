# [S] Honor explicit Windows Graphics GPU preference in Gpu::new

## Goal

Honor an explicit Windows per-app Graphics GPU preference in `Gpu::new` while
keeping discrete-first (high performance) selection as the default when unset,
and verify on a dual-GPU Windows host that **Power saving** renders and
hardware-encodes on the preferred integrated adapter rather than failing
discrete MFT activation and falling back to software encoding. When the user's
preferred Windows GPU adapter has no usable hardware encoder, keep the
preferred adapter and fall back to software encoding via `kodecs`
(`kodecs-h264`, using `moq-video`'s `kodecs-h264-encode` pure-Rust H.264
encoder rather than `openh264`), relying on the existing Health popover and
Details view (`rs/moq-studio/src/ui/shell.rs:1449,1477`,
`rs/moq-studio/src/ui/live.rs:1204-1209`) plus startup/refusal logs with no
new window chrome.

Non-goals: changing non-Windows adapter selection, switching GPUs away from the
user's preferred adapter for encoding, or adding new visible window chrome for
software-fallback warnings.

## Plan

Verified root cause and current encoder state on `main`:

- `Gpu::new` (`rs/moq-studio/src/engine.rs:140-177`) calls
  `instance.enumerate_adapters(backends).await` and unconditionally sorts
  adapters with `Self::adapter_sort_key`
  (`rs/moq-studio/src/engine.rs:127-138`), which ranks `DiscreteGpu` (`0`)
  ahead of `IntegratedGpu` (`1`).
- On dual-GPU Windows (e.g., NVIDIA dGPU + Intel iGPU) when Windows **Settings
  > System > Display > Graphics** sets Studio to **Power saving**
  (`HKCU\Software\Microsoft\DirectX\UserGpuPreferences`, `GpuPreference=1;`),
  re-sorting discrete adapters first overrides DXGI's `EnumAdapters1` order
  (where Windows places the process's configured GPU first),
  `moq_video::render::export::dx12` pins that discrete adapter LUID, and Media
  Foundation fails to activate the NVIDIA H.264 MFT (`0x8000FFFF`), falling
  back to software encoding.
- `moq-video` provides the pure-Rust software H.264 encoder behind
  `kodecs-h264-encode = ["kodecs-h264/encode"]`
  (`moq/rs/moq-video/Cargo.toml:92-95`, backend name `"kodecs-h264"` in
  `moq/rs/moq-video/src/encode/backend/kodecs_h264.rs:16`), and
  `moq/rs/moq-video/src/encode/backend/mod.rs:436-455` tries hardware backends
  first, then `openh264` (if enabled), then `kodecs-h264` (if
  `kodecs-h264-encode` is enabled). Currently `rs/moq-studio/Cargo.toml:37,47`
  wires `openh264` into `release` without `kodecs-h264-encode`, and
  `Probe::sources_backend` (`rs/moq-studio/src/engine.rs:2281-2287`) and
  `probe::smooth` (`rs/moq-studio/src/probe.rs:86-88,483`) only check for
  `"openh264"` as a software encoder name.

Implementation steps:

1. **Honor explicit Windows GPU preference in `Gpu::new` (`rs/moq-studio/src/engine.rs`, `rs/moq-studio/Cargo.toml`)**:
   - On Windows (`cfg!(windows)`), read the current executable path's entry in
     `HKCU\Software\Microsoft\DirectX\UserGpuPreferences` (distinguishing
     unset / `"Let Windows decide"` / `GpuPreference=0;` from explicit Power
     saving `GpuPreference=1;`, High performance `GpuPreference=2;`, and
     Specific GPU, while ignoring missing or malformed values).
   - When an explicit preference is present, preserve DXGI's `EnumAdapters1`
     order returned by `instance.enumerate_adapters(backends)` instead of
     re-sorting discrete adapters ahead of integrated ones; when unset or
     `"Let Windows decide"`, keep the existing discrete-first
     `adapter_sort_key` order as the default. Escalate to explicit
     `IDXGIFactory6::EnumAdapterByGpuPreference` + HAL LUID matching only if
     dual-GPU Windows testing shows `enumerate_adapters` does not place the
     Windows-configured adapter first.
   - Log the selected adapter name, device type, backend, and LUID at startup
     (keeping encoder refusal logs intact if software fallback occurs).
   - Leave Linux and macOS adapter selection untouched.
2. **Use `kodecs-h264` as the software fallback when the preferred adapter has no usable hardware encoder (`rs/moq-studio/Cargo.toml`, `rs/moq-studio/src/engine.rs`, `rs/moq-studio/src/probe.rs`)**:
   - Keep the user's preferred adapter when no hardware encoder is usable on
     it; do not switch to another GPU and do not add new window chrome (rely on
     the existing Health popover and Details view at
     `rs/moq-studio/src/ui/shell.rs:1449,1477` and
     `rs/moq-studio/src/ui/live.rs:1204-1209` plus startup/refusal logs).
   - Wire `moq-video/kodecs-h264-encode` in `rs/moq-studio/Cargo.toml` and use
     it for software H.264 fallback instead of `openh264` (noting that
     `moq/rs/moq-video/src/encode/backend/mod.rs:436-455` selects `openh264`
     ahead of `kodecs-h264` if both features are enabled on `moq-video`).
   - Make constant-bitrate RTMP/WHIP destinations open on `kodecs-h264` before
     removing `openh264`: every preset in `rs/moq-studio/src/sharing.rs:69`
     sets `constant: true`, which causes `outputs::configure`
     (`rs/moq-studio/src/engine/outputs.rs:63-67`) to set
     `Qp::default().with_min(0)`, and `kodecs-h264` currently rejects explicit
     QP bounds (`moq/rs/moq-video/src/encode/backend/kodecs_h264.rs:59-63`).
     Either land QP-floor support upstream in `moq-video`'s `kodecs_h264`
     backend first (`just upgrade-moq`), or drop the explicit QP floor in
     `outputs::configure` / `Probe::open` when falling back to `kodecs-h264`.
   - Update `Probe::sources_backend` (`rs/moq-studio/src/engine.rs:2281-2287`)
     and `probe::smooth` (`rs/moq-studio/src/probe.rs:86-88,483`) so
     `"kodecs-h264"` is recognized as a software encoder (letting CPU-captured
     sources fall back via `Backend::Auto` and keeping new shows at 30 fps on
     software encoding).
3. **Unit tests**:
   - Add unit tests covering `UserGpuPreferences` value parsing (absent,
     `GpuPreference=0;`, `GpuPreference=1;`, `GpuPreference=2;`, Specific GPU,
     extra tokens, malformed values), the resulting adapter-ordering choice,
     `"kodecs-h264"` handling in `probe::smooth` and `Probe::sources_backend`,
     and opening the default `Encode` (`constant: true`) on `kodecs-h264`.
4. **Dual-GPU Windows verification**:
   - Verify on a dual-GPU Windows 11 host across default (unset), Power saving
     (`GpuPreference=1;`), High performance (`GpuPreference=2;`), single-GPU
     fallback, and invalid registry entries.
   - Confirm that under Power saving, DX12 selects the integrated adapter,
     D3D12->D3D11 NV12 export succeeds, and Intel Quick Sync MFT activation
     encodes in hardware (and when hardware encoding is unavailable on the
     preferred adapter, Studio stays on that adapter and falls back to
     `kodecs-h264` surfaced in Health/Details and logs). If Intel Quick Sync
     MFT fails on the iGPU, file and land the upstream `moq-dev/moq` fix first
     (`just upgrade-moq`).

Validation: `just ci` passes on Linux; native `just test-rust` and dual-GPU
Windows verification pass on Windows.

## Hosts

- windows - verify DX12 adapter selection, D3D12->D3D11 NV12 export, and Intel Quick Sync MFT activation on a dual-GPU Windows host

## Closes

- [#520](https://github.com/moq-dev/studio/issues/520)

## Related

- [#526](https://github.com/moq-dev/studio/issues/526) - also modifies `Gpu::new` adapter enumeration in `rs/moq-studio/src/engine.rs`
