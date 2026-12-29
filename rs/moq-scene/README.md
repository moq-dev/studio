# `moq-scene`

UI-free scene graph, live source runtime, and `wgpu` GPU compositor used by
[`moq-studio`](../moq-studio). Kept free of windowing or UI dependencies so
headless compositors, tests, and future wasm targets can reuse it.

## Key types

- `Collection` — version 1 credential-free TOML scene graph (`Canvas`,
  `Transition`, `Source`, `Audio`, `Scene`, `Item`, top layer), with
  validated canvas, leaf values, broadcast paths, and bounded transitions
- `Draft`, `Edit`, `History` — reversible edits and undo/redo history
- `source::Sources` — runs `image`, `media`, `color`, `broadcast`, `text`, and
  nested `scene` sources and mixes program audio
- `Compositor` & `Scaler` — renders program, off-air stage, transitions,
  filters, and thumbnails on a caller-supplied `wgpu::Device`

## Testing

```sh
cargo nextest run --locked -p moq-scene
just render-sw  # runs ignored GPU compositor and scaler tests on software Vulkan
```

`tests/docs.rs` parses and validates every fenced `toml` scene example in
[README.md](../../README.md) and [`doc/`](../../doc/scene-file.md).

See [Scene file](../../doc/scene-file.md) for the TOML schema.
