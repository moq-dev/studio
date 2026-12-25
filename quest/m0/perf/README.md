# Studio runtime performance (m0)

## Goal

Low-conflict `moq-scene` and `moq-studio` runtime performance fixes land in
`m0`: zero-copy CEF browser texture rings without GPU stalls, fixed effects
raster pooling and single-channel shadows, event-driven UI repaints, and a
shared source runtime with streaming media files.

Non-goals: cross-repo `moq-video` API changes, engine/UI actor refactoring, or
touching features slated for deletion in
[Prune Studio to a lean m0](/quest/m0/prune/README.md); those live in
[Studio runtime performance (m1)](/quest/m1/perf/README.md).
