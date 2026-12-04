# [M] The mods shots test finishes well inside the CI timeout

## Goal

`shots::a_mod_switched_off_turns_its_feature_off` (`rs/moq-studio/src/shots.rs`)
passes in Nightly's `just shots` step under the `ci` nextest profile (SLOW
at 60 s, killed at 120 s), and the test still checks all nine shows. It
finishes in under 60 s when pinned to four cores, as measured below. The timeout is not raised.

## Plan

It timed out in every scheduled run that reached `just shots` after it
landed: 2026-11-23, 11-24, and 11-25, at 120 s each. Latest:
[run 45666144456](https://github.com/moq-dev/studio/actions/runs/45666144456)
(job Software render, step Shots):

```
SLOW [> 60.000s] moq-studio::bin/moq-studio shots::a_mod_switched_off_turns_its_feature_off
TIMEOUT [ 120.042s] (17/98) moq-studio::bin/moq-studio shots::a_mod_switched_off_turns_its_feature_off
Summary [ 155.566s] 20/98 tests run: 19 passed, 1 timed out, 306 skipped
```

Since 2026-11-26
[the control journey](/quest/m0/nightly-green/control-web-field.md) has
failed first, so this step has not run. Nothing since has touched the test.
Culprit: [moq-dev/studio#235](https://github.com/moq-dev/studio/pull/235),
which added it. [moq-dev/studio#237](https://github.com/moq-dev/studio/pull/237)
then edited it.

The test starts a fresh engine and window for each of nine shows, one after
another, on lavapipe. In the same runs, other shots tests with one engine took
10 to 40 s on the 4-vCPU `ubuntu-24.04` runner. So it is most likely
slow, not hung, but measure before deciding. `just shots` cannot run it
alone, because it fails on a test that writes no PNG. Instead, set
`VK_DRIVER_FILES` to lavapipe's ICD as the `shots` recipe does. Take the
before time without nextest's timeout, which would kill a run past 120 s
and record no time:
`quest gate taskset -c 0-3 cargo test --locked -p moq-studio --features openh264 --bin moq-studio -- --ignored --exact shots::a_mod_switched_off_turns_its_feature_off`
(its `test result` line prints the elapsed time). Validate the fix under the
unchanged `ci` profile:
`NEXTEST_PROFILE=ci quest gate taskset -c 0-3 cargo nextest run --locked -p moq-studio --features openh264 --run-ignored only -E 'test(=shots::a_mod_switched_off_turns_its_feature_off)'`.
If one show stalls, fix that stall.
If it is only slow, cut the per-show cost or split it, for example into one
test per mod, which nextest can run side by side. Then measure again the
same way, and record the before and after times in the PR.

`.config/nextest.toml` says to make a slow test fast rather than raise the
timeout. Follow it.
