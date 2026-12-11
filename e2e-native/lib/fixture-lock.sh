# shellcheck shell=sh
# The lock of e2e-native/fixture/node_modules (sourced; POSIX sh). build-binaries.sh deletes, installs and patches
# that tree in place, and tools/ota-patch-check.sh reads the installed launcher files from it: a check that ran while
# a build changed the tree read files that were absent or half installed. Each one holds this lock while it uses the
# tree, and refuses to start while another live process holds it (no wait: the line names the holder).
#
#   FIXTURE_LOCK=<dir> (default <repo>/e2e-native/out/fixture-node-modules.lock)
#   fixture_lock_take <what>   0 when this process holds the lock; 1 with an error line when another one holds it
#   fixture_lock_release       deletes the lock when this process holds it
#
# The lock is a directory with a file `owner` (`<pid> <what>`). It is claimed by the rename of `<lock>.tmp.<pid>`,
# which already holds the owner, so the lock never exists with no owner. A lock with no owner, or whose process no
# longer runs (a build that was killed), is stale: it is renamed to `<lock>.stale.<pid>` first, and taken over with a
# line that says so (the tree can be half installed; build-binaries.sh installs it again, and the check compares each
# file's hash). When the directory moved aside has another owner than the one that was read, another process took the
# lock in the meantime: it is put back and the take is refused. The release renames the lock to
# `<lock>.release.<pid>` and deletes that. ferrobase_build::fixture_lock (the Rust tests) has the same protocol.

# The rename(2) of directory $1 to $2, which must not exist: 1 when it exists. `mv` moves a directory INTO an
# existing directory, so a $2 that came between the test and the move is seen, and that move is undone.
_fl_rename() {
    [ -e "$2" ] && return 1
    mv "$1" "$2" 2> /dev/null || return 1
    _fl_base=$(basename "$1")
    if [ ! -e "$1" ] && [ -e "$2/$_fl_base" ]; then
        mv "$2/$_fl_base" "$1" 2> /dev/null
        return 1
    fi
    return 0
}

# The claim: 0 when this process holds the lock, 1 when the lock exists, 2 when the temporary directory cannot be made.
_fl_claim() {
    _fl_tmp="$_fl_dir.tmp.$$"
    rm -rf "$_fl_tmp"
    if ! { mkdir "$_fl_tmp" && echo "$1" > "$_fl_tmp/owner"; } 2> /dev/null; then
        rm -rf "$_fl_tmp"
        echo "error: cannot write the lock directory $_fl_tmp" >&2
        return 2
    fi
    _fl_rename "$_fl_tmp" "$_fl_dir" && return 0
    rm -rf "$_fl_tmp"
    return 1
}

fixture_lock_take() {
    _fl_dir="${FIXTURE_LOCK:?}"
    mkdir -p "$(dirname "$_fl_dir")"
    for _fl_try in 1 2 3; do
        _fl_claim "$$ $1"
        case $? in
            0) return 0 ;;
            2) return 1 ;;
        esac
        _fl_owner=$(cat "$_fl_dir/owner" 2> /dev/null || true)
        _fl_pid=${_fl_owner%% *}
        if [ -n "$_fl_pid" ] && kill -0 "$_fl_pid" 2> /dev/null; then
            echo "error: ${_fl_owner#* } (pid $_fl_pid) uses e2e-native/fixture/node_modules now (lock $_fl_dir): run $1 after it ends" >&2
            return 1
        fi
        [ -e "$_fl_dir" ] || continue
        echo "note: the lock $_fl_dir of '${_fl_owner:-no owner}' is stale (its process does not run): $1 takes it" >&2
        _fl_aside="$_fl_dir.stale.$$"
        rm -rf "$_fl_aside"
        _fl_rename "$_fl_dir" "$_fl_aside" || continue
        _fl_moved=$(cat "$_fl_aside/owner" 2> /dev/null || true)
        if [ "$_fl_moved" != "$_fl_owner" ]; then
            if _fl_rename "$_fl_aside" "$_fl_dir"; then
                echo "error: $_fl_moved took the lock $_fl_dir while $1 took over a stale one: run $1 after it ends" >&2
            else
                echo "error: $_fl_moved took the lock $_fl_dir while $1 took over a stale one, and it cannot be put back from $_fl_aside" >&2
            fi
            return 1
        fi
        rm -rf "$_fl_aside"
    done
    echo "error: the lock $_fl_dir changed three times while $1 took it" >&2
    return 1
}

fixture_lock_release() {
    _fl_dir="${FIXTURE_LOCK:?}"
    _fl_owner=$(cat "$_fl_dir/owner" 2> /dev/null || true)
    [ "${_fl_owner%% *}" = "$$" ] || return 0
    _fl_gone="$_fl_dir.release.$$"
    rm -rf "$_fl_gone"
    _fl_rename "$_fl_dir" "$_fl_gone" && rm -rf "$_fl_gone"
}
