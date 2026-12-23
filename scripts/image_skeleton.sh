#!/bin/sh
# image_skeleton.sh — the workspace without its code, for the Dockerfile.
#
# Usage: scripts/image_skeleton.sh <sources> <output folder>
#
# The output has every Cargo.toml, Cargo.lock, and an empty program in the place
# of every file that cargo starts to compile from. Building it compiles the
# dependencies and nothing of ours, and it is the same after a change in the
# code: so the image keeps that layer until the dependencies change.

set -eu

[ $# -eq 2 ] || { echo "usage: $0 <sources> <output folder>" >&2; exit 2; }
mkdir -p "$2"
to=$(cd "$2" && pwd)
cd "$1"

cp Cargo.toml Cargo.lock "$to/"
find crates tools -name target -prune -o -type f \( \
    -name Cargo.toml -o -path '*/src/lib.rs' -o -path '*/src/main.rs' \
    -o -path '*/src/bin/*.rs' -o -name build.rs \) -print |
while IFS= read -r file; do
    mkdir -p "$to/${file%/*}"
    case $file in
        *.rs) echo 'fn main() {}' >"$to/$file" ;;
        *) cp "$file" "$to/$file" ;;
    esac
done
