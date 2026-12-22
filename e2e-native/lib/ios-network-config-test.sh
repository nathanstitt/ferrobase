#!/bin/bash
# ios-network-config-test.sh — the checks of lib/ios-network-config.sh (CA review, item 3: NSAllowsLocalNetworking
# only in a debug binary). No device: scratch Info.plist files. macOS (plutil).
#
# Usage: bash e2e-native/lib/ios-network-config-test.sh
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-ios-network-test.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
PASSED=0
FAILED=0

check() { # check <name> <0 when good>
    if [ "$2" = 0 ]; then
        PASSED=$((PASSED + 1))
        echo "  ok   $1"
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL $1"
    fi
}

# shellcheck source=SCRIPTDIR/ios-network-config.sh
source "$HERE/ios-network-config.sh" || { echo "  FAIL lib/ios-network-config.sh does not load"; exit 1; }

# The Info.plist that One's prebuild writes: ATS on, with the local network exception.
prebuilt() { # prebuilt <file>
    cat > "$1" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Fixture</string>
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsArbitraryLoads</key><false/>
    <key>NSAllowsLocalNetworking</key><true/>
  </dict>
</dict>
</plist>
EOF
}
has_local() { plutil -extract NSAppTransportSecurity.NSAllowsLocalNetworking raw "$1" > /dev/null 2>&1; }
yes_if() { "$@" && echo 0 || echo 1; }
no_if() { "$@" && echo 1 || echo 0; }

RELEASE="$WORK/release.plist"
prebuilt "$RELEASE"
ios_network_for_config release "$RELEASE"
check "the release Info.plist has no NSAllowsLocalNetworking" "$(no_if has_local "$RELEASE")"
check "the release Info.plist keeps NSAllowsArbitraryLoads false" \
    "$([ "$(plutil -extract NSAppTransportSecurity.NSAllowsArbitraryLoads raw "$RELEASE" 2>/dev/null)" = false ] && echo 0 || echo 1)"
check "the release Info.plist keeps its other keys" \
    "$([ "$(plutil -extract CFBundleName raw "$RELEASE" 2>/dev/null)" = Fixture ] && echo 0 || echo 1)"
ios_network_for_config release "$RELEASE"
check "a second release step on the same file is no error" "$?"
check "check release passes for the release Info.plist" "$(yes_if ios_network_check release "$RELEASE" 2> /dev/null)"

DEBUG="$WORK/debug.plist"
prebuilt "$DEBUG"
ios_network_for_config debug "$DEBUG"
check "the debug Info.plist keeps NSAllowsLocalNetworking" "$(yes_if has_local "$DEBUG")"
check "check debug passes for the debug Info.plist" "$(yes_if ios_network_check debug "$DEBUG" 2> /dev/null)"

check "check release refuses an Info.plist with NSAllowsLocalNetworking" \
    "$(no_if ios_network_check release "$DEBUG" 2> /dev/null)"
check "check debug refuses an Info.plist with no NSAllowsLocalNetworking" \
    "$(no_if ios_network_check debug "$RELEASE" 2> /dev/null)"
# TLS review of Task 32, item 7: the other ways to allow plain HTTP to the dev server are refused in a release binary.
ats() { # ats <file> <the inner keys of NSAppTransportSecurity>
    printf '%s\n' '<?xml version="1.0" encoding="UTF-8"?>' \
        '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">' \
        "<plist version=\"1.0\"><dict><key>NSAppTransportSecurity</key><dict>$2</dict></dict></plist>" > "$1"
}
exception() { # exception <domain> <key>: an exception domain with <key> true
    printf '<key>NSExceptionDomains</key><dict><key>%s</key><dict><key>%s</key><true/></dict></dict>' "$1" "$2"
}
ats "$WORK/arbitrary.plist" '<key>NSAllowsArbitraryLoads</key><true/>'
check "check release refuses NSAllowsArbitraryLoads true" "$(no_if ios_network_check release "$WORK/arbitrary.plist" 2> /dev/null)"
for domain in localhost my-mac.local local 192.168.1.2 10.0.2.2; do
    ats "$WORK/exception.plist" "$(exception "$domain" NSExceptionAllowsInsecureHTTPLoads)"
    check "check release refuses NSExceptionAllowsInsecureHTTPLoads for $domain" \
        "$(no_if ios_network_check release "$WORK/exception.plist" 2> /dev/null)"
done
ats "$WORK/exception.plist" "$(exception local NSAllowsLocalNetworking)"
check "check release refuses NSAllowsLocalNetworking in an exception domain" \
    "$(no_if ios_network_check release "$WORK/exception.plist" 2> /dev/null)"
ats "$WORK/exception.plist" "$(exception example.com NSExceptionAllowsInsecureHTTPLoads)"
check "check release keeps an exception of a public name (not the dev server)" \
    "$(yes_if ios_network_check release "$WORK/exception.plist" 2> /dev/null)"

check "check refuses a file that is not a plist" "$(no_if ios_network_check release "$WORK/missing.plist" 2> /dev/null)"
check "an unknown configuration is an error" "$(no_if ios_network_for_config profile "$DEBUG" 2> /dev/null)"

echo "ios-network-config-test: $PASSED checks ok, $FAILED failed"
[ "$FAILED" = 0 ]
