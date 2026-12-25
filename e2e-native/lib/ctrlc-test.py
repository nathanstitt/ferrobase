"""^C on a terminal reaches a locked runner (Review 7, item 3; lock-test.sh check 9).

A wrapper (bash -c, as a terminal user or a tool starts a script) runs a locked runner on a pseudo terminal. The test
types ^C and reads the terminal. Each wait is a read of the terminal: no time.

Usage: python3 -I ctrlc-test.py <lock.sh> <work dir>
Prints `runner got INT`, `wrapper status 130` and `lock free` when each holds; the caller checks the lines.
"""
import fcntl
import os
import pty
import signal
import subprocess
import sys

lock_sh, work = sys.argv[1], sys.argv[2]
runner = os.path.join(work, "ctrlc-runner.sh")
never = os.path.join(work, "ctrlc-never")
with open(runner, "w") as f:
    f.write(
        f"""#!/bin/bash
source {lock_sh}; device_lock "$@"
trap 'echo runner-got-INT; exit 130' INT
echo "runner-ready"
read -r _ < {never}
"""
    )
os.chmod(runner, 0o755)
os.mkfifo(never)
env = dict(os.environ, FERROBASE_DEVICE_LOCK_DIR=os.path.join(work, "ctrlc-lock"))
pid, fd = pty.fork()
if pid == 0:
    # A terminal session has these at their default. A detached job (nohup, a background job of a script) ignores them,
    # its children inherit that, and a shell cannot trap a signal that was ignored at its start: ^C would do nothing.
    # Python itself ignores PIPE and XFSZ.
    for number in (signal.SIGINT, signal.SIGQUIT, signal.SIGHUP, signal.SIGPIPE, signal.SIGXFSZ):
        signal.signal(number, signal.SIG_DFL)
    os.execvpe("bash", ["bash", "-c", f"{runner}; echo wrapper-after-runner $?"], env)


def read_until(token):
    """Reads the terminal up to `token`; the end of the terminal (the wrapper ended) also ends the read."""
    buf = b""
    while token not in buf:
        try:
            chunk = os.read(fd, 1024)
        except OSError:
            break
        if not chunk:
            break
        buf += chunk
    return buf.decode(errors="replace")


read_until(b"runner-ready")
os.write(fd, b"\x03")
out = read_until(b"wrapper-after-runner")
out += read_until(b"\n")
if "runner-got-INT" in out:
    print("runner got INT", flush=True)
for line in out.splitlines():
    if line.startswith("wrapper-after-runner"):
        print("wrapper status " + line.split()[-1], flush=True)
os.waitpid(pid, 0)
# A blocking flock(2) that the kernel grants when the guard has stopped the runner's group: then a new runner runs.
with open(os.path.join(work, "ctrlc-lock", "device.lock"), "a") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    fcntl.flock(lock, fcntl.LOCK_UN)
# device_lock starts its script again, so the second runner is a script file too.
second = os.path.join(work, "ctrlc-second.sh")
with open(second, "w") as f:
    f.write(f'#!/bin/bash\nsource {lock_sh}; device_lock "$@"\necho second-ran\n')
os.chmod(second, 0o755)
held = subprocess.run([second], env=env, capture_output=True, text=True)
if held.returncode == 0 and held.stdout.strip() == "second-ran":
    print("lock free", flush=True)
