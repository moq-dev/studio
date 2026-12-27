#!/usr/bin/env bash
# Launch the installed Flatpak as its menu entry does, on a headless sway with
# private D-Bus and PipeWire sessions, and check that it lists cameras through
# the camera portal and audio through PipeWire, then quits cleanly when its
# window closes. Needs flatpak, sway, pipewire, wireplumber, and
# xdg-desktop-portal on the host.
# Then it opens a show through its control socket, puts the repository's
# A/V clip on program while recording, and checks the recording with FFmpeg
# (`packaging/recording.sh`), which needs ffmpeg too.
set -euo pipefail

clip=$(cd "$(dirname "$0")/../.." && pwd)/rs/moq-scene/src/test_data/clip.mkv
verify=$(cd "$(dirname "$0")/.." && pwd)/recording.sh

# The portal starts on the session bus when the studio first calls it, and
# finds PipeWire in the runtime directory the bus was started with.
if [[ -z ${STUDIO_SMOKE:-} ]]; then
    XDG_RUNTIME_DIR=$(mktemp -d)
    export XDG_RUNTIME_DIR STUDIO_SMOKE=1
    # The document portal mounts itself in the runtime directory and can still
    # be unmounting as the bus ends; it may also be gone already.
    trap 'fusermount3 -uz "$XDG_RUNTIME_DIR/doc" 2>/dev/null || true; rm -rf "$XDG_RUNTIME_DIR"' EXIT
    dbus-run-session -- "$0" "$@"
    exit
fi

runtime=$XDG_RUNTIME_DIR
log=$runtime/studio.log
# The sandbox shares the home folder but not /tmp, so the recorded show, its
# clip, and its control socket live in the app's data folder.
data=~/.var/app/live.kixel.studio/data
mkdir -p "$data"
work=$(mktemp -d "$data/smoke.XXXXXX")
recording_log=$work/studio.log
pids=()
cleanup() {
    if ((${#pids[@]})); then
        kill "${pids[@]}" 2>/dev/null || true
        wait "${pids[@]}" 2>/dev/null || true
    fi
    if [[ -f $log ]]; then
        echo "--- the studio's log"
        cat "$log"
    fi
    if [[ -f $recording_log ]]; then
        echo "--- the recording studio's log"
        cat "$recording_log"
    fi
    rm -rf "$work"
}
trap cleanup EXIT

fail() {
    echo "$1" >&2
    exit 1
}

# Wait for a socket, failing as soon as the daemon that should create it exits.
await() {
    until compgen -G "$2" >/dev/null; do
        kill -0 "$1"
        sleep 0.1
    done
}

# The menu entry finds its icon only where Flatpak exports it.
icon=$(flatpak info --show-location live.kixel.studio)/export/share/icons/hicolor/scalable/apps/live.kixel.studio.svg
[[ -f $icon ]] || fail "the Flatpak exports no icon at $icon"

pipewire &
pids+=("$!")
await "$!" "$runtime/pipewire-0"
wireplumber &
pids+=("$!")

WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway --config /dev/null &
pids+=("$!")
await "$!" "$runtime/sway-ipc.*.sock"
await "$!" "$runtime/wayland-*[0-9]"
SWAYSOCK=$(compgen -G "$runtime/sway-ipc.*.sock")
WAYLAND_DISPLAY=$(basename "$(compgen -G "$runtime/wayland-*[0-9]")")
export SWAYSOCK WAYLAND_DISPLAY

# A show that does not exist yet, so the launch runs guided setup rather than
# opening the library.
# shellcheck disable=SC2016 # Expanded inside the sandbox.
flatpak run --env=NO_COLOR=1 --command=sh live.kixel.studio -c 'exec moq-studio-desktop "$XDG_DATA_HOME/smoke.toml"' 2>"$log" &
studio=$!
pids+=("$studio")

# Guided setup lists the devices on the first launch. The log ends when the
# studio exits, and the timeout ends a launch that hangs.
timeout 300 grep -m1 -q 'listed devices' <(tail --pid="$studio" -n +1 -F "$log" 2>/dev/null) ||
    fail "the studio never listed its devices"
listing=$(grep 'listed devices' "$log")
for kind in cameras audio; do
    [[ $listing == *"$kind=Ok("* ]] || fail "the studio could not list $kind"
done

# Setup lists the devices before its window opens.
deadline=$((SECONDS + 120))
until swaymsg -t get_tree | grep -q '"app_id": "live.kixel.studio"'; do
    kill -0 "$studio" || fail "the studio exited before its window opened"
    ((SECONDS < deadline)) || fail "the studio's window never opened"
    sleep 0.1
done
swaymsg '[app_id="live.kixel.studio"] kill' >/dev/null
wait "$studio" || fail "the studio did not quit cleanly when its window closed"

# A show with an empty scene on program and the clip in a second scene,
# opened with a control socket and recording beside it. The clip plays for a
# second, from its start when it goes on program, so its scene goes on once
# recording runs.
cp "$clip" "$work/clip.mkv"
cat >"$work/show.toml" <<'TOML'
version = 1

[canvas]
width = 640
height = 360
framerate = 30

[[scenes]]
name = "Main"

[[scenes]]
name = "Clip"
items = [{ source = "clip", rect = { x = 0, y = 0, width = 640, height = 360 } }]

[[audio_scenes]]
name = "Program"
program = true
sounds = ["clip"]

[sources.clip]
kind = "media"
path = "clip.mkv"
restart = true
TOML
mkdir "$work/recordings"
socket=$work/studio.sock
# Saved preferences, such as a locked picture, start fresh. `flatpak run
# --env` cannot override XDG_DATA_HOME, so `env` sets it inside the sandbox.
flatpak run --env=NO_COLOR=1 --command=env live.kixel.studio XDG_DATA_HOME="$work/data" moq-studio \
    --control "$socket" --recordings "$work/recordings" "$work/show.toml" 2>"$recording_log" &
studio=$!
pids+=("$studio")
await "$studio" "$socket"
ctl() {
    flatpak run --command=moq-studio live.kixel.studio ctl --socket "$socket" --reply 60s "$@"
}
started=$SECONDS
ctl wait --state '/app="studio"' --timeout 120s
ctl click 'Start recording'
ctl wait --state '/studio/recording=true' --timeout 30s
# Put the known moving picture and tone on program before recording it.
ctl click 'Clip'
ctl wait --state '/studio/program="Clip"' --timeout 30s
# The clip's one second on program, and a margin for the recording to catch up.
sleep 2
ctl click 'contains:Stop recording'
ctl wait --state '/studio/recording=false' --timeout 60s
ctl quit
wait "$studio" || fail "the recording studio did not quit cleanly"
! grep -q 'panicked' "$log" "$recording_log" || fail "the studio panicked"
recordings=("$work"/recordings/*.mp4)
((${#recordings[@]} == 1)) && [[ -f ${recordings[0]} ]] ||
    fail "the studio recorded ${#recordings[@]} files, not one: ${recordings[*]}"
"$verify" "${recordings[0]}"
echo "recorded and checked in $((SECONDS - started)) s"
