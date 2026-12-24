"""stream-read.py <file> <after> [--guard=<seconds>] [--hang-guard=<seconds>]: prints each whole line of <file> after
its first <after> lines (lib/wait.sh). --hang-guard only names the runner's whole guard in the message.

When the file has no whole line after them, it waits for the file to grow: a kernel event (kqueue, EVFILT_VNODE with
NOTE_WRITE and NOTE_EXTEND), no poll. A line is whole when it ends with a line feed. macOS (and BSD) only.

--guard is a hang guard, not a time limit of a check: when the file has no new whole line in that time (a writer that
hangs and does not end), it exits 4 (as the guard of assert-log.py wait).
"""

import os
import select
import sys
import time

# The exit when the hang guard ended the wait.
GUARD_EXIT = 4


def new_lines(path, after):
    with open(path, 'rb') as handle:
        lines = handle.read().split(b'\n')[:-1]  # the last part has no line feed yet
    return lines[after:]


def main() -> int:
    args = [a for a in sys.argv[1:] if not a.startswith('--')]
    options = dict(a[2:].split('=', 1) for a in sys.argv[1:] if a.startswith('--') and '=' in a)
    guard = None
    if 'guard' in options:
        try:
            guard = float(options['guard'])
        except ValueError:
            guard = -1.0
    # The guard that the runner set (HANG_GUARD), for the message: wait_event gives each call only what is left of it.
    named = options.get('hang-guard', f'{guard:g}' if guard is not None else '')
    known = len(options) == len([a for a in sys.argv[1:] if a.startswith('--')]) and set(options) <= {'guard', 'hang-guard'}
    if not known or len(args) != 2 or not args[1].isdigit() or (guard is not None and not guard > 0):
        print('usage: stream-read.py <file> <after> [--guard=<seconds, more than 0>] [--hang-guard=<seconds, for the '
              'message>]', file=sys.stderr)
        return 2
    path, after = args[0], int(args[1])
    deadline = None if guard is None else time.monotonic() + guard
    queue = select.kqueue()
    fd = os.open(path, os.O_RDONLY)
    try:
        queue.control([select.kevent(fd, select.KQ_FILTER_VNODE, select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                                     select.KQ_NOTE_WRITE | select.KQ_NOTE_EXTEND)], 0)
        while True:
            lines = new_lines(path, after)
            if lines:
                sys.stdout.buffer.write(b'\n'.join(lines) + b'\n')
                return 0
            # Blocks until the file grows; with a guard, at most until the guard's end.
            if deadline is None:
                queue.control(None, 1)
                continue
            left = deadline - time.monotonic()
            if (left <= 0 or not queue.control(None, 1, left)) and not new_lines(path, after):
                print(f'hang guard: no line ended the read of {path} in HANG_GUARD={named} s', file=sys.stderr)
                return GUARD_EXIT
    finally:
        os.close(fd)
        queue.close()


if __name__ == '__main__':
    sys.exit(main())
