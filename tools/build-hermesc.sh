#!/usr/bin/env bash
# Builds the Hermes compiler (hermesc) that the ferrobase binary embeds, into target/hermesc/hermesc, and the
# Hermes VM of the same commit for the host, into target/hermesc/hermes. Only the tests use the VM (they run a
# native dev bundle in it, crates/ferrobase-build/tests/native_dev_facts.rs); the binary does not embed it.
#
# Needs git, CMake, Ninja and a C++ compiler. Works on macOS and Linux. The VM needs nothing more than the
# compiler: the configure step of Hermes finds ICU for both, on Linux (macOS uses the system's). A second run,
# with the compiler present and of the right bytecode version and the VM present, does nothing and exits 0.
# Then build ferrobase again (crates/ferrobase/build.rs embeds the file; FERROBASE_HERMESC names another one).
#
# The compiler is in target/, so `cargo clean` deletes it: run this script again after a `cargo clean`.
# After a successful build the script deletes the Hermes source and build trees (about 260 MB); only the
# compiler is needed, and a later run with the compiler present does nothing. After a failed build it keeps
# them, so that you can read the log; delete them as the error says to start again from a clean tree.
#
# Cargo does not watch a compiler that is not there (a watch on a missing file would rebuild ferrobase on
# every build), and it compares modification times only. So crates/ferrobase/build.rs watches the stamp
# target/hermesc/hermesc.stamp, which holds the tag, the commit and the SHA-256 of the compiler. The script
# writes the stamp only when its content changes: after it installs a compiler, or when the stamp does not
# match the compiler that is present. Then the next build of ferrobase embeds the compiler. A run with
# nothing to do writes nothing, and the next build of ferrobase is fresh. A compiler that you put at
# target/hermesc/hermesc by hand is seen after you run this script. The script changes no tracked file.
#
# TAG and COMMIT must equal HERMES_TAG and HERMES_COMMIT in crates/ferrobase-build/src/native/hermes.rs
# (a test compares them). A clone whose tag points to another commit is refused: the tag moved.
set -euo pipefail

TAG="hermes-v260318099.0.4"
COMMIT="d412d3bd851278712c20cca25d094e32641a0465"
BYTECODE_VERSION=99

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIR="$ROOT/target/hermesc"
SRC="$DIR/src"
BUILD="$DIR/build"
OUT="$DIR/hermesc"
TMP="$OUT.tmp"
VM="$DIR/hermes"
VM_TMP="$VM.tmp"
STAMP="$DIR/hermesc.stamp"
STAMP_TMP="$STAMP.tmp"

# The unfinished compiler, VM and stamp are removed on every exit (each probe removes its own directory).
trap 'rm -f "$TMP" "$VM_TMP" "$STAMP_TMP"' EXIT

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

# Compiles a small file with the compiler $1 and prints the bytecode version that it writes. It runs in
# a subshell, whose own trap removes the probe directory on every exit (an interrupt too).
probe() (
    work="$(mktemp -d "$DIR/probe.XXXXXX")"
    trap 'rm -rf "$work"' EXIT
    echo 'var x = 1;' > "$work/probe.js"
    if (cd "$work" && "$1" -emit-binary -out probe.hbc probe.js) > /dev/null 2>&1; then
        bytecode_version "$work/probe.hbc"
    else
        echo "none"
    fi
)

# Runs a small script in the VM $1 and prints what it prints (42 for a VM that works), or "none".
vm_probe() (
    work="$(mktemp -d "$DIR/probe.XXXXXX")"
    trap 'rm -rf "$work"' EXIT
    echo 'print(6 * 7);' > "$work/probe.js"
    "$1" "$work/probe.js" 2> /dev/null || echo "none"
)

mkdir -p "$DIR"

sha256() {
    if command -v sha256sum > /dev/null; then
        sha256sum "$1" | cut -d' ' -f1
    else
        shasum -a 256 "$1" | cut -d' ' -f1
    fi
}

# Writes the stamp that crates/ferrobase/build.rs watches, only when its content changes (see the top of
# this file). A write that is not needed would make Cargo build ferrobase again for nothing.
write_stamp() {
    local content
    content="$(printf '%s\n%s\n%s' "$TAG" "$COMMIT" "$(sha256 "$OUT")")"
    if [ -f "$STAMP" ] && [ "$(cat "$STAMP")" = "$content" ]; then
        return
    fi
    printf '%s\n' "$content" > "$STAMP_TMP"
    mv "$STAMP_TMP" "$STAMP"
}

if [ -x "$OUT" ] && [ "$(probe "$OUT")" = "$BYTECODE_VERSION" ] && [ -x "$VM" ] && [ "$(vm_probe "$VM")" = 42 ]; then
    write_stamp
    echo "$OUT and $VM are present (bytecode version $BYTECODE_VERSION, $TAG); nothing to do"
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
HEAD="$(git -C "$SRC" rev-parse HEAD)"
if [ "$HEAD" != "$COMMIT" ]; then
    echo "error: the tag $TAG is at commit $HEAD, not $COMMIT: the tag moved. Check the Hermes release; to accept it, change COMMIT here and HERMES_COMMIT in crates/ferrobase-build/src/native/hermes.rs, and delete $SRC" >&2
    exit 1
fi

LOG="$DIR/build.log"
if ! { cmake -S "$SRC" -B "$BUILD" -G Ninja -DCMAKE_BUILD_TYPE=Release && cmake --build "$BUILD" --target hermesc hermes; } > "$LOG" 2>&1; then
    tail -n 40 "$LOG" >&2
    echo "error: the Hermes build failed; the whole log is $LOG. To start again from a clean build, delete $BUILD (rm -rf \"$BUILD\") and run this script again" >&2
    exit 1
fi

cp "$BUILD/bin/hermesc" "$TMP"
strip "$TMP"
chmod 0755 "$TMP"
VERSION="$(probe "$TMP")"
if [ "$VERSION" != "$BYTECODE_VERSION" ]; then
    echo "error: the compiler of $TAG writes bytecode version $VERSION, not $BYTECODE_VERSION" >&2
    exit 1
fi
cp "$BUILD/bin/hermes" "$VM_TMP"
strip "$VM_TMP"
chmod 0755 "$VM_TMP"
if [ "$(vm_probe "$VM_TMP")" != 42 ]; then
    echo "error: the VM of $TAG does not run a script that prints 42" >&2
    exit 1
fi
mv "$TMP" "$OUT"
mv "$VM_TMP" "$VM"
write_stamp
rm -rf "$SRC" "$BUILD"

echo "built $OUT and $VM from $TAG (bytecode version $VERSION) in $(( $(date +%s) - START )) s, $(wc -c < "$OUT" | tr -d ' ') and $(wc -c < "$VM" | tr -d ' ') bytes; the source and build trees are deleted"
