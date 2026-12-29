# [XS] Cut CI, build, and test resource waste to unlock higher agent concurrency

## Goal

Eliminate redundant Cargo compilations, oversized per-worktree artifacts,
oversubscribed test thread pools, slow real-clock test waits, and monolithic
Nix CI closures so multiple agents can run concurrently on shared hosts and
merge-queue throughput stays fast.

Non-goals: cross-repository worktree/submodule setup changes in T3 Code (such
as passing `--reference` for `.git/worktrees/<wt>/modules/moq`), upstream
`moq-dev/moq` crate dependency deduplication, or runtime GPU export
optimizations (owned by [m1/perf](/quest/m1/perf/README.md)).
