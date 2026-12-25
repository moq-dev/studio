# Studio runtime performance (m1)

## Goal

Studio's compositor, engine concurrency model, upstream `moq-video` GPU ingest
and export paths, and virtual cameras scale to 10x video sources at 120 fps
with a single tick `queue.submit()`, zero redundant full-frame GPU copies or
CPU readbacks, zero UI/compositor lock contention, and cross-frame dirty
caching, while keeping `moq-scene` strictly UI-free.

Non-goals: arbitrary CI performance gates, or revisiting features removed by
[Prune Studio to a lean m0](/quest/m0/prune/README.md).
