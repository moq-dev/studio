# [S] Listen warns on speakers

## Goal

**Listen**, under the Layers column's Stream meter, warns there before it
plays when the output it plays on is not headphones and a layer on program
plays a microphone: the one feedback loop the studio cannot prevent. Where
the system cannot tell what an output is, it says nothing.

## Plan

Split from the MIX page. Listen now sits at the Layers column's foot
(`Panels::stream_meter` in `rs/moq-studio/src/ui/audio.rs`), its output
picked from a right click on it or in a sound layer's inspector, and cannot
tell headphones from speakers yet.

- `mix::Speaker` carries the output's kind from
  `moq_audio::playback::Device`, and the system default's kind is the
  default device's.
- The warning is amber, as everything that needs attention but is not an
  error, and does not block Listen: a speaker in another room is fine.
- A headset counts as headphones.

## Required

- [moq-audio's output kind is pinned](/quest/m0/pin-output-kind.md) - whether an output is headphones, where the system can tell
