# [M] The studio's checks pass natively on Windows

## Goal

On the `windows` host, which has no Nix, an agent runs the Rust half of
`just check` and `just test` natively and they pass: `cargo clippy -D
warnings` and `cargo nextest run` for `moq-scene` and `moq-studio` with
`capture`. A Windows-only regression then shows up before a Windows quest
pushes, rather than in a user's hands.

## Plan

Found 2026-12-01 setting up the host (moq-dev/studio#293):

- Clippy: 36 warnings, all dead code from the Unix-only `--control` socket
  (`rs/moq-studio/src/control.rs`, `hotkeys.rs`, and `main.rs`'s headless
  branch). Gate what only the socket uses on `unix` rather than allowing the
  lints.
- Four `moq-scene` publish tests (`a_video_encodes_while_used`,
  `a_video_follows_its_use_without_a_picture`,
  `an_unshown_video_encodes_while_subscribed`,
  `the_program_reclaims_a_replays_session`) encode 64x48 pictures, which the
  hardware Media Foundation encoder refuses (`SetOutputType: The input type
  is not supported for D3D device`, `0xC00D6D76`).
- Five media-file tests hang until nextest's 60 s limit:
  `a_heard_media_file_encodes_only_its_sound`,
  `a_media_file_is_published_on_one_timeline`,
  `a_replay_is_published_as_it_plays`,
  `stopping_the_sources_finishes_a_media_files_tracks`, and
  `a_playing_media_file_gives_its_session_back_at_once`.
- Decide how the natively runnable subset is invoked (a `just` recipe that
  skips the Nix-only tools, or documented commands) so it stays in step with
  `just check`.

## Hosts

- windows - the checks run natively there
