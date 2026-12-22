#!/bin/sh
# Each temporary directory has mode 0700. `tempfile::tempdir()`, `TempDir::new()` and `Builder::tempdir()` give the
# directory the mode of the umask (0755 under 022), in the world-readable /tmp, and so does a directory made by hand
# under `std::env::temp_dir()`. Another user of the machine could then read the databases and keys in it.
#
# - Production code makes each temporary directory with `private_tempdir` (src/private_temp.rs of its crate).
# - Test code (tests/, benches/, examples/, `#[cfg(test)]` and `test-support` code in src/) makes each one with
#   `ferrobase_testlog::private_tempdir`, `private_tempdir_in` or `private_tempdir_with_prefix`
#   (crates/ferrobase-testlog/src/temp.rs).
#
# This check fails when a .rs file under crates/ calls one of the tempfile functions, or joins a name to
# `temp_dir()`, outside those helper files. A comment line is not checked.
#
# `pending` lists the crate directories that the sweep has not done yet; the check skips them.
#
# Usage: tools/check-private-tempdir.sh [root]; the root is the repository by default.
set -eu

root=${1:-$(cd "$(dirname "$0")/.." && pwd)}

pending="
ferrobase
ferrobase-auth
ferrobase-backup
ferrobase-build
ferrobase-config
ferrobase-convert
ferrobase-data
ferrobase-js
ferrobase-log
ferrobase-mail
ferrobase-migrate
ferrobase-packages
ferrobase-pkg-dav
ferrobase-pkg-fbtest
ferrobase-push
ferrobase-react-compiler
ferrobase-s3
ferrobase-spawn
ferrobase-sync
ferrobase-thumbs
"

is_pending() {
    for crate in $pending; do
        [ "$crate" = "$1" ] && return 0
    done
    return 1
}

found=$(
    find "$root/crates" -name '*.rs' ! -name private_temp.rs ! -path '*/crates/ferrobase-testlog/src/temp.rs' -print |
        sort |
        while IFS= read -r file; do
            rel=${file#"$root"/}
            crate=${rel#crates/}
            crate=${crate%%/*}
            if is_pending "$crate"; then
                continue
            fi
            awk -v file="$rel" '
                /^[[:space:]]*\/\// { next }
                /tempfile::tempdir[[:space:]]*\(|(^|[^[:alnum:]_])tempdir_in[[:space:]]*\(|TempDir::(new|new_in|with_prefix|with_prefix_in|with_suffix|with_suffix_in)[[:space:]]*\(|\.tempdir[[:space:]]*\(|temp_dir\(\)\.join\(/ {
                    print file ":" FNR ": " $0
                }
            ' "$file"
        done
)

if [ -n "$found" ]; then
    echo "$found" >&2
    echo "error: a temporary directory gets the mode of the umask; production code uses private_tempdir (src/private_temp.rs of the crate), test code uses ferrobase_testlog::private_tempdir (mode 0700)" >&2
    exit 1
fi
echo "each temporary directory is made with mode 0700"
