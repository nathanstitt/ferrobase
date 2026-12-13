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

# ios_network_no_cleartext <Info.plist>: the other ATS keys that allow plain HTTP to the dev server (TLS review of
# Task 32, item 7): NSAllowsArbitraryLoads true, and an exception domain for localhost, `local` or a name below it, or
# an IP literal, with NSExceptionAllowsInsecureHTTPLoads or NSAllowsLocalNetworking true. A domain key can hold dots,
# which a plutil key path cannot name, so the file is read with plistlib.
ios_network_no_cleartext() {
    python3 -I - "$1" <<'PY'
import ipaddress, plistlib, sys
with open(sys.argv[1], 'rb') as f:
    ats = plistlib.load(f).get('NSAppTransportSecurity') or {}
found = []
if ats.get('NSAllowsArbitraryLoads') is True:
    found.append('NSAllowsArbitraryLoads')
def dev_host(domain):
    name = domain.lower().rstrip('.')
    if name in ('localhost', 'local') or name.endswith('.local'):
        return True
    try:
        ipaddress.ip_address(name)
        return True
    except ValueError:
        return False
for domain, keys in (ats.get('NSExceptionDomains') or {}).items():
    if not dev_host(domain) or not isinstance(keys, dict):
        continue
    for key in ('NSExceptionAllowsInsecureHTTPLoads', 'NSAllowsLocalNetworking'):
        if keys.get(key) is True:
            found.append(f'{key} for {domain}')
for item in found:
    print(f'error: the release Info.plist allows plain HTTP to the dev server: {item}', file=sys.stderr)
sys.exit(1 if found else 0)
PY
}

# ios_network_check <release|debug> <Info.plist>: release refuses NSAllowsLocalNetworking and the keys of
# ios_network_no_cleartext; debug needs NSAllowsLocalNetworking (the dev server on the LAN). A file that is not a plist
# fails.
ios_network_check() {
    plutil -lint -s "$2" > /dev/null || { echo "error: $2 is not a plist" >&2; return 1; }
    local value
    value=$(plutil -extract NSAppTransportSecurity.NSAllowsLocalNetworking raw "$2" 2> /dev/null) || value=""
    case "$1" in
        release)
            [ -z "$value" ] || { echo "error: the release Info.plist has NSAllowsLocalNetworking" >&2; return 1; }
            ios_network_no_cleartext "$2" ;;
        debug)
            [ "$value" = true ] || { echo "error: the debug Info.plist has no NSAllowsLocalNetworking" >&2; return 1; } ;;
        *) echo "error: unknown configuration $1" >&2; return 2 ;;
    esac
}
