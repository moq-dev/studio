# [XS] Build queue candidates with Quest's queue-run action

## Goal

Studio's queue build runs its candidate through Quest's released, commit-pinned
`queue-run` action instead of hand-written guard, checkout, and mbx steps, with
the moq pin check, runner admission, and the `Queue / Check` name unchanged.

## Plan

Settled 2026-12-25 from [#433](https://github.com/moq-dev/studio/issues/433):
adopt the shared action, so later guard fixes arrive as pin bumps.

In [`.github/workflows/queue-build.yml`](/.github/workflows/queue-build.yml):

1. Replace all five steps (case-sensitive ref guard, `actions/checkout`, moq pin
   check, `mbx setup --yes`, `nix develop --command just ci`) with one step
   using `kixel-ai/quest/.github/actions/queue-run@<40-char-sha> # vX.Y.Z`,
   pinned to the released tag's commit. Read that release's `action.yml` first:
   the inputs below come from the unmerged pull request. Confirm it runs
   `command` with `bash -e`, or a failed pin check would not stop the build.

   ```yaml
   with:
     submodules: "true"
     fetch-depth: "0"
     command: |
       base=$(git merge-base origin/main HEAD)
       before=$(git rev-parse "$base:moq")
       after=$(git rev-parse HEAD:moq)
       if [ "$before" != "$after" ]; then
         sh/check-moq-main.sh
       fi
       exec nix develop --command just ci
   ```

   - Keep the `moq` gitlink comparison inline, not in a checked-out script: a
     candidate cannot edit `main`'s workflow, and it adds no file.
     `sh/check-moq-pin.sh` already runs inside `just ci`.
   - `exec` lets a cancellation reach the build.
   - The action's defaults cover the `main` base and `mbx setup --yes`. Leave
     `check-picks` off: it is new behavior that needs `pull-requests: read`.
2. Add `!github.event.deleted` to the job's `if:`, so deleting the candidate
   branch takes no runner.
3. Keep the rest of the job: its other `if:` conditions, `runs-on`,
   `timeout-minutes`, `permissions`, `env`, and the `Check` name that
   [`queue.yml`](/.github/workflows/queue.yml) turns into the required
   `Queue / Check`.

The quests under Related edit the same file. Preserve whatever landed first: the
GC-rooted `nix develop --profile ...` goes in the `exec` line, and
`MOQ_STUDIO_NO_CEF_RPATH=1` stays in the job's `env`.

Validation: `actionlint`, `zizmor --offline .github`, and reading the pinned
`action.yml`. `queue.yml` calls `queue-build.yml@main`, so the adopting PR lands
through the old steps and the next candidate is the first to use the action:
watch that run. A revert's own candidate would also run the broken action, so
it needs a maintainer to bypass `Queue / Check`; say so in the PR. Pinning a
cross-repository action on the self-hosted runner may need the maintainer's
confirmation at merge.

## Waiting

- kixel-ai/quest: a release ships `.github/actions/queue-run` (from [kixel-ai/quest#2583](https://github.com/kixel-ai/quest/pull/2583)) and Quest's own queue has landed a candidate through it. Check: `gh api repos/kixel-ai/quest/releases/latest` points to a tag containing `.github/actions/queue-run/action.yml`, and `gh run list -R kixel-ai/quest -w queue.yml --status success` shows a successful run after that commit.

## Closes

- [#433](https://github.com/moq-dev/studio/issues/433)

## Related

- [Fix Nix cache config, publish CEF/devShells to nix.kixel.quest, and speed up join.yml](/quest/m0/ci-speed/nix-and-join-cache.md) - GC-roots the `nix develop` call in the same `queue-build.yml`
- [Fix queue.yml mbx cache killers (rpath bypass, CC=gcc) and overlap non-Rust lints](/quest/m0/ci-speed/queue-mbx-and-lint-overlap.md) - adds `MOQ_STUDIO_NO_CEF_RPATH=1` to the same `queue-build.yml` job
