"""wait-pid.py <pid>: blocks until the process <pid> of this host ends, then exits 0 (lib/wait.sh).

It waits on the kernel event of the end of the process (lib/watch.py): no poll and no time. A process that has already
ended is also an end. A simulator app is a process of the Mac, so this works for the iOS simulator.
"""

import os
import sys

# `python3 -I` has no script directory in sys.path. No bytecode file in the source tree.
sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import watch  # noqa: E402


def main() -> int:
    if len(sys.argv) != 2 or not sys.argv[1].isdigit():
        print("usage: wait-pid.py <pid>", file=sys.stderr)
        return 2
    events = watch.Watch()
    try:
        if events.process(int(sys.argv[1])):
            events.wait()
    finally:
        events.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
