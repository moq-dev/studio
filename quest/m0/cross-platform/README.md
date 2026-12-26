# Close cross-platform runtime, permission, GPU, and desktop-integration gaps

## Goal

Bring Windows, macOS, and Linux (Wayland, X11, and Flatpak) to reliable
runtime parity across DPI manifests, native chrome, path/UTF-16 and
credential-store safety, system audio, parented native dialogs, permission
denial/revocation recovery, Wayland/X11 clipboard and hotkey handling,
hybrid-GPU adapter/encoder alignment, PipeWire virtual camera compatibility,
and macOS/Flatpak packaging hardening.

Non-goals:

- Editing `moq/` in this repository (media, capture, codec, audio, catalog,
  and transport fixes land upstream in `moq-dev/moq` first per `AGENTS.md`
  and arrive via [Pin current moq](/quest/m0/pin-moq.md)).
- Duplicating concurrency, teardown, and macOS CoreMediaIO FFI safety work
  owned by [Harden Studio pipeline safety, teardown, and failure recovery](/quest/m0/resilience/README.md)
  (including [Fix macOS virtual camera FFI safety and camera extension concurrency](/quest/m0/resilience/macos-vcam-ffi-and-extension-safety.md)
  and [Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md)).
- Duplicating virtual camera color metadata, frame accounting, or CMIO
  sub-frame pacing owned by
  [Tag virtual camera color metadata, fix sent/dropped accounting, and remove macOS CMIO sleep judder](/quest/m0/media-quality/vcam-color-metadata-and-pacing.md)
  or HDR/BT.709 color quests in
  [Eliminate silent A/V drift, color fidelity bugs, and pacing glitches](/quest/m0/media-quality/README.md).
- Duplicating first-launch onboarding, fatal startup GUI dialogs, Cargo-jargon
  error cleanup, Flatpak `--recordings` wrapper removal, or Wayland
  GlobalShortcuts retry buttons planned in
  [moq-dev/studio#465](https://github.com/moq-dev/studio/pull/465).
- Duplicating the unsigned Windows installer and `.ico` generation
  ([Windows installer](/quest/m0/packaging/windows.md)), Windows virtual
  camera ([Windows virtual camera](/quest/m0/vcam/windows.md)), Windows CEF
  bring-up ([Browser sources on Windows](/quest/m0/browser-source/windows.md)),
  direct Win32/Carbon hotkey replacement
  ([Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md)),
  single-backend `wgpu` trimming
  ([Trim wgpu to per-platform native backends](/quest/m0/deps/trim-wgpu-backends.md)),
  AMD Vulkan Video pinning
  ([moq's AMD Vulkan encoder is pinned](/quest/m0/pin-amd-encode.md)),
  or Flatpak env-leak checking
  ([Truth-sync AGENTS.md/REVIEW.md, add Flatpak env-leak check, and log CEF GPU preflight](/quest/m0/dev-quality/agents-flatpak-env-and-cef-diag.md)).
- Touching features slated for deletion in
  [Prune Studio to a lean m0](/quest/m0/prune/README.md) (such as `REVIEW`,
  `record/repair.rs`, `show.history.toml`, `dark.rs`, or `Published` scenes).

## Plan

Four of the six child quests are immediately implementable on `main`;
system audio enablement waits on [Pin current moq](/quest/m0/pin-moq.md) and
PipeWire virtual-camera disconnect recovery builds on
[Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md):

- [Harden Windows DPI manifest, GUI subsystem, paths, shell open, and credential errors](/quest/m0/cross-platform/windows-manifest-paths-and-shell-open.md)
- [Harden macOS fullscreen chrome, TCC permission recovery, and bundle signing](/quest/m0/cross-platform/macos-chrome-permissions-and-bundle-hardening.md)
- [Parent native file dialogs and make Wayland/Flatpak portal revocation recoverable](/quest/m0/cross-platform/dialog-parenting-and-portal-recovery.md)
- [Enable Windows WASAPI and Linux PipeWire system audio in Studio](/quest/m0/cross-platform/enable-windows-linux-system-audio.md)
- [Fix Wayland clipboard, Super/Win hotkey modifier, GlobalShortcuts portal sync, and X11 grab bugs](/quest/m0/cross-platform/linux-wayland-x11-input-and-hotkeys.md)
- [Align Linux hybrid-GPU adapter/encoder selection and harden PipeWire vcam and Flatpak sandbox](/quest/m0/cross-platform/linux-hybrid-gpu-pipewire-and-flatpak.md)
