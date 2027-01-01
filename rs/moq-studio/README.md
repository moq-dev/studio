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
nix run .#swole -- bench -- --no-default-features --features moq-studio/mixer-bench,moq-studio/openh264 --bench mixer --locked
```

Each tick times two spans from the same start, and neither includes encoding or
mapping the readback:

- `cpu_submit_ns` ends when the tick's last `queue.submit()` returns. It is the
  CPU time to record and submit.
- `gpu_complete_ns` ends when the queue then goes idle. It includes
  `cpu_submit_ns`, so the difference between them is the wait left for the GPU.

Swole reports the median of both, full-frame GPU copies (`gpu_copies`), total
`queue.submit()` calls (`queue_submits`) and encoded frames per second
(`encoder_load`). For p50, p95 and max (and p99 from 100 samples up), separate
scene, studio, exporter and readback submit counts, and the run's tags, run each
case once through Cargo. Swole captures this output during timing runs.

```sh
cargo bench --locked -p moq-studio --no-default-features --features moq-studio/mixer-bench,moq-studio/openh264 --bench mixer
```

Each case discards 15 warm-up ticks, one lap of the snapshot ring, then measures
300 on a GPU or 30 on a CPU adapter such as Lavapipe. Its line is tagged with the
adapter, backend, device type, driver, the full and half-size encoders and their
export routes, and how completion was measured (`method=sync-wait`, a blocking
wait for the queue). Only compare runs whose tags match.

Studio prefers a discrete GPU, then an integrated GPU, and tries CPU adapters
last. The encoder decides the export route on Linux. To measure a hardware one,
replace `moq-studio/openh264`. Hardware encoders are preferred, so
`--no-default-features` keeps `nvidia` from being picked over the one you name:

| Feature | Encoder | Route |
| --- | --- | --- |
| `moq-studio/nvidia` (default) | NVENC | `Gpu` |
| `moq-studio/vulkan-video` | Vulkan Video on AMD | `Gpu` |
| `moq-studio/vaapi` | VA-API on Intel or AMD | `Readback` |
| `moq-studio/openh264` | OpenH264 on the CPU | `Readback` |

To force CI's software Vulkan path, prefix either OpenH264 command with
`VK_DRIVER_FILES="$MESA_LVP_ICD" LP_NUM_THREADS=2`. Compare the same case before
and after a render-pipeline change. Lavapipe renders on the CPU, so never compare
its times with a hardware GPU's. The
[hardware baseline](../../quest/m1/perf/README.md#mixer-baseline) records the
RX 9070.
