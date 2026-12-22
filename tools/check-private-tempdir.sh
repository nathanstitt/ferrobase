#!/bin/sh
# Each temporary directory has mode 0700. `tempfile::tempdir()`, `TempDir::new()`, `Builder::tempdir()` and
# `Builder::make()` give the directory (or file) the mode of the umask (0755 under 022), in the world-readable /tmp, and
# so does a directory made by hand under `std::env::temp_dir()`. Another user of the machine could then read the
# databases and keys in it.
#
# - Production code makes each temporary directory with `private_tempdir` (src/private_temp.rs of its crate).
# - Test code (tests/, benches/, examples/, `#[cfg(test)]` and `test-support` code in src/) makes each one with
#   `ferrobase_testlog::private_tempdir`, `private_tempdir_in`, `private_tempdir_with_prefix` or
#   `private_tempdir_in_with_prefix` (crates/ferrobase-testlog/src/temp.rs).
#
# The check fails when a .rs file of any crate under crates/ (other than those helper files) calls a tempfile function
# that makes a directory, calls a bare `tempdir(` (an import or a local wrapper of it), or names `temp_dir`. A comment
# line is not checked. A use of `temp_dir` that makes no directory with the mode of the umask (a path to compare, the
# path of an error, a parent made private and checked) is in `allowed` below: its file and its line with no indent. A
# changed line is checked again. tools/check-private-tempdir-test.sh is the test of this check.
#
# Usage: tools/check-private-tempdir.sh [root]; the root is the repository by default.
set -eu

root=${1:-$(cd "$(dirname "$0")/.." && pwd)}

allowed='
crates/ferrobase-convert/src/read_limit.rs|let found = system::read_dirs(Path::new("/etc/fonts"), Path::new("/usr/share/fontconfig"), &std::env::temp_dir());
crates/ferrobase-build/src/schema_bundle.rs|crate::private_temp::private_tempdir("ferrobase-schema-").map_err(io("create", std::env::temp_dir()))
crates/ferrobase-build/src/manifest_bundle.rs|crate::private_temp::private_tempdir("ferrobase-manifest-").map_err(io("create", std::env::temp_dir()))
crates/ferrobase-build/tests/routes.rs|assert_no_machine_path(&files, &[app.path(), out.path(), &std::env::temp_dir()]);
crates/ferrobase-build/tests/output.rs|assert_no_path(&a, &[first_root.path(), second_root.path(), &std::env::temp_dir()]);
crates/ferrobase-build/tests/native_hermes.rs|let mut paths = vec![work.path().to_path_buf(), work.path().canonicalize().unwrap(), std::env::temp_dir()];
crates/ferrobase-build/tests/native_hermes.rs|paths.push(std::env::temp_dir().canonicalize().unwrap());
crates/ferrobase/tests/build_command.rs|let temp = std::env::temp_dir();
crates/ferrobase/tests/common/dev.rs|let parent = std::env::temp_dir().join(format!("ferrobase-shared-native-{uid}"));
'
export allowed

found=$(
    find "$root/crates" -name '*.rs' -print |
        sort |
        while IFS= read -r file; do
            rel=${file#"$root"/}
            crate=${rel#crates/}
            crate=${crate%%/*}
            # Only the exact helper files, not another file of the same name.
            if [ "$rel" = "crates/$crate/src/private_temp.rs" ] || [ "$rel" = "crates/ferrobase-testlog/src/temp.rs" ]; then
                continue
            fi
            awk -v file="$rel" '
                BEGIN {
                    n = split(ENVIRON["allowed"], lines, "\n")
                    for (i = 1; i <= n; i++) {
                        if (lines[i] != "") { allow[lines[i]] = 1 }
                    }
                }
                /^[[:space:]]*\/\// { next }
                /tempfile::tempdir[[:space:]]*\(|(^|[^[:alnum:]_])tempdir_in[[:space:]]*\(|TempDir::(new|new_in|with_prefix|with_prefix_in|with_suffix|with_suffix_in)[[:space:]]*\(|\.tempdir[[:space:]]*\(|(^|[^[:alnum:]_.:])tempdir[[:space:]]*\(|\.make(_in)?[[:space:]]*\(([^()|]*,[[:space:]]*)?(move[[:space:]]+)?\||(^|[^[:alnum:]_])temp_dir([^[:alnum:]_]|$)/ {
                    text = $0
                    sub(/^[[:space:]]+/, "", text)
                    sub(/[[:space:]]+$/, "", text)
                    if ((file "|" text) in allow) { next }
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
