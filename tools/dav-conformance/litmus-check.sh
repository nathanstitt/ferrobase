#!/usr/bin/env bash
# The check of a litmus output (DAV spec 23.3; plan dav-2 ruling 18 and the owner decision of 2026-12-20).
#
# Usage: tools/dav-conformance/litmus-check.sh <litmus output file>
#
# The script prints the summary of each group and exits with 0 only when each of the five groups (basic, copymove,
# props, locks, http) has a summary with 0 failed, and litmus issued no warning other than the one permitted warning
# (see ALLOWED below). A second warning, also a second warning of that test, fails. The script exits with 1 on a fail,
# and with 2 on bad usage.
set -euo pipefail

if [ "$#" -ne 1 ]; then
    echo "usage: $0 <litmus output file>" >&2
    exit 2
fi
out=$1
if [ ! -r "$out" ]; then
    echo "error: cannot read $out" >&2
    exit 2
fi

# ALLOWED: the one permitted warning, basic/delete_fragment (owner decision 2026-12-20). litmus sends
# `DELETE <collection>/#ment`. hyper builds the request URI with `http::PathAndQuery::from_shared`, which cuts the
# request target at `#` before any handler sees it, so `dav` gets a DELETE of the collection itself. RFC 9112 does not
# allow `#` in a request target. Each other warning fails this check.
allowed_group=basic
allowed_test=delete_fragment

# litmus writes a carriage return before each test line; tr gives each one its own line. In awk, `group` is the group
# that runs and `test` is the last test that started; a WARNING line belongs to that test (a second warning of a test
# comes on a line with no test name).
tr '\r' '\n' <"$out" | awk -v groups="basic copymove props locks http" \
    -v allowed_group="$allowed_group" -v allowed_test="$allowed_test" '
    BEGIN { group = ""; test = ""; warnings = 0; issued = 0; other = 0 }
    /^-> running `[A-Za-z0-9_]+'\'':/ {
        group = $3
        sub(/^`/, "", group)
        sub(/'\'':$/, "", group)
        test = ""
    }
    /^ *[0-9]+\. [A-Za-z0-9_]+\./ {
        name = $0
        sub(/^ *[0-9]+\. /, "", name)
        sub(/\..*$/, "", name)
        test = name
    }
    /WARNING:/ {
        warnings++
        if (group != allowed_group || test != allowed_test) {
            other++
            printf "error: warning in %s/%s: %s\n", group, test, $0 > "/dev/stderr"
        }
    }
    /^-> [0-9]+ warnings? (was|were) issued/ { issued += $2 }
    /^<- summary for `[A-Za-z0-9_]+'\'':/ {
        name = $4
        sub(/^`/, "", name)
        sub(/'\'':$/, "", name)
        summary[name] = $0
    }
    END {
        failed = 0
        print "summary:"
        n = split(groups, list, " ")
        for (i = 1; i <= n; i++) {
            g = list[i]
            if (!(g in summary)) {
                printf "  %s: no summary\n", g
                failed = 1
                continue
            }
            printf "  %s\n", summary[g]
            if (index(summary[g], ", 0 failed.") == 0) {
                failed = 1
            }
        }
        if (issued != warnings) {
            printf "error: litmus issued %d warning(s), but the output has %d WARNING line(s)\n", issued, warnings > "/dev/stderr"
            failed = 1
        }
        if (other > 0) {
            printf "error: litmus issued %d warning(s) other than %s/%s\n", other, allowed_group, allowed_test > "/dev/stderr"
            failed = 1
        }
        if (warnings - other > 1) {
            printf "error: %s/%s issued %d warnings; only one is permitted\n", allowed_group, allowed_test, warnings - other > "/dev/stderr"
            failed = 1
        }
        if (warnings - other == 1) {
            printf "  the one permitted warning: %s/%s (owner decision 2026-12-20)\n", allowed_group, allowed_test
        }
        exit failed
    }
'
