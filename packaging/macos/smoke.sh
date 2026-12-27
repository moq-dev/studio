#!/usr/bin/env bash
# Launch the app bundle given through Launch Services, as Finder does, and
# check that it lists cameras and audio, opens its window, and quits when
# asked without crashing. Without arguments it opens the library of recent
# shows, so it is handed a show not yet made, whose guided setup lists the
# devices.
# Given a disk image instead, it mounts it as a download is and launches the
# app inside, after checking the image offers the drag to Applications.
# Then it opens a show through its control socket, puts the repository's
# A/V clip on program while recording, and checks the recording with FFmpeg
# (`packaging/recording.sh`), which needs ffmpeg on the PATH.
set -euo pipefail

clip=$(cd "$(dirname "$0")/../.." && pwd)/rs/moq-scene/src/test_data/clip.mkv
verify=$(cd "$(dirname "$0")/.." && pwd)/recording.sh

# Resolved, since /var is a link and the process lists its real path.
home=$(cd "$(mktemp -d)" && pwd -P)
log=$home/studio.log
recording_log=$home/recording.log
touch "$log" "$recording_log"
pid=
volume=

cleanup() {
    if [[ -n $pid ]]; then
        kill "$pid" 2>/dev/null || true
    fi
    if [[ -n $volume ]]; then
        hdiutil detach -force "$volume" >/dev/null || true
    fi
    echo "--- the studio's log"
    cat "$log"
    echo "--- the recording studio's log"
    cat "$recording_log"
    rm -rf "$home"
}
trap cleanup EXIT

fail() {
    echo "$1" >&2
    exit 1
}

if [[ $1 == *.dmg ]]; then
    volume=$home/volume
    mkdir "$volume"
    hdiutil attach -nobrowse -readonly -noautoopen -mountpoint "$volume" "$1" >/dev/null
    [[ $(readlink "$volume/Applications") == /Applications ]] || fail "the image has no link to Applications"
    apps=("$volume"/*.app)
    ((${#apps[@]} == 1)) && [[ -d ${apps[0]} ]] || fail "the image holds no single app"
    app=${apps[0]}
else
    app=$(cd "$1" && pwd -P)
fi
executable=$app/Contents/MacOS/moq-studio

# The camera extension, where the system looks for it, signed with the
# sandbox every Camera Extension needs. Installing it takes a user's approval,
# which no runner gives.
extension=$app/Contents/Library/SystemExtensions/live.kixel.studio.camera.systemextension
[[ -x $extension/Contents/MacOS/moq-studio-camera ]] || fail "the app carries no camera extension"
codesign --verify --strict "$extension" || fail "the camera extension is not signed"
codesign -d --entitlements - --xml "$extension" | grep com.apple.security.app-sandbox >/dev/null ||
    fail "the camera extension is not sandboxed"

# Whether the studio has a window on screen. Listing windows by owner needs
# no permission, unlike reading their titles.
window() {
    osascript -l JavaScript - "$pid" <<'JS'
ObjC.import("CoreGraphics");
function run(argv) {
	const windows = ObjC.deepUnwrap(ObjC.castRefToObject(
		$.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly, $.kCGNullWindowID)));
	return windows.some((w) => w.kCGWindowOwnerPID === Number(argv[0]) && w.kCGWindowLayer === 0);
}
JS
}

# A crash leaves a report here, not in the log.
reports=~/Library/Logs/DiagnosticReports
marker=$home/started
touch "$marker"

show=$home/show.toml
open -n "$app" --stdout "$log" --stderr "$log" --env HOME="$home" --env NO_COLOR=1 --args "$show"
deadline=$((SECONDS + 30))
until pid=$(pgrep -nfx "$executable $show"); do
    ((SECONDS < deadline)) || fail "the studio never started"
    sleep 0.1
done

# Guided setup lists the devices before its window opens.
deadline=$((SECONDS + 300))
until grep -q 'listed devices' "$log"; do
    kill -0 "$pid" 2>/dev/null || fail "the studio exited before listing its devices"
    ((SECONDS < deadline)) || fail "the studio never listed its devices"
    sleep 0.1
done
listing=$(grep 'listed devices' "$log")
for kind in cameras audio; do
    [[ $listing == *"$kind=Ok("* ]] || fail "the studio could not list $kind"
done

deadline=$((SECONDS + 120))
until [[ $(window) == true ]]; do
    kill -0 "$pid" 2>/dev/null || fail "the studio exited before its window opened"
    ((SECONDS < deadline)) || fail "the studio's window never opened"
    sleep 0.5
done

# Quit as the menu, the Dock, and logging out do.
osascript -e 'tell application id "live.kixel.studio" to quit'
deadline=$((SECONDS + 60))
while kill -0 "$pid" 2>/dev/null; do
    ((SECONDS < deadline)) || fail "the studio did not quit when asked"
    sleep 0.1
done
pid=

# A show with an empty scene on program and the clip in a second scene,
# opened with a control socket and recording beside it. The clip plays for a
# second, from its start when it goes on program, so its scene goes on once
# recording runs.
show=$home/recorded/show.toml
mkdir -p "$home/recorded/recordings"
cp "$clip" "$home/recorded/clip.mkv"
cat >"$show" <<'TOML'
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
socket=$home/studio.sock
open -n "$app" --stdout "$recording_log" --stderr "$recording_log" --env HOME="$home" --env NO_COLOR=1 \
    --args --control "$socket" --recordings "$home/recorded/recordings" "$show"
deadline=$((SECONDS + 30))
until pid=$(pgrep -nfx "$executable --control $socket --recordings $home/recorded/recordings $show"); do
    ((SECONDS < deadline)) || fail "the recording studio never started"
    sleep 0.1
done
deadline=$((SECONDS + 120))
until [[ -S $socket ]]; do
    kill -0 "$pid" 2>/dev/null || fail "the recording studio exited before making its socket"
    ((SECONDS < deadline)) || fail "the recording studio never made its socket"
    sleep 0.1
done
ctl() {
    "$executable" ctl --socket "$socket" --reply 60s "$@"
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
deadline=$((SECONDS + 60))
while kill -0 "$pid" 2>/dev/null; do
    ((SECONDS < deadline)) || fail "the recording studio did not quit"
    sleep 0.1
done
pid=
recordings=("$home"/recorded/recordings/*.mp4)
((${#recordings[@]} == 1)) && [[ -f ${recordings[0]} ]] ||
    fail "the studio recorded ${#recordings[@]} files, not one: ${recordings[*]}"
"$verify" "${recordings[0]}"
echo "recorded and checked in $((SECONDS - started)) s"

crashed=
if [[ -d $reports ]]; then
    crashed=$(find "$reports" -name 'moq-studio*' -newer "$marker")
fi
[[ -z $crashed ]] || fail "the studio crashed: $crashed"
! grep -q 'panicked' "$log" "$recording_log" || fail "the studio panicked"
