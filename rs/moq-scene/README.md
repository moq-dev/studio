# `moq-scene`

UI-free scene graph, live source runtime, and `wgpu` GPU compositor used by
[`moq-studio`](../moq-studio). Kept free of windowing or UI dependencies so
headless compositors, tests, and future wasm targets can reuse it.

## Key types

- `Collection` — version 1 credential-free TOML scene graph (`Canvas`,
  `Transition`, `Source`, `Audio`, `Video`, `Scene`, `Item`, top layer)
- `Draft`, `Edit`, `History`, `Clip` — reversible edits, undo/redo history, and
  text clipboard serialization
- `source::Sources` — runs `image`, `media`, `color`, `broadcast`, `text`, and
  nested `scene` sources and mixes program audio
- `Compositor` & `Scaler` — renders program, off-air stage, transitions,
  filters, and thumbnails on a caller-supplied `wgpu::Device`
- `file` — sniffs PNG/JPEG stills and supported media containers by header bytes

## Testing

```sh
cargo nextest run --locked -p moq-scene
just render-sw  # runs ignored GPU compositor and scaler tests on software Vulkan
```

`tests/docs.rs` parses and validates every fenced `toml` scene example in
[README.md](../../README.md) and [`doc/`](../../doc/scene-file.md).

See [Scene file](../../doc/scene-file.md) for the TOML schema.
