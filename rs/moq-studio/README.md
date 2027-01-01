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

## Mixer performance benchmark

From the repository root in `nix develop`, run the production compositor and
export workload for 1, 4, and 12 planar video sources. The flake provides the
pinned Swole CLI on demand.

```sh
nix run .#swole -- bench -- --features moq-studio/mixer-bench,moq-studio/openh264 --bench mixer --locked
```

Swole reports median CPU submission time (`frame_time_ns`), full-frame GPU
copies (`gpu_copies`), total `queue.submit()` calls (`queue_submits`) and
encoded frames per second (`encoder_load`). For p50, p95 and p99 in nanoseconds
and separate scene, studio, exporter and readback submit counts, run each case
once through Cargo. Swole captures this output during timing runs.

```sh
cargo bench --locked -p moq-studio --features moq-studio/mixer-bench,moq-studio/openh264 --bench mixer
```

Studio prefers a discrete GPU, then an integrated GPU, and tries CPU adapters
last. For Linux hardware encoding, replace `moq-studio/openh264` with
`moq-studio/nvidia` (NVENC, enabled by default), `moq-studio/vaapi` (Intel or
AMD), or `moq-studio/vulkan-video` (AMD).

To force CI's software Vulkan path, prefix either OpenH264 command with
`VK_DRIVER_FILES="$MESA_LVP_ICD" LP_NUM_THREADS=2`. Compare the same case before
and after a render-pipeline change. Record hardware GPU measurements separately
from Lavapipe measurements.
