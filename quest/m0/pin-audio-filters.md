# [XS] moq-audio's filter chain is pinned

## Goal

The `moq` submodule includes moq-audio's per-source built-in filter chain
(noise suppression, noise gate, compressor, limiter, and ducking), from
[moq-audio filter chain](https://github.com/moq-dev/moq/blob/main/quest/m3/audio-filters.md).

## Plan

Once the wait clears, advance it with `just upgrade-moq` in its own PR,
fixing whatever the new API breaks here.

## Waiting

- moq-dev/moq: `moq-audio`'s built-in per-source filter chain (noise
  suppression, noise gate, compressor, limiter, and ducking) is on moq's
  `main`, independent of whether upstream still tracks VST3/CLAP plugin
  hosting separately. Check: `moq/rs/moq-audio` exports the built-in filter
  chain API on `main`.
