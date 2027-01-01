set shell := ["bash", "-euo", "pipefail", "-c"]

# Exercise every optional mixer codec.
features := "moq-studio/openh264,moq-studio/vaapi,moq-studio/vulkan-video"

# Lint workspace members as nextest compiles them, including the separate docs target.
clippy := "RUSTC_WORKSPACE_WRAPPER=clippy-driver CLIPPY_ARGS=-Dwarnings"
kio_guards := "KIO_DENY_HOST_TIMERS=1 KIO_DENY_HOST_WALL=1 KIO_LOCK_ORDER=1"

# The ignored tests each recipe runs, as nextest filters.
# `sh/check-ignored-tests.sh` reads `<recipe>_filter` to find a test its recipe
# misses, so each names its package, as the recipe's `-p` does.
render_sw_scene := "package(=moq-scene) & kind(lib) & (test(/^compositor::tests::/) | test(/^scale::test::/))"
render_sw_studio := "package(=moq-studio) & (test(=api::test::room::guests_join_renew_mix_and_leave) | test(=api::test::e2e::headless_show_end_to_end) | test(=serves_the_api_while_the_relay_is_unreachable) | test(=api::test::moq_preview_requires_a_ticket_and_serves_only_preview_routes) | test(=api::test::thumbnails_show_unplaced_sources_and_scenes) | test(/^engine::tests::software_/))"
render_sw_outputs := "package(=moq-studio) & test(/^api::test::outputs::(destinations_survive_restart_and_share_video_without_a_relay|one_recording_and_one_encoder_across_go_live_and_end_stream|canvas_changes_roll_the_recording_and_shutdown_flushes_it|an_unfunded_canvas_still_records_full_resolution|opus_resumes_on_the_program_clock_while_aac_keeps_running|restarting_a_proven_destination_survives_an_ingest_refusal)$/)"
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
    sh/check-dependencies.sh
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
    # Check test gates separately so dev-dependencies stay out of the builds above.
    cargo check --locked -p moq-studio --no-default-features --tests
    cargo check --locked -p moq-studio --tests
    cargo check --locked -p moq-scene --tests

# Run the tests.
[positional-arguments]
test *args: _test-js
    just test-rust "$@"

_test-js:
    bun run test

# Exercise the real TypeScript client once the workspace packages are installed.
test_wire_filter := "package(=moq-studio) & test(=api::test::contract::producer_wire_contract)"
test-wire:
    {{ clippy }} {{ kio_guards }} cargo nextest run --locked -p moq-studio --features {{ features }} --run-ignored only -E '{{ test_wire_filter }}'

_test-docs:
    {{ clippy }} {{ kio_guards }} cargo nextest run --locked -p moq-scene -p moq-studio --test docs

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
    export {{ clippy }} {{ kio_guards }}
    cargo check --locked --workspace --benches --features {{ features }},moq-studio/mixer-bench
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
    export KIO_LOCK_ORDER=1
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

# Build the published bundle, serve it from a software-Vulkan mixer, and drive
# both the producer and guest pages in a real headless Chromium.
smoke-web:
    sh/smoke-web.sh
