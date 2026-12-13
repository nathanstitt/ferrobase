"""wait-pid.py <pid>: blocks until the process <pid> of this host ends, then exits 0 (lib/wait.sh).

It waits on the kernel event of the end of the process (kqueue, EVFILT_PROC with NOTE_EXIT): no poll and no time. A
process that has already ended gives ESRCH at the registration, which is also an end. A simulator app is a process of
the Mac, so this works for the iOS simulator. macOS (and BSD) only.
"""

import errno
import select
import sys


def main() -> int:
    if len(sys.argv) != 2 or not sys.argv[1].isdigit():
        print("usage: wait-pid.py <pid>", file=sys.stderr)
        return 2
    pid = int(sys.argv[1])
    queue = select.kqueue()
    event = select.kevent(pid, filter=select.KQ_FILTER_PROC, flags=select.KQ_EV_ADD | select.KQ_EV_ONESHOT, fflags=select.KQ_NOTE_EXIT)
    try:
        queue.control([event], 0)
    except OSError as error:
        if error.errno == errno.ESRCH:
            return 0
        raise
    queue.control(None, 1)
    return 0


if __name__ == "__main__":
    sys.exit(main())
