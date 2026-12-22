# [S] Studio lands through Kixel Quest's queue

## Goal

`main` lands through Kixel Quest's own queue. A reviewed pick that is only
behind `main` is built squashed onto the current `main` and landed, so no PR
merges `main` or reruns Check because another PR landed first. An admin can
still merge past the queue.

Only studio's side is in scope. Moving other moq-dev repositories is not.

## Plan

Decided 2026-11-25 (maintainer, `/quest-run`):

- ✅ Kixel Quest's own queue (rejected: GitHub's merge queue, which this
  public repository could use today; accepting the churn).
- ✅ The goal above, with studio's side only (rejected: moving every moq-dev
  repository, which dotfiles' tree would own).
- m0 (agent's choice): every `/quest-run` here pays the cost, and m0 is where
  that work happens.

Decided 2026-12-14 (afk, /quest-afk): Use the moq-bot watcher on
`azure-x64`. The protected push calls the public runner workflow on main
and reports `Queue / Check`.

Done: `main` requires `quest land` and `Queue / Check`, the watcher runs, and
[each candidate so far](https://github.com/moq-dev/studio/actions/workflows/queue.yml)
passed. Pull requests run no CI, and the redundant pre-push hook is gone.

1. Confirm two reviewed picks behind main land in one candidate, main reaches
   the tested SHA and a failing candidate is dropped with the check named.
   Confirm ordinary merges are refused.
