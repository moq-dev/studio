# [XS] RISK.md names studio's release pull requests

## Goal

`RISK.md` exists with a `## Releases` section that names studio's release
pull requests. Kixel Quest's merge queue then builds each one alone and
runs [`release-checks.yml`](/quest/m0/release-checks.md) on that candidate
before it lands.

## Plan

Decided 2026-12-01 (maintainer, the cross-repo release model in
[kixel-ai/quest#1154](https://github.com/kixel-ai/quest/pull/1154)): ✅ a
release pull request is one whose source or target matches `RISK.md`'s
`## Releases`: a release-plz pull request into `main`, a `main -> release`
promotion, or a backport into `release`. Add the section if it is missing.

Studio has no `RISK.md`, no release-plz, and no `release` branch. Today it
cuts releases directly from `main` (`release.yml`). The section therefore
names the `release` target, covering promotions and backports once studio
lands through a `release` queue. It names no release-plz source. Today's
`## Releases` grammar lists source-branch patterns only
(`packages/web/src/release.ts` in kixel-ai/quest). The target selector
lands with the upstream quest below, so wait for it rather than write an
entry the parser cannot read. Add only `## Releases`. `quest review` also
reads `RISK.md` to set risk tiers, but writing studio's risk sections is
separate work.

## Waiting

- kixel-ai/quest: `quest/m0/ci/release-candidate-checks.md` lands with the
  `## Releases` target selector. Check: it is deleted on kixel-ai/quest's
  `main`.

## Required

- [Every studio release runs its release checks first](/quest/m0/release-checks.md) - the `release-checks.yml` the merge queue runs on each release pull request
