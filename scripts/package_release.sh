#!/usr/bin/env bash
# package_release.sh — packs what a build has made into the archive of a release.
#
# Usage:
#   scripts/package_release.sh <tag> <target> <folder of the build> <output folder>
#
# The folder of the build has the two programs and a list of the parts of each
# (CycloneDX). The output is cave-runtime-<tag>-<target>.tar.gz and its SHA-256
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
  "$BUILT/cave-runtime" "$BUILT/cave-runtime.cdx.json"
  "$BUILT/cavectl" "$BUILT/cavectl.cdx.json"
  "$ROOT/README.md" "$ROOT/LICENSE" "$ROOT/NOTICE"
)
for file in "${FILES[@]}"; do
  [ -s "$file" ] || { echo "missing or empty: $file" >&2; exit 1; }
done

NAME=cave-runtime-$TAG-$TARGET
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/$NAME"
cp "${FILES[@]}" "$WORK/$NAME/"
chmod 755 "$WORK/$NAME/cave-runtime" "$WORK/$NAME/cavectl"

mkdir -p "$OUT"
tar -C "$WORK" -czf "$OUT/$NAME.tar.gz" "$NAME"
cd "$OUT"
# macOS has shasum only.
if command -v sha256sum >/dev/null; then sum=(sha256sum); else sum=(shasum -a 256); fi
"${sum[@]}" "$NAME.tar.gz" >"$NAME.tar.gz.sha256"
cat "$NAME.tar.gz.sha256"
