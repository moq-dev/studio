# Simplify Studio architecture, state machines, and configuration

## Goal

Remove two high-leverage structural leftovers exposed by Studio's `m0` feature
pruning without dropping user-facing capabilities or breaking `show.toml`:

1. **Stream settings indirection**: collapse the dual hand-indexed
   `Form`/`GuestForm`/`Edits<N>` state machines (orphaned once multi-studio
   merge is removed) and mirrored `Overridden` booleans into one `StreamEditor`
   and `Layered<T>` config ahead of RTMP/WHIP destinations.
2. **Dead Studio Mode preview split**: replace `Compositor`'s leftover
   Preview/Program split (`preview_scene`, `set_previewing`, `preview_off_air`,
   and save/mutate/rollback workarounds in `take`/`panic`) with explicit
   `off_air: Option<SceneId>` and direct `cut`/`transition`.

Non-goals:

- Deleting cut features and overbuilt subsystems already scheduled under
  [Prune Studio to a lean m0](/quest/m0/prune/README.md).
- Dropping documented user-facing capabilities or breaking `show.toml` (such as
  removing per-source `[video.<source>]` looks or moving `Scene::safe`).
- Refactoring `Engine::state` into an actor + `ArcSwap<UiSnapshot>` +
  `OutputRing` (owned by
  [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md)).
- Eliminating per-source Tokio runtimes and full-file media pinning or
  frame-rate UI repaints (owned by
  [Studio runtime performance (m0)](/quest/m0/perf/README.md)).
- Runtime `SceneId` / `Item::id` selection, `TransientUi` generation resets,
  `kit` input guardrails, or test teardown deduplication (owned by
  [Eliminate recurring Studio development friction](/quest/m0/dev-quality/README.md)).
- Pipeline crash/shutdown leak fixes (owned by
  [Harden Studio pipeline safety, teardown, and failure recovery](/quest/m0/resilience/README.md)),
  CLI help/flag contradiction fixes (owned by
  [Fix CLI flag contradictions, upfront validation, and help clarity](/quest/m0/onboarding/cli-flags-and-help-cleanup.md)),
  replacing `global-hotkey` (owned by
  [Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md)),
  or rewriting `Monitor` / audio routing (owned by
  [Audio is layers](/quest/m0/ux/audio-layers.md)).
- Low-ROI or cosmetic internal typestate refactors on single-threaded or
  already-hardened structs (`Controls`, `Line`/`Encoder`, `Feed`/`Driver`,
  `Window`/`Task`, `Hotkeys`) whose churn outweighs their payback.

## Plan

Every child quest in this directory is sequenced cleanly after the in-flight
`prune/`, `dev-quality/`, and `onboarding/` cuts that touch the same modules,
so each simplification lands directly on the lean post-prune codebase without
churning code slated for deletion.

Keep `rs/moq-scene` strictly UI-free (no `egui` types) across all scene-crate
simplifications, and keep `moq/` untouched (upstream work stays in
`moq-dev/moq`).
