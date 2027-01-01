#!/bin/sh
# Runs the commit-msg rules over commits that already exist.
#
#   check-commits.sh                what this branch adds to origin/master, or all of history
#   check-commits.sh <rev>..<rev>   any range or revision git rev-list understands
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
hook=$root/.githooks/commit-msg

if [ "$#" -gt 0 ] && [ -n "$1" ]; then
    range=$1
elif git rev-parse --verify --quiet origin/master >/dev/null; then
    range=origin/master..HEAD
else
    range=HEAD
fi

# A bad range must fail here, not read as "no commits".
commits=$(git rev-list --reverse --end-of-options "$range" --)

tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT

checked=0
failed=0
for commit in $commits; do
    checked=$((checked + 1))
    short=$(git rev-parse --short "$commit")
    git show -s --format=%B "$commit" >"$tmp"
    if ! "$hook" --raw "$tmp"; then
        printf '    in %s\n' "$short" >&2
        failed=$((failed + 1))
    fi
    if git show -s --format='%ae %ce' "$commit" | grep -qiE '@(anthropic|openai)\.com'; then
        printf 'commit rejected: an AI vendor is the author or committer\n    in %s\n' "$short" >&2
        failed=$((failed + 1))
    fi
done

if [ "$failed" -gt 0 ]; then
    printf '%s problem(s) in %s commit(s) of %s\n' "$failed" "$checked" "$range" >&2
    exit 1
fi
printf '%s commit(s) ok in %s\n' "$checked" "$range"
