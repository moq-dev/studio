set shell := ["bash", "-euo", "pipefail", "-c"]

# The device, codec, and browser features off by default, which every check
# covers too.
features := "moq-scene/capture,moq-studio/capture,moq-studio/openh264,moq-studio/vaapi,moq-studio/vulkan-video,moq-studio/pipewire,moq-studio/cef"

# The ignored tests each recipe runs, as nextest filters.
# `sh/check-ignored-tests.sh` reads `<recipe>_filter` to find a test its recipe
# misses, so each names its package, as the recipe's `-p` does.
render_sw_scene := "package(=moq-scene) & kind(lib) & (test(/^compositor::tests::/) | test(/^scale::test::/))"
render_sw_layers := "package(=moq-scene) & kind(lib) & test(/^browser::layers::tests::/)"
render_sw_pipewire := "package(=moq-studio) & (test(=engine::tests::the_virtual_camera_reaches_a_pipewire_app) | test(=devices::test::system_audio_hears_other_programs_but_not_the_monitor))"
render_sw_studio := "package(=moq-studio) & ((test(/^engine::(tests|outputs::test)::/) - (" + render_sw_pipewire + ")) | test(=probe::tests::times_every_canvas) | binary(control))"
render_sw_browser := "package(=moq-scene) & binary(browser)"
render_sw_filter := "(" + render_sw_scene + ") | (" + render_sw_layers + ") | (" + render_sw_studio + ") | (" + render_sw_browser + ") | (" + render_sw_pipewire + ")"
shots_filter := "package(=moq-studio) & test(/^shots::/)"
ui_filter := "package(=moq-studio) & test(/^ui_tests::/)"
v4l2loopback_filter := "package(=moq-studio-v4l2)"
vcam_metal_filter := "package(=moq-studio) & test(=vcam::macos::test::metal_delivers_bgra_rows_to_the_sink_queue)"

# List the available development commands.
default:
    @just --list

# Lint the repository tooling, the quest tree, the join page, and the workspace.
check: check-other check-rust

# Check dependency policy, repository tooling, quests, and the join page.
check-other:
    sh/check-moq-pin.sh
    sh/check-ignore-recipes.sh
    cargo deny --locked check licenses bans sources
    quest check
    actionlint
    shellcheck sh/*.sh packaging/*.sh packaging/flatpak/*.sh packaging/macos/*.sh packaging/windows/*.sh
    shfmt -d sh/*.sh packaging/*.sh packaging/flatpak/*.sh packaging/macos/*.sh packaging/windows/*.sh
    taplo format --check
    nixfmt --check flake.nix
    bun install --frozen-lockfile
    bun biome check .
    bun run check
    bun run --cwd js/join build

# Check RustSec and yanked crates nightly, independently of code changes.
audit:
    cargo deny --locked check advisories

# Lint the Rust workspace alone, which needs no Nix, so it runs natively on
# Windows, where `pipewire` builds as a no-op and `cef` needs Ninja. `test-rust` lints the
# full-feature build.
check-rust:
    cargo fmt --all --check
    cargo clippy --locked --workspace --all-targets -- -D warnings
    # The studio as `cargo run -p moq-studio` builds it: alone, so the features
    # only its tests' dependencies turn on cannot hide one it needs.
    cargo check --locked -p moq-studio --features {{ features }}
    # Without the default `nvidia`, which could hide a missing feature gate.
    cargo check --locked -p moq-studio --no-default-features
    # The compositor alone, so nothing the studio turns on can hide a feature
    # it needs.
    cargo check --locked -p moq-scene --features capture,pipewire,cef
    # The virtual camera crate is built by its own CI job, so check it without
    # workspace feature unification hiding a missing dependency feature.
    cargo check --locked -p moq-studio-v4l2

# Run the tests.
[positional-arguments]
test *args:
    bun run test
    just test-rust "$@"

# Lint and run the Rust tests alone, which, like `check-rust`, run natively on
# macOS, with its Bash 3.2 and BSD tools, and on Windows. Clippy lints the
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
    export RUSTC_WORKSPACE_WRAPPER=clippy-driver CLIPPY_ARGS=-Dwarnings
    cargo nextest run --locked --workspace --features {{ features }} "$@"
    # Keep fixture device IDs away from real capture backends. This build
    # also exercises Quick Start without a browser. To rerun one UI test, use
    # cargo nextest run --locked -p moq-studio --no-default-features --features openh264 ui_tests::the_show_menu_switches_shows
    if (($# == 0)); then
        cargo nextest run --locked -p moq-studio --no-default-features --features openh264 -E '{{ ui_filter }}'
    fi
    (($#)) || sh/check-ignored-tests.sh {{ features }}

# Run what CI's Check runs: `check` and `test`. Everything but Rust runs in the
# background of `check-rust`, which takes longer even with a warm cache, and
# prints once both are done. A failure in either stops before the Rust tests.
ci:
    #!/usr/bin/env bash
    set -euo pipefail
    log=$(mktemp)
    trap 'rm -f "$log"' EXIT
    (just check-other && bun run test) >"$log" 2>&1 &
    other=$!
    failed=()
    just check-rust || failed+=("just check-rust")
    wait "$other" || failed+=("just check-other && bun run test")
    echo "--- just check-other && bun run test"
    cat "$log"
    if ((${#failed[@]})); then
        printf 'just ci: failed: %s\n' "${failed[@]}" >&2
        exit 1
    fi
    just test-rust

# Apply formatters without changing program behavior.
fix:
    shfmt -w sh/*.sh packaging/*.sh packaging/flatpak/*.sh packaging/macos/*.sh packaging/windows/*.sh
    taplo format
    nixfmt flake.nix
    bun biome check --write .
    cargo fmt --all

# Composite scenes, render browser sources, publish a program, show it as a
# PipeWire camera, and capture system audio, through wgpu on Mesa's software
# Vulkan driver, so no GPU is needed.
render-sw:
    #!/usr/bin/env bash
    set -euo pipefail
    export VK_DRIVER_FILES="${MESA_LVP_ICD:-/run/opengl-driver/share/vulkan/icd.d/lvp_icd.$(uname -m).json}"
    cargo nextest run --locked -p moq-scene --lib --run-ignored only -E '{{ render_sw_scene }}'
    cargo nextest run --locked -p moq-scene --lib --features cef --run-ignored only -E '{{ render_sw_layers }}'
    # The control journey runs here, without `cef` but with OpenH264, as the
    # Flatpak builds: its media file's H.264 needs a software decoder.
    cargo nextest run --locked -p moq-studio --features openh264 --run-ignored only -E '{{ render_sw_studio }}'
    # The browser tests run the studio as their helper. Named by its absolute
    # path, since nextest runs a test from its package's directory.
    studio=$(realpath -ms "${CARGO_TARGET_DIR:-target}")/debug/moq-studio
    cargo build --locked -p moq-studio --features cef
    MOQ_STUDIO_BIN=$studio cargo nextest run --locked -p moq-scene --features cef --run-ignored only -E '{{ render_sw_browser }}'
    sh/pipewire-session.sh cargo nextest run --locked -p moq-studio --features pipewire --run-ignored only -E '{{ render_sw_pipewire }}'

# Exercise the camera's IOSurface handoff on a Mac with a Metal device.
vcam-metal:
    cargo nextest run --locked -p moq-studio --no-default-features --run-ignored only -E '{{ vcam_metal_filter }}'

# Render named views of the window to PNG in `target/shots`, or in `$SHOTS_DIR`,
# with no display: every view, or those named (`just shots studio audio`). It
# draws on Mesa's software Vulkan driver, so every machine uses the same one,
# which makes it Linux only.
[positional-arguments]
shots *views:
    #!/usr/bin/env bash
    set -euo pipefail
    export VK_DRIVER_FILES="${MESA_LVP_ICD:-/run/opengl-driver/share/vulkan/icd.d/lvp_icd.$(uname -m).json}"
    custom=${SHOTS_DIR:+1}
    SHOTS_DIR=$(realpath -ms "${SHOTS_DIR:-target/shots}")
    export SHOTS_DIR
    filter='{{ shots_filter }}'
    if (($#)); then
        filter=$(printf 'test(=shots::%s) | ' "$@")
        filter=${filter% | }
        # A name no test has would otherwise be skipped without a word.
        for view in "$@"; do rm -f "$SHOTS_DIR/$view.png"; done
    elif [[ -z $custom ]]; then
        # A view removed from the table must not leave its old picture behind;
        # only the default directory is ours to clear.
        rm -f "$SHOTS_DIR"/*.png
    fi
    cargo nextest run --locked -p moq-studio --features openh264 --run-ignored only -E "$filter"
    for view in "$@"; do
        [[ -f $SHOTS_DIR/$view.png ]] || { echo "no view named $view" >&2; exit 1; }
    done
    echo "shots in $SHOTS_DIR"

# Render each mod's picture on the MODS page, from the view of the window
# showing what it adds, to `rs/moq-studio/mods/<mod>.webp` at 640x400.
mod-pictures:
    #!/usr/bin/env bash
    set -euo pipefail
    declare -A views=(
        [guests]=add_guests [audio]=mix
        [formats]=build_dual
    )
    mkdir -p target
    dir=$(mktemp -d -p target)
    trap 'rm -rf "$dir"' EXIT
    SHOTS_DIR=$dir just shots "${views[@]}"
    for mod in "${!views[@]}"; do
        cwebp -quiet -q 70 -resize 640 400 "$dir/${views[$mod]}.png" -o "rs/moq-studio/mods/$mod.webp"
    done
    du -cb rs/moq-studio/mods/*.webp | tail -1

# Show the program through a v4l2loopback device, which needs the module loaded
# (`sudo modprobe v4l2loopback exclusive_caps=1`) and the device writable.
[positional-arguments]
v4l2loopback *args:
    cargo nextest run --locked -p moq-studio-v4l2 --run-ignored only -E '{{ v4l2loopback_filter }}' "$@"

# Move the moq submodule to moq-dev/moq's main tip (FETCH_HEAD after the check fetches it) or a given commit on it, and refresh Cargo.lock and bun.lock.
upgrade-moq rev="FETCH_HEAD":
    sh/upgrade-moq.sh {{ rev }}

# Serve the join page locally while working on it.
join:
    bun install --frozen-lockfile
    bun run --cwd js/join dev
