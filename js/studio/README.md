# `@moq/studio-web` (`js/studio`)

Static TypeScript + `@moq/signals` + Vite web application serving both the
producer UI (`/`) and the browser guest join page (`/join/`).

## Commands

Run from the repository root (inside `nix develop`):

```sh
bun install --frozen-lockfile
bun run --cwd js/studio build  # outputs js/studio/dist for moq-studio --web-dir
bun run --cwd js/studio dev    # local dev server (or `just join`)
bun run --cwd js/studio check  # TypeScript check
bun run --cwd js/studio test   # unit tests
```

## Layout

- `src/api.ts` — authenticated HTTP/WebSocket client for `/api/v1`
- `src/producer/` — producer studio UI (stage, scenes, layers, inspector, guests, top bar, shortcuts)
- `src/join/` — guest invite link parser, room session, in-band token renewal, and join page UI
- `src/routing.ts` — compatibility redirect for legacy `join.studio.moq.dev/#...` links to `/join/`

Changes on `main` deploy automatically via
[`.github/workflows/join.yml`](../../.github/workflows/join.yml).

See [Producer page](../../doc/producer.md) and
[Guests and mix-minus](../../doc/guests.md).
