# [S] Audio filters

## Goal

Each microphone's and system audio source's built-in filter chain (noise
suppression, noise gate, compressor, limiter, and ducking) is configured from
the studio and saved with the scene collection. Ducking lowers one source
(music) when another (the microphone) is active.

Guest, broadcast, media, and browser sound stays unfiltered. Third-party VST3
and CLAP plugin hosting is out of scope.

## Plan

Changed 2026-11-02 (maintainer), when the studio moved out of moq: the chain
itself and its filters are moq-audio work in
[moq-audio filter chain](https://github.com/moq-dev/moq/blob/main/quest/m3/audio-filters.md),
in moq's m3.
This quest is the studio's side: the controls, the scene-file shape, and wiring
each source's chain into the program bus.

Decided 2026-12-10 (maintainer, /quest-plan): ✅ built-in filters only: noise
suppression, noise gate, compressor, limiter, and ducking (rejected: VST3 and
CLAP out-of-process plugin hosting, which adds major crash and IPC surface for
a niche need; dropping audio filters completely).

Its controls go in each sound's options popover (or audio layer inspector once
[Audio is layers](/quest/m0/ux/audio-layers.md) lands), as the
[mock-up](/quest/m0/ux/mock/overhaul-popovers.webp)'s **+ Filter** row:
the popover leaves that row out until a filter can be added.

Decided 2026-11-09 (maintainer, /quest-audit): ✅ the Goal covers
microphones and system audio only (rejected: widening moq's chain to bus
channels). moq's chain runs on the capture producer, so only captured sources
have one; sound that reaches the bus another way never passes through it.

## Required

- [moq-audio's filter chain is pinned](/quest/m0/pin-audio-filters.md) - the chain this configures
