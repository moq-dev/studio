# [S] Verify live /api/v1/moq preview playback in browser smoke

## Goal

Extend `js/studio/smoke.ts` (`just smoke-web`) so headless Chromium verifies
same-origin MoQ producer preview playback (`/api/v1/moq`) end-to-end — both
`program` and `off-air` — closing the gap where `#614` shipped without manual
browser verification and `browser-smoke-deploy-gate` only asserts `/api/v1/ws`,
static assets, and `/join/`.

Non-goals: pixel-exact visual diffing across codecs, or adding real camera/mic
WebRTC capture devices to headless Chromium.

## Plan

Decided 2026-12-31 with the maintainer (`/quest-plan` after the 24-hour PR
audit): add real-browser `/api/v1/moq` verification on top of `just smoke-web`
so same-origin MoQ preview cannot silently regress to JPEG fallback in live
deploys.

Implementation steps:

1. **Verify H.264 WebCodecs support and Lavapipe + `openh264` smoke setup (`flake.nix`, `sh/smoke-web.sh`)**:
   - First confirm whether `devShells.smoke`'s pinned Chromium reports
     `VideoDecoder.isConfigSupported` for the mixer's H.264 profile (many
     open-source Chromium builds omit H.264 decoding). If it does not, pin a
     Playwright-supported browser build with H.264 WebCodecs support in
     `devShells.smoke` (and document it).
   - Ensure `sh/smoke-web.sh` runs `moq-studio` on software Vulkan (Lavapipe,
     never `--no-gpu`/noop) built with `--features moq-studio/openh264` so
     real rendering and H.264 encoding are active on headless CI runners.
2. **Assert live `/api/v1/moq` preview negotiation and playback on the MoQ canvas (`js/studio/smoke.ts`, `js/studio/src/producer/stage.ts`)**:
   - Note that `stage.ts:44-62` renders two `<canvas class="picture">` elements
     (`program` for MoQ playback and `still` for JPEG fallback, toggling
     `still.hidden = preview.mode === "moq"`). Expose clean, non-test-only
     semantic markers if helpful (e.g. `data-preview="moq"` / `data-preview="still"`
     and `data-preview-mode` on `.frame`), and always sample pixels from the
     MoQ `program` canvas — never the JPEG `still` canvas.
   - Observe WebSocket connections to `/api/v1/moq`, assert the stage enters
     MoQ mode (`still.hidden === true`), add a distinct solid color source to
     the program scene, and assert the MoQ `program` canvas paints non-blank
     decoded frames matching that color.
3. **Assert off-air broadcast switch without reconnect or JPEG fallback (`js/studio/smoke.ts`)**:
   - Open a second scene with a contrasting solid color off-air (`Edit off air`)
     and assert:
     - the `/api/v1/moq` WebSocket connection count stays 1 (no reconnect),
     - the stage remains in MoQ mode (`still.hidden === true`, not falling back
       to `still` JPEGs),
     - the MoQ `program` canvas updates to the contrasting off-air color.
   - Return to program and assert the stage stays in MoQ mode, the MoQ canvas
     switches back to the program color, and there are zero uncaught page
     errors or console errors.

Validation: `nix develop .#smoke --command quest gate -- just smoke-web` and
`just ci` pass cleanly.

## Required

- [Gate GitHub Pages deploys on a real-browser Playwright smoke test](/quest/m1/browser-smoke-deploy-gate.md) - establishes `devShells.smoke`, `js/studio/smoke.ts`, and `just smoke-web`
