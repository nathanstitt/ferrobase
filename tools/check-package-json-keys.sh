#!/bin/sh
# The top keys of "ferrobase" in an app's package.json are one list: `AppKey` in
# crates/ferrobase-config/src/app_keys.rs. The auth load refuses each other top key, so a reader that goes around the
# list can read a key that every start refuses. This check fails when the src/ of a crate reads "ferrobase" of a JSON
# value (`get("ferrobase")`, `pointer("/ferrobase`, `["ferrobase"]`) outside app_keys.rs and the files of the allow
# list below.
#
# Usage: tools/check-package-json-keys.sh [root]; the root is the repository by default.
set -eu

root=${1:-$(cd "$(dirname "$0")/.." && pwd)}

# Each file that reads a key "ferrobase" that is not the one of an app's package.json.
allowed='
crates/ferrobase-config/src/app_keys.rs
crates/ferrobase-packages/src/set.rs
'
# app_keys.rs: the one accessor.
# set.rs: "ferrobase" is the peer name in the `peerVersions` of a package manifest, not the app's key.

found=$(
    find "$root/crates" -path '*/src/*' -name '*.rs' -print |
        sort |
        while IFS= read -r file; do
            relative=${file#"$root"/}
            if printf '%s\n' "$allowed" | grep -qxF "$relative"; then
                continue
            fi
            # An index `value["ferrobase"]` follows a name or a bracket; an array `&["ferrobase"]` is not a read.
            grep -nE -e 'get\("ferrobase"\)' -e 'pointer\("/ferrobase' -e '[]A-Za-z0-9_)]\["ferrobase"\]' "$file" |
                sed "s|^|$relative:|" || true
        done
)

if [ -n "$found" ]; then
    echo "$found" >&2
    echo "error: code reads a key of \"ferrobase\" in package.json around the one list; use ferrobase_config::app_key with an AppKey (crates/ferrobase-config/src/app_keys.rs)" >&2
    exit 1
fi
echo "each read of the ferrobase keys of package.json goes through the one list"
