#!/usr/bin/env bash
# check_release_version.sh — the programs of a release say the version of its tag.
#
# Usage: scripts/check_release_version.sh <tag> <program>...
#
# For the tag v1.2.3 the last word of `<program> --version` has to be 1.2.3. It
# comes from `version` in Cargo.toml, which has to change before the tag is set.
#
# Exit 0 = it is, 1 = it is not, 2 = wrong usage.

set -euo pipefail

[ $# -ge 2 ] || { echo "usage: $0 <tag> <program>..." >&2; exit 2; }
TAG=$1
shift
for program in "$@"; do
  said=$("$program" --version) || { echo "$program --version does not work" >&2; exit 1; }
  [ "v${said##* }" = "$TAG" ] || { echo "the tag is $TAG, and $program says '$said'" >&2; exit 1; }
  echo "$said"
done
