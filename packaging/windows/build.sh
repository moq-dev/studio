#!/usr/bin/env bash
# Build moq-studio with the `release` feature and pack it into an installer at
# the path given, unsigned. Runs in Git Bash, and needs cargo, Visual Studio's
# C++ tools, curl, and jq.
set -euo pipefail

installer=$1
packaging=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$(dirname "$installer")"
output=$(cd "$(dirname "$installer")" && pwd)
cd "$packaging/../.."

fail() {
    echo "$1" >&2
    exit 1
}

# The installer's compiler, unpacked in portable mode, which writes nothing
# outside its directory: no registry keys, shortcuts, or file associations.
# Its license allows commercial use (license.txt beside it).
inno_version=7.1.1
inno_sha256=8a5a6711c3766a6e5fb74f280ba0e3551e719ce94538d901fdbd1f8f9920b3f0
inno=$PWD/.tmp/inno-$inno_version
if [[ ! -f $inno/ISCC.exe ]]; then
    mkdir -p .tmp
    setup=$(mktemp -d -p .tmp)
    trap 'rm -rf "$setup"' EXIT
    curl -fsSL -o "$setup/inno.exe" \
        "https://github.com/jrsoftware/issrc/releases/download/is-${inno_version//./_}/innosetup-$inno_version-x64.exe"
    echo "$inno_sha256 *$setup/inno.exe" | sha256sum -c
    # Git Bash would otherwise take each /FLAG for a path.
    MSYS2_ARG_CONV_EXCL='*' "$setup/inno.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CURRENTUSER /PORTABLE=1 \
        "/DIR=$(cygpath -w "$inno")"
fi

# The C runtime linked in, since a fresh Windows lacks Visual C++'s DLLs.
export RUSTFLAGS="-C target-feature=+crt-static"
json=$(cargo build --locked --release -p moq-studio --bin moq-studio --features release \
    --message-format=json-render-diagnostics)
executable=$(jq -r 'select(.reason == "compiler-artifact" and .target.name == "moq-studio" and .executable != null) | .executable' <<<"$json")
# Build the camera as a top-level library and pin the exact DLL the UAC
# helper is allowed to install. The helper never loads it to register it.
camera=$(cargo build --locked --release -p moq-studio-vcam --lib --message-format=json-render-diagnostics)
vcam=$(jq -r 'select(.reason == "compiler-artifact" and .target.name == "moq_studio_vcam") | .filenames[]? | select(test("\\.dll$"))' <<<"$camera")
[[ -f $vcam ]] || fail "no virtual-camera DLL"
digest=$(sha256sum <"$vcam")
vcam_hash=$vcam.sha256
printf '%s\n' "${digest%% *}" >"$vcam_hash"
helper=$(cargo build --locked --release -p moq-studio-vcam \
    --bin moq-studio-vcam-setup --message-format=json-render-diagnostics)
vcam_setup=$(jq -r 'select(.reason == "compiler-artifact" and .target.name == "moq-studio-vcam-setup" and .executable != null) | .executable' <<<"$helper")
[[ -f $vcam_setup ]] || fail "no virtual-camera setup helper"
"$vcam_setup" --verify || fail "the virtual-camera helper and DLL do not match"
# The build script's output, which holds the icon it drew.
out=$(jq -r 'select(.reason == "build-script-executed" and (.package_id | test("/rs/moq-studio#"))) | .out_dir' <<<"$json")
version=$(cargo metadata --locked --no-deps --format-version 1 | jq -r '.packages[] | select(.name == "moq-studio") | .version')
[[ -f $executable && -f $vcam && -f $vcam_hash && -f $out/moq-studio.ico && -n $version ]] || fail "the build left no executable, virtual-camera DLL, digest, icon, or version"
# A DLL is named in the executable that needs it. A runner has these, so
# launching there would not notice.
for binary in "$executable" "$vcam" "$vcam_setup"; do
    ! grep -aqiE '(vcruntime|msvcp)[0-9_]+\.dll' "$binary" || fail "$binary needs Visual C++'s runtime DLLs"
done

MSYS2_ARG_CONV_EXCL='*' "$inno/ISCC.exe" /Qp "/DVersion=$version" "/DExe=$executable" "/DVcam=$vcam" "/DIcon=$out\\moq-studio.ico" \
    "/DVcamHash=$vcam_hash" \
    "/DVcamSetup=$vcam_setup" \
    "/O$(cygpath -w "$output")" "/F$(basename "$installer" .exe)" "$(cygpath -w "$packaging/moq-studio.iss")"
