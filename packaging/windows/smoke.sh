#!/usr/bin/env bash
# Install the installer given as a user would, silently, and check that the
# studio it installs lists its devices, opens its window, and quits when asked;
# that Setup leaves a running studio alone; that installing again keeps the
# user's files; and that uninstalling removes what was installed and nothing
# else. Runs in Git Bash.
#
# A home folder of its own keeps it off this user's settings and Start menu,
# since Windows finds both through USERPROFILE. The entry in Windows' list of
# installed apps is the user's own, so it refuses to run beside an installed
# Studio. It checks no recording, as the other platforms' smoke tests do: the
# control socket they drive the studio through isn't supported on Windows.
set -euo pipefail

installer=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
packaging=$(cd "$(dirname "$0")" && pwd)

# Git Bash would otherwise take each /FLAG for a path.
export MSYS2_ARG_CONV_EXCL='*'

home=$(mktemp -d)
log=$home/studio.log
touch "$log"
pid=
# The registry key names the AppId, whose brace the script doubles.
app_id=$(sed -n 's/^AppId={//p' "$packaging/moq-studio.iss" | tr -d '\r')
key="HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\${app_id}_is1"
app=$home/AppData/Local/Programs/moq-studio
data=$home/AppData/Roaming/moq-studio
shortcut="$home/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/kixel.live Studio.lnk"

fail() {
    echo "$1" >&2
    exit 1
}

installed() {
    reg query "$key" >/dev/null 2>&1
}

[[ -n $app_id ]] || fail "the installer script names no AppId"
! installed || fail "Studio is already installed for this user; uninstall it first"

cleanup() {
    if [[ -n $pid ]]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    # Only this test's copy can be installed: it refused to start otherwise.
    if installed && [[ -f $app/unins000.exe ]]; then
        uninstall || true
    fi
    echo "--- the studio's log"
    cat "$log"
    for name in install refused upgrade uninstall; do
        if [[ -f $home/$name.log ]]; then
            echo "--- $name"
            tail -n 40 "$home/$name.log"
        fi
    done
    rm -rf "$home"
}
trap cleanup EXIT

USERPROFILE=$(cygpath -w "$home")
APPDATA=$USERPROFILE\\AppData\\Roaming
LOCALAPPDATA=$USERPROFILE\\AppData\\Local
export USERPROFILE APPDATA LOCALAPPDATA

setup() {
    "$installer" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART "/LOG=$(cygpath -w "$home/$1.log")"
}

uninstall() {
    "$app/unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART "/LOG=$(cygpath -w "$home/uninstall.log")"
}

# A checksum of every file of the user's own, which no step may change.
user_files() {
    (cd "$home" && find AppData/Roaming/moq-studio AppData/Local/Programs/moq-studio/notes.txt show.toml Videos \
        -type f -exec sha256sum {} + | sort -k 2)
}

setup install || fail "the installer failed"
[[ -f $app/moq-studio.exe ]] || fail "no studio was installed at $app"
"$app/moq-studio-vcam-setup.exe" --verify || fail "missing or mismatched virtual-camera files"
[[ -f $shortcut ]] || fail "the Start menu has no shortcut"
installed || fail "Windows does not list the studio as installed"
version=$(powershell -NoProfile -Command \
    "(Get-Item '$(cygpath -w "$app/moq-studio.exe")').VersionInfo.ProductVersion" | tr -d '\r')
[[ -n $version ]] || fail "the installed studio carries no version"
reg query "$key" /v DisplayVersion | grep -qF "$version" || fail "the installed studio is not version $version"

# A show not yet made, so the launch runs guided setup, which lists the
# devices, rather than opening the library.
NO_COLOR=1 "$app/moq-studio.exe" "$(cygpath -w "$home/show.toml")" >"$log" 2>&1 &
pid=$!
deadline=$((SECONDS + 300))
until grep -q 'listed devices' "$log"; do
    kill -0 "$pid" 2>/dev/null || fail "the studio exited before listing its devices"
    ((SECONDS < deadline)) || fail "the studio never listed its devices"
    sleep 0.1
done
listing=$(grep 'listed devices' "$log")
for kind in cameras displays windows audio; do
    [[ $listing == *"$kind=Ok("* ]] || fail "the studio could not list $kind"
done

window=$(cat "/proc/$pid/winpid")
deadline=$((SECONDS + 120))
until [[ $(powershell -NoProfile -Command "(Get-Process -Id $window).MainWindowTitle" | tr -d '\r') == "kixel.live Studio" ]]; do
    kill -0 "$pid" 2>/dev/null || fail "the studio exited before its window opened"
    ((SECONDS < deadline)) || fail "the studio's window never opened"
    sleep 0.5
done

# Both find the studio running, and stop rather than end a stream.
! setup refused || fail "the installer replaced a running studio"
! uninstall || fail "the uninstaller removed a running studio"
kill -0 "$pid" 2>/dev/null || fail "the installer or uninstaller ended a running studio"
[[ -f $app/moq-studio.exe ]] || fail "the uninstaller removed the files of a running studio"
installed || fail "the uninstaller took a running studio off Windows' list"

# Close the window, as its button, the taskbar, and signing out do.
powershell -NoProfile -Command "if (-not (Get-Process -Id $window).CloseMainWindow()) { exit 1 }" ||
    fail "the studio's window took no close"
deadline=$((SECONDS + 60))
while kill -0 "$pid" 2>/dev/null; do
    ((SECONDS < deadline)) || fail "the studio did not quit when its window closed"
    sleep 0.1
done
wait "$pid" || fail "the studio did not quit cleanly"
pid=
! grep -q 'panicked' "$log" || fail "the studio panicked"

# What a user leaves beside the settings and show the launch saved: a show in
# the app's storage, a browser profile, a recording, and a file of their own in
# the installed folder.
[[ -f $data/data/app.ron && -f $home/show.toml ]] || fail "the studio saved no settings or show"
mkdir -p "$data/data/browser" "$data/data/shows" "$home/Videos"
cp "$home/show.toml" "$data/data/shows/My Show.toml"
echo cookies >"$data/data/browser/Cookies"
echo recording >"$home/Videos/recording.mp4"
echo notes >"$app/notes.txt"
before=$(user_files)

setup upgrade || fail "installing over the installed studio failed"
"$app/moq-studio-vcam-setup.exe" --verify || fail "the upgraded camera files do not match"
[[ -f $app/moq-studio.exe ]] || fail "installing again left no studio"
[[ $(user_files) == "$before" ]] || fail "installing again changed the user's files"

uninstall || fail "the uninstaller failed"
! installed || fail "Windows still lists the studio as installed"
[[ ! -e $shortcut ]] || fail "the Start menu still has the shortcut"
# It exits just before its last file, itself, goes.
deadline=$((SECONDS + 30))
until [[ $(ls -A "$app") == notes.txt ]]; do
    ((SECONDS < deadline)) || fail "uninstalling left more than the user's file: $(ls -A "$app")"
    sleep 0.1
done
[[ $(user_files) == "$before" ]] || fail "uninstalling changed the user's files"
echo "installed, ran, upgraded, and uninstalled moq-studio $version"
