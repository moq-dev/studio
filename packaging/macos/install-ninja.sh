#!/usr/bin/env bash
# Use the same Ninja for CEF's C++ wrapper on every macOS runner.
set -euo pipefail

directory=$(mktemp -d)
cd "$directory"
curl -fsSL -o ninja-mac.zip https://github.com/ninja-build/ninja/releases/download/v1.13.2/ninja-mac.zip
echo "c99048673aa765960a99cf10c6ddb9f1fad506099ff0a0e137ad8960a88f321b  ninja-mac.zip" | shasum -a 256 -c
unzip -q ninja-mac.zip ninja
echo "$directory" >>"$GITHUB_PATH"
