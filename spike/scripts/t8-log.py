#!/usr/bin/env python3
"""t8-log.py — Task 8 of spike 2: read the app's log lines of a phone, a simulator or an emulator.

  t8-log.py starttime <ios|android> <log file> [label]
      The start time of one cold start: from the start of the app's process to the bundle's first marker
      (`[spike-upd] start label=...`), both times from the device's own log (the same clock).
      Process start: Android: ActivityManager `Start proc <pid>:<package>`; iOS: the first line that the app's process
      (the marker's pid) writes to the system log.
      Prints `<ms> label=<label> pid=<pid>` or `NA <reason>`; exit 0 / 1.
  t8-log.py median <ms> ...           prints the median.

Log formats that are read:
  Android `adb logcat -v threadtime`:  12-01 22:30:01.123  5678  5700 E ReactNativeJS: [spike-upd] start label=A ...
  iOS simulator `log show --style compact`: 2026-12-01 22:30:01.123 E  Fixture[5678:1a2b] [...] [spike-upd] start ...
  iOS device `idevicesyslog`:          Dec  1 22:30:01.123456 RedBaron Fixture(Foundation)[5678] <Notice>: ...
"""
import re
import statistics
import sys

APP = 'org.ferrobase.spike.fixture'
TIME = re.compile(r'(\d\d):(\d\d):(\d\d)(?:\.(\d+))?')
IOS_PROC = re.compile(r'\bFixture(?:\([^)]*\))?\[(\d+)')


def ms(line):
    m = TIME.search(line)
    if not m:
        return None
    h, mi, s, frac = m.groups()
    frac = (frac or '0')[:3].ljust(3, '0')
    return ((int(h) * 60 + int(mi)) * 60 + int(s)) * 1000 + int(frac)


def has_fraction(line):
    m = TIME.search(line)
    return bool(m and m.group(4))


def android_pid(line):
    parts = line.split()
    return parts[2] if len(parts) > 3 else None


def starttime(platform, path, label=None):
    lines = open(path, errors='replace').read().splitlines()
    marker = next((l for l in lines if '[spike-upd] start label=' in l and (label is None or f'start label={label} ' in l)), None)
    if not marker:
        return None, 'no start marker in the log'
    got = re.search(r'start label=(\S+)', marker).group(1)
    if not has_fraction(marker):
        return None, 'the log has no sub-second times'
    if platform == 'android':
        pid = android_pid(marker)
        start = next((l for l in lines if re.search(rf'Start proc {pid}:{re.escape(APP)}', l)), None)
        if not start:
            return None, f'no "Start proc {pid}:{APP}" line'
    else:
        m = IOS_PROC.search(marker)
        if not m:
            return None, 'no Fixture[pid] in the marker line'
        pid = m.group(1)
        start = next((l for l in lines if (p := IOS_PROC.search(l)) and p.group(1) == pid), None)
    d = ms(marker) - ms(start)
    if d < 0:
        d += 24 * 3600 * 1000
    return f'{d} label={got} pid={pid}', None


def main():
    cmd = sys.argv[1]
    if cmd == 'starttime':
        value, why = starttime(sys.argv[2], sys.argv[3], sys.argv[4] if len(sys.argv) > 4 else None)
        print(value if value else f'NA {why}')
        sys.exit(0 if value else 1)
    if cmd == 'median':
        values = [int(v) for v in sys.argv[2:]]
        print(int(statistics.median(values)) if values else 'NA')
        return
    sys.exit(f'unknown command {cmd}')


if __name__ == '__main__':
    main()
