#!/bin/bash
# maestro-test.sh — the checks of the Maestro command of a run (lib/maestro.sh). No device and no sleep; no connection
# reaches an emulator of this machine: the sandbox refuses each one before it leaves the process.
#
# Usage: bash e2e-native/lib/maestro-test.sh
# The last check runs the installed Maestro (on PATH or in ~/.maestro/bin; JAVA_HOME as for run.sh) for an iOS device
# that does not exist, with a stand-in emulator port that never answers; it is left out when Maestro is not installed.
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-maestro-test.XXXXXX")
PASSED=0
FAILED=0
cleanup() {
    [ -z "${STANDIN:-}" ] || kill "$STANDIN" 2> /dev/null
    rm -rf "$WORK"
}
trap cleanup EXIT

check() { # check <name> <0 when good>
    if [ "$2" = 0 ]; then
        PASSED=$((PASSED + 1))
        echo "  ok   $1"
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL $1"
    fi
}

# shellcheck source=maestro.sh
source "$HERE/maestro.sh" || exit 1

# connect.py <port>...: one line per port, `<port> <errno name, or connected>`, for a TCP connection to localhost.
cat > "$WORK/connect.py" << 'PY'
import errno, socket, sys
for port in sys.argv[1:]:
    try:
        socket.create_connection(('localhost', int(port))).close()
        print(port, 'connected')
    except OSError as error:
        print(port, errno.errorcode.get(error.errno, error.errno))
PY

echo "== the sandbox of Maestro on iOS"
# A listener of this test, on a port that the system gives: the sandbox allows each port but the adb ones. Each
# stand-in writes its port to a FIFO and closes it; the read of the line is the wait.
mkfifo "$WORK/port"
python3 -I -c '
import socket, sys
server = socket.socket()
server.bind(("127.0.0.1", 0))
server.listen(8)
with open(sys.argv[1], "w") as fifo:
    print(server.getsockname()[1], file=fifo)
while True:
    server.accept()[0].close()
' "$WORK/port" &
STANDIN=$!
read -r FREE_PORT < "$WORK/port"
OUT=$(sandbox-exec -p "$(maestro_sandbox_profile)" python3 -I "$WORK/connect.py" 5037 5554 5555 5580 5581 5684 5685 "$FREE_PORT")
for port in 5037 5554 5555 5580 5581 5684 5685; do
    grep -qx "$port EPERM" <<< "$OUT"
    check "port $port is refused in the sandbox" $?
done
grep -qx "$FREE_PORT connected" <<< "$OUT"
check "another port is allowed" $?
kill "$STANDIN" 2> /dev/null
wait "$STANDIN" 2> /dev/null
STANDIN=

echo "== the environment of Maestro"
mkdir -p "$WORK/sdk/platform-tools" "$WORK/bin"
printf '#!/bin/sh\nexit 0\n' > "$WORK/sdk/platform-tools/adb"
# The stand-in Maestro: it writes its arguments, the adb it finds and the SDK variables.
printf '#!/bin/sh\necho "args $*"\necho "adb $(command -v adb || echo none)"\necho "sdk ${ANDROID_HOME:-none} ${ANDROID_SDK_ROOT:-none}"\n' \
    > "$WORK/bin/maestro"
chmod +x "$WORK/sdk/platform-tools/adb" "$WORK/bin/maestro"
run_standin() { # run_standin <platform>
    PLATFORM="$1" DEVICE=the-device MAESTRO="$WORK/bin/maestro" ANDROID_HOME="$WORK/sdk" ANDROID_SDK_ROOT="$WORK/sdk" \
        PATH="$WORK/sdk/platform-tools:/usr/bin:/bin" maestro_on_device test flow.yaml
}
OUT=$(run_standin ios)
grep -qx "args --device the-device test flow.yaml" <<< "$OUT"
check "ios: Maestro gets --device and the arguments" $?
grep -qx "adb none" <<< "$OUT"
check "ios: no adb on the PATH of Maestro" $?
grep -qx "sdk none none" <<< "$OUT"
check "ios: no ANDROID_HOME or ANDROID_SDK_ROOT" $?
OUT=$(run_standin android)
grep -qx "args --device the-device test flow.yaml" <<< "$OUT"
check "android: Maestro gets --device and the arguments" $?
grep -qx "adb $WORK/sdk/platform-tools/adb" <<< "$OUT"
check "android: Maestro keeps adb" $?
grep -qx /usr/bin:/bin <<< "$(path_without_adb "/usr/bin::$WORK/sdk/platform-tools:/bin")"
check "path_without_adb keeps the other directories in order" $?

echo "== the installed Maestro on iOS"
MAESTRO_BIN=$(command -v maestro || echo "$HOME/.maestro/bin/maestro")
if [ ! -x "$MAESTRO_BIN" ]; then
    echo "  (no Maestro installed: the check is left out)"
else
    # A stand-in emulator port of this machine that never answers (as the console port that stopped Maestro in the
    # first device run of G39): it counts the connections that reach it, on IPv4 and IPv6. The first free port from the
    # top of the ports that dadb tries (5555 to 5683).
    python3 -I -c '
import socket, sys, threading
log = open(sys.argv[2], "a")
for port in range(5683, 5554, -1):
    servers = []
    try:
        for family, host in ((socket.AF_INET, "127.0.0.1"), (socket.AF_INET6, "::1")):
            server = socket.socket(family)
            server.bind((host, port))
            server.listen(8)
            servers.append(server)
    except OSError:
        for server in servers:
            server.close()
        continue
    break
else:
    with open(sys.argv[1], "w") as fifo:
        print("none", file=fifo)
    sys.exit(1)
def serve(server):
    while True:
        server.accept()
        print("connection", file=log, flush=True)
for server in servers:
    threading.Thread(target=serve, args=(server,), daemon=True).start()
with open(sys.argv[1], "w") as fifo:
    print(port, file=fifo)
threading.Event().wait()
' "$WORK/port" "$WORK/silent" &
    STANDIN=$!
    read -r SILENT_PORT < "$WORK/port"
    grep -qx '[0-9]*' <<< "$SILENT_PORT"
    check "a free port in the emulator range for the stand-in" $?
    printf 'appId: org.ferrobase.none\n---\n- launchApp\n' > "$WORK/none.yaml"
    STATUS=0
    OUT=$(cd "$WORK" && PLATFORM=ios DEVICE=00000000-0000-0000-0000-000000000000 MAESTRO="$MAESTRO_BIN" \
        maestro_on_device test none.yaml 2>&1) || STATUS=$?
    [ "$STATUS" != 0 ] && grep -q "was requested, but it is not connected" <<< "$OUT"
    check "Maestro ends with 'not connected' for a device that does not exist (port $SILENT_PORT never answers)" $?
    ! grep -q '^connection$' "$WORK/silent"
    check "no connection of Maestro reached the stand-in emulator port $SILENT_PORT" $?
fi

echo "maestro-test: $PASSED ok, $FAILED failed"
[ "$FAILED" = 0 ]
