#!/usr/bin/env bash
# draft_release.sh — puts the archives of a tag and their sums on a draft release.
#
# Usage: GH_REPO=<owner>/<name> scripts/draft_release.sh <tag> <folder of the archives>
#
# Every archive has to be there and to have the sum beside it, and the tag may
# have no release yet, a draft included. It needs gh, with a token that may write
# releases: without that GitHub does not show drafts.

set -euo pipefail

[ $# -eq 2 ] || { echo "usage: $0 <tag> <folder of the archives>" >&2; exit 2; }
TAG=$1
export TAG
cd "$2"

files=()
for target in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu aarch64-apple-darwin; do
  archive=cave-runtime-$TAG-$target.tar.gz
  sha256sum -c "$archive.sha256"
  files+=("$archive" "$archive.sha256")
done

there=$(gh api --paginate "repos/$GH_REPO/releases?per_page=100" --jq '.[] | select(.tag_name == env.TAG) | .html_url')
[ -z "$there" ] || { echo "$TAG has a release: $there" >&2; exit 1; }
gh release create "$TAG" --verify-tag --draft --generate-notes --title "Cave Runtime $TAG" "${files[@]}" || {
  echo "$TAG may have a draft now that is not complete: delete the draft before this runs again" >&2
  exit 1
}
