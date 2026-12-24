#!/usr/bin/env bash
# package_release.sh — packs what a build has made into the archive of a release.
#
# Usage:
#   scripts/package_release.sh <tag> <target> <folder of the build> <output folder>
#
# The folder of the build has the two programs, and for each a list of its parts
# (CycloneDX) and the texts of their licences. The output is cave-runtime-<tag>-<target>.tar.gz and its SHA-256
# sum, in the form `sha256sum -c` and `shasum -c` read. Each file has to be
# there and not be empty; otherwise it ends with 1 and writes nothing.

set -euo pipefail

[ $# -eq 4 ] || { echo "usage: $0 <tag> <target> <folder of the build> <output folder>" >&2; exit 2; }
TAG=$1 TARGET=$2 BUILT=$3 OUT=$4
for part in "$TAG" "$TARGET"; do
  # Both are part of a file name.
  [[ $part =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || { echo "not a tag or a target: '$part'" >&2; exit 2; }
done
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

FILES=(
  "$BUILT/cave-runtime" "$BUILT/cave-runtime.cdx.json" "$BUILT/cave-runtime.licenses.html"
  "$BUILT/cavectl" "$BUILT/cavectl.cdx.json" "$BUILT/cavectl.licenses.html"
  "$ROOT/README.md" "$ROOT/LICENSE" "$ROOT/NOTICE"
)
for file in "${FILES[@]}"; do
  [ -s "$file" ] || { echo "missing or empty: $file" >&2; exit 1; }
done
[ -d "$ROOT/LICENSES" ] || { echo "missing: $ROOT/LICENSES" >&2; exit 1; }

NAME=cave-runtime-$TAG-$TARGET
mkdir -p "$OUT"
# In the output folder, so that the last step is a change of name.
WORK=$(mktemp -d "$OUT/.packing.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/$NAME"
cp "${FILES[@]}" "$WORK/$NAME/"
cp -R "$ROOT/LICENSES" "$WORK/$NAME/"
chmod 755 "$WORK/$NAME/cave-runtime" "$WORK/$NAME/cavectl"

# The files of an archive belong to root. macOS has another tar, and shasum only.
if tar --version | grep -q GNU; then owner=(--owner=0 --group=0); else owner=(--uid 0 --gid 0); fi
if command -v sha256sum >/dev/null; then sum=(sha256sum); else sum=(shasum -a 256); fi
(
  cd "$WORK"
  tar "${owner[@]}" --numeric-owner -czf "$NAME.tar.gz" "$NAME"
  "${sum[@]}" "$NAME.tar.gz" >"$NAME.tar.gz.sha256"
)
mv "$WORK/$NAME.tar.gz" "$WORK/$NAME.tar.gz.sha256" "$OUT/"
cat "$OUT/$NAME.tar.gz.sha256"
