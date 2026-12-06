# [S] The composition broadcast carries MSF beside hang

## Goal

The composition broadcast publishes its catalog through moq-mux's catalog
producer, so it carries MSF beside hang, each update still stamped with the
frame it applies at.

## Plan

[moq-dev/studio#146](https://github.com/moq-dev/studio/pull/146) publishes the
composition through a hang-only `moq_json::snapshot::Producer`. Studio's pin
includes [moq-dev/moq#9281](https://github.com/moq-dev/moq/pull/9281), so the
composition can use `moq_mux::catalog::Producer` with the program frame's
timestamp.

## Waiting

- moq-dev/moq: [MSF rendition references can drop the program's tracks](https://github.com/moq-dev/moq/issues/10841)
  when the program path and the composition path both end in the segment
  `composition`. After Studio pins the fix, enable
  `publishes_msf_when_the_program_matches_the_catalog_path_suffix` and delete
  this quest when it passes.
