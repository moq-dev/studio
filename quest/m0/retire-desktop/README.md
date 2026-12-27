# Retire the native desktop app, installers, and desktop CI

## Goal

Remove the retired `egui` desktop UI, virtual camera crates, 3-OS desktop
installers, desktop-only CI workflows, and patched `wgpu` fork so `m0` builds
on a lean headless Rust + TypeScript workspace rebranded to **MoQ Studio**
(`dev.moq.studio`).

Non-goals: building the new headless actor engine, HTTP/WS API, or Web
Producer UI (owned by [Headless mixer daemon](/quest/m0/mixer/README.md) and
[Web Producer & Guest Studio UI](/quest/m0/web/README.md)), or slimming
`moq-scene` internals (owned by [Pure headless moq-scene](/quest/m0/scene/README.md)).

## Plan

Delete the retired desktop surface first so every subsequent `moq-scene`,
`moq-studio`, and `js/studio` quest builds against a fast, minimal workspace
with no desktop dependency graph or `zbus` advisories.
