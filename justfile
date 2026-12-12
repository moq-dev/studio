set shell := ["bash", "-euo", "pipefail", "-c"]

# The device, codec, and browser features off by default, which every check
# covers too.
features := "moq-scene/capture,moq-studio/capture,moq-studio/openh264,moq-studio/pipewire,moq-studio/cef"

# List the available development commands.
default:
    @just --list

# Lint the repository tooling, the quest tree, the join page, and the workspace.
check:
    sh/check-moq-pin.sh
    sh/check-ignore-recipes.sh
    quest check
    actionlint
    shellcheck sh/*.sh packaging/*.sh packaging/flatpak/*.sh packaging/macos/*.sh
    shfmt -d sh/*.sh packaging/*.sh packaging/flatpak/*.sh packaging/macos/*.sh
    taplo format --check
    nixfmt --check flake.nix
    bun install --frozen-lockfile
    bun biome check .
    bun run check
    bun run --cwd js/join build
    just check-rust

# Lint the Rust workspace and its moq pin alone, which need no Nix, so they run
# natively on Windows, where `pipewire` and `cef` build as no-ops. `test-rust`
# lints the full-feature build.
check-rust:
    # A pin moved from origin/main must be on moq's main; only then does this fetch.
    if [ "$(git ls-tree origin/main moq --object-only 2>/dev/null)" != "$(git ls-tree HEAD moq --object-only)" ]; then sh/check-moq-main.sh >/dev/null; fi
    cargo fmt --all --check
    cargo clippy --locked --workspace --all-targets -- -D warnings
    # The studio as `cargo run -p moq-studio` builds it: alone, so the features
    # only its tests' dependencies turn on cannot hide one it needs.
    cargo check --locked -p moq-studio --features {{ features }}

# Run the tests.
[positional-arguments]
test *args:
    bun run test
    just test-rust "$@"

# Lint and run the Rust tests alone, which, like `check-rust`, run natively on
# Windows. Clippy lints the workspace as it compiles the tests, so the
# full-feature build happens once rather than again for `cargo clippy`.
# `CLIPPY_ARGS` is how `cargo clippy` hands clippy-driver its flags, so the
# deny reaches only workspace members, never the moq path dependencies. The
# wrapper's artifacts hash apart from a plain build's, so switching to
# `cargo run` rebuilds nothing on return.
[positional-arguments]
test-rust *args:
    RUSTC_WORKSPACE_WRAPPER=clippy-driver CLIPPY_ARGS=-Dwarnings cargo nextest run --locked --workspace --features {{ features }} "$@"

# Run what CI's Check runs: the lints, then the tests.
ci:
    just check
    just test

# Apply formatters without changing program behavior.
fix:
    shfmt -w sh/*.sh packaging/*.sh packaging/flatpak/*.sh packaging/macos/*.sh
    taplo format
    nixfmt flake.nix
    bun biome check --write .
    cargo fmt --all

# Composite scenes, render browser sources, publish a program, and show it as a
# PipeWire camera through wgpu on Mesa's software Vulkan driver, so no GPU is
# needed.
render-sw:
    #!/usr/bin/env bash
    set -euo pipefail
    mesa=$(nix build --inputs-from . --no-link --print-out-paths nixpkgs#mesa)
    icd=("$mesa"/share/vulkan/icd.d/lvp_icd.*.json)
    export VK_DRIVER_FILES="${icd[0]}"
    cargo nextest run --locked -p moq-scene --lib --run-ignored only -E 'test(/^compositor::tests::/) | test(/^dark::tests::/) | test(/^browser::layers::tests::/)'
    # The control journey runs here, without `cef` but with OpenH264, as the
    # Flatpak builds: its media file's H.264 needs a software decoder.
    cargo nextest run --locked -p moq-studio --features openh264 --run-ignored only -E '(test(/^engine::tests::/) - test(=engine::tests::the_virtual_camera_reaches_a_pipewire_app)) | test(/^watch::tests::/) | test(=probe::tests::times_every_canvas) | binary(control)'
    cargo nextest run --locked -p moq-studio --features cef --run-ignored only -E 'binary(browser)'
    sh/pipewire-session.sh cargo nextest run --locked -p moq-studio --features pipewire --run-ignored only -E 'test(=engine::tests::the_virtual_camera_reaches_a_pipewire_app)'

# Render named views of the window to PNG in `target/shots`, or in `$SHOTS_DIR`,
# with no display: every view, or those named (`just shots studio audio`). It
# draws on Mesa's software Vulkan driver, so every machine uses the same one,
# which makes it Linux only.
[positional-arguments]
shots *views:
    #!/usr/bin/env bash
    set -euo pipefail
    mesa=$(nix build --inputs-from . --no-link --print-out-paths nixpkgs#mesa)
    icd=("$mesa"/share/vulkan/icd.d/lvp_icd.*.json)
    export VK_DRIVER_FILES="${icd[0]}"
    custom=${SHOTS_DIR:+1}
    SHOTS_DIR=$(realpath -ms "${SHOTS_DIR:-target/shots}")
    export SHOTS_DIR
    filter='test(/^shots::/)'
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
        [guests]=add_guests [audio]=mix [review]=review_picked [studio]=build_studio
        [layout]=build_slots [formats]=build_dual [multiview]=multiview
        [remote]=settings_remote_paired [published]=build_published [graph]=graph
        [linked]=build_linked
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
v4l2loopback:
    cargo nextest run --locked -p moq-studio --run-ignored only -E 'test(=vcam::v4l2::tests::a_v4l2_app_reads_the_program)'

# Move the moq submodule to moq-dev/moq's main tip (FETCH_HEAD after the check fetches it) or a given commit on it, and refresh Cargo.lock and bun.lock.
upgrade-moq rev="FETCH_HEAD":
    sh/upgrade-moq.sh {{ rev }}

# Serve the join page locally while working on it.
join:
    bun install --frozen-lockfile
    bun run --cwd js/join dev
