"""stream-read.py <file> <after>: prints each whole line of <file> after its first <after> lines (lib/wait.sh).

When the file has no whole line after them, it waits for the file to grow: a kernel event (kqueue, EVFILT_VNODE with
NOTE_WRITE and NOTE_EXTEND), no poll and no time. A line is whole when it ends with a line feed. macOS (and BSD) only.
"""

import os
import select
import sys


def new_lines(path, after):
    with open(path, 'rb') as handle:
        lines = handle.read().split(b'\n')[:-1]  # the last part has no line feed yet
    return lines[after:]


def main() -> int:
    if len(sys.argv) != 3 or not sys.argv[2].isdigit():
        print('usage: stream-read.py <file> <after>', file=sys.stderr)
        return 2
    path, after = sys.argv[1], int(sys.argv[2])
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
            # Blocks until the file grows; no time limit.
            queue.control(None, 1)
    finally:
        os.close(fd)
        queue.close()


if __name__ == '__main__':
    sys.exit(main())
