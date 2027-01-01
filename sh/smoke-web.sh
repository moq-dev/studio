#!/usr/bin/env bash
set -euo pipefail

root=$(git rev-parse --show-toplevel)
cd "$root"

: "${PLAYWRIGHT_VERSION:?enter nix develop .#smoke before running just smoke-web}"
actual=$(jq -r '.devDependencies.playwright // empty' package.json)
if [[ "$actual" != "$PLAYWRIGHT_VERSION" ]]; then
    echo "package.json pins Playwright $actual, but the smoke shell provides $PLAYWRIGHT_VERSION" >&2
    exit 1
fi

bun install --frozen-lockfile
bun run --cwd js/studio build
# The private preview needs real pixels and an H.264 encoder: the smoke shell
# pins Lavapipe, and OpenH264 encodes what it draws.
cargo build --locked -p moq-studio --no-default-features --features moq-studio/openh264

temporary_directory=$(mktemp -d)
server_pid=
server_output=
cleanup() {
    status=$?
    if [[ -n "$server_pid" ]] && kill -0 "$server_pid" 2>/dev/null; then
        kill "$server_pid" 2>/dev/null || true
        wait "$server_pid" 2>/dev/null || true
    fi
    rm -rf "$temporary_directory"
    exit "$status"
}
trap cleanup EXIT INT TERM

studio_port=$(
    python3 - <<'PY'
import socket

with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
    listener.bind(("127.0.0.1", 0))
    print(listener.getsockname()[1])
PY
)
token=smoke-token

# Small, since a software renderer, encoder, and decoder share the runner's CPU.
cat >"$temporary_directory/show.toml" <<'TOML'
version = 1

[canvas]
width = 640
height = 360
framerate = 30

[[scenes]]
name = "Scene"
items = []
TOML

coproc STUDIO {
    cd "$temporary_directory"
    exec "$root/target/debug/moq-studio" \
        --listen "127.0.0.1:$studio_port" \
        --api-token "$token" \
        --relay http://127.0.0.1:1 \
        --room guests \
        --join-page "http://127.0.0.1:$studio_port/join/" \
        --guest-expiry 1m \
        --web-dir "$root/js/studio/dist" \
        --scene "$temporary_directory/show.toml"
}
server_pid=$STUDIO_PID
exec {server_output}<&"${STUDIO[0]}"
ready=
while IFS= read -r -u "$server_output" line; do
    echo "$line" >&2
    if [[ "$line" == *"control API ready"* ]]; then
        ready=1
        break
    fi
done
if [[ -z "$ready" ]]; then
    wait "$server_pid"
    echo "moq-studio exited before the control API became ready" >&2
    exit 1
fi

# Keep reading, so a full pipe never blocks the mixer on a log line.
cat <&"$server_output" >&2 &

SMOKE_BASE_URL="http://127.0.0.1:$studio_port/" \
    SMOKE_TOKEN="$token" \
    bun run --cwd js/studio smoke
