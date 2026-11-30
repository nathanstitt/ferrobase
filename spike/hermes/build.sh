#!/bin/sh
# build.sh <git tag> — builds the Hermes compiler (hermesc) for one Hermes tag and stores it by bytecode version.
set -e
TAG="$1"; ROOT="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$ROOT/bin"
[ -d "$ROOT/src-$TAG" ] || git clone --quiet --depth 1 --branch "$TAG" https://github.com/facebook/hermes "$ROOT/src-$TAG"
START=$(date +%s)
cmake -S "$ROOT/src-$TAG" -B "$ROOT/build-$TAG" -G Ninja -DCMAKE_BUILD_TYPE=Release > "$ROOT/build-$TAG.log" 2>&1
cmake --build "$ROOT/build-$TAG" --target hermesc >> "$ROOT/build-$TAG.log" 2>&1
echo 'var x = 1;' > "$ROOT/probe.js"
"$ROOT/build-$TAG/bin/hermesc" -emit-binary -out "$ROOT/probe.hbc" "$ROOT/probe.js"
# the bytecode version is the little-endian u32 at byte offset 8 of the file
VERSION=$(od -A n -t u4 -j 8 -N 4 "$ROOT/probe.hbc" | tr -d ' ')
cp "$ROOT/build-$TAG/bin/hermesc" "$ROOT/bin/hermesc-$VERSION"
strip "$ROOT/bin/hermesc-$VERSION"
echo "built hermesc-$VERSION from $TAG in $(( $(date +%s) - START )) s, $(wc -c < "$ROOT/bin/hermesc-$VERSION") bytes"
