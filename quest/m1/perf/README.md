# Headless GPU compositor & export performance (m1)

## Goal

`moq-scene` and headless `moq-studio` scale to 10+ concurrent MoQ video
sources at 60–120 fps with a single work-carrying tick `queue.submit()` and
zero redundant full-frame intermediate GPU copies, while keeping `moq-scene`
strictly UI-free.

Non-goals: arbitrary CI performance gates, or desktop UI / virtual camera
paths retired in [m0](/quest/m0/README.md).
