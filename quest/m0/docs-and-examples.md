# [S] Write outsider-first README and doc/ with verified TOML examples

## Goal

Replace the legacy 1,800-line desktop `README.md` with a concise (~200-line)
outsider-first entry guide for headless **MoQ Studio** (quick start locally
and on a GPU server, connecting browser producers/guests plus `moq-dev/obs`
and `moq-cli`, architecture overview, and links to focused `doc/` guides),
and add a `moq-scene` test that validates every fenced `toml` scene example
in `README.md` and `doc/` via `Collection::from_toml` and
`Collection::validate()`.

Non-goals: maintaining migration notes for retired pre-1.0 desktop `show.toml`
fields, or building custom markdown anchor/link checkers.

## Plan

Implementation steps:

1. **Rewrite `README.md` (~200 lines) and focused `doc/` guides**:
   - `README.md`: plain-English pitch for headless MoQ Studio, quick start
     running `moq-studio` + opening the Web Producer UI, inviting a guest,
     publishing native desktop capture from `moq-dev/obs` or `moq-cli`, and
     an index to `doc/`:
     - `doc/api.md` (HTTP + WebSocket JSON control plane, bearer auth, `curl` examples)
     - `doc/scene-file.md` (`show.toml` schema and validated examples)
     - `doc/guests.md` (room keys, invite links, mix-minus return feeds)
     - `doc/egress-and-recording.md` (MoQ relay, RTMP/RTMPS/WHIP, AAC support, fMP4 recording)
     - `doc/deployment.md` (running locally vs GPU server/container, hardware encoders, Nix dev shell)
2. **Add doc-TOML validation test (`rs/moq-scene`)**:
   - Scan `README.md` and `doc/**/*.md` for fenced ```` ```toml ```` scene
     examples (skipping non-scene snippets marked e.g. `toml,ignore`), parse
     each with `Collection::from_toml`, and assert `Collection::validate()`
     passes.
3. **Verify**:
   - `just ci` passes and intentionally breaking a documented TOML example
     fails `just test-rust`.

## Required

- [Expose authenticated HTTP and WebSocket JSON control API](/quest/m0/mixer/http-ws-control-api.md) - finalizes CLI flags and HTTP/WS API routes to document
- [Simplify moq-scene Collection model for single-canvas per-source mixing](/quest/m0/scene/simplify-collection-model.md) - finalizes the `show.toml` schema validated by doc tests
- [Wire MoQ guest rooms and per-guest mix-minus return feeds](/quest/m0/mixer/guests-and-mix-minus.md) - supplies working invites and return feeds for the guest guide
- [Wire moq-egress (RTMP/WHIP with AAC) and single-program fMP4 recording](/quest/m0/mixer/egress-and-recording.md) - supplies the output and recording workflows
- [Build Web Producer Studio UI](/quest/m0/web/producer-studio-ui.md) - supplies the producer workflow for the quick start

## Related

- [Slim CI to headless Linux/JS and finish MoQ Studio rebrand](/quest/m0/retire-desktop/slim-ci-and-rebrand.md) - completes the `MoQ Studio` / `dev.moq.studio` naming pass
