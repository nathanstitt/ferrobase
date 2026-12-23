#!/usr/bin/env python3
"""ota-server-log.py — the server log checks of the flow `ota` of e2e-native/run.sh (plan 5c, Task 20).

  ota-server-log.py [--step=<name>] <log file> <from byte> <check>...
      Reads the lines of a `ferrobase serve` log (stderr, with RUST_LOG=info,ota=debug) from byte <from byte> on
      (the bytes that the server wrote since the step began; a part line at the offset is not read). An `ota` line is
      the debug line of each request below /ota/v1 (design 5c, Task 14):
          <time> DEBUG ota: ota request path="<path>" status=<status> length=<n>
      Prints one line for each check (`  ok   <step>: ...` or `  FAIL <step>: ...`); exit 0 when all pass, 3 when
      one fails. Any other exit (a Python error exits 1, bad arguments 2) means that the checks were not all evaluated.
  ota-server-log.py --self-test
      Checks an 8-line log text with each check kind, also failing ones. Prints `self-test ok`.

Checks (a path regex is searched in the request path):
  count:<n>:<status>:<path regex>   exactly n `ota` lines have that status and a path that matches
  some:<status>:<path regex>        at least one `ota` line has that status and a path that matches
  none:<path regex>                 no `ota` line has a path that matches
  lines:<n>:<regex>                 exactly n lines of the log (any line, not only `ota` lines) match
"""
import os
import re
import sys
import tempfile

# The server writes the path as one quoted field with `\\` and `\"` escapes (crates/ferrobase/src/log_format.rs).
OTA_LINE = re.compile(r' DEBUG ota: ota request path="((?:[^"\\]|\\.)*)" status=(\d{3}) length=\d+\s*$')
ESCAPE = re.compile(r'\\([\\"])')


def read_lines(path, offset):
    with open(path, 'rb') as handle:
        if offset > 0:
            handle.seek(offset - 1)
            # A line that the offset cuts belongs to the time before the step.
            if handle.read(1) != b'\n':
                handle.readline()
        data = handle.read()
    text = data.decode('utf-8', errors='replace')
    return text.split('\n')[:-1] if text.endswith('\n') else text.split('\n')


def ota_requests(lines):
    found = []
    for line in lines:
        match = OTA_LINE.search(line)
        if match:
            found.append((ESCAPE.sub(r'\1', match.group(1)), int(match.group(2))))
    return found


def run_checks(step, lines, checks, out):
    requests = ota_requests(lines)
    failed = False

    def report(ok, text):
        nonlocal failed
        failed |= not ok
        out.append(f"  {'ok  ' if ok else 'FAIL'} {step}: {text}")

    for check in checks:
        kind, _, rest = check.partition(':')
        if kind == 'count':
            want, status, pattern = rest.split(':', 2)
            got = sum(1 for path, code in requests if code == int(status) and re.search(pattern, path))
            report(got == int(want), f'server: {got} requests {status} /{pattern}/ (want {want})')
        elif kind == 'some':
            status, _, pattern = rest.partition(':')
            got = sum(1 for path, code in requests if code == int(status) and re.search(pattern, path))
            report(got > 0, f'server: {got} requests {status} /{pattern}/ (want 1 or more)')
        elif kind == 'none':
            hit = next((f'{code} {path}' for path, code in requests if re.search(rest, path)), None)
            report(hit is None, f'server: no request /{rest}/' + (f' (found {hit[:160]})' if hit else ''))
        elif kind == 'lines':
            want, _, pattern = rest.partition(':')
            got = sum(1 for line in lines if re.search(pattern, line))
            report(got == int(want), f'server: {got} log lines /{pattern}/ (want {want})')
        else:
            raise ValueError(f'unknown check {check}')
    return failed


SAMPLE = (
    'old line before the step\n'
    '2026-12-11T10:11:15.351574Z DEBUG ota: ota request path="/ota/v1/production/hbc-99/ios/0123/manifest.json"'
    ' status=200 length=1745\n'
    '2026-12-11T10:11:15.360000Z DEBUG ota: ota request path="/ota/v1/production/hbc-99/ios/0123/assets/AbC"'
    ' status=200 length=9\n'
    '2026-12-11T10:11:15.368816Z  WARN ferrobase::ota::http: a binary that does not fit code="update_app"\n'
    '2026-12-11T10:11:15.368875Z DEBUG ota: ota request path="/ota/v1/production/hbc-99/ios/0123/manifest.json"'
    ' status=426 length=234\n'
    '2026-12-11T10:11:15.394972Z DEBUG ota: ota request path="/ota/v1/staging/hbc-99/ios/0123/manifest.json"'
    ' status=404 length=73\n'
    '2026-12-11T10:11:15.395000Z DEBUG ota: ota request path="/ota/v1/production/hbc-99/ios/0123/assets/q\\"x"'
    ' status=404 length=0\n'
    # The old unquoted form: the server no longer writes it, so it is no `ota` line.
    '2026-12-11T10:11:15.396000Z DEBUG ota: ota request path=/ota/v1/production/hbc-99/ios/0123/manifest.json'
    ' status=418 length=0\n'
)


def self_test():
    def fail(text):
        print(f'error: self-test: {text}', file=sys.stderr)
        sys.exit(1)

    with tempfile.TemporaryDirectory() as work:
        path = os.path.join(work, 'server.log')
        with open(path, 'w', encoding='utf-8') as handle:
            handle.write(SAMPLE)
        first = len(SAMPLE.split('\n', 1)[0]) + 1
        lines = read_lines(path, first)
        if len(lines) != 7 or lines[0].find('manifest.json" status=200') < 0:
            fail(f'the lines after byte {first} are {lines!r}')
        # An offset inside the first line reads from the next line.
        if read_lines(path, 3) != lines:
            fail('an offset inside a line must start at the next line')
        cases = [
            ('count:1:200:/manifest\\.json$', True),
            ('count:2:200:/manifest\\.json$', False),
            ('count:1:200:/assets/AbC$', True),
            ('count:1:426:/manifest\\.json$', True),
            ('some:200:/manifest\\.json$', True),
            ('some:404:/ota/v1/staging/', True),
            ('some:200:/ota/v1/staging/', False),
            ('none:/assets/', False),
            ('none:/ota/v1/beta/', True),
            ('lines:1: WARN .*update_app', True),
            ('lines:1:old line', False),
            ('lines:0:old line', True),
            ('some:404:/assets/q"x$', True),
            ('some:418:', False),
        ]
        for check, want in cases:
            out = []
            failed = run_checks('self-test', lines, [check], out)
            if failed == want or len(out) != 1:
                fail(f'{check}: passed={not failed}, want {want} ({out})')
        out = []
        if not run_checks('self-test', lines, [c for c, _ in cases], out) or len(out) != len(cases):
            fail('a list with failing checks must fail and print one line for each check')
        try:
            run_checks('self-test', lines, ['nonsense:1'], [])
            fail('an unknown check must stop the run')
        except ValueError:
            pass
    print('self-test ok')


def main():
    args = sys.argv[1:]
    if args == ['--self-test']:
        self_test()
        return
    step = 'server'
    if args and args[0].startswith('--step='):
        step = args.pop(0)[len('--step='):]
    if len(args) < 3:
        print(__doc__, file=sys.stderr)
        sys.exit(2)
    path, offset, checks = args[0], int(args[1]), args[2:]
    out = []
    failed = run_checks(step, read_lines(path, offset), checks, out)
    print('\n'.join(out))
    sys.exit(3 if failed else 0)


if __name__ == '__main__':
    main()
