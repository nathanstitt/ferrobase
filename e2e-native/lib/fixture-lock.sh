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
# A lock whose process no longer runs (a build that was killed) is stale: it is taken over, with a line that says so
# (the tree can be half installed; build-binaries.sh installs it again, and the check compares each file's hash).

fixture_lock_take() {
    _fl_dir="${FIXTURE_LOCK:?}"
    mkdir -p "$(dirname "$_fl_dir")"
    if mkdir "$_fl_dir" 2> /dev/null; then
        echo "$$ $1" > "$_fl_dir/owner"
        return 0
    fi
    _fl_owner=$(cat "$_fl_dir/owner" 2> /dev/null || true)
    _fl_pid=${_fl_owner%% *}
    if [ -n "$_fl_pid" ] && kill -0 "$_fl_pid" 2> /dev/null; then
        echo "error: ${_fl_owner#* } (pid $_fl_pid) uses e2e-native/fixture/node_modules now (lock $_fl_dir): run $1 after it ends" >&2
        return 1
    fi
    echo "note: the lock $_fl_dir of '${_fl_owner:-no owner}' is stale (its process does not run): $1 takes it" >&2
    rm -rf "$_fl_dir"
    mkdir "$_fl_dir" || { echo "error: cannot take the lock $_fl_dir" >&2; return 1; }
    echo "$$ $1" > "$_fl_dir/owner"
}

fixture_lock_release() {
    _fl_dir="${FIXTURE_LOCK:?}"
    _fl_owner=$(cat "$_fl_dir/owner" 2> /dev/null || true)
    [ "${_fl_owner%% *}" = "$$" ] || return 0
    rm -rf "$_fl_dir"
}
