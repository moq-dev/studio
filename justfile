set shell := ["bash", "-euo", "pipefail", "-c"]

# Exercise every optional mixer codec.
features := "moq-studio/openh264,moq-studio/vaapi,moq-studio/vulkan-video"

# Lint workspace members as nextest compiles them, including the separate docs target.
clippy := "RUSTC_WORKSPACE_WRAPPER=clippy-driver CLIPPY_ARGS=-Dwarnings"

# The ignored tests each recipe runs, as nextest filters.
# `sh/check-ignored-tests.sh` reads `<recipe>_filter` to find a test its recipe
# misses, so each names its package, as the recipe's `-p` does.
render_sw_scene := "package(=moq-scene) & kind(lib) & (test(/^compositor::tests::/) | test(/^scale::test::/))"
render_sw_studio := "package(=moq-studio) & (test(=api::test::room::guests_join_renew_mix_and_leave) | test(=serves_the_api_while_the_relay_is_unreachable) | test(/^api::test::(router_enforces_authentication_and_builds_axum_routes|moq_preview_requires_a_ticket_and_serves_only_preview_routes|invalid_edits_leave_show_and_history_unchanged|item_edits_undo_and_redo_keep_ids|top_items_are_created_restacked_and_deleted|media_sources_play_and_stop|edits_sharing_a_gesture_undo_together|thumbnails_show_unplaced_sources_and_scenes|websocket_commands_return_compact_acknowledgements|websocket_delivers_(the_state_and_source_status_changes|panic_mid_transition_as_one_revision))$/) | test(/^engine::tests::(software_go_live_opens_the_program_encoder|software_program_decodes_and_flushes_tail_on_shutdown|panic_during_fade_mutes_inputs_hides_top_and_cuts_blank|hear_off_source_is_heard_again_when_retaken|take_replace_silence_and_undo_preserve_live_audio|undo_placement_preserves_route_in_another_program_scene)$/))"
render_sw_outputs := "package(=moq-studio) & test(/^api::test::outputs::/)"
render_sw_filter := "(" + render_sw_scene + ") | (" + render_sw_studio + ") | (" + render_sw_outputs + ")"

# List the available development commands.
default:
    @just --list

# Lint the repository tooling, the quest tree, the web app, and the workspace.
check: check-other check-rust

# Check dependency policy, repository tooling, quests, and the web app.
check-other: _check-tooling _check-deny _check-js

_check-deny:
    cargo deny --locked check licenses bans sources

_check-tooling:
    sh/check-moq-pin.sh
    sh/check-ignore-recipes.sh
    quest check
    actionlint
    shellcheck sh/*.sh
    shfmt -d sh/*.sh
    taplo format --check
    nixfmt --check flake.nix

_check-js:
    # Pages uses setup-bun on cache hits without Nix. Keep its pin in sync.
    bun --version | diff -u .bun-version -
    sh/install-js.sh
    biome check .
    bun run check
    bun run --cwd js/studio build

# Check RustSec and yanked crates nightly.
audit:
    cargo deny --locked check advisories

# Lint with defaults. test-rust also lints with all mixer codecs.
check-rust: _check-rustfmt _check-features
    cargo clippy --locked --workspace --all-targets -- -D warnings

_check-rustfmt:
    git ls-files -z ':(glob)rs/**/*.rs' | xargs -0 -r rustfmt --edition 2024 --config-path rs/.rustfmt.toml --check

_check-features:
    # The studio as `cargo run -p moq-studio` builds it: alone, so the features
    # only its tests' dependencies turn on cannot hide one it needs.
    cargo check --locked -p moq-studio --features {{ features }}
    # Without the default `nvidia`, which could hide a missing feature gate.
    cargo check --locked -p moq-studio --no-default-features
    # The compositor alone, so nothing the studio turns on can hide a feature
    # it needs.
    cargo check --locked -p moq-scene

# Run the tests.
[positional-arguments]
test *args: _test-js
    just test-rust "$@"

_test-js:
    bun run test

_test-docs:
    {{ clippy }} cargo nextest run --locked -p moq-scene --test docs

# Quest runs the documentation examples separately on their own inputs.
_test-rust-gate: _check-rustfmt (test-rust "-E" "not binary(=docs)") _check-ignored-tests

_check-ignored-tests:
    {{ clippy }} sh/check-ignored-tests.sh {{ features }}

# Lint and run the Rust tests. Clippy lints the
# workspace as it compiles the tests, so the full-feature build happens once
# rather than again for `cargo clippy`. `CLIPPY_ARGS` is how `cargo clippy`
# hands clippy-driver its flags, so the deny reaches only workspace members,
# never the moq path dependencies. The wrapper's artifacts hash apart from a
# plain build's, so switching to `cargo run` rebuilds nothing on return. A run
# of every test also checks, from the binaries it built, that a recipe runs
# each ignored one.
[positional-arguments]
test-rust *args:
    #!/usr/bin/env bash
    set -euo pipefail
    export {{ clippy }}
    cargo check --locked --workspace --benches --features {{ features }}
    cargo nextest run --locked --workspace --features {{ features }} "$@"
    (($#)) || just _check-ignored-tests

# Run the gate tasks affected by this checkout's diff. Pass `--all` for a full
# run. A clean checkout on `main` keeps the old full-check behavior for callers
# that use `just ci` as a baseline health check.
[positional-arguments]
ci *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if (($# == 0)) && [[ $(git branch --show-current) == main ]] && [[ -z $(git status --porcelain) ]]; then
        set -- --all
    fi
    exec quest test --tier gate "$@"

# Apply formatters without changing program behavior.
fix:
    shfmt -w sh/*.sh
    taplo format
    nixfmt flake.nix
    biome check --write .
    cargo fmt --all

# Render scenes and exercise the H.264 encoder on Mesa's software Vulkan driver.
render-sw:
    #!/usr/bin/env bash
    set -euo pipefail
    export VK_DRIVER_FILES="${MESA_LVP_ICD:-/run/opengl-driver/share/vulkan/icd.d/lvp_icd.$(uname -m).json}"
    export LP_NUM_THREADS="${LP_NUM_THREADS:-2}"
    cargo nextest run --locked -p moq-scene -p moq-studio --features moq-studio/openh264 --run-ignored only -E '{{ render_sw_filter }}'

# Move the moq submodule to moq-dev/moq's main tip (FETCH_HEAD after the check fetches it) or a given commit on it, and refresh Cargo.lock and bun.lock.
upgrade-moq rev="FETCH_HEAD":
    sh/upgrade-moq.sh {{ rev }}

# Serve the web app locally (guest invites use /join/).
join:
    sh/install-js.sh
    bun run --cwd js/studio dev
