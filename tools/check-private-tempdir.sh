#!/bin/sh
# Production code makes each temporary directory with the helper `private_tempdir` (src/private_temp.rs of its crate),
# mode 0700. `tempfile::tempdir()`, `TempDir::new()` and `Builder::tempdir()` give the directory the mode of the umask
# (0755 under 022), in the world-readable /tmp. This check fails when the src/ of a crate calls one of them outside
# private_temp.rs.
#
# Test code is not checked yet (a later sweep): the check ignores tests/, benches/ and examples/ directories, the files
# tests.rs and test_support.rs, and each item after an attribute `#[cfg(...)]` that names test (`cfg(test)`,
# `cfg(any(test, ...))`, `cfg(feature = "test-support")`), but not `cfg(not(test))`. A module file that only a
# `test-support` attribute in another file turns on is still checked.
#
# Usage: tools/check-private-tempdir.sh [root]; the root is the repository by default.
set -eu

root=${1:-$(cd "$(dirname "$0")/.." && pwd)}

found=$(
    find "$root/crates" -path '*/src/*' -name '*.rs' \
        ! -path '*/tests/*' ! -path '*/benches/*' ! -path '*/examples/*' \
        ! -name tests.rs ! -name test_support.rs ! -name private_temp.rs -print |
        sort |
        while IFS= read -r file; do
            awk -v file="${file#"$root"/}" '
                # The item after a test attribute is skipped: one line when it ends with ";", when it ends with "," and
                # closes each brace that it opens (a struct field, a field of a struct literal, an argument), or when
                # it closes each brace that it opens; a module at the top runs to the end of the file
                # (clippy::items_after_test_module, and a string of its tests can hold a line "}"); else up to the line
                # "}" at the indent of the attribute.
                function starts_item(line,    opened, closed) {
                    opened = gsub(/\{/, "{", line)
                    closed = gsub(/\}/, "}", line)
                    if (line ~ /;[[:space:]]*$/ || (opened > 0 && opened == closed)) { skip = 0; return }
                    if (line ~ /,[[:space:]]*$/ && opened == closed) { skip = 0; return }
                    if (indent == "" && line ~ /^(pub(\([^)]*\))? )?mod /) { skip = 3; return }
                    skip = 2
                }
                skip == 3 { next }
                skip == 2 {
                    if ($0 ~ ("^" indent "}")) { skip = 0 }
                    next
                }
                skip == 1 {
                    if ($0 ~ /^[[:space:]]*(#\[|\/\/|$)/) { next }
                    starts_item($0)
                    next
                }
                /^[[:space:]]*#\[cfg(_attr)?\(.*test/ && !/not\(test\)/ {
                    match($0, /^[[:space:]]*/)
                    indent = substr($0, 1, RLENGTH)
                    rest = $0
                    sub(/^[[:space:]]*#\[[^]]*\][[:space:]]*/, "", rest)
                    if (rest == "") { skip = 1 } else { starts_item(rest) }
                    next
                }
                /^[[:space:]]*\/\// { next }
                /tempfile::tempdir[[:space:]]*\(|tempdir_in[[:space:]]*\(|TempDir::(new|new_in|with_prefix|with_prefix_in|with_suffix|with_suffix_in)[[:space:]]*\(|\.tempdir[[:space:]]*\(/ {
                    print file ":" FNR ": " $0
                }
            ' "$file"
        done
)

if [ -n "$found" ]; then
    echo "$found" >&2
    echo "error: production code makes a temporary directory with the mode of the umask; use private_tempdir (src/private_temp.rs of the crate), mode 0700" >&2
    exit 1
fi
echo "each temporary directory of production code is made by private_tempdir"
