# [XS] moq-audio's filter chain is pinned

## Goal

The `moq` submodule includes moq-audio's per-source built-in filter chain
(noise suppression, noise gate, compressor, limiter, and ducking), from
[moq-audio filter chain](https://github.com/moq-dev/moq/blob/main/quest/m3/audio-filters.md).

## Plan

Once the wait clears, advance it with `just upgrade-moq` in its own PR,
fixing whatever the new API breaks here.

## Waiting

- moq-dev/moq: the upstream quest above lands. Check: that quest's PR has
  merged on moq's `main`, deleting its file, and moq-audio's filter chain is
  there. A quest file that moved, or went away without its work landing, does
  not count.
