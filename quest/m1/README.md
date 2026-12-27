# m1: after headless MoQ Studio ships

## Goal

High-density GPU compositing and export performance work held until headless
`m0` ships and runs real multi-guest shows end-to-end.

## Plan

`m1` holds the GPU rendering and export pipeline optimizations in `moq-scene`
and `moq-studio`: direct planar compositing and single-submit batched export.
Desktop-only `m1` work (Apple signing renewal, macOS virtual camera bring-up,
and zero-copy virtual camera sinks) was retired on 2026-12-27 with the
headless mixer pivot.
