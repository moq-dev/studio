# [M] Pure headless moq-scene compositor

## Goal

`rs/moq-scene` is a lean, pure-headless GPU scene graph and wgpu compositor
with zero OS capture backends, zero CEF browser plumbing, zero per-source track
publishing, zero dual-format canvas duplication, and zero multi-bus
`AudioScene` DAG indirection.

Non-goals: direct planar compositing or batched GPU export (owned by
[m1](/quest/m1/perf/README.md)), or upstream `moq-dev/moq` media/decoder work.

## Plan

Strip retired desktop and overbuilt subsystems out of `rs/moq-scene` first so
the headless mixer daemon builds on a small, clean, rock-solid core.
