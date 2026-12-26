# Make first-launch, going live, recording, and troubleshooting self-explanatory

## Goal

A first-time creator installing Studio from a Flatpak, macOS disk image, or
source build can add their first source, record a test video (knowing where it
saved or why it failed), configure a destination and go live (even with a
publish-only token), recover from permission or device errors without hitting
Cargo-feature jargon, and invite a remote guest without reading 2,400+ lines of
documentation or dropping into external CLIs.

Non-goals:

- Adding RTMP/RTMPS/WHIP egress (handled in
  [RTMP(S) and WHIP destinations](/quest/m0/destinations.md) and
  [AAC for destinations that require it](/quest/m0/destinations-aac.md)).
- Regular non-fragmented MP4 file import (handled in
  [Pin moq MP4 import](/quest/m0/pin-mp4-import.md)).
- Default Mic/Computer sound layers and audio-in-layers UX (handled in
  [Audio is layers](/quest/m0/ux/audio-layers.md)).
- Wayland Quick Start "Looking…" bypass, export sidecar checks, or inspector
  `×` overlap (handled in [Editor leftovers](/quest/m0/ux/editor-leftovers.md)).
- First-frame natural source sizing and swap-source fit (handled in
  [Sources start at their real size](/quest/m0/ux/source-size.md) and
  [Swapping a layer's source fits the new picture](/quest/m0/ux/swap-source-fit.md)).
- Always-shown Inspector panel layout (settled in
  [Broadcaster UX](/quest/m0/ux/README.md) via `#323`).
- Guest join-page token renewal recovery and WebCodecs/playback error reporting
  (handled in
  [Fix guest join-page renewal recovery and WebCodecs/playback error reporting](/quest/m0/resilience/join-page-errors-and-renewal-recovery.md)).
- Failover bandwidth allocation (handled in
  [Fix failover bandwidth allocator](/quest/m0/resilience/failover-bandwidth-allocator.md)).
- Deleting cut features and splitting `README.md` into `doc/` (handled in
  [Prune Studio to a lean m0](/quest/m0/prune/README.md) and
  [Split monolithic README.md into doc/ and test-verify TOML and CLI flag docs](/quest/m0/dev-quality/docs-split-and-verification.md)).
- Adding permanent window chrome, setup wizards, or new top-level pages (every
  fix in this epic stays inside existing surfaces, transient toasts, or
  startup failure dialogs).

## Plan

All six child quests are independently landable and scoped so none conflict
with in-flight pruning PRs:

- [Make Quick Start honest across platforms and recoverable on failed sources](/quest/m0/onboarding/quick-start-and-platform-honesty.md)
- [Surface recording completion and failures and unlock Flatpak folder choice](/quest/m0/onboarding/recording-feedback-and-flatpak-folder.md)
- [Make Go Live URL validation, publish-only probes, and off-air encoder checks clear](/quest/m0/onboarding/go-live-setup-and-probe-clarity.md)
- [Show startup error dialogs, plain-English errors, and actionable platform recovery](/quest/m0/onboarding/actionable-errors-and-startup-dialog.md)
- [Fix CLI flag contradictions, upfront validation, and help clarity](/quest/m0/onboarding/cli-flags-and-help-cleanup.md)
- [Add in-app guest key generation, relay protocol feedback, and join-page pre-flight](/quest/m0/onboarding/guided-guest-setup-and-greenroom.md)

Documentation restructuring and verified `README.md` factual drift fixes are
folded into
[Split monolithic README.md into doc/ and test-verify TOML and CLI flag docs](/quest/m0/dev-quality/docs-split-and-verification.md).
