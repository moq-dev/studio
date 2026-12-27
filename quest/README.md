# MoQ Studio questline

## Goal

Keep the repository's living work organized as visible, versioned quests,
grouped into milestones ordered by priority.

## Plan

MoQ Studio is a headless GPU live mixer (`rs/moq-studio`, built on UI-free
`rs/moq-scene` and `rs/moq-egress`) with a thin web producer and guest UI
(`js/studio`, evolving `js/join`). Native desktop capture stays in
`moq-dev/obs` and `moq-cli`.

The studio moved here from `moq-dev/moq` on 2026-11-02 and pivoted from a
native `egui` desktop app to the headless mixer + web studio on 2026-12-27
(see [m0](/quest/m0/README.md)).

Work that changes a `moq` crate is planned in
[moq's quest tree](https://github.com/moq-dev/moq/tree/main/quest) and lands
there first. A quest here that needs it waits on a pin quest, which
`just upgrade-moq` advances.
