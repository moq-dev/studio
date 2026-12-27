# Eliminate silent A/V drift, rotation, and color fidelity bugs

## Goal

Eliminate silent media-quality and timing degradations in `moq-scene` where
the headless mixer stays up with no errors while viewers see late media audio,
sideways rotated clips/broadcasts, or washed-out HDR sources.

Non-goals: program clock unification (built directly into
[Build actor-owned headless Engine on moq_mux::Clock](/quest/m0/mixer/actor-engine-and-program-clock.md))
or `m1` GPU compositing/export batching (owned by
[m1](/quest/m1/perf/README.md)).
