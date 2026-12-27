#!/usr/bin/env bash
# Build moq-studio with the `release` feature and pack it into an installer at
# the path given, unsigned. Runs in Git Bash, and needs cargo, Visual Studio's
# C++ tools, llvm-readobj, curl, and jq.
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
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C target-feature=+crt-static"
json=$(cargo build --locked --release -p moq-studio --bin moq-studio --features release \
    --message-format=json-render-diagnostics)
executable=$(jq -r 'select(.reason == "compiler-artifact" and .target.name == "moq-studio" and .executable != null) | .executable' <<<"$json")
# The build script's output, which holds the icon it drew.
out=$(jq -r 'select(.reason == "build-script-executed" and (.package_id | test("/rs/moq-studio#"))) | .out_dir' <<<"$json")
version=$(cargo metadata --locked --no-deps --format-version 1 | jq -r '.packages[] | select(.name == "moq-studio") | .version')
[[ -f $executable && -f $out/moq-studio.ico && -n $version ]] || fail "the build left no executable, icon, or version"
# The runner has the redistributable installed, so launching there would
# miss a dynamic dependency. Check the imported DLLs, including delay loads.
imports=$(llvm-readobj --coff-imports "$executable" | awk '$1 == "Name:" { print $2 }')
[[ -n $imports ]] || fail "could not read DLL imports from $executable"
if grep -Ei '^(vcruntime|msvcp[0-9]|msvcr[0-9]|concrt|ucrtbase|api-ms-win-crt-).*\.dll' <<<"$imports"; then
    fail "$executable needs Visual C++'s runtime DLLs"
fi

MSYS2_ARG_CONV_EXCL='*' "$inno/ISCC.exe" /Qp "/DVersion=$version" "/DFileVersion=${version%%[-+]*}" \
    "/DExe=$executable" "/DIcon=$out\\moq-studio.ico" \
    "/O$(cygpath -w "$output")" "/F$(basename "$installer" .exe)" "$(cygpath -w "$packaging/moq-studio.iss")"
