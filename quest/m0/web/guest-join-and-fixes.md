# [S] Unify js/join into js/studio and fix renewal/error bugs

## Goal

Fix the verified `Group.Consumer` leak, resubscribe recovery gap, and unwired
error banners in the guest join client (`js/join`), and structure the web
workspace as `js/studio` serving the guest join experience at `/join` (while
keeping backward-compatible deployment for `join.studio.moq.dev`) ready for
the Producer Studio UI at `/`.

Non-goals: building the Producer Studio UI itself (owned by
[Build Web Producer Studio UI](/quest/m0/web/producer-studio-ui.md)), or
changing the guest JWT fragment format or `@moq/room` track layout.

## Plan

Implementation steps:

1. **Fix verified `js/join` renewal and error bugs**:
   - Always call `group.close()` in a `finally` block inside `renew.ts` so
     every renewal releases its `@moq/net` `Group.Consumer`.
   - Wrap initial `broadcast.track(TRACK).subscribe()` in the recovery loop
     and keep backing off if `recover()`'s resubscribe throws while
     `request.active.peek() === broadcast`.
   - Wire `Renew.follow`'s `onError` and `show.broadcast.out.error` into the
     page error banner, and hide `#error` when clicking `#leave`.
2. **Prepare unified `js/studio` package structure**:
   - Move/rename `js/join` → `js/studio` (`@moq/studio-web`). Configure a
     Vite multi-page build with two HTML inputs, `index.html` for producers
     and `join/index.html` for guests. GitHub Pages must serve a direct
     visit to `/join` (canonical `/join/`) without an SPA fallback.
   - On `join.studio.moq.dev`, redirect a root URL to `/join/` **only**
     when `link.ts` parses a valid guest link (`url`, `name`, `jwt`,
     `generation`). Preserve the full fragment. Leave producer links such as
     `#mixer=<url>&token=<tok>` on the producer `/` view so hosted producer
     and legacy guest links never collide.
   - Update root `package.json`, `justfile`, and `.github/workflows/join.yml`
     (or rename to `web.yml`) so `bun run check`, `bun run test`, and GitHub
     Pages deployment build `js/studio`. Update the workflow path filter
     and upload the entire `js/studio/dist` directory.
3. **Tests**:
   - Vitest/Bun tests verifying `renew.ts` closes every `Group.Consumer` and
     retries resubscribe throws, verifying guest link fragment parsing and
     error banner behavior, and verifying root-fragment routing distinguishes
     guest join links from `#mixer=...` producer links.
   - Serve the built output as plain static files with directory indexes.
     Verify `/`, a direct guest link to `/join` and a reload of `/join/`
     open their respective pages with the fragment intact.
   - `just check` and `bun run test` pass.

## Related

- [Build Web Producer Studio UI](/quest/m0/web/producer-studio-ui.md) - builds the producer `/` view in `js/studio`
- [Wire MoQ guest rooms and per-guest mix-minus return feeds](/quest/m0/mixer/guests-and-mix-minus.md) - mixer-side room and return feed
