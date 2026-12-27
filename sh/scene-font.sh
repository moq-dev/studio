#!/usr/bin/env bash
# Regenerate the Noto Sans face embedded by moq-scene's text source.
#
#   nix shell nixpkgs#python3Packages.fonttools --command sh/scene-font.sh
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
scene="$root/rs/moq-scene/assets"
fonts_rev=cc39c4c2c304bc368c9b7c311ea2bcc6013299fe

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

ofl="https://raw.githubusercontent.com/google/fonts/$fonts_rev/ofl"
mkdir -p "$scene"
curl -sfL -o "$work/text.ttf" "$ofl/notosans/NotoSans%5Bwdth,wght%5D.ttf"
curl -sfL -o "$scene/notosans.OFL.txt" "$ofl/notosans/OFL.txt"

fonttools varLib.instancer -q "$work/text.ttf" wdth=100 wght=600 -o "$work/text-semibold.ttf"
unicodes="U+0000-024F,U+0300-036F,U+0370-03FF,U+0400-04FF,U+1E00-1EFF,U+2000-206F,U+20A0-20CF,U+2100-214F,U+2190-21FF,U+2212,U+2215,U+FFFD"
# Set glyph by glyph, without shaping, so the compositor needs no layout tables.
fonttools subset "$work/text-semibold.ttf" --unicodes="$unicodes" --no-hinting \
    --layout-features="" --output-file="$scene/NotoSans-SemiBold.ttf"
