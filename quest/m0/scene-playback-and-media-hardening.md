# [S] Harden moq-scene media playback, broadcast stalls, and edit history invariants

## Goal

Fix verified infinite-loop, false-stall, cache-eviction, path-confinement, and
edit-merge bugs in `rs/moq-scene`'s media/broadcast playback and collection
edit layer (`source.rs`, `media.rs`, `edit.rs`), with targeted regression tests
for each defect.

Non-goals: GPU compositor caching, `Effects` raster pooling, or `Slot::clear()`
rendering behavior (handled in
[scene-compositor-and-effects-hardening](/quest/m0/scene-compositor-and-effects-hardening.md)),
broad new `klaw` models and `proptest` suites (sequenced into `m1` in
[scene-and-engine-klaw-proptest-proofs](/quest/m1/scene-and-engine-klaw-proptest-proofs.md)
per the settled `m0`/`m1` split), or video rotation / HDR tone-mapping (tracked
in `quest/m0/media-quality/`).

## Plan

Decided 2026-12-31 (`Orchestrator:` bug-hunt `/quest-plan`): keep `m0` focused
on verified playback, broadcast-stall, cache-eviction, and edit-merge bugs with
fast targeted regression tests, while placing new `klaw` models and broad
`proptest` suites in `m1` per `quest/m0/README.md`'s settled `m0`/`m1` split
(rejected: combining all `moq-scene` fixes into one `[L]` quest; bundling heavy
new `klaw` models into `m0`).

### Verified defects to fix

1. **Zero-duration looping spin loop & wall-clock drift (`rs/moq-scene/src/source.rs:1207-1246, 1387-1430`)**:
   - A 1-frame (or equal-PTS) looping video clip yields `end == begin`;
     `ahead(end, WRITE_LEAD)` returns immediately and `Driver::media` loops
     with `next = Some(begin)` forever at 100% CPU, spawning `Input::replay()`
     jobs nonstop and growing `shows.queue` unboundedly.
   - Additionally, if `replay()` or decode outruns a short clip's duration,
     passing an already-past `end` as `next = Some(end)` leaves looping
     permanently behind wall clock with all audio samples cut by
     `Writer::fill`.
   - For zero-duration clips (`end <= begin`), hold the decoded picture without
     loop-spinning (or fail closed for zero-duration loops), and clamp `next`
     against `kio::clock::now()` when a loop pass finishes in the past so audio
     and video resync cleanly.
2. **Stale `delivered` timestamp on broadcast reconnect and video-off (`rs/moq-scene/src/source.rs:777-788, 936-960, 1048-1052`)**:
   - `self.delivered` is never cleared when a broadcast goes offline
     (`Ok(None)`), ends/fails, reconnects (`Ok(Some(_))`), or switches to
     audio-only (`(None, None)` at line 1048). Returning guests immediately
     report false `Stall::Picture(offline_duration)`, and video->audio-only
     broadcasts report a permanent, ever-growing `Stall::Picture`.
   - Clear `self.delivered` on offline/end/reconnect and on video track
     removal so `Feed::stalled(now)` honors its contract.
3. **Local media cache idle expiry evicting unread groups (`rs/moq-scene/src/media.rs:129, 274-294`)**:
   - `Input::start()` sets `with_expiry(AHEAD + AUDIO_GROUP)` (`3s`) on an
     unbacked local broadcast pool, and `Stream::reclaim()` runs `pool.poll()`
     *before* `track.pin(*from..)`. Files with uneven track interleaving,
     late-starting tracks during `prime()`, or >3s VFR/keyframe gaps can have
     unread groups evicted (`StreamError::Evicted`).
   - Pin active group ranges before polling (or remove idle expiry on local
     unbacked media pools that already rely on explicit `reclaim()`).
4. **Supporting contract & hygiene fixes**:
   - `rs/moq-scene/src/media.rs:545`: tighten `media::container` MPEG-TS
     detection so short (<189-byte) files starting with `'G'` (`0x47`) are not
     misclassified as TS.
   - `rs/moq-scene/src/source.rs:239-269`: in `canonicalize_missing`, handle
     `..` components in dangling symlink targets safely: canonicalize the
     longest existing prefix first, and fold `..` *only* across non-existent
     trailing components (never folding `..` lexically across an existing or
     symlinked parent, which would exclude the wrong private path).
   - `rs/moq-scene/src/source.rs:576-592, 1178`: unroute a silent media
     source's `Strip` from `Sources.program` once `self.silent` is discovered.
   - `rs/moq-scene/src/edit.rs:191-210, 403-424, 469-477`: check `after == *b`
     in `Change::merge` for `Change::Item` (matching `Source`/`Audio`/
     `Transition`/`Canvas`), and unify `Draft::change` vs `Collection::apply`
     version bumping so `visual_version` never exceeds `version`.

### Verification

- Targeted regression tests for:
  - 1-frame / equal-PTS looping clip (bounded CPU/queue, no spin) and
    slow-replay loop resync against wall clock,
  - broadcast offline -> reconnect and video -> audio-only `Feed::stalled()`,
  - uneven-interleave local media playback without `StreamError::Evicted`,
  - `canonicalize_missing` with a dangling symlink containing `..` across an
    existing symlinked parent (`current/../secrets.toml` where `current` links
    to `private/v2` resolves to `private/secrets.toml`, not beside the link),
  - short ASCII `'G'` files rejected by `media::container`, silent media
    `Strip` cleanup, and non-adjacent `Change::Item` merge rejection.

Validation: `just ci` passes cleanly (including `render-sw` on Linux).

## Related

- [Harden moq-scene compositor caching, invalidation, and effects math](/quest/m0/scene-compositor-and-effects-hardening.md) - sibling `moq-scene` quest covering GPU compositor, `Effects`, `Slot::clear()`, and `Scaler`
- [Add klaw state-machine models and proptest suites for moq-scene and engine](/quest/m1/scene-and-engine-klaw-proptest-proofs.md) - `m1` exhaustive `klaw` and `proptest` verification for `Driver::media`, `Driver::broadcast`, `playout::Writer`, `Text`, and `edit`
