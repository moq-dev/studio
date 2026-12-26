#!/usr/bin/env bash
# An ignored test runs only if a recipe's nextest filter selects it, so fail on
# one the filter of the `just` recipe its reason names misses, or, whatever its
# reason, that no recipe's filter selects. `$1` is the features to build with.
#
# A recipe's filter is the justfile's `<recipe>_filter`. This checks only tests
# this platform builds, with those features: one behind a feature its recipe
# leaves off passes here but never runs, so give it a line of its own in the
# recipe, as the PipeWire test has. `check-ignore-recipes.sh` checks the recipes
# exist.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

# Benchmarks run by hand, and the process a test starts and kills.
exempt='test(/(^|::)bench::/) | (binary(browser) & test(=a_studio_that_dies))'

# Each test naming a recipe, as `recipe file function`. A macro fills in the
# names of its tests, so its recipe has to run every ignored test of the file.
# Tracked files only, so the moq submodule is skipped.
# shellcheck disable=SC2016 # The `$`s are awk's.
named=$(git grep -lzE '#\[ignore' -- '*.rs' | xargs -0 awk '
    FNR == 1 { reason = "" }
    /#\[ignore/ { reason = $0; next }
    reason != "" && match($0, /fn [$]?[[:alnum:]_]+/) {
        name = substr($0, RSTART + 3, RLENGTH - 3)
        if (name ~ /^[$]/) name = ".*"
        while (match(reason, /(^|[^[:alnum:]_])just [[:alnum:]_-]+/)) {
            recipe = substr(reason, RSTART, RLENGTH)
            sub(/.*just /, "", recipe)
            print recipe, FILENAME, name
            reason = substr(reason, RSTART + RLENGTH)
        }
        reason = ""
    }
' | sort -u)
[[ $named ]] || {
    echo "check-ignored-tests: found no ignored test naming a recipe" >&2
    exit 1
}

union=''
missed=''
while read -r recipe; do
    filter=$(just --evaluate "${recipe//-/_}_filter")
    union+="($filter) | "
    while read -r file; do
        names=$(awk -v recipe="$recipe" -v file="$file" '$1 == recipe && $2 == file { print $3 }' <<<"$named" | paste -sd '|' -)
        [[ $file =~ ^rs/([^/]+)/(src|tests)/(.+)\.rs$ ]] || {
            echo "check-ignored-tests: $file is in no crate" >&2
            exit 1
        }
        # The module path the file gives its tests.
        scope="package(=${BASH_REMATCH[1]})"
        module=${BASH_REMATCH[3]}
        if [[ ${BASH_REMATCH[2]} == tests ]]; then
            scope+=" & binary(=$module)"
            module=''
        else
            [[ $module == main || $module == lib ]] && module=''
            module=${module%/mod}
            module=${module:+${module//\//::}::}
        fi
        missed+="(($scope & test(/^$module(.*::)?($names)\$/)) - ($filter)) | "
    done < <(awk -v recipe="$recipe" '$1 == recipe { print $2 }' <<<"$named" | sort -u)
done < <(cut -d ' ' -f 1 <<<"$named" | sort -u)

lost=$(cargo nextest list --locked --workspace --features "$1" --run-ignored only --message-format oneline \
    -E "$missed(all() - ($union$exempt))")
[[ -z $lost ]] && exit
{
    echo "check-ignored-tests: the justfile's filters miss these ignored tests, so nothing runs them:"
    echo "$lost"
} >&2
exit 1
