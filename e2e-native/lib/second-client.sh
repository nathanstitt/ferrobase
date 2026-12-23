# shellcheck shell=bash
# The second client of the flow server of run-dev.sh (sourced; bash).
#
#   second_client <ws url> <user id> <email> <password> <title>
#       runs lib/second-client.mjs with node; its exit and output are the client's (second-client.mjs header).
#
# The password goes into the environment of that one node process (the prefix assignment; no export): the argument
# list of a process is readable by every local user (`ps`, /proc/<pid>/cmdline is 0444), its environment only by the
# same user and root (/proc/<pid>/environ is 0400).

second_client() {
    SECOND_CLIENT_PASSWORD="$4" node "$(dirname "${BASH_SOURCE[0]}")/second-client.mjs" "$1" "$2" "$3" "$5"
}
