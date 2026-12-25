# Harden Studio pipeline safety, teardown, and failure recovery

## Goal

Eliminate the verified teardown leaks, blocking compositor sends, partial-init
`Engine::lift` leaks, failover bandwidth blindness, sleep-jump audio
allocations, FFI safety bugs, and guest join-page blind spots uncovered in the
API misuse-proofing and failure-mode resilience audit, while adding bounded
local pipeline diagnostics for diagnosing live studio glitches quickly.

Non-goals: duplicating work slated for deletion in
[Prune Studio to a lean m0](/quest/m0/prune/README.md) (such as Blitz
overlays, CPU `Matte`, Phone Remote, published scenes, `--watch`, `.echo`
viewer telemetry, Replay/`Past`, or per-source H.264/Opus publishing),
duplicating test-teardown work in
[Deduplicate shutdown and enforce Engine::release() in all tests](/quest/m0/dev-quality/raii-engine-teardown.md),
duplicating `Engine::state` actor decoupling in
[Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md),
sealing `Collection` fields that Studio only edits through `Draft`/`from_toml`,
or adding speculative runtime fallback machinery or default window chrome.
