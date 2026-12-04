# [S] The control journey adds its media without a web page field

## Goal

`moq-studio`'s `control::an_agent_builds_a_show` (`rs/moq-studio/tests/control.rs`)
passes in Nightly's Software render job again, on a build without the `cef`
feature, like the Flatpak's.

## Plan

Failing since the 2026-11-26 scheduled run, deterministically (5 of 5), and
stops `just render-sw` before the job reaches `just shots`. Latest:
[run 46497919536](https://github.com/moq-dev/studio/actions/runs/46497919536)
(job Software render):

```
thread 'an_agent_builds_a_show' panicked at rs/moq-studio/tests/control.rs:88:9:
ctl ["click", "Web page URL"]: Error: named "Web page URL" is disabled
```

`just render-sw` runs `binary(control)` without `cef`.
[moq-dev/studio#262](https://github.com/moq-dev/studio/pull/262) made two
changes together. It disabled Add's "Web page URL" row whenever
`moq_scene::browser::MISSING` is set (`rs/moq-studio/src/ui/add.rs`). It also
rewrote the journey to type the media path into that field, only to copy it
to the clipboard and paste it over the canvas. The test is `#[ignore]`d,
so `just ci` never ran it before that PR merged.

Disabling the row is intended: it keeps a build that cannot render pages
from adding a layer that only fails. Fix the test, not the row.

Recommended (agent): get the path onto the clipboard through a text field
that every build enables, so the journey keeps covering the studio the
Flatpak ships, which has no `cef`. Moving `binary(control)` into
`render-sw`'s `--features cef` run would also pass, but then no test drives
a no-CEF studio. Prefer adding a step to the journey over adding a `ctl`
command just for the test.

Verify with `just render-sw` locally. The control step is the
`binary(control)` line.
