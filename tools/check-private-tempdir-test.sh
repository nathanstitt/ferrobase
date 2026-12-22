#!/bin/sh
# The test of tools/check-private-tempdir.sh. Each case writes one file in a new tree and runs the check on the tree:
# a case that makes a directory with the mode of the umask must fail and name the line; a case that does not, or that
# is a helper file or an allowed line, must pass.
#
# Usage: tools/check-private-tempdir-test.sh
set -eu

check="$(cd "$(dirname "$0")" && pwd)/check-private-tempdir.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
failures=0
count=0

# The tree of one case: `path` holds `text` (lines separated by "\n" in printf form).
tree() {
    count=$((count + 1))
    root="$work/$count"
    mkdir -p "$root/crates" "$(dirname "$root/$1")"
    printf "$2" >"$root/$1"
}

# expect_fail <name> <path> <text> <line>: the check exits 1 and names `<path>:<line>:`.
expect_fail() {
    tree "$2" "$3"
    if out=$("$check" "$root" 2>&1); then
        echo "FAIL $1: the check passed" >&2
        failures=$((failures + 1))
    elif ! printf '%s\n' "$out" | grep -q "^$2:$4: "; then
        echo "FAIL $1: no line $2:$4 in: $out" >&2
        failures=$((failures + 1))
    fi
}

# expect_pass <name> <path> <text>: the check exits 0.
expect_pass() {
    tree "$2" "$3"
    if ! out=$("$check" "$root" 2>&1); then
        echo "FAIL $1: the check failed: $out" >&2
        failures=$((failures + 1))
    fi
}

t=crates/x/tests/a.rs
expect_fail tempdir "$t" 'fn a() {\n    let d = tempfile::tempdir().unwrap();\n}\n' 2
expect_fail tempdir_in "$t" 'fn a(p: &Path) {\n    let d = tempfile::tempdir_in(p).unwrap();\n}\n' 2
expect_fail TempDir::new "$t" 'fn a() {\n    let d = TempDir::new().unwrap();\n}\n' 2
expect_fail TempDir::new_in "$t" 'fn a(p: &Path) {\n    let d = tempfile::TempDir::new_in(p).unwrap();\n}\n' 2
expect_fail TempDir::with_prefix "$t" 'fn a() {\n    let d = TempDir::with_prefix("a").unwrap();\n}\n' 2
expect_fail builder_tempdir "$t" 'fn a() {\n    let d = tempfile::Builder::new()\n        .prefix("a")\n        .tempdir()\n        .unwrap();\n}\n' 4
expect_fail builder_tempdir_in "$t" 'fn a(b: Builder, p: &Path) {\n    let d = b.tempdir_in(p).unwrap();\n}\n' 2
expect_fail bare_tempdir "$t" 'use tempfile::tempdir;\nfn a() {\n    let d = tempdir().unwrap();\n}\n' 3
expect_fail local_wrapper "$t" 'fn tempdir() -> TempDir {\n    todo!()\n}\n' 1
expect_fail builder_make "$t" 'fn a() {\n    let d = Builder::new().make(|path| File::create(path)).unwrap();\n}\n' 2
expect_fail builder_make_in "$t" 'fn a(p: &Path) {\n    let d = Builder::new().make_in(p, |path| File::create(path)).unwrap();\n}\n' 2
expect_fail temp_dir_join "$t" 'fn a() {\n    let p = std::env::temp_dir().join("x");\n}\n' 2
expect_fail temp_dir_push "$t" 'fn a() {\n    let mut p = std::env::temp_dir();\n    p.push("x");\n}\n' 2
expect_fail temp_dir_join_next_line "$t" 'fn a() {\n    let p = std::env::temp_dir()\n        .join("x");\n}\n' 2
expect_fail temp_dir_as_function "$t" 'fn a() {\n    let p = Some(1).map(|_| ()).map_or_else(std::env::temp_dir, |_| todo!());\n}\n' 2
expect_fail cfg_test_in_src crates/x/src/lib.rs '#[cfg(test)]\nmod tests {\n    fn b() {\n        let d = tempfile::tempdir().unwrap();\n    }\n}\n' 4
expect_fail private_temp_name_in_tests crates/x/tests/private_temp.rs 'fn a() {\n    let d = tempfile::tempdir().unwrap();\n}\n' 2
expect_fail private_temp_name_deeper crates/x/src/sub/private_temp.rs 'fn a() {\n    let d = tempfile::Builder::new().tempdir().unwrap();\n}\n' 2
expect_fail an_allowed_line_in_another_file "$t" 'fn a() {\n    assert_no_path(&a, &[first_root.path(), second_root.path(), &std::env::temp_dir()]);\n}\n' 2

expect_pass production_helper crates/x/src/private_temp.rs 'fn a() {\n    tempfile::Builder::new().permissions(p).tempdir()\n}\n'
expect_pass test_helper crates/ferrobase-testlog/src/temp.rs 'fn a() {\n    tempfile::Builder::new().tempdir_in(p)\n}\n'
expect_pass comment "$t" '// tempfile::tempdir() and std::env::temp_dir() give the mode of the umask.\n'
expect_pass helpers "$t" 'fn a(p: &Path) {\n    let d = ferrobase_testlog::private_tempdir();\n    let e = ferrobase_testlog::private_tempdir_in(p);\n    let f = ferrobase_testlog::private_tempdir_with_prefix("a");\n    let g = crate::private_temp::private_tempdir("a");\n}\n'
expect_pass another_make "$t" 'fn a(&self, entry: &Entry) {\n    self.make(&entry)?;\n}\n'
expect_pass an_allowed_line crates/ferrobase-build/tests/output.rs 'fn a() {\n    assert_no_path(&a, &[first_root.path(), second_root.path(), &std::env::temp_dir()]);\n}\n'

if [ "$failures" -ne 0 ]; then
    echo "error: $failures of $count cases of tools/check-private-tempdir.sh failed" >&2
    exit 1
fi
echo "each of the $count cases of tools/check-private-tempdir.sh passed"
