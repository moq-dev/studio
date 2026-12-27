# Web Producer & Guest Studio UI

## Goal

One lean TypeScript + `@moq/signals` + Vite web application (`js/studio`,
evolving `js/join`) serves both **producers** (`/`) and **remote guests**
(`/join`), giving creators and teams a fast, zero-install live production
console over the mixer's HTTP/WS control API and MoQ media tracks.

Non-goals: heavy frontend frameworks (React/Solid), offline WASM video
compositing, or native OS device-permission/capture plumbing outside standard
browser `getUserMedia` / `getDisplayMedia` + `@moq/room`.

## Plan

Preserve and harden the working guest join page first, then build the
producer console around the mixer's HTTP/WS API and `@moq/watch` / `@moq/room`.
