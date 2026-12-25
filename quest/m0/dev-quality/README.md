# Eliminate recurring Studio development friction

## Goal

Close the structural quality, testing, ownership, identity, UI-guardrail, doc-drift,
and CI blind spots mined from Studio's git history and PR review threads so future
`m0` and `m1` work stops repeating the same classes of bugs, flakes, and review thrash.

Non-goals: duplicating feature pruning
([Prune Studio to a lean m0](/quest/m0/prune/README.md)), CI build-cache speedups
([Speed up Studio CI and releases 4x-8x](/quest/m0/ci-speed/README.md)), runtime
GPU/actor performance work
([Studio runtime performance (m0)](/quest/m0/perf/README.md),
[Studio runtime performance (m1)](/quest/m1/perf/README.md)), or upstream
`moq-dev/moq` changes.
