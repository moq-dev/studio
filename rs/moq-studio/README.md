# `moq-studio`

Headless GPU live mixer binary for MoQ Studio. One process runs one show: it
owns the `Engine` actor on a shared `moq_mux::Clock`, composites scenes via
[`moq-scene`](../moq-scene), publishes over MoQ, fans out RTMP/RTMPS/WHIP via
[`moq-egress`](../moq-egress), writes local fMP4 recordings, manages browser
guest rooms with mix-minus return feeds, and serves the authenticated HTTP and
WebSocket control API (plus optional static web assets).

## Usage

```sh
cargo run --locked -p moq-studio -- --help
cargo run --locked -p moq-studio -- --scene show.toml --web-dir js/studio/dist
```

## Features

| Feature | Default | Purpose |
| --- | --- | --- |
| `nvidia` | Yes | NVIDIA NVENC/NVDEC hardware codecs (Linux) |
| `vaapi` | No | Intel/AMD VA-API hardware codecs (Linux, loads `libva` at runtime) |
| `vulkan-video` | No | AMD Vulkan Video hardware encoding (Linux) |
| `openh264` | No | Vendored software H.264 encoder |

## Guides

- [Control API](../../doc/api.md)
- [Guests and mix-minus](../../doc/guests.md)
- [Egress and recording](../../doc/egress-and-recording.md)
- [Deployment](../../doc/deployment.md)
