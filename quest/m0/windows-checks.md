# [S] The studio's checks pass natively on Windows

## Goal

On the `windows` host, which has no Nix, `just check-rust` and `just
test-rust`, the Rust half of `just check` and `just test` that the pre-push
hook runs there, pass. A Windows-only regression then shows up before a
Windows quest pushes, rather than in a user's hands.

## Plan

`just check-rust` passes there since moq-dev/studio#294. `just test-rust`
fails nine `moq-scene` tests, all on one moq-side cause: Media Foundation's
encoder opens at any size and configures the MFT only at the first picture,
where the host's hardware encoder refuses the tests' 64x48 and 64x64 pictures
(`SetOutputType: The input type is not supported for D3D device`,
`0xC00D6D76`). NVENC refuses such a size at open, so `Kind::Auto` falls
back to OpenH264; Media Foundation's late refusal leaves it nothing to fall
back to, so a small capture or media file fails its track in the app too.

- `publish::tests::a_video_encodes_while_used`
- `publish::tests::a_video_follows_its_use_without_a_picture`
- `publish::tests::an_unshown_video_encodes_while_subscribed`
- `publish::tests::the_program_reclaims_a_replays_session`
- `publish::tests::a_heard_media_file_encodes_only_its_sound`
- `publish::tests::a_media_file_is_published_on_one_timeline`
- `publish::tests::a_replay_is_published_as_it_plays`
- `publish::tests::stopping_the_sources_finishes_a_media_files_tracks`
- `source::media_tests::a_playing_media_file_gives_its_session_back_at_once`

The maintainer chose to land moq-dev/studio#294 with these nine failing
rather than hold it for moq's fix
(https://github.com/moq-dev/studio/pull/294#issuecomment-7332910754).
Once moq refuses at open what the MFT will not take, bump the submodule
(`just upgrade-moq`) and run `just test-rust` on the host.

`source::tests::a_layer_sounds_past_both_playouts` also timed out at 60 s
once in a full `just test-rust` on the host while other agents' builds and
tests ran, yet passes there alone in 2 s, and on Linux. It plays sound
against a paused clock while moq-video decodes on threads tokio cannot see,
so find what it waits on when the host is busy (slow only the test, such as
pinning it to one core, never load the host) and fix that.

Until both pass, `.githooks/pre-push` runs only `just check-rust` on Windows,
so the known failures don't refuse every push; once they pass, add `just
test-rust` back to its Windows line.

## Hosts

- windows - the checks run natively there

## Waiting

- moq-dev/moq: the Media Foundation encoder refuses at open a size its MFT
  will not encode, so `Kind::Auto` falls back to OpenH264; check that
  `rs/moq-video/src/encode/backend/mediafoundation.rs` no longer defers
  every refusal to the first picture.
