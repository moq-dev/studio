# [S] Delete Phone Remote

## Goal

Phone remote pairing, the remote web page (`remote.html`), and the studio's
`.remote` / `.press` room channels are completely removed from `moq-studio` and
`js/join`.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ delete Phone Remote (rejected:
keeping it). Requiring an auth-verified MoQ relay, ES256 JWK room key, and
hosted join page just to switch scenes from a phone adds 1.9k LOC with no real
usage.

- Delete `rs/moq-studio/src/guests/remote.rs`, `rs/moq-studio/src/ui/remotes.rs`,
  `js/join/remote.html`, `js/join/src/remote.ts`, `js/join/src/remote.css`,
  `js/join/src/desk.ts`, and `js/join/src/desk.test.ts`.
- Remove `remote.html` from `js/join/vite.config.ts` and any deploy/build
  checks, and remove `@moq/clock` and `@moq/json` from `js/join/package.json`
  (`remote.ts` is their sole importer in `js/join`).
- Remove Settings > Remote, `Mod::Remote`, `room.remotes.toml` persistence, and
  remote press handling from `guests.rs` and `engine.rs`.
- Update `README.md`, `rs/moq-studio/src/shots.rs`, and tests.
