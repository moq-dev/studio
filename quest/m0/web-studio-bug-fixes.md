# [M] Fix web studio listener leaks, Delay/Preview/Mixer crashes, and UI bugs

## Goal

Fix verified runtime crashes, unbounded listener leaks, stale-state races,
UI/interaction bugs, and guest-join failures in `js/studio/src/`, simplify
`Mixer`'s optimistic-patch & shutdown model, and add targeted unit regression
tests for every defect.

Non-goals: Playwright Chromium deploy gating or live `/api/v1/moq` browser
smoke tests (tracked in
[browser-smoke-deploy-gate](/quest/m1/browser-smoke-deploy-gate.md) and
[browser-moq-preview-smoke](/quest/m1/browser-moq-preview-smoke.md)), or broad
`fast-check` property-test expansion across `js/studio` (sequenced into `m1`
in [api-egress-and-web-verification-proofs](/quest/m1/api-egress-and-web-verification-proofs.md)
per the settled `m0`/`m1` split).

## Plan

Decided 2026-12-31 (`Orchestrator:` bug-hunt `/quest-plan`): fix all verified
`js/studio` bugs together in one `[M]` quest with clean simplifications to
`Mixer`, `Preview`, and `fields.ts` plus targeted regression tests in `m0`,
while sequencing broad `fast-check` expansion into `m1` (rejected: fixing
individual UI symptoms without replacing `Mixer.#lastState` and `#optimistic`;
reversing the settled `m0`/`m1` boundary for broad property-test suites).

### Verified defects to fix

1. **Unbounded `AbortSignal` event-listener leaks (`js/studio/src/producer/preview.ts:64-67, 100-103, 147-150`, `js/studio/src/api.ts:283-286`)**:
   - Every stage JPEG tick (~8.3/s), every thumbnail tick (~18/s for 10 scenes
     + 4 guests), and every preview/WS retry loop registers a fresh
     `effect.abort.addEventListener("abort", ..., { once: true })` that is
     never removed when the timer fires normally (leaking ~30k–65k closures/hr).
   - Replace all four loops with `sleep(Duration.millis(...), { signal: effect.abort })`
     (matching `player.ts:44`) or `effect.race(...)` (matching `renew.ts:101`).
2. **Optimistic `patchAudio` `TypeError` crash on Delay slider & sticky failed overlays (`js/studio/src/api.ts:420-448, 472-475, 581-593`, `js/studio/src/producer/inspector.ts:328-333`)**:
   - `patchAudio(name, { delay: number })` writes a raw number into
     `collection.audio[name].delay` via `#optimistic`, crashing
     `milliseconds()` (`(duration ?? "").matchAll(...)`) with `TypeError` on
     every Delay slider drag/reset.
   - Merging overlapping edits for the same `key` into a single `#optimistic`
     entry retains a rejected first edit until later queued edits finish.
   - Normalize `delay` (`typeof delay === "number" ? \`${delay}ms\` : delay`)
     before optimistic overlay, and replay per-edit pending patches in queue
     order instead of merging them into one map entry.
3. **`Preview` stuck error overlay, inverted `offAir` initial state, & wasted ticket (`js/studio/src/producer/preview.ts:77, 85-90, 94-113, 168-174`, `js/studio/src/producer/player.ts:21, 35-49`)**:
   - Clear `#error` when `#mode` enters `"moq"` and ignore aborted fetches in
     `catch` so `"No picture from the mixer"` never covers live MoQ video.
   - Guard `effect.get(offAir) === true` instead of `!== false` so initial
     `Computed` `undefined` starts on `offer.program`, not `offer.off_air`.
   - Reuse the initial `descriptor.token` on the first dial in `player.ts`
     instead of immediately calling `refresh()`, and wrap `paint()` in
     `try/finally { picture.close() }`.
4. **`Mixer.close()` sending queued HTTP mutations & `#lastState` stale rollback (`js/studio/src/api.ts:216-234, 253-262, 345, 450-487, 547`)**:
   - `close()` does not clear `#queue`, stop `#drain()`, or abort in-flight
     `#request()`s, so queued edits fall back to HTTP `fetch()` after close.
   - `#command()` overwrites `#lastState` unconditionally (rolling back past
     newer WS state), HTTP `addItem()` skips updating `#lastState`, and
     `#listen()` keeps extra `type: "state"`.
   - Reject `#queue` and abort in-flight HTTP requests (composing
     `this.#signals.abort` with `AbortSignal.timeout`) on `close()`, and derive
     latest accepted state monotonically inside `#receive`/`reduce` (deleting
     the separate `#lastState` shadow).
5. **Negative crops, DnD, fields, stage pointer capture, revoked guests, storage, and `/join/` bugs**:
   - `js/studio/src/producer/geometry.ts:23, 85-95` & `inspector.ts:272-275`:
     fix `clamp`/`trim` IEEE-754 negative-crop underflow and Inspector `most`
     clamping so negative crops are never sent (`400`).
   - `js/studio/src/producer/layers.ts:135, 190-209`: fix dead `dragstart`
     `<input>` guard (HTML5 fires `dragstart` with `event.target === <li>`),
     guard `dragleave` with `!root.contains(event.relatedTarget)`, read live
     `entry.peek().item.source`, and scope `dragging` per list with cleanup.
   - `js/studio/src/producer/fields.ts:83-152`, `scenes.ts:62-75, 96`,
     `topbar.ts:212-214, 394-426`: use `step="any"` with explicit
     clamping/rounding so decimal crops, non-50ms transitions, and `even()`
     are not silently rejected by `checkValidity()`; re-sync inputs on rejected
     server edits; guard `at >= 0` in `scenes.ts:move()`.
   - `js/studio/src/producer/stage.ts:94, 112-157`: handle
     `lostpointercapture` (and `event.buttons === 0`) so drags never stick, and
     ignore non-primary right-click deselection.
   - `js/studio/src/producer/guests.ts:71-80, 155-162`, `add.ts:138-145`,
     `host.ts:31-42, 101`, `join/link.ts:40-42`: filter `!guest.removed` so
     revoked guests do not render failing `"Add camera"`/`"Add screen"`
     buttons; share strict guest-name validation across producer, host, and
     join; surface return-feed errors in `host.ts` and check `taken?.screen`.
   - `js/studio/src/producer/index.ts`, `target.ts`, `host.ts`: wrap
     `sessionStorage`/`localStorage` in a shared safe storage helper (matching
     `join/page.ts`).
   - `js/studio/src/join/index.ts:36-41, 201-226, 276-278`: clone `#preview`
     canvas on rejoin (matching `#show`) and fall back to default devices on
     `OverconstrainedError` when a saved `deviceId` was unplugged.
   - `js/studio/src/producer/keys.ts:34-85`, `studio.ts:100-128, 185-186`,
     `state.ts:294-302`: reset `nudge` gesture on selection change/undo, honor
     `item.locked` on `Delete`/`Backspace`, guard `altKey`/`isComposing`, check
     target scene before `putSource` in `studio.ts:create()`, fix the TDZ on
     `timer` (`studio.ts:185-186`), and fix `same()` (`Object.hasOwn` +
     `Array.isArray`).

### Verification

- Targeted unit/regression tests:
  - `preview.test.ts`: implement real `switch()` on fake `Playback`, assert
    `program` <-> `off-air`, initial `undefined`, `#error` clearing on MoQ
    recovery, and zero listener accumulation across ticks.
  - `api.test.ts`: `close()` with queued edits (no HTTP after close),
    overlapping failed optimistic edits, numeric `delay` + `milliseconds()`,
    and stale HTTP response vs newer WS state.
  - Regression tests for `geometry.ts:trim` float-underflow negative crop,
    revoked-guest UI hiding, and `player.ts` initial ticket reuse.

Validation: `just ci` passes cleanly.

## Related

- [Add klaw, proptest, and fast-check verification suites for API, egress, store, and web](/quest/m1/api-egress-and-web-verification-proofs.md) - `m1` broad `fast-check` property suites and untested module coverage for `js/studio`
- [Gate GitHub Pages deploys on a real-browser Playwright smoke test](/quest/m1/browser-smoke-deploy-gate.md) - end-to-end Chromium smoke gate for `js/studio`
- [Verify live /api/v1/moq preview playback in browser smoke](/quest/m1/browser-moq-preview-smoke.md) - real-browser verification of `Preview` and `player.ts`
