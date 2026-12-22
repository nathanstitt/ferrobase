#!/bin/sh
# The top keys of "ferrobase" in an app's package.json are one list: `AppKey` in
# crates/ferrobase-config/src/app_keys.rs. The auth load refuses each other top key, so a reader that goes around the
# list can read a key that every start refuses. This check fails when the src/ of a crate, outside the files of the
# allow list below:
# - calls get, get_mut, contains_key, remove, entry, pointer or pointer_mut with the text "ferrobase" or "/ferrobase…";
# - indexes a value with ["ferrobase"] (an array `&["ferrobase"]` is not a read);
# - declares a field `ferrobase:` (a serde struct of package.json), or a serde `rename`/`alias` "ferrobase".
# Space inside the call or the brackets is allowed. A call over two lines is not found.
#
# Usage: tools/check-package-json-keys.sh [root]; the root is the repository by default.
set -eu

root=${1:-$(cd "$(dirname "$0")/.." && pwd)}

if [ ! -d "$root/crates" ]; then
    echo "error: $root/crates is not a directory" >&2
    exit 2
fi

# Each file that reads a key "ferrobase" that is not the one of an app's package.json.
allowed='
crates/ferrobase-config/src/app_keys.rs
crates/ferrobase-packages/src/set.rs
crates/ferrobase-packages/src/manifest.rs
'
# app_keys.rs: the one accessor.
# set.rs, manifest.rs: "ferrobase" is the peer name in the `peerVersions` of a package manifest, not the app's key.

# The key ends at the quote, or at the `/` of a pointer: "ferrobase_x" and "ferrobase-auth" are other keys.
call='\.(get|get_mut|contains_key|remove|entry|pointer|pointer_mut)[[:space:]]*\([[:space:]]*"/?ferrobase["/]'
index='[]A-Za-z0-9_)][[:space:]]*\[[[:space:]]*"ferrobase"[[:space:]]*\]'
field='^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?(r#)?ferrobase[[:space:]]*:([^:]|$)'
serde='(rename|alias)[[:space:]]*=[[:space:]]*"ferrobase"'

found=$(
    find "$root/crates" -path '*/src/*' -name '*.rs' -print |
        sort |
        while IFS= read -r file; do
            relative=${file#"$root"/}
            if printf '%s\n' "$allowed" | grep -qxF "$relative"; then
                continue
            fi
            # grep exits 1 when nothing matches; another failure is a line of the output, so the check fails.
            status=0
            hits=$(grep -nE -e "$call" -e "$index" -e "$field" -e "$serde" "$file") || status=$?
            if [ "$status" -gt 1 ]; then
                echo "$relative: cannot be read"
            elif [ -n "$hits" ]; then
                printf '%s\n' "$hits" | sed "s|^|$relative:|"
            fi
        done
)

if [ -n "$found" ]; then
    echo "$found" >&2
    echo "error: code reads a key of \"ferrobase\" in package.json around the one list; use ferrobase_config::app_key with an AppKey (crates/ferrobase-config/src/app_keys.rs)" >&2
    exit 1
fi
echo "each read of the ferrobase keys of package.json goes through the one list"
