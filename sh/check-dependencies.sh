#!/usr/bin/env bash
# Resolve normal edges for every target, including transitive dependencies.
# Select each crate alone so another member cannot turn on its features.
set -euo pipefail

dependencies() {
    cargo tree --locked --edges normal --target all --prefix none -p "$@"
}

# Optional features must respect the crate boundaries too.
for crate in moq-egress moq-scene; do
    dependencies "$crate" --all-features | awk -v crate="$crate" '
        seen[$1]++ { next }
        crate == "moq-egress" && $1 ~ /^(moq-video|moq-audio|wgpu)$/ ||
        crate == "moq-scene" && $1 ~ /^(axum|hyper|moq-egress)$/ {
            print crate " must not depend on " $1
            failed = 1
        }
        END { exit failed }
    ' >&2
done

# Default builds allow platform bindings and the RenderDoc runtime loader.
# Review new -sys crates here rather than guessing every codec/capture name.
for crate in moq-egress moq-scene moq-studio; do
    dependencies "$crate" | awk -v crate="$crate" '
        seen[$1]++ { next }
        $1 ~ /^(android_log|core-foundation|jni|js|linux-raw|renderdoc|security-framework|web|windows)-sys$/ { next }
        $1 == "jni-sys-macros" { next }
        $1 ~ /[-_]sys[0-9]*($|[-_])/ || $1 ~ /^(cros-libva|libva|alsa|pipewire)$/ {
            print crate " pulls " $1 " into its default build; keep native codecs and capture opt-in"
            failed = 1
        }
        END { exit failed }
    ' >&2
done
