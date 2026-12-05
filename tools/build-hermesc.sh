#!/usr/bin/env bash
# Builds the Hermes compiler (hermesc) that the ferrobase binary embeds, into target/hermesc/hermesc.
#
# Needs git, CMake, Ninja and a C++ compiler. Works on macOS and Linux. A second run, with the compiler
# present and of the right bytecode version, does nothing and exits 0. Then build ferrobase again
# (crates/ferrobase/build.rs embeds the file; FERROBASE_HERMESC names another one).
#
# Cargo does not watch a compiler that is not there (a watch on a missing file would rebuild ferrobase on
# every build), and it compares modification times only. So each run, also one with nothing to do, touches
# crates/ferrobase/build.rs, and the next build of ferrobase embeds the compiler. A compiler that you put
# at target/hermesc/hermesc by hand (or with an old time, `cp -p`) is seen after you run this script or
# touch crates/ferrobase/build.rs.
#
# The tag must equal HERMES_TAG in crates/ferrobase-build/src/native/hermes.rs (a test compares them).
set -euo pipefail

TAG="hermes-v260318099.0.4"
BYTECODE_VERSION=99

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIR="$ROOT/target/hermesc"
SRC="$DIR/src"
BUILD="$DIR/build"
OUT="$DIR/hermesc"

# The bytecode version of a compiled file: the little-endian u32 at byte offset 8.
bytecode_version() {
    local bytes
    read -r -a bytes <<< "$(od -A n -t u1 -j 8 -N 4 "$1")"
    if [ "${#bytes[@]}" -ne 4 ]; then
        echo "none"
        return
    fi
    echo $(( bytes[0] + (bytes[1] << 8) + (bytes[2] << 16) + (bytes[3] << 24) ))
}

# Compiles a small file with the compiler $1 and prints the bytecode version that it writes.
probe() {
    local work
    work="$(mktemp -d "$DIR/probe.XXXXXX")"
    echo 'var x = 1;' > "$work/probe.js"
    if (cd "$work" && "$1" -emit-binary -out probe.hbc probe.js) > /dev/null 2>&1; then
        bytecode_version "$work/probe.hbc"
    else
        echo "none"
    fi
    rm -rf "$work"
}

mkdir -p "$DIR"

# Makes Cargo run crates/ferrobase/build.rs again at the next build (see the top of this file).
mark_for_cargo() {
    touch "$ROOT/crates/ferrobase/build.rs"
}

if [ -x "$OUT" ] && [ "$(probe "$OUT")" = "$BYTECODE_VERSION" ]; then
    mark_for_cargo
    echo "$OUT is present (bytecode version $BYTECODE_VERSION, $TAG); nothing to do"
    exit 0
fi

START=$(date +%s)

# A source tree of another tag (or a broken clone) is cloned again.
if [ -d "$SRC" ] && [ "$(git -C "$SRC" describe --tags --exact-match 2> /dev/null || true)" != "$TAG" ]; then
    rm -rf "$SRC" "$BUILD"
fi
if [ ! -d "$SRC" ]; then
    git -c advice.detachedHead=false clone --quiet --depth 1 --branch "$TAG" https://github.com/facebook/hermes "$SRC"
fi

LOG="$DIR/build.log"
if ! { cmake -S "$SRC" -B "$BUILD" -G Ninja -DCMAKE_BUILD_TYPE=Release && cmake --build "$BUILD" --target hermesc; } > "$LOG" 2>&1; then
    tail -n 40 "$LOG" >&2
    echo "error: the Hermes build failed; the whole log is $LOG" >&2
    exit 1
fi

TMP="$OUT.tmp"
cp "$BUILD/bin/hermesc" "$TMP"
strip "$TMP"
chmod 0755 "$TMP"
VERSION="$(probe "$TMP")"
if [ "$VERSION" != "$BYTECODE_VERSION" ]; then
    rm -f "$TMP"
    echo "error: the compiler of $TAG writes bytecode version $VERSION, not $BYTECODE_VERSION" >&2
    exit 1
fi
mv "$TMP" "$OUT"
mark_for_cargo

echo "built $OUT from $TAG (bytecode version $VERSION) in $(( $(date +%s) - START )) s, $(wc -c < "$OUT" | tr -d ' ') bytes"
