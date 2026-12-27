# m1: after headless MoQ Studio ships

## Goal

High-density GPU compositing and export performance work held until headless
`m0` ships and runs real multi-guest shows end-to-end.

## Plan

`m1` holds the remaining GPU export pipeline optimization in `moq-studio`.
Direct planar compositing in `moq-scene` is complete.
Desktop-only `m1` work (Apple signing renewal, macOS virtual camera bring-up,
and zero-copy virtual camera sinks) was retired on 2026-12-27 with the
headless mixer pivot.
