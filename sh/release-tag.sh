#!/usr/bin/env bash
set -euo pipefail

mode=$1
version=$2
sha=$3
tag=v$version
ref=refs/tags/$tag
run_url=$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID

if [[ "$mode" != check && "$mode" != claim ]]; then
    echo "expected check or claim, got $mode" >&2
    exit 1
fi
if [[ -z "$version" ]] || ! git check-ref-format "$ref"; then
    echo "invalid release version: $version" >&2
    exit 1
fi

echo "Checking release $tag for build $sha"
# GraphQL variables are passed separately from the query.
# shellcheck disable=SC2016
state=$(gh api graphql \
    -f owner="${GITHUB_REPOSITORY%/*}" -f repo="${GITHUB_REPOSITORY#*/}" \
    -f tag="$tag" -f ref="$ref" -f query='
		query($owner: String!, $repo: String!, $tag: String!, $ref: String!) {
			repository(owner: $owner, name: $repo) {
				release(tagName: $tag) { id }
				ref(qualifiedName: $ref) {
					target { ... on Tag { message target { oid } } }
				}
			}
		}' | jq -er --arg run "$run_url" --arg sha "$sha" '
			.data.repository // error("cannot read release repository")
			| if .release != null then "released"
			  elif .ref == null then "unused"
			  elif ((.ref.target.message // "") | rtrimstr("\n")) == $run
			       and .ref.target.target.oid == $sha then "owned"
			  else "tagged"
			  end
		')

case "$state" in
    released)
        echo "::error::A GitHub release for $tag already exists" >&2
        exit 1
        ;;
    owned | tagged)
        if [[ "$state" == owned && "$GITHUB_RUN_ATTEMPT" -gt 1 ]]; then
            echo "Reusing $tag from this workflow run"
            exit 0
        fi
        echo "::error::Git tag $tag already exists" >&2
        exit 1
        ;;
esac

if [[ "$mode" == claim ]]; then
    # The annotated tag records the run that claimed it and the exact build SHA.
    # Creating the ref fails if another writer took the tag after the read.
    object=$(gh api --method POST "repos/$GITHUB_REPOSITORY/git/tags" \
        -f tag="$tag" -f object="$sha" -f type=commit -f message="$run_url" \
        -f 'tagger[name]=github-actions[bot]' \
        -f 'tagger[email]=41898282+github-actions[bot]@users.noreply.github.com' --jq .sha)
    gh api --method POST "repos/$GITHUB_REPOSITORY/git/refs" \
        -f ref="$ref" -f sha="$object" --jq .ref
fi
