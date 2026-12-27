# Post-audit soundness, IPC, lifecycle, and security stabilization

## Goal

Fix every verified P0 and P1 soundness, security, host-boundary, CEF IPC,
lifecycle/shutdown race, text DoS, compositor effects/off-air, and UI/join-page
regression uncovered in the 2026-12-27 audit of recent `main` PRs so Studio's
core runtime meets the shipping bar before cutting the next release.

Non-goals: duplicating work already landed in `#551` (shared source runtime,
removing `Source::Text` per-keystroke threads, and streaming bounded MP4
playback) or already planned in
[Centralize transient UI state behind a generation-reset TransientUi](/quest/m0/dev-quality/transient-ui-reset.md),
[Collapse dual stream settings forms and mirrored CLI override structs](/quest/m0/simplify/unified-stream-settings-and-overrides.md),
[Prune Studio to a lean m0](/quest/m0/prune/README.md)'s final sweep, or
editing the `moq/` submodule here (upstream `moq-mux` seekable MP4
consolidation is tracked in
[moq-dev/moq#14602](https://github.com/moq-dev/moq/issues/14602)).
