#!/usr/bin/env python3
"""q6-assert.py <step name> <log file> <check>... : checks the Q6 lines of one step's app log.
Checks:
  style:<probe>:<theme>:<key>=<json>   the last `Q6 style <probe> theme=<theme> {...}` line has key == value
  layout:<probe>:w=<n>[:h=<n>]         a `Q6 layout <probe> w=<n> h=<n>` line exists
  last-layout:<probe>:w=<n>            the last layout line of the probe has that width
  line:<regex>                         a line matches
  noline:<regex>                       no line matches
  order:<regex1>|<regex2>|...          lines match in this order
Prints one line per check; exits 1 when one fails."""
import json, re, sys

step, path, *checks = sys.argv[1:]
lines = [l.rstrip('\n') for l in open(path, encoding='utf-8', errors='replace')]
failed = False


def report(ok, text):
    global failed
    failed |= not ok
    print(f"  {'ok  ' if ok else 'FAIL'} {step}: {text}")


for check in checks:
    kind, _, rest = check.partition(':')
    if kind == 'style':
        probe, theme, assignment = rest.split(':', 2)
        key, _, expected = assignment.partition('=')
        want = json.loads(expected)
        found = [l for l in lines if l.startswith(f'Q6 style {probe} theme={theme} ')]
        got = json.loads(found[-1].split(' ', 4)[4]).get(key) if found else '(no style line)'
        report(got == want, f'{probe} [{theme}] {key} = {json.dumps(got)} (want {json.dumps(want)})')
    elif kind in ('layout', 'last-layout'):
        probe, *dims = rest.split(':')
        pattern = re.compile(rf'^Q6 layout {re.escape(probe)} ' + ' '.join(dims).replace('=', '='))
        found = [l for l in lines if l.startswith(f'Q6 layout {probe} ')]
        ok = bool(found) and (pattern.match(found[-1]) if kind == 'last-layout' else any(pattern.match(l) for l in found))
        report(bool(ok), f'{kind} {probe} {" ".join(dims)} (seen: {"; ".join(l[10:] for l in found) or "none"})')
    elif kind == 'line':
        hit = next((l for l in lines if re.search(rest, l)), None)
        report(hit is not None, f'line /{rest}/' + (f' -> {hit[:120]}' if hit else ''))
    elif kind == 'noline':
        hit = next((l for l in lines if re.search(rest, l)), None)
        report(hit is None, f'no line /{rest}/' + (f' (found {hit[:120]})' if hit else ''))
    elif kind == 'order':
        at, ok = 0, True
        for pat in rest.split('|'):
            while at < len(lines) and not re.search(pat, lines[at]):
                at += 1
            if at == len(lines):
                ok = False
                break
            at += 1
        report(ok, f'order {rest}')
    else:
        report(False, f'unknown check {check}')
sys.exit(1 if failed else 0)
