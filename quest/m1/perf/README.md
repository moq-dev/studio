# Headless GPU compositor & export performance (m1)

## Goal

`moq-scene` and headless `moq-studio` scale to 10+ concurrent MoQ video
sources at 60–120 fps with a single work-carrying tick `queue.submit()`, lazy
source pulls (never decoding hidden/inactive sources), zero redundant
full-frame intermediate GPU copies, non-blocking GPU-completion + submit-count
live health telemetry, and measured sub-200 ms glass-to-glass producer and
guest feedback, while keeping `moq-scene` strictly UI-free.

Non-goals: arbitrary CI performance gates, or desktop UI / virtual camera
paths retired in [m0](/quest/m0/README.md).

## Plan

### Mixer baseline

The pre-refactor baseline for
[single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md),
measured 2027-01-01 at `977aa9f1` with the [mixer
benchmark](/rs/moq-studio/README.md#mixer-performance-benchmark). Times are
milliseconds: the median of six trials of 300 ticks, then the range across
trials.

| Sources | `cpu_submit_ns` p50 | p95 | max | `gpu_complete_ns` p50 | p95 | max |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 0.49 (0.40–0.60) | 0.57 (0.53–0.76) | 0.89 (0.74–2.49) | 1.60 (1.32–1.77) | 2.10 (1.85–2.17) | 2.69 (2.27–5.39) |
| 4 | 0.83 (0.79–1.02) | 0.93 (0.89–1.30) | 1.80 (1.14–3.31) | 2.23 (2.06–2.39) | 2.85 (2.53–3.18) | 3.72 (2.93–5.26) |
| 12 | 1.75 (1.67–2.02) | 2.04 (1.84–3.49) | 4.91 (2.69–9.57) | 3.97 (3.73–4.42) | 4.76 (4.44–7.34) | 7.49 (5.36–11.62) |

Every trial and case recorded 5 `gpu_copies` and 7 submits a tick (2 scene, 2
studio, 2 exporter, 1 readback). Median `encoder_load` was 81, 78.5 and 74 frames
per second at 1, 4 and 12 sources.

- **Judge by p50.** A change inside a range above is inconclusive.
  `max` doubled between trials, so it cannot show a regression here. Other work
  lands in between, so alternate trials of the change and its parent commit
  rather than crediting it with the whole difference from this table.
- **Tags:** `AMD Radeon RX 9070 (RADV GFX1201)`, Vulkan, `DiscreteGpu`, radv Mesa
  26.3.1, full and half-size encoder `vulkan` on route `Gpu`,
  `method=sync-wait`.
- **Host:** `desktop`, Core Ultra 7 270K Plus, Linux 7.0.0-48, `powersave`
  governor. The GPU also drives the desktop session, and its clocks were neither
  fixed nor recorded under load.
- **Load:** a shared host. Trials count only if the 1-minute load was under 12 of
  24 cores and CPU stall (PSI `some avg10`) under 5% both before and after; these
  had a load of 6.0–11.4 and at most 4.4% stall.
- **Cores:** pinned to the performance cores. Unpinned, threads also land on
  efficiency cores, and in an earlier run CPU p50 varied up to 2x between quiet
  trials.

```sh
taskset -c 0-7 cargo bench --locked -p moq-studio --no-default-features --features moq-studio/mixer-bench,moq-studio/vulkan-video --bench mixer
```
