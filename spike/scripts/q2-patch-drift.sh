#!/bin/sh
# q2-patch-drift.sh [builtInDepPatches.ts] — compares One's list of node_modules patches with the list
# that Ferrobase reviewed (spike/patches/one-dep-patches.lock). Each entry of One's `builtInDepPatches`
# array is one block of text; the check hashes each block. Exit 0 only when One has the same modules
# with the same text. A new, removed or changed patch is printed and the exit code is 1.
# No Node: plain text processing of One's TypeScript source (vxrn ships `src/`).
# Write a new lock (after a review): q2-patch-drift.sh <file> --write
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="${1:-$ROOT/fixture/node_modules/vxrn/src/patches/builtInDepPatches.ts}"
LOCK="$ROOT/patches/one-dep-patches.lock"
[ -f "$SRC" ] || { echo "error: $SRC not found"; exit 2; }
CURRENT=$(mktemp "${TMPDIR:-/tmp}/drift.XXXXXX")
# A block starts at a line "  {" (2-space indent: one array entry) and runs to the line before the next
# such line or the end of the array ("]"). Template strings inside a patch can hold "  }" lines, so the
# end of a block is not searched for. Comments between entries belong to the block before them.
DIR=$(mktemp -d "${TMPDIR:-/tmp}/drift-blocks.XXXXXX")
awk -v dir="$DIR" '
    /^\]/ { inblock = 0 }
    /^  \{$/ { inblock = 1; i++; file = sprintf("%s/%03d", dir, i) }
    inblock { print > file }
' "$SRC"
for f in "$DIR"/*; do
    module=$(grep -oE "module: '[^']+'" "$f" | head -1 | sed "s/module: '//; s/'$//")
    printf '%s\t%s\t%s\n' "$module" "$(shasum -a 256 "$f" | cut -c1-16)" "$(wc -l < "$f" | tr -d ' ')"
done > "$CURRENT"
rm -rf "$DIR"
[ -s "$CURRENT" ] || { echo "error: no patch blocks found in $SRC"; exit 2; }
if [ "$2" = "--write" ]; then
    { echo "# One's builtInDepPatches (module, sha256 prefix of the block, lines). Written by q2-patch-drift.sh --write."; cat "$CURRENT"; } > "$LOCK"
    echo "wrote $LOCK ($(wc -l < "$CURRENT" | tr -d ' ') patches)"; rm -f "$CURRENT"; exit 0
fi
STATUS=0
grep -v '^#' "$LOCK" | cut -f1,2 | sort > "$CURRENT.lock"
cut -f1,2 "$CURRENT" | sort > "$CURRENT.now"
for module in $(cut -f1 "$CURRENT.lock" "$CURRENT.now" | sort -u); do
    old=$(awk -F'\t' -v m="$module" '$1 == m { print $2 }' "$CURRENT.lock")
    new=$(awk -F'\t' -v m="$module" '$1 == m { print $2 }' "$CURRENT.now")
    if [ -z "$new" ]; then echo "REMOVED by One: $module"; STATUS=1
    elif [ -z "$old" ]; then echo "NEW in One: $module ($(awk -F'\t' -v m="$module" '$1 == m { print $3 }' "$CURRENT") lines)"; STATUS=1
    elif [ "$old" != "$new" ]; then echo "CHANGED in One: $module"; STATUS=1
    fi
done
echo "One: $(wc -l < "$CURRENT.now" | tr -d ' ') patches; reviewed: $(wc -l < "$CURRENT.lock" | tr -d ' '); drift: $([ $STATUS = 0 ] && echo none || echo yes)"
rm -f "$CURRENT" "$CURRENT.lock" "$CURRENT.now"
exit $STATUS
