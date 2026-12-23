#!/bin/bash
# The real-cgroup check of the router (plan 9-2, Task 11 Step 5). Run it as root on a Linux host with systemd 254 or
# later and cgroup v2, after the build of the workspace:
#
#   cargo build -p ferrobase --features test-support && cargo build -p ferrobase-router
#   sudo crates/ferrobase-router/tests/root-cgroup-check.sh
#
# It installs the two systemd units of the README ("The systemd units") for a scratch root, makes one org (its create
# opens it, so a shard starts), and checks:
#   (a) the helper runs in <unit cgroup>/helper (DelegateSubgroup=helper);
#   (b) the shard runs in <unit cgroup>/shards/child-<helper pid>-<id>, and memory.max, pids.max and cpu.max there are
#       the values of router.toml, as the router writes them;
#   (c) after a stop of the helper unit no process of the uid range is left, and the shards cgroup has no process;
#   (d) the router logged no `nofile_low` (its unit has LimitNOFILE=65536).
# It prints PASS or FAIL for each, and exits with 1 when one fails. A trap removes the units, the scratch root and the
# binary copies on each exit. The system user ferrobase-router stays.
#
# `--dry-run` (no root needed) prints the systemd version check, the unit files, router.toml and the expected cgroup
# values, and changes nothing.
set -eu

# The checkout and its build.
CHECKOUT=/srv/ferrobase/wt/ferrobase-shards-9-2
BUILD="$CHECKOUT/target/debug"
# The binaries that the units run: copies of root, so that the helper's start checks pass.
BINARIES="ferrobase ferrobase-router"
BIN_DIR=/srv/ferrobase-router-root-bins/cgroup-check
# The `ops` fixture of the core, whose app the end to end tests use, and the node modules of that app.
FIXTURE="$CHECKOUT/crates/ferrobase/tests/fixtures/ops"
NODE_MODULES="$CHECKOUT/example/node_modules"
# The scratch directory: the router's root and a copy of the fixture.
SCRATCH=/srv/ferrobase-router-cgroup-check
ROOT="$SCRATCH/root"
APP="$SCRATCH/fixture/app"
ROUTER_USER=ferrobase-router
HELPER_UNIT=ferrobase-router-helper.service
ROUTER_UNIT=ferrobase-router.service
UNIT_DIR=/etc/systemd/system
UNIT_CGROUP="/sys/fs/cgroup/system.slice/$HELPER_UNIT"
CGROUP_ROOT="$UNIT_CGROUP/shards"
# The uid range: outside each system uid (the helper refuses a uid of the range with a passwd entry).
UID_BASE=3999200
UID_RANGE=8
# The limits of a shard, small and known.
MEMORY_MB=1024
PIDS=256
CPU=50
BIND=127.0.0.1:18731
BASE_DOMAIN=example.test
SLUG=cgcheck
PLAN=solo
# The bounds of the waits, in seconds.
SERVE_WAIT=60
CREATE_WAIT=900
STOP_WAIT=30

DRY_RUN=0
if [ "${1-}" = "--dry-run" ]; then
    DRY_RUN=1
elif [ "$#" -gt 0 ]; then
    echo "usage: $0 [--dry-run]" >&2
    exit 2
fi

# The expected texts of the cgroup files, as `Limits::memory_text` and `Limits::cpu_text` of src/cgroup.rs write them.
EXPECT_MEMORY=$((MEMORY_MB * 1024 * 1024))
EXPECT_PIDS=$PIDS
EXPECT_CPU="$((CPU * 1000)) 100000"

# The major version of systemd from the first line of `systemctl --version` ("systemd 257 (257.13-1~deb13u1)").
systemd_version() {
    systemctl --version | sed -n '1s/^systemd \([0-9][0-9]*\).*/\1/p'
}

helper_unit_text() {
    local router_uid=$1 router_gid=$2
    cat <<EOF
[Unit]
Description=Ferrobase router: the root helper (cgroup check)

[Service]
ExecStartPre=/bin/sh -c 'echo "+memory +pids +cpu" > $UNIT_CGROUP/cgroup.subtree_control'
ExecStartPre=/bin/mkdir -p $CGROUP_ROOT
ExecStartPre=/bin/sh -c 'echo "+memory +pids +cpu" > $CGROUP_ROOT/cgroup.subtree_control'
ExecStart=$BIN_DIR/ferrobase-router helper --root $ROOT --router-uid $router_uid --router-gid $router_gid --uid-base $UID_BASE --uid-range $UID_RANGE --ferrobase-bin $BIN_DIR/ferrobase --cgroup-root $CGROUP_ROOT
User=root
Delegate=yes
DelegateSubgroup=helper
KillMode=control-group
Restart=on-failure
EOF
}

router_unit_text() {
    cat <<EOF
[Unit]
Description=Ferrobase router (cgroup check)
Requires=$HELPER_UNIT
After=$HELPER_UNIT

[Service]
ExecStart=$BIN_DIR/ferrobase-router serve --root $ROOT
User=$ROUTER_USER
NoNewPrivileges=yes
LimitNOFILE=65536
Restart=on-failure
EOF
}

router_toml_text() {
    cat <<EOF
[router]
baseDomain = "$BASE_DOMAIN"
ferrobaseBin = "$BIN_DIR/ferrobase"
publicScheme = "http"

[router.http]
bind = "$BIND"

[apps]
one = "$APP"

[plans.$PLAN]
shared = false
idleMinutes = 0

[shards]
cap = 1
max = 2
idleStopMinutes = 0
cgroupRoot = "$CGROUP_ROOT"
memoryMb = $MEMORY_MB
pids = $PIDS
cpu = $CPU
uidBase = $UID_BASE
uidRange = $UID_RANGE

[builds]
concurrency = 1
memoryMb = 2048
pids = 1024
cpu = 200
EOF
}

version=$(systemd_version)
if [ -z "$version" ] || [ "$version" -lt 254 ]; then
    echo "FAIL: systemd ${version:-of an unknown version} is older than 254 (DelegateSubgroup= needs 254)" >&2
    exit 1
fi
echo "systemd $version: DelegateSubgroup= is supported"

if [ "$DRY_RUN" = 1 ]; then
    echo "--- $UNIT_DIR/$HELPER_UNIT (with the uid and gid of $ROUTER_USER)"
    helper_unit_text '<R>' '<G>'
    echo "--- $UNIT_DIR/$ROUTER_UNIT"
    router_unit_text
    echo "--- $ROOT/router.toml"
    router_toml_text
    echo "--- the expected cgroup files of the shard"
    echo "memory.max = $EXPECT_MEMORY"
    echo "pids.max = $EXPECT_PIDS"
    echo "cpu.max = $EXPECT_CPU"
    exit 0
fi

if [ "$(id -u)" != 0 ]; then
    echo "run this script as root (or with --dry-run)" >&2
    exit 2
fi
if [ "$(cat /proc/sys/fs/protected_hardlinks)" != 1 ]; then
    echo "FAIL: fs.protected_hardlinks is not 1 (the helper refuses to start)" >&2
    exit 1
fi
if [ ! -f /sys/fs/cgroup/cgroup.controllers ]; then
    echo "FAIL: /sys/fs/cgroup is not cgroup v2" >&2
    exit 1
fi
for name in $BINARIES; do
    if [ ! -x "$BUILD/$name" ]; then
        echo "FAIL: no $BUILD/$name: build the workspace first (see the head of this script)" >&2
        exit 1
    fi
done
for dir in "$FIXTURE/app" "$NODE_MODULES"; do
    if [ ! -d "$dir" ]; then
        echo "FAIL: no directory $dir" >&2
        exit 1
    fi
done
if [ -e "$SCRATCH" ] || [ -e "$UNIT_DIR/$HELPER_UNIT" ] || [ -e "$UNIT_DIR/$ROUTER_UNIT" ]; then
    echo "FAIL: $SCRATCH or a unit file exists: remove the rest of an earlier run first" >&2
    exit 1
fi
last=$((UID_BASE + UID_RANGE - 1))
for uid in $(seq "$UID_BASE" "$last"); do
    if getent passwd "$uid" >/dev/null; then
        echo "FAIL: the uid $uid of the range has a passwd entry" >&2
        exit 1
    fi
done

cleanup() {
    status=$?
    set +e
    echo "--- cleanup"
    for unit in "$ROUTER_UNIT" "$HELPER_UNIT"; do
        if [ -e "$UNIT_DIR/$unit" ]; then
            systemctl stop "$unit"
            systemctl disable "$unit" 2>/dev/null
            rm -f "$UNIT_DIR/$unit"
        fi
    done
    systemctl daemon-reload
    systemctl reset-failed "$ROUTER_UNIT" "$HELPER_UNIT" 2>/dev/null
    rm -rf "$SCRATCH" "$BIN_DIR"
    echo "note: the system user $ROUTER_USER stays (userdel $ROUTER_USER removes it)"
    exit "$status"
}
trap cleanup EXIT

# The router's user and its own group, outside the range (a system uid is below 1000).
if ! getent passwd "$ROUTER_USER" >/dev/null; then
    useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin "$ROUTER_USER"
fi
router_uid=$(id -u "$ROUTER_USER")
router_gid=$(id -g "$ROUTER_USER")
if [ "$router_uid" -ge "$UID_BASE" ] && [ "$router_uid" -le "$last" ]; then
    echo "FAIL: the uid $router_uid of $ROUTER_USER is in the range" >&2
    exit 1
fi

# The binaries: files of root, 0755, in directories of root that the group and others cannot write.
install -d -o root -g root -m 0755 "$(dirname "$BIN_DIR")"
install -d -o root -g root -m 0755 "$BIN_DIR"
for name in $BINARIES; do
    install -o root -g root -m 0755 "$BUILD/$name" "$BIN_DIR/$name"
done

# The scratch directory: the root (0711 of root in a parent of root that others cannot write; ruling 3: the helper
# makes the directories in it), and the fixture (of root, readable by each uid: the build jobs and the shards read the
# app).
install -d -o root -g root -m 0755 "$SCRATCH"
install -d -o root -g root -m 0711 "$ROOT"
cp -R "$FIXTURE" "$SCRATCH/fixture"
chown -R root:root "$SCRATCH/fixture"
chmod -R u+rwX,go+rX,go-w "$SCRATCH/fixture"
ln -s "$NODE_MODULES" "$APP/node_modules"
router_toml_text >"$ROOT/router.toml"
printf 'FERROBASE_TEST_VALUE=1\n' >"$ROOT/operator.env"
chown "$ROUTER_USER:$ROUTER_USER" "$ROOT/router.toml" "$ROOT/operator.env"
chmod 0600 "$ROOT/router.toml" "$ROOT/operator.env"

helper_unit_text "$router_uid" "$router_gid" >"$UNIT_DIR/$HELPER_UNIT"
router_unit_text >"$UNIT_DIR/$ROUTER_UNIT"
systemctl daemon-reload

# The helper first, until its socket exists; then the router, until its admin socket answers.
since=$(date '+%Y-%m-%d %H:%M:%S')
systemctl start "$HELPER_UNIT"
waited=0
until [ -S "$ROOT/helper/helper.sock" ]; do
    if [ "$waited" -ge "$SERVE_WAIT" ]; then
        echo "FAIL: the helper did not serve in $SERVE_WAIT s" >&2
        journalctl -u "$HELPER_UNIT" --no-pager -n 50 >&2
        exit 1
    fi
    sleep 1
    waited=$((waited + 1))
done
systemctl start "$ROUTER_UNIT"
waited=0
until "$BIN_DIR/ferrobase-router" --root "$ROOT" org list >/dev/null 2>&1; do
    if [ "$waited" -ge "$SERVE_WAIT" ]; then
        echo "FAIL: the router did not serve in $SERVE_WAIT s" >&2
        journalctl -u "$ROUTER_UNIT" --no-pager -n 50 >&2
        exit 1
    fi
    sleep 1
    waited=$((waited + 1))
done
echo "the helper and the router serve"

# The create builds the org and opens it (README, "Create an org"): a shard starts. Then one request through the
# front with the org's Host, which the open org answers.
if ! timeout "$CREATE_WAIT" "$BIN_DIR/ferrobase-router" --root "$ROOT" org create "$SLUG" --plan "$PLAN" --app one \
    --owner-email owner@example.test >/dev/null; then
    echo "FAIL: org create $SLUG" >&2
    journalctl -u "$ROUTER_UNIT" -u "$HELPER_UNIT" --no-pager -n 80 >&2
    exit 1
fi
status_code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 60 -H "Host: $SLUG.$BASE_DOMAIN" "http://$BIND/" || true)
echo "GET / of $SLUG through the front: $status_code"

shards=$("$BIN_DIR/ferrobase-router" --root "$ROOT" shard list)
shard_pid=$(printf '%s\n' "$shards" | sed -n 's/.*"pid": *\([0-9][0-9]*\).*/\1/p' | head -n 1)
shard_slot=$(printf '%s\n' "$shards" | sed -n 's/.*"slot": *\([0-9][0-9]*\).*/\1/p' | head -n 1)
if [ -z "$shard_pid" ] || [ -z "$shard_slot" ]; then
    echo "FAIL: no shard with a pid and a slot in: $shards" >&2
    exit 1
fi
helper_pid=$(systemctl show -p MainPID --value "$HELPER_UNIT")
echo "helper pid $helper_pid, shard pid $shard_pid (slot $shard_slot, uid $((UID_BASE + shard_slot)))"

failed=0
check() {
    if [ "$2" = "$3" ]; then
        echo "PASS ($1): $2"
    else
        echo "FAIL ($1): found '$2', expected '$3'"
        failed=1
    fi
}

# (a) The helper runs in <unit>/helper.
helper_cgroup=$(sed -n 's/^0:://p' "/proc/$helper_pid/cgroup")
check a "$helper_cgroup" "/system.slice/$HELPER_UNIT/helper"

# (b) The shard runs in <unit>/shards/child-<helper pid>-<id>, with the limits of router.toml.
shard_cgroup=$(sed -n 's/^0:://p' "/proc/$shard_pid/cgroup")
prefix="/system.slice/$HELPER_UNIT/shards/child-$helper_pid-"
case "$shard_cgroup" in
    "$prefix"[0-9]*) shard_in_place=yes ;;
    *) shard_in_place=no ;;
esac
check b "the shard cgroup $shard_cgroup is ${prefix}<id>: $shard_in_place" "the shard cgroup $shard_cgroup is ${prefix}<id>: yes"
dir="/sys/fs/cgroup$shard_cgroup"
check b "$(cat "$dir/memory.max" 2>/dev/null || echo none)" "$EXPECT_MEMORY"
check b "$(cat "$dir/pids.max" 2>/dev/null || echo none)" "$EXPECT_PIDS"
check b "$(cat "$dir/cpu.max" 2>/dev/null || echo none)" "$EXPECT_CPU"

# (d) The limit of open files of the router unit covers its connection caps.
nofile_lines=$(journalctl -u "$ROUTER_UNIT" --since "$since" --no-pager | grep -c nofile_low || true)
check d "nofile_low lines: $nofile_lines" "nofile_low lines: 0"

# (c) A stop of the helper unit ends each process of the range (the router stops too: it requires the helper).
systemctl stop "$HELPER_UNIT"
waited=0
left=""
while :; do
    left=$(ps -e -o uid=,pid= | awk -v first="$UID_BASE" -v last="$last" '$1 >= first && $1 <= last { print $2 }' | tr '\n' ' ')
    if [ -z "$left" ] || [ "$waited" -ge "$STOP_WAIT" ]; then
        break
    fi
    sleep 1
    waited=$((waited + 1))
done
check c "processes of the range: ${left:-none}" "processes of the range: none"
procs="gone"
if [ -e "$CGROUP_ROOT/cgroup.procs" ]; then
    procs=$(find "$CGROUP_ROOT" -name cgroup.procs -exec cat {} + | tr '\n' ' ')
    procs=${procs:-empty}
fi
case "$procs" in
    gone | empty) procs_ok=yes ;;
    *) procs_ok=no ;;
esac
check c "the shards cgroup ($procs) is gone or empty: $procs_ok" "the shards cgroup ($procs) is gone or empty: yes"

if [ "$failed" = 0 ]; then
    echo "RESULT: PASS"
else
    echo "RESULT: FAIL"
    exit 1
fi
