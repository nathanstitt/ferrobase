#!/bin/sh
# ios-try.sh <bundle file> — put a JS or bytecode bundle in a copy of the release app, start it, print JS errors
set -e
U=0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
rm -rf /tmp/Fixture.app && cp -R "$ROOT/reference/bin/Fixture-release.app" /tmp/Fixture.app
cp "$1" /tmp/Fixture.app/main.jsbundle
xcrun simctl terminate $U org.ferrobase.spike.fixture 2>/dev/null || true
xcrun simctl install $U /tmp/Fixture.app
xcrun simctl launch $U org.ferrobase.spike.fixture >/dev/null
sleep 4
xcrun simctl spawn $U log show --last 6s --predicate 'process == "Fixture"' 2>/dev/null | grep -E "react.log:javascript" | cut -c90-1500 | head -8
echo "--- running: $(xcrun simctl spawn $U launchctl list | grep -c fixture)"
