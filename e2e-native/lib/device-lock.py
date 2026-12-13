"""device-lock.py <lock file>: the lock of lib/lock.sh on descriptor 8, which the calling shell opened on <lock file>.

It takes an exclusive flock(2) lock on descriptor 8 with no wait. The lock belongs to the open file of the shell, not
to this process: each child of the shell inherits the descriptor, so the lock stays until the last process that holds
the descriptor ends (also after kill -9 of the shell). A lock that the same open file holds already (a script that a
locked runner started) is taken again at once.

Exit codes: 0 the lock is held; 75 another open file holds the lock (EX_TEMPFAIL); 3 descriptor 8 is not open on
<lock file>; 1 another error (with a message on stderr).
"""

import errno
import fcntl
import os
import sys

FD = 8


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: device-lock.py <lock file>", file=sys.stderr)
        return 1
    try:
        held = os.fstat(FD)
    except OSError:
        return 3
    try:
        wanted = os.stat(sys.argv[1])
    except OSError as error:
        print(f"device-lock.py: cannot read {sys.argv[1]}: {error.strerror}", file=sys.stderr)
        return 1
    if (held.st_dev, held.st_ino) != (wanted.st_dev, wanted.st_ino):
        return 3
    try:
        fcntl.flock(FD, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as error:
        if error.errno in (errno.EWOULDBLOCK, errno.EAGAIN):
            return 75
        print(f"device-lock.py: flock of {sys.argv[1]} failed: {error.strerror}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
