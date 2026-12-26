# [S] Surface recording completion and failures and unlock Flatpak folder choice

## Goal

Every recording end state (`Saved`, `Empty`, or `Failed`) is visibly reported
in the studio window — showing the saved filename with an **Open folder**
action on success and an explicit error message on failure or empty output —
without depending on the `REVIEW` page, and Linux Flatpak desktop launches use
the app-storage default recording folder without permanently locking Settings >
Recording's **Change** button.

Non-goals: simplifying local recording internals to single-program fMP4
(handled by
[Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md))
or deleting the `REVIEW` page itself (handled by
[Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md)).

## Plan

Decided 2026-12-26 (maintainer, `/quest-review`): ✅ default app-storage shows
(`recordings: None`) to Videos/Movies in `Saved::folder`, hide `"Beside the
show"` for app-storage shows, and delete `packaging/flatpak/moq-studio-desktop.sh`
(rejected: keeping the Flatpak wrapper with a non-locking default flag;
migrating older `show.stream.toml` files on open).

Why this matters (verified in code):

- **Silent recording failures and zero completion feedback**: Across all of
  `rs/moq-studio/src/ui*`, `record::Finished::Failed(why)` is currently read
  only in `rs/moq-studio/src/ui/review.rs:1054` (off by default behind the
  `REVIEW` mod, and slated for complete deletion in
  [Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md)).
  The title-bar record button (`rs/moq-studio/src/ui/shell.rs:704`) filters out
  `status.done`, so whether a recording succeeded, produced no frames
  (`Finished::Empty`, deleting the file), or failed mid-session (disk full,
  encoder error, write failure -> `Finished::Failed`), the button silently
  flips from `■ 00:12` back to `● REC`. Clicking stop only toasts
  `"stopping the recording"` (`rs/moq-studio/src/controls.rs:511`); the user
  never sees where the file landed or whether it failed.
- **Flatpak desktop menu permanently locks Settings > Recording**:
  `packaging/flatpak/live.kixel.studio.desktop:6` runs `moq-studio-desktop`
  (`packaging/flatpak/moq-studio-desktop.sh:6`:
  `exec moq-studio --recordings "$(xdg-user-dir VIDEOS)" "$@"`), while
  `packaging/flatpak/live.kixel.studio.yml:11` sets `command: moq-studio`
  (making `flatpak run live.kixel.studio` behave differently from the desktop
  launcher). Passing `--recordings` sets `overridden.recordings = true`, which
  permanently disables Settings > Recording's **Change** button with
  `"--recordings sets this for this run."`
  (`rs/moq-studio/src/ui/settings.rs:995`) for every desktop-launched Flatpak
  user — even though `rs/moq-studio/src/show.rs:226-231` already defaults new
  app-storage shows to `show::videos()`.
- **macOS folder copy mismatch**: `dirs::video_dir()` resolves to `~/Movies` on
  macOS, while UI/help copy hardcodes `"Videos folder"`.

Implementation steps:

1. **Surface recording completion and failure in the main UI (`rs/moq-studio/src/ui.rs`, `rs/moq-studio/src/ui/shell.rs`)**:
   - Track the last observed `record::Status` completion (keyed by recording
     identity / `started` timestamp so each finished recording reports once,
     never repeating across frames and cleanly resetting when a new show opens)
     with three disjoint, exhaustive cases across `status.files` (covering
     single files, canvas-change rollovers, and per-source files):
     - **Any `Finished::Failed(reason)`**: show a prominent error banner/toast
       with the failure reason(s) (noting if any other files still saved) that
       stays visible until dismissed or a new recording starts, rather than
       auto-fading silently after a few seconds.
     - **No failures and at least one `Finished::Saved`** (ignoring any
       `Finished::Empty` files): show a toast naming the saved file (or saved
       file count on rollover/multi-file recordings) and destination folder,
       with a one-click **Open folder** button that opens the recordings
       directory in the OS file manager (extracting/using a small folder-open
       helper independent of `rs/moq-studio/src/shelf.rs`, which
       `drop-replay-review-markers.md` deletes, and falling back to copying the
       path if launching the file manager fails).
     - **No failures and zero `Finished::Saved`** (all `Finished::Empty` or
       empty list): show a warning/error toast explaining that nothing was
       written (e.g., recording stopped before a video or audio frame was
       encoded) so the user is not left hunting for a deleted file.
   - Ensure this reporting has zero dependency on `ui/review.rs`, `shelf.rs`,
     or `Mod::Review` so it survives `drop-replay-review-markers.md` cleanly.
2. **Default app-storage shows to `show::videos()` in `Saved::folder`, fix Settings > Recording copy, and remove the Flatpak wrapper (`rs/moq-studio/src/stream.rs`, `rs/moq-studio/src/show.rs`, `rs/moq-studio/src/ui/settings.rs`, `packaging/flatpak/*`)**:
   - Make `show::in_storage` `pub(crate)` and update `Saved::folder(&self, scene: &Path)`
     (`rs/moq-studio/src/stream.rs:109`) so when `self.recordings` is `None`
     and `show::in_storage(scene)` is true, it falls back to `show::videos()`
     before falling back to `scene.parent()`. That gives both new shows and
     older app-storage shows created before `show.rs:226` the user's Videos
     (macOS: Movies) folder by default *without* needing a `--recordings`
     override.
   - Update Settings > Recording (`rs/moq-studio/src/ui/settings.rs:995-1025`)
     using `show::in_storage(&scene)`:
     - For app-storage shows, hide the **"Beside the show"** button (since
       saving `recordings: None` resolves to Videos/Movies rather than the
       internal app-storage folder; when a custom folder other than
       `show::videos()` is set, offer **"Reset to Videos"** / **"Reset to
       Movies"** instead) and update the `recordings: None` caption at
       `settings.rs:997` to `"Your Videos folder, by default."` (macOS: `"Your
       Movies folder, by default."`).
     - For standalone `show.toml` files outside app storage, keep **"Beside the
       show"** and `"Beside the show file, by default."` unchanged.
   - Delete `packaging/flatpak/moq-studio-desktop.sh`, remove its install step
     from `packaging/flatpak/live.kixel.studio.yml`, change
     `packaging/flatpak/live.kixel.studio.desktop:6` to `Exec=moq-studio`, and
     update `packaging/flatpak/smoke.sh` (dropping the `moq-studio-desktop`
     invocation and its stale "guided setup" comments).
   - Now launching from the desktop menu and `flatpak run live.kixel.studio`
     behave identically, and Flatpak users can freely change their recordings
     folder in Settings > Recording.
3. **Use platform-accurate default folder naming (`rs/moq-studio/src/ui/settings.rs`, `README.md`)**:
   - Refer to the default recordings folder as `"Movies folder"` on macOS
     (`cfg!(target_os = "macos")`) and `"Videos folder"` elsewhere (or show the
     actual folder name from `show::videos()`).
4. **Tests and CI**:
   - Add unit tests covering `Saved::folder` for app-storage shows (both with
     and without `recordings` set) and standalone scene files, Settings >
     Recording hiding `"Beside the show"` for app-storage shows, plus UI
     harness tests verifying `Finished::Saved`, mixed `Saved` + `Empty`, all
     `Empty`, and `Finished::Failed` notifications appear with `Mod::Review`
     off.
   - Because `packaging/flatpak/*` changes, dispatch `flatpak.yml` on the PR
     branch before landing per `CONTRIBUTING.md`.

No new persistent chrome is added: completion uses the existing toast surface
(with an inline **Open folder** button) and failures use the existing error
banner/toast mechanism.

Validation: `just ci` passes; `flatpak.yml` passes on the PR branch; stopping a
recording shows where it saved and opens the folder; simulating a write error
surfaces the failure message visibly.

## Related

- [Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md) - removes the only current reader of `Finished::Failed` (`ui/review.rs:1054`)
- [Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md) - simplifies recording muxing and file naming underneath `record::Status`
- [Split monolithic README.md into doc/ and test-verify TOML and CLI flag docs](/quest/m0/dev-quality/docs-split-and-verification.md) - updates docs after Flatpak's desktop wrapper is removed
