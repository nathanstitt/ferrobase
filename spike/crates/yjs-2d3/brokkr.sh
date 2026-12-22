#!/bin/bash
# Runs one timed part of the yjs-2d3 spike (S3, S4 or S6) on the Linux build machine through buri-run, from committed
# code only, and only when the machine has no other build.
#
#   spike/crates/yjs-2d3/brokkr.sh <worktree> s3 <yrs|octo> --round <1|2|3>
#   spike/crates/yjs-2d3/brokkr.sh <worktree> s4 <yrs|octo> --run <1|2|3>
#   spike/crates/yjs-2d3/brokkr.sh <worktree> s6 <yrs|octo>
#
# - One command is one round of S3 (a baseline run and an import run, about 3 min) or one run of S4 (about 3 min), so
#   the engines run in turn: yrs 1, octo 1, yrs 2, octo 2, yrs 3, octo 3. `yjs-2d3 report s3` (or s4) on the Mac
#   joins the `S3RUN` / `S4RUN` lines of all the parts into the overall row of each engine.
# - S4 prints a stall analysis in its part (the phases of each writer transaction, the WAL checkpoints, the
#   compaction, the largest stalls and what ran then, and /proc/pressure each second).
# - buri-run copies the working tree (not .git), so this script refuses a tree with any change or untracked file, and
#   gives the binary the commit (`git rev-parse HEAD`) in YJS_2D3_COMMIT.
# - YJS_2D3_REQUIRE_IDLE=1: after the build, the binary checks that no other cargo, rustc, clippy-driver or rustdoc
#   process runs; if one runs, it prints `busy: …` and stops with no result (run it again later). During the run it
#   records the load each second and marks the run not valid when another build starts (R5).
# - The scratch directory is /srv/ferrobase/scratch (on the disk; /tmp can be a tmpfs).
# - Cargo runs with --offline: the crates of spike/Cargo.lock must be in the cargo registry of the machine. If they are
#   not, cargo stops with "failed to select a version … (offline)" or "attempting to make an HTTP request, but
#   --offline was specified"; then the crates must first be fetched once on the machine
#   (`cargo fetch --manifest-path spike/Cargo.toml`, which needs the network there).
# - The result files written on the machine do not come back (the next copy deletes them). The log is the way back:
#   save the text from `## S3 part …` (or S4, S6) to the VERDICT lines as
#   spike/crates/yjs-2d3/results/parts/<spike>-linux-<part>.md, then run `yjs-2d3 report <spike>` on the Mac.
set -euo pipefail
if [ $# -lt 3 ]; then
    echo "usage: brokkr.sh <worktree> <s3|s4|s6> <yrs|octo> [--round <n> | --run <n>]" >&2
    exit 2
fi
wt="${1%/}"
shift
case "$1" in
    s3 | s4 | s6) ;;
    *)
        echo "brokkr.sh: only s3, s4 and s6 are timed parts" >&2
        exit 2
        ;;
esac
if [ -n "$(git -C "$wt" status --porcelain)" ]; then
    echo "brokkr.sh: refused: $wt has uncommitted or untracked files (buri-run copies the working tree; commit first)" >&2
    exit 2
fi
head="$(git -C "$wt" rev-parse HEAD)"
exec /Users/nas/code/vendor/bin/buri-run "$wt" -- env YJS_2D3_COMMIT="$head" YJS_2D3_REQUIRE_IDLE=1 \
    YJS_2D3_SCRATCH=/srv/ferrobase/scratch sh -c 'mkdir -p "$YJS_2D3_SCRATCH" &&
        cargo build -q --release --offline --manifest-path spike/Cargo.toml -p yjs-2d3 &&
        cargo run -q --release --offline --manifest-path spike/Cargo.toml -p yjs-2d3 -- "$@"' sh "$@"
