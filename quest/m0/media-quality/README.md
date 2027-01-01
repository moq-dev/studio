# Eliminate silent A/V drift and sideways rotation bugs in m0

## Goal

Eliminate silent media-quality and timing degradations in `moq-scene` that can
ship immediately without waiting on upstream `moq` `0.24` releases: uneven
track interleaving audio starvation (`MKV`/`TS`/`FLV`) and sideways rotated
broadcasts and streaming clips (`catalog.video.rotation`).

Non-goals: upstream `moq` `0.24` waits for HDR tone-mapping and MP4
`mp4::Track::rotation` (moved to [m1/media-quality](/quest/m1/media-quality/README.md)
so `m0` can close cleanly), or `m1` GPU compositing/export batching (owned by
[m1/perf](/quest/m1/perf/README.md)).
