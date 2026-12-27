# [L] Complete Linux GPU virtual camera delivery

## Goal

Linux PipeWire virtual-camera delivery uses exportable Vulkan images through
`SPA_DATA_DmaBuf`, with explicit producer and consumer synchronization, and its
MemFd fallback copies directly from pooled mapped staging storage. Program-tick
camera blits share the tick submission without holding the UI mutex.

## Plan

The macOS GPU handoff, reusable CPU fallback storage, camera status lifetime,
and v4l2loopback ring buffer landed in the first slice of this work. This
remainder stays parked until the upstream media seams and the staged submission
path are available.

## Waiting

- moq-dev/moq: add the reusable mapped-readback destination and the Vulkan
  export and completion seams needed by the PipeWire producer, then verify the
  pinned gitlink is bumped here.
- Maintainer: record the deferral of this Linux remainder before
  landing the first slice.
  - Keep this quest open (Recommended) - the repository continues tracking the
    unimplemented Linux zero-copy and single-submit requirements.
  - Re-scope the quest - close the remainder only after a separate approved
    scope decision.

## Related

- [Virtual camera](/quest/m0/vcam/README.md) - shared camera design
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - removes the state mutex around camera offering
