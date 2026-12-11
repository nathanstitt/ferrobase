# shellcheck shell=bash
# Sourced. One device run at a time on this machine (spec 21). Call it as the first step: device_lock "$@".
# The first call starts the calling script again as a child of lockf (macOS /usr/bin/lockf), with
# FERROBASE_DEVICE_LOCKED=1, and exits with the code of the child; in the child it returns 0. The lock ends with the
# process that holds it, also on kill -9. A held lock: a message on stderr and the code 75 (EX_TEMPFAIL, lockf -t 0); no
# other script of e2e-native uses 75. The lock file: ${FERROBASE_DEVICE_LOCK_DIR:-$HOME/Library/Caches/ferrobase}/device.lock.
device_lock() {
    [ "${FERROBASE_DEVICE_LOCKED:-}" = 1 ] && return 0
    command -v lockf > /dev/null || { echo "error: lockf not found (macOS has it in /usr/bin)" >&2; exit 1; }
    local dir="${FERROBASE_DEVICE_LOCK_DIR:-$HOME/Library/Caches/ferrobase}" code=0
    mkdir -p "$dir"
    FERROBASE_DEVICE_LOCKED=1 lockf -k -s -t 0 "$dir/device.lock" "$0" "$@" || code=$?
    [ "$code" -ne 75 ] || echo "error: another device run holds $dir/device.lock; this run did not start" >&2
    exit "$code"
}
