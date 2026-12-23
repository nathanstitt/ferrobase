# shellcheck shell=bash
# The Maestro command of a run (sourced by run.sh; bash): `maestro_on_device <maestro arguments>` runs Maestro for
# $DEVICE on $PLATFORM. Needs MAESTRO, DEVICE and PLATFORM.
#
# Maestro 2.6.1 lists the Android devices before each flow on both platforms (DeviceService.listDevices; neither
# --device nor --platform stops it). Its library dadb asks the adb server on localhost:5037; when that server lists no
# device, dadb connects to each localhost port from 5555 to 5683 and waits for the adb handshake with no time limit. A
# port of an emulator of another session that does not answer the handshake (its console port, or an emulator that is
# still booting) stops Maestro for ever: in the first device run of G39, an iOS flow waited 8 minutes on port 5580.
#
# On iOS Maestro needs no Android port. It runs in a sandbox that refuses each TCP connection to the adb server port
# and to each emulator port (5554 to 5685, the console and adb ports of each emulator). dadb then finds no Android
# device at once, and Maestro talks only to the simulator $DEVICE.
#
# The sandbox alone is not enough: when dadb cannot reach port 5037, it starts a server (`adb -P 5037 start-server`,
# dadb AdbBinary.ensureServerRunning) with the adb that `which adb` or ANDROID_HOME gives. That adb inherits the
# sandbox: with no server on the machine, it would leave a server daemon that cannot reach an emulator, and the adb of
# every other session would then use that server. So the first adb on the PATH of Maestro is lib/no-adb/adb, which
# refuses, and the environment has no Android SDK. No other directory of the PATH is changed.
#
# On Android Maestro uses the adb server, so the sandbox cannot be used. Our emulator is always on that server, so the
# list is never empty and dadb does not try the ports. Maestro still asks each device of the server for its properties
# before it takes $DEVICE; dadb has the server port 5037 fixed, and a second adb server would connect to each emulator
# of the machine, so a run cannot hide the other devices of the machine from it.

# The first and last ports that an emulator can use (console port 5554 to 5684, adb port one more).
MAESTRO_EMULATOR_PORTS=(5554 5685)

# maestro_sandbox_profile: the sandbox profile of Maestro on iOS (sandbox-exec(1)): everything is allowed but a TCP
# connection to the adb server or an emulator port.
maestro_sandbox_profile() {
    local port rules='(deny network-outbound (remote tcp "localhost:5037"))'
    for ((port = MAESTRO_EMULATOR_PORTS[0]; port <= MAESTRO_EMULATOR_PORTS[1]; port++)); do
        rules+=" (deny network-outbound (remote tcp \"localhost:$port\"))"
    done
    printf '(version 1) (allow default) %s\n' "$rules"
}

# The directory of the adb that refuses (lib/no-adb), first on the PATH of Maestro on iOS.
MAESTRO_NO_ADB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/no-adb" && pwd)" || return 1

# maestro_on_device <maestro arguments>: Maestro for $DEVICE, on iOS in the sandbox above.
maestro_on_device() {
    if [ "$PLATFORM" = ios ]; then
        env -u ANDROID_HOME -u ANDROID_SDK_ROOT PATH="$MAESTRO_NO_ADB_DIR:$PATH" \
            /usr/bin/sandbox-exec -p "$(maestro_sandbox_profile)" "$MAESTRO" --device "$DEVICE" "$@"
    else
        "$MAESTRO" --device "$DEVICE" "$@"
    fi
}
