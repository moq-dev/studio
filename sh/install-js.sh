#!/usr/bin/env bash
set -euo pipefail

stamp=node_modules/.studio-js-install
libav=moq/js/libav
moq_revision=$(git -C moq rev-parse HEAD)
inputs=$(git hash-object bun.lock package.json bunfig.toml | git hash-object --stdin)
source=npm
if command -v nix >/dev/null; then
    source=nix
fi
key="$moq_revision $inputs $source"

# A separate postinstall (including upgrade-moq) can replace dist without
# updating our stamp. Fingerprint the complete package on both install paths.
libav_digest() (
    cd "$libav/dist" || exit 1
    workers=(libav-*-opus-aac-af.wasm.mjs)
    [[ ${#workers[@]} == 1 ]] || exit 1
    files=(README.md index.d.ts package.json libav-opus-aac-af.mjs "${workers[0]}" "${workers[0]%.mjs}.wasm")
    for file in "${files[@]}"; do
        [[ -s $file ]] || exit 1
    done
    {
        printf '%s\n' "${files[@]}"
        git hash-object --no-filters "${files[@]}"
    } | git hash-object --stdin
)

if [[ -f $stamp && -d $libav/dist ]] && digest=$(libav_digest) &&
    [[ $(<"$stamp") == "$key $digest" ]]; then
    exec bun install --frozen-lockfile --ignore-scripts
fi

bun install --frozen-lockfile
# Upstream's staging cache checks just the entry module. Never certify a
# partially deleted package even if the postinstall succeeded.
digest=$(libav_digest) || {
    echo "Incomplete libav package. Remove moq/js/libav/dist and run sh/install-js.sh again." >&2
    exit 1
}
if [[ $source == nix ]]; then
    diff -qr "$libav/result/" "$libav/dist/"
fi
tmp=$(mktemp "$stamp.XXXXXX")
trap 'rm -f "$tmp"' EXIT
printf '%s\n' "$key $digest" >"$tmp"
mv -f "$tmp" "$stamp"
