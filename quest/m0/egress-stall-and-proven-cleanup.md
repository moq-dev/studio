# [S] Refresh moq-egress stall monitor on catalog updates and stop retaining plaintext secrets

## Goal

Fix the two verified production gaps in `rs/moq-egress` uncovered during the
`#597` / `#604` audit: stall detection breaking silently after mid-session
catalog/track changes, and `Egress::proven` retaining deleted/rotated plaintext
credentials indefinitely in memory. Also add coverage for the real origin
background cache-sweep task without weakening `stall.rs`'s deterministic heap
test.

Non-goals: adding new egress protocols, changing retry backoff formulas, or
editing `moq/`.

## Plan

Decisions settled 2026-12-29 (24-hour PR audit `/quest-plan`):

1. **Refresh stall-detection `media` monitor on `Update::Catalog` (`rs/moq-egress/src/destination.rs`)**:
   - In `session()` (`rs/moq-egress/src/destination.rs:378-425`), re-resolve `media(&self.origin,
     &view.catalog.snapshot())` whenever `Update::Catalog(catalog)` (`destination.rs:412`) updates the
     destination's filtered view (and advance its baseline once so a brand-new
     track is tracked accurately).
   - Prefer tracking the rendition selected by the destination's filtered
     catalog (falling back to audio if no enabled video rendition exists) so
     canvas resize, track replacement, or top-rung disable under congestion
     never leaves `media` pinned to a retired track.
2. **Stop retaining plaintext secret `Endpoint`s indefinitely in `Egress::proven` (`rs/moq-egress/src/egress.rs`, `destination.rs`)**:
   - Replace `HashSet<Endpoint>` (`rs/moq-egress/src/egress.rs:30`, which holds plaintext RTMP
     stream keys and full WHIP URLs for the lifetime of `moq-studio`'s
     long-lived `Egress`) with a bounded set keyed by a per-`Egress` keyed hash
     (e.g., randomly keyed `SipHash`/BLAKE/SHA-256 digest of the canonical
     endpoint) and cap its size (e.g., LRU/FIFO cap) so deleted or rotated
     destination secrets are never retained in plaintext or unbounded memory.
3. **Cover catalog refresh, secret redaction/bounding, and real origin cache eviction (`rs/moq-egress/tests/`)**:
   - Keep `stall.rs`'s synchronous `pool.poll(now, &kio::Waiter::noop())`
     (`rs/moq-egress/tests/stall.rs:100`) so `#597`'s deterministic heap peak
     assertion cannot regress into a scheduler flake, and add a separate
     focused test exercising `moq_tokio::origin::spawn_config`'s real
     background sweep task on `kio::clock::Manual`.
   - Add tests verifying stall detection still triggers after a mid-session
     video track replacement / catalog update, and that `proven` retains no
     plaintext secret strings and stays bounded across many rotated endpoints.

Validation: `just ci` passes, including `cargo nextest run --locked -p moq-egress --test stall --stress-count 10` and `just render-sw` destination tests.
