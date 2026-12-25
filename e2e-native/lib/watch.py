"""watch.py: the waits of lib/assert-log.py, lib/stream-read.py and lib/wait-pid.py on the growth of a file and on the
end of a process. Each is a kernel event: no poll and no time. Linux: inotify (IN_MODIFY) and pidfd. macOS (and BSD):
kqueue (EVFILT_VNODE with NOTE_WRITE and NOTE_EXTEND, EVFILT_PROC with NOTE_EXIT).

A truncate of the file wakes a wait on Linux, not on macOS (no NOTE_ATTRIB): truncate no file while a wait runs on it.

Register each watch before the first read of the state that it watches: an event after the registration is then not
lost.
"""

import ctypes
import errno
import math
import os
import select
import sys

IN_MODIFY = 0x2


class _Inotify:
    def __init__(self):
        self._poll = select.poll()
        self._libc = ctypes.CDLL(None, use_errno=True)
        self._inotify = None
        self._pidfds = {}

    def _check(self, result):
        if result < 0:
            raise OSError(ctypes.get_errno(), os.strerror(ctypes.get_errno()))
        return result

    def file(self, fd):
        if self._inotify is None:
            self._inotify = self._check(self._libc.inotify_init1(os.O_CLOEXEC))
            self._poll.register(self._inotify, select.POLLIN)
        # The open file itself, not what its path names now.
        self._check(self._libc.inotify_add_watch(self._inotify, f'/proc/self/fd/{fd}'.encode(), IN_MODIFY))

    def process(self, pid):
        try:
            pidfd = os.pidfd_open(pid)
        except OSError as error:
            # A reaped process gives ESRCH, but EINVAL (ENOENT on newer kernels) while its number is still the number
            # of its group or session: /proc has no entry for it then.
            ended = error.errno in (errno.ESRCH, errno.EINVAL, errno.ENOENT)
            if ended and pid > 0 and not os.path.exists(f'/proc/{pid}'):
                return False
            raise
        self._pidfds[pidfd] = pid
        self._poll.register(pidfd, select.POLLIN)
        return True

    def wait(self, timeout=None):
        events = self._poll.poll(None if timeout is None else max(0, math.ceil(timeout * 1000)))
        if not events:
            return None
        ended = set()
        for fd, _ in events:
            if fd == self._inotify:
                os.read(fd, 4096)
            else:
                ended.add(self._pidfds.pop(fd))
                self._poll.unregister(fd)
                os.close(fd)
        return ended

    def close(self):
        for fd in [*self._pidfds, self._inotify]:
            if fd is not None:
                os.close(fd)


class _Kqueue:
    def __init__(self):
        self._queue = select.kqueue()

    def file(self, fd):
        self._queue.control([select.kevent(fd, select.KQ_FILTER_VNODE, select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                                           select.KQ_NOTE_WRITE | select.KQ_NOTE_EXTEND)], 0)

    def process(self, pid):
        try:
            self._queue.control([select.kevent(pid, select.KQ_FILTER_PROC, select.KQ_EV_ADD | select.KQ_EV_ONESHOT,
                                               select.KQ_NOTE_EXIT)], 0)
        except ProcessLookupError:
            return False
        return True

    def wait(self, timeout=None):
        events = self._queue.control(None, 8, timeout)
        if not events:
            return None
        return {event.ident for event in events if event.filter == select.KQ_FILTER_PROC}

    def close(self):
        self._queue.close()


# Watch(): file(fd) watches an open file; process(pid) watches a process, and is False when it has already ended;
# wait(timeout) blocks until an event and gives the set of the ended processes (empty: only the file changed), or None
# when `timeout` seconds passed with no event; close().
Watch = _Inotify if sys.platform.startswith('linux') else _Kqueue
