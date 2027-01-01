# Upstream moq 0.24 media quality pins

## Goal

Adopt upstream `moq-dev/moq` `0.24` media-quality primitives in `moq-scene` once
they land on `moq`'s `main`: HDR (PQ/HLG) + BT.2020 tone-mapping in
`moq-video` and MP4 `mp4::Track::rotation` (regular and fragmented) in `moq-mux`.

Non-goals: re-implementing HDR color conversion or MP4 box parsing locally in
`studio`, or blocking headless `m0` on `moq` `0.24` releases.
