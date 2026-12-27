# [S] AAC for destinations

## Goal

A destination can take AAC: the creator, or a preset, picks it for a
destination whose ingest requires it, and the studio encodes it with the
platform's encoder on macOS and Windows. Destinations that share a program format and encode settings still share one
encoder. On Linux,
choosing AAC fails loudly when no encoder is available.

## Plan

Decided 2026-11-09 (maintainer, /quest-audit): ✅ split from
the RTMP and WHIP destinations (rejected: leaving them blocked on AAC), which
landed with Opus first: `rs/moq-egress` remuxes the program to each server, and
`rs/moq-studio/src/sharing.rs` holds how each takes it, which AAC joins.

Decided 2026-10-22 with the maintainer, carried from there:

- **AAC for RTMP ingests,** which commonly require H.264 and AAC. Opus stays
  the default.
- **AAC encoders:** platform encoders only, from the AudioToolbox and Media
  Foundation quests. moq-audio has no software AAC tier, and none is
  planned. On Linux, choosing AAC for a destination fails loudly when no
  encoder is available. It never silently falls back to another codec.
