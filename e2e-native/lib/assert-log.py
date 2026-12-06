#!/usr/bin/env python3
"""assert-log.py — the app log checks of e2e-native/run.sh (port of spike/tools/q6-assert.py).

  assert-log.py ready <stream file> <pid>
      Waits until the stream file has its first line (the log tool writes it when it reads the log). Exit 1 when
      the process <pid> (the log tool) ends first.
  assert-log.py wait <stream file> <after line> <regex> <pid>
      Waits until a line after line number <after line> (counted from 1) matches <regex>, and prints its line
      number. Exit 1 when the process <pid> ends first. The wait is on file events (kqueue), not a poll: a line
      that the app wrote is read as soon as the log tool writes it.
  assert-log.py slice <stream file> <after line> <to line> <out file>
      Writes the app messages of lines after <after line> up to <to line> (included) to <out file>.
  assert-log.py check <step> <messages file> <check>...
      Checks one step's messages. Prints one line for each check (`  ok   <step>: ...` or `  FAIL <step>: ...`);
      exit 1 when one fails.

A message is the text of a log line from the app's tag on (`[fixture...] ` or `Q6 `); a line with no such tag
(a system or crash line) is kept whole.

Checks:
  style:<probe>:<theme>:<key>=<json>   the last `Q6 style <probe> theme=<theme> {...}` line has key == value
  layout:<probe>:w=<n>[:h=<n>]         a `Q6 layout <probe> w=<n> h=<n>` line exists
  last-layout:<probe>:w=<n>            the last layout line of the probe has that width
  line:<regex>                         a message matches
  noline:<regex>                       no message matches
  count:<n>:<regex>                    exactly n messages match
  order:<regex1>|<regex2>|...          messages match in this order
  every:<regex>::<regex2>              there is a message that matches regex, and every that matches regex also matches regex2
  asset-scale:<ios|android>            the scale that React Native picked for `pixel` is the first of 1, 2, 3 that is
                                       not below the pixel ratio (else 3), the loaded file is that scale's file
                                       (10 × scale pixels square), and the URI names it (iOS `pixel@<s>x.png`,
                                       Android the drawable resource `assets_pixel`)
"""
import json
import os
import re
import select
import sys

TAG = re.compile(r'(\[fixture[a-z-]*\] |Q6 )')


def message(line):
    found = TAG.search(line)
    return line[found.start():].rstrip() if found else line.rstrip()


def read_lines(path):
    with open(path, encoding='utf-8', errors='replace') as handle:
        return handle.read().split('\n')[:-1]  # the last part has no line feed yet


def wait_for(path, pid, test):
    """Calls test(lines) at each change of the file until it gives a result; None when the process ends first."""
    queue = select.kqueue()
    fd = os.open(path, os.O_RDONLY)
    try:
        events = [
            select.kevent(fd, select.KQ_FILTER_VNODE, select.KQ_EV_ADD | select.KQ_EV_CLEAR, select.KQ_NOTE_WRITE | select.KQ_NOTE_EXTEND),
            select.kevent(pid, select.KQ_FILTER_PROC, select.KQ_EV_ADD | select.KQ_EV_ONESHOT, select.KQ_NOTE_EXIT),
        ]
        try:
            queue.control(events, 0)
        except ProcessLookupError:
            result = test(read_lines(path))
            return result
        while True:
            result = test(read_lines(path))
            if result is not None:
                return result
            fired = queue.control(None, 4)  # blocks until the file grows or the process ends
            if any(e.filter == select.KQ_FILTER_PROC for e in fired):
                return test(read_lines(path))
    finally:
        os.close(fd)
        queue.close()


def cmd_ready(path, pid):
    found = wait_for(path, int(pid), lambda lines: True if lines else None)
    if found is None:
        print(f'the log tool (pid {pid}) ended before it wrote a line to {path}', file=sys.stderr)
        sys.exit(1)


def cmd_wait(path, after, pattern, pid):
    after = int(after)
    regex = re.compile(pattern)

    def test(lines):
        for number in range(after + 1, len(lines) + 1):
            if regex.search(lines[number - 1]):
                return number
        return None

    found = wait_for(path, int(pid), test)
    if found is None:
        print(f'the log tool (pid {pid}) ended before a line matched /{pattern}/', file=sys.stderr)
        sys.exit(1)
    print(found)


def cmd_slice(path, after, to, out):
    lines = read_lines(path)[int(after):int(to)]
    with open(out, 'w', encoding='utf-8') as handle:
        handle.writelines(message(line) + '\n' for line in lines)


def pick_scale(ratio):
    return next((s for s in (1, 2, 3) if s >= ratio), 3)


def cmd_check(step, path, checks):
    lines = [l.rstrip('\n') for l in open(path, encoding='utf-8', errors='replace')]
    failed = False

    def report(ok, text):
        nonlocal failed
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
            pattern = re.compile(rf'^Q6 layout {re.escape(probe)} ' + ' '.join(dims) + r'(\s|$)')
            found = [l for l in lines if l.startswith(f'Q6 layout {probe} ')]
            ok = bool(found) and (pattern.match(found[-1]) if kind == 'last-layout' else any(pattern.match(l) for l in found))
            report(bool(ok), f'{kind} {probe} {" ".join(dims)} (seen: {"; ".join(l[10:] for l in found) or "none"})')
        elif kind == 'line':
            hit = next((l for l in lines if re.search(rest, l)), None)
            report(hit is not None, f'line /{rest}/' + (f' -> {hit[:160]}' if hit else ''))
        elif kind == 'noline':
            hit = next((l for l in lines if re.search(rest, l)), None)
            report(hit is None, f'no line /{rest}/' + (f' (found {hit[:160]})' if hit else ''))
        elif kind == 'count':
            want, _, pattern = rest.partition(':')
            got = sum(1 for l in lines if re.search(pattern, l))
            report(got == int(want), f'{got} lines /{pattern}/ (want {want})')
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
        elif kind == 'every':
            select_pattern, _, must = rest.partition('::')
            chosen = [l for l in lines if re.search(select_pattern, l)]
            bad = next((l for l in chosen if not re.search(must, l)), None)
            report(bool(chosen) and bad is None, f'{len(chosen)} lines /{select_pattern}/ all match /{must}/' + (f' (not: {bad[:160]})' if bad else ''))
        elif kind == 'asset-scale':
            resolve = next((l for l in lines if l.startswith('[fixture-assets] resolve pixel ')), None)
            load = next((l for l in lines if l.startswith('[fixture-assets] load pixel ')), None)
            if not resolve or not load:
                report(False, f'asset scale: no resolve or load line for pixel (resolve={resolve}, load={load})')
                continue
            fields = dict(part.split('=', 1) for part in resolve.split(' ')[3:])
            loaded = dict(part.split('=', 1) for part in load.split(' ')[3:])
            ratio, scale = float(fields['pixelRatio']), float(fields['scale'])
            want = pick_scale(ratio)
            uri_ok = fields['uri'].endswith(f'/assets/pixel@{want}x.png') if rest == 'ios' else fields['uri'] == 'assets_pixel'
            size_ok = float(loaded['w']) == 10 * want and float(loaded['h']) == 10 * want
            report(scale == want, f'pixel ratio {ratio}: React Native picked scale {scale} (want {want})')
            report(uri_ok, f'pixel uri {fields["uri"]} is the file or resource of scale {want}')
            report(size_ok, f'the loaded pixel is {loaded["w"]}x{loaded["h"]} (want {10 * want}x{10 * want}, the @{want}x file)')
        else:
            report(False, f'unknown check {check}')
    return 1 if failed else 0


def main():
    command, *args = sys.argv[1:]
    if command == 'ready':
        cmd_ready(*args)
    elif command == 'wait':
        cmd_wait(*args)
    elif command == 'slice':
        cmd_slice(*args)
    elif command == 'check':
        sys.exit(cmd_check(args[0], args[1], args[2:]))
    else:
        print(__doc__, file=sys.stderr)
        sys.exit(2)


if __name__ == '__main__':
    main()
