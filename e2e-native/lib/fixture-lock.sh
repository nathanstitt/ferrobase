# shellcheck shell=sh
# The lock of e2e-native/fixture/node_modules (sourced; POSIX sh). build-binaries.sh deletes, installs and patches
# that tree in place, and tools/ota-patch-check.sh reads the installed launcher files from it: a check that ran while
# a build changed the tree read files that were absent or half installed. Each one holds this lock while it uses the
# tree, and refuses to start while another process holds it (no wait: the line names the holder).
#
#   FIXTURE_LOCK=<file> (default <repo>/e2e-native/out/fixture-node-modules.lock)
#   fixture_lock_take <what>   0 when this shell holds the lock; 1 with an error line when another process holds it
#   fixture_lock_release       closes this shell's descriptor of the lock
#
# The lock is a kernel lock, flock(2), on the lock file (review 18, item 1; the method of the device lock of the native
# dev lane): the shell opens the file on descriptor 7, and python3 takes an exclusive flock(2) lock with no wait on that
# inherited descriptor. The lock belongs to the open file of the shell: each child of the shell inherits the
# descriptor, so the lock stays until the last process that holds it ends, also after a kill -9 of the shell (a child
# that still changes the tree keeps it). A holder that ends frees the lock at once: there is no stale lock and no
# take-over. The file holds `<pid> <what>` of the holder, for the message only. ferrobase_build::fixture_lock (the
# Rust tests, which only read the tree) takes a shared flock(2) lock on the same file (`File::try_lock_shared`): the
# readers of many processes hold it at one time, adding one line each to the file, and this exclusive lock excludes
# them all (and they exclude it). The message of a refusal by readers names the reader of the first line, which can
# have ended: `lsof` names the readers that hold the lock. macOS lockf(1) and Linux flock(1) also use flock(2) (their
# manuals), so a lock that they hold excludes this one too.
#
# A process that must outlive the script (a daemon) must start with descriptor 7 closed (`7>&-`), or it keeps the lock.

# flock(2) with no wait on descriptor 7, which must be open on the file $1: exit 0 (held), 75 (another open file holds
# it), 3 (descriptor 7 is not that file), 1 (another error).
_fl_flock() {
    python3 -I -c '
import errno, fcntl, os, sys
try:
    held, wanted = os.fstat(7), os.stat(sys.argv[1])
except OSError as error:
    print(f"fixture-lock: {error}", file=sys.stderr)
    sys.exit(3)
if (held.st_dev, held.st_ino) != (wanted.st_dev, wanted.st_ino):
    sys.exit(3)
try:
    fcntl.flock(7, fcntl.LOCK_EX | fcntl.LOCK_NB)
except OSError as error:
    if error.errno in (errno.EWOULDBLOCK, errno.EAGAIN):
        sys.exit(75)
    print(f"fixture-lock: flock of {sys.argv[1]}: {error.strerror}", file=sys.stderr)
    sys.exit(1)
' "$1"
}

fixture_lock_take() {
    _fl_file="${FIXTURE_LOCK:?}"
    if [ -d "$_fl_file" ]; then
        echo "error: the lock file $_fl_file is a directory (a lock of an older protocol): delete it" >&2
        return 1
    fi
    command -v python3 > /dev/null || { echo "error: python3 not found (the lock of the fixture needs it)" >&2; return 1; }
    mkdir -p "$(dirname "$_fl_file")" || { echo "error: cannot make the directory of $_fl_file" >&2; return 1; }
    exec 7>> "$_fl_file" || { echo "error: cannot open the lock file $_fl_file" >&2; return 1; }
    _fl_code=0
    _fl_flock "$_fl_file" || _fl_code=$?
    case "$_fl_code" in
        0)
            printf '%s %s\n' "$$" "$1" > "$_fl_file"
            return 0
            ;;
        75)
            exec 7>&-
            _fl_owner=$(cat "$_fl_file" 2> /dev/null || true)
            _fl_pid=${_fl_owner%% *}
            if [ -n "$_fl_pid" ] && kill -0 "$_fl_pid" 2> /dev/null; then
                echo "error: ${_fl_owner#* } (pid $_fl_pid) uses e2e-native/fixture/node_modules now (lock $_fl_file): run $1 after it ends" >&2
            else
                echo "error: a child process of ${_fl_owner#* } (pid ${_fl_pid:-unknown}, which ended; \`lsof $_fl_file\` names it) uses e2e-native/fixture/node_modules now (lock $_fl_file): run $1 after it ends" >&2
            fi
            return 1
            ;;
        *)
            exec 7>&-
            echo "error: the lock $_fl_file could not be taken (flock exited $_fl_code)" >&2
            return 1
            ;;
    esac
}

fixture_lock_release() {
    exec 7>&-
}
