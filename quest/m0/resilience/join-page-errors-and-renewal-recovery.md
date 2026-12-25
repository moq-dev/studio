# [S] Fix guest join-page renewal recovery and WebCodecs/playback error reporting

## Goal

The guest join page (`js/join`) recovers from transient token renewal stream
errors instead of silently stopping renewals until JWT expiry and surfaces
WebCodecs camera/screen encoder errors alongside `Watch.Player` video/audio
decoder and renderer failures.

Non-goals: fixing `js/join/src/remote.ts` or `rs/moq-studio/src/guests/remote.rs`
(scheduled for deletion in [Delete Phone Remote](/quest/m0/prune/drop-phone-remote.md)),
clearing `connection.error` on transient disconnects (`@moq/net` only sets
`connection.error` after retrying stops permanently for a URL, not on
transient drops), or adding microphone/screen-audio encoder errors to
`@moq/room` inside this repository (tracked upstream in
[moq-dev/moq#14077](https://github.com/moq-dev/moq/issues/14077)).

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`, refined in `/quest-review`):
✅ require [Pin current moq](/quest/m0/pin-moq.md) so `js/join` builds
directly on `moq` `main`'s `@moq/room` `local.camera.error`/`retry`,
`local.screen.error`/`retry`, and automatic `screenEnabled.set(false)` on
share end, and focus on renewal stream recovery plus WebCodecs/playback error
surfacing (rejected: patching `screen.enabled` against the stale pin, or
testing a transient `connection.error` recovery state `@moq/net` does not
emit).

Why this matters:

- In `js/join/src/renew.ts:47-61`, any stream error other than
  `Net.StreamCode.Old` throws out of `effect.spawn(...)`, permanently
  stopping token renewals for that broadcast instance with no UI indication
  until the guest's JWT expires and disconnects them mid-show.
- `js/join/src/index.ts:42-78` only observes `local.camera.source.out.error`
  and `local.microphone.source.out.error`: WebCodecs encoder failures
  (`local.camera.error`, `local.screen.error` on updated `@moq/room`) and
  return-feed decode/WebGPU failures (`show.video.source.out.error`,
  `show.video.out.error`, `show.audio.source.out.error`,
  `show.renderer.out.error`) leave the page showing green "Connected" with
  silent/black media.

Implementation steps:

1. **Recover token renewal stream errors (`js/join/src/renew.ts`, `js/join/src/renew.test.ts`)**:
   - Catch non-`Old` errors in `Renew.follow`'s `recvGroup` / `readString`
     loop, report a warning/callback, and re-subscribe with bounded
     exponential backoff while the broadcast remains active instead of
     terminating the loop permanently.
   - Add a `bun test` case in `renew.test.ts` verifying that a transient
     non-`Old` stream error retries and delivers subsequent tokens.
2. **Surface WebCodecs, playback, and screen-share errors (`js/join/src/index.ts`)**:
   - Subscribe to `local.camera.error`, `local.screen.error` (from updated
     `@moq/room` via `pin-moq`, plus `local.microphone.error` once
     [moq-dev/moq#14077](https://github.com/moq-dev/moq/issues/14077) lands),
     `show.video.source.out.error`, `show.video.out.error`,
     `show.audio.source.out.error`, and `show.renderer.out.error`, displaying
     actionable messages in `#capture` / `#error` (with a Retry action for
     encoder errors via `local.camera.retry?.()` / `local.screen.retry?.()`).
   - Drop the manual screen-share error workaround that clashed with an open
     picker once `@moq/room`'s `screen.source.out.state` reports picker cancel
     and share end cleanly, and add a one-line `leave?.()` defense-in-depth
     guard before assigning `leave = join(link)`.
3. **Tests**:
   - Run `bun test`, `bun run check`, and `bun run build` in `js/join`, with
     the new `renew.test.ts` recovery test passing.

Validation: `just ci` and `js/join` `bun test` / `bun run check` / `bun run build` pass.

## Required

- [Pin current moq](/quest/m0/pin-moq.md) - brings in `@moq/room` `local.camera.error`/`retry`, `local.screen.error`/`retry`, and `screen.source.out.state` auto-disable

## Related

- [Delete Phone Remote](/quest/m0/prune/drop-phone-remote.md) - removes `js/join/src/remote.ts` and `desk.ts`
