# Eliminate silent A/V drift, color fidelity bugs, and pacing glitches

## Goal

Eliminate the silent media-quality and timing degradations uncovered in the
media-quality audit where Studio stays up with no crashes or error banners
while viewers see A/V lip-sync drift, color/gamut shifts, washed-out HDR,
darkened downscales, crop-edge seams, virtual-camera judder, or unreported
audio underruns over multi-hour live streams.

Non-goals: duplicating work slated for deletion in
[Prune Studio to a lean m0](/quest/m0/prune/README.md) (such as per-source
H.264/Opus tracks, viewer-side composition, `--watch`, Replay, Blitz HTML
overlays, CPU `Matte` background removal, Capture Gone Dark, or Keep out of
the way), duplicating repaint/browser/export batching work in
[Studio runtime performance](/quest/m0/perf/README.md) and
[m1 runtime performance](/quest/m1/perf/README.md), duplicating monolithic
audio-bus skip bounds in
[Bound audio bus advance per tick and skip cleanly across host sleep jumps](/quest/m0/resilience/bounded-audio-clock-advance.md),
or adding persistent default window chrome.
