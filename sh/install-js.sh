#!/usr/bin/env bash
set -euo pipefail

stamp_dir=node_modules
moq_stamp="$stamp_dir/.studio-libav-moq-rev"
lock_stamp="$stamp_dir/.studio-bun-lock-rev"
libav=moq/js/libav/dist/libav-opus-aac-af.mjs
moq_revision=$(git rev-parse HEAD:moq)
lock_revision=$(git hash-object bun.lock)

if [[ -d $stamp_dir && -f $moq_stamp && -f $lock_stamp && -f $libav ]] &&
    [[ $(<"$moq_stamp") == "$moq_revision" ]] &&
    [[ $(<"$lock_stamp") == "$lock_revision" ]]; then

    bun install --frozen-lockfile --ignore-scripts
else
    bun install --frozen-lockfile
    printf '%s\n' "$moq_revision" >"$moq_stamp"
    printf '%s\n' "$lock_revision" >"$lock_stamp"
fi
