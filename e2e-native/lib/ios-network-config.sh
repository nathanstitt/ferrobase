# shellcheck shell=bash
# ios-network-config.sh — NSAllowsLocalNetworking of the iOS fixture, for the debug configuration only (CA review of
# Task 31, item 3). One's prebuild writes the key into the one Info.plist of both configurations; a release binary
# must not have it. Tests: lib/ios-network-config-test.sh.

# ios_network_for_config <release|debug> <Info.plist>: a release Info.plist loses NSAllowsLocalNetworking (its other
# ATS keys stay); a debug Info.plist does not change.
ios_network_for_config() {
    case "$1" in
        debug) return 0 ;;
        release) ;;
        *) echo "error: unknown configuration $1" >&2; return 2 ;;
    esac
    plutil -lint -s "$2" > /dev/null || return 1
    if plutil -extract NSAppTransportSecurity.NSAllowsLocalNetworking raw "$2" > /dev/null 2>&1; then
        plutil -remove NSAppTransportSecurity.NSAllowsLocalNetworking "$2" || return 1
    fi
}

# ios_network_check <release|debug> <Info.plist>: release refuses NSAllowsLocalNetworking; debug needs it (the dev
# server on the LAN). A file that is not a plist fails.
ios_network_check() {
    plutil -lint -s "$2" > /dev/null || { echo "error: $2 is not a plist" >&2; return 1; }
    local value
    value=$(plutil -extract NSAppTransportSecurity.NSAllowsLocalNetworking raw "$2" 2> /dev/null) || value=""
    case "$1" in
        release)
            [ -z "$value" ] || { echo "error: the release Info.plist has NSAllowsLocalNetworking" >&2; return 1; } ;;
        debug)
            [ "$value" = true ] || { echo "error: the debug Info.plist has no NSAllowsLocalNetworking" >&2; return 1; } ;;
        *) echo "error: unknown configuration $1" >&2; return 2 ;;
    esac
}
