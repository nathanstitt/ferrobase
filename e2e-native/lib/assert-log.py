#!/usr/bin/env python3
"""assert-log.py — the app log checks of e2e-native/run.sh (port of spike/tools/q6-assert.py).

  assert-log.py wait <file> <after line> <regex> <pid> [<stop regex>] [--guard=<seconds>]
      Waits until a line after line number <after line> (counted from 1) of a file that a process <pid> writes
      matches <regex>, and prints its line number (exit 0). The wait is on events (kqueue: the file grows, the
      process ends); exit 1 when the process ends first, exit 2 when a line matches the stop regex first, exit 5
      ("log file missing" on stderr) when the file cannot be opened. With no
      guard there is no time limit. --guard is a hang guard for a wait on a reader that can lose a line (the live
      device log): exit 4, with the regex that no line matched, when no event gave a result in that time. It is
      not a time limit of a check. (The emulator's boot line; the hang line of the OTA spike.)
  assert-log.py window <dump file> <previous marker> <end marker> <out file>
      Cuts a step's window from a read of the device log: the app messages after the last line that contains the
      previous marker, up to the first line after it that contains the end marker (both as fixed text). Exit 6 when
      the previous marker is not in the dump (lines were lost), 7 when the end marker is not after it.
  assert-log.py oslog-decode <file> <out file>
      The bytes of a read of the iOS log store (`log show`): each octal escape \\ooo (a backslash is \\134) is the
      byte that the app wrote.
  assert-log.py check <step> <messages file> <check>...
      Checks one step's messages. Prints one line for each check (`  ok   <step>: ...` or `  FAIL <step>: ...`;
      `asset-scale` prints three); exit 0 when all pass, 3 when one fails. Any other exit (a Python error exits 1)
      means that the checks were not all evaluated.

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
  last:<regex>::<regex2>               there is a message that matches regex, and the last one also matches regex2
  refusal-json:<status>:<key>=<value>  exactly one line `[fixture-ota] error code=E_UPDATES_REFUSED message=<JSON>`;
                                       the JSON is {"status": <status>, "body": <text>}, and the body is JSON with
                                       key == value (the launcher's refusal, design 5c section 10, change 4)
  refusal-body:<status>:<file>         the same line, and the body is the text of <file>
  error:<code>:<regex>                 a line `[fixture-ota] error code=<code> …` whose message matches regex
  (the message of an error line is inline, `message=<text>`, or in parts: `parts=<n>`, then the n lines
  `[fixture-ota] error-part <i> <text>`; the device logs cut a long line)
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
import time

TAG = re.compile(r'(\[fixture[a-z-]*\] |Q6 )')


def message(line):
    found = TAG.search(line)
    return line[found.start():].rstrip() if found else line.rstrip()


def read_lines(path):
    with open(path, encoding='utf-8', errors='replace') as handle:
        return handle.read().split('\n')[:-1]  # the last part has no line feed yet


class NoFile(Exception):
    """The file of `wait` cannot be opened (it does not exist yet, or no access)."""


class HangGuard(Exception):
    """The hang guard of `wait` ended the wait: no event gave a result in its time."""


def wait_for(path, pids, test, guard=None):
    """Calls test(lines) at each change of the file until it gives a result. Returns (result, None), or
    (None, pid) when one of the processes `pids` ends first (the file is read one more time then). With `guard`
    (seconds), raises HangGuard when neither comes in that time: a guard against a hang, not a time limit of a
    check (the caller's failure names the event that did not come)."""
    try:
        fd = os.open(path, os.O_RDONLY)
    except OSError as error:
        raise NoFile(error.strerror) from error
    queue = select.kqueue()
    try:
        queue.control([select.kevent(fd, select.KQ_FILTER_VNODE, select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                                     select.KQ_NOTE_WRITE | select.KQ_NOTE_EXTEND)], 0)
        ended = None
        deadline = None if guard is None else time.monotonic() + guard
        for pid in pids:
            try:
                queue.control([select.kevent(pid, select.KQ_FILTER_PROC, select.KQ_EV_ADD | select.KQ_EV_ONESHOT,
                                             select.KQ_NOTE_EXIT)], 0)
            except ProcessLookupError:
                ended = pid
        while True:
            result = test(read_lines(path))
            if result is not None:
                return result, None
            if ended is not None:
                return None, ended
            # Blocks until the file grows or a process ends; with a guard, at most until the guard's end.
            if guard is None:
                events = queue.control(None, 4)
            else:
                left = deadline - time.monotonic()
                events = queue.control(None, 4, left) if left > 0 else []
                if not events:
                    if test(read_lines(path)) is None:
                        raise HangGuard()
                    continue
            for event in events:
                if event.filter == select.KQ_FILTER_PROC:
                    ended = event.ident
    finally:
        os.close(fd)
        queue.close()


# The exit of `wait` when a line matches the stop pattern before a line matches the pattern.
WAIT_STOPPED = 2


# The exit of `wait` when its hang guard ended it.
WAIT_GUARD = 4


# The exit of `wait` when the file cannot be opened (a missing file is not "the process ended first").
WAIT_NO_FILE = 5


def cmd_wait(path, after, pattern, pid, stop=None, guard=None):
    after = int(after)
    regex = re.compile(pattern)
    stop_regex = re.compile(stop) if stop else None

    def test(lines):
        for n in range(after + 1, len(lines) + 1):
            if regex.search(lines[n - 1]):
                return ('found', n)
            if stop_regex and stop_regex.search(lines[n - 1]):
                return ('stopped', lines[n - 1])
        return None

    try:
        found, _ = wait_for(path, [int(pid)], test, guard)
    except NoFile as error:
        print(f'log file missing: {path}: {error}', file=sys.stderr)
        sys.exit(WAIT_NO_FILE)
    except HangGuard:
        print(f'hang guard: no line matched /{pattern}/ in {guard:g} s, and the process {pid} still runs',
              file=sys.stderr)
        sys.exit(WAIT_GUARD)
    if found is None:
        print(f'the process {pid} ended before a line matched /{pattern}/', file=sys.stderr)
        sys.exit(1)
    kind, value = found
    if kind == 'stopped':
        print(f'a line matched the stop pattern /{stop}/ before a line matched /{pattern}/: {value[:200]}',
              file=sys.stderr)
        sys.exit(WAIT_STOPPED)
    print(value)


# The exit codes of `window`.
WINDOW_NO_PREVIOUS_MARKER, WINDOW_NO_END_MARKER = 6, 7


def cmd_window(path, previous, end, out):
    lines = read_lines(path)
    start = next((n for n in range(len(lines) - 1, -1, -1) if previous in lines[n]), None)
    if start is None:
        print(f'no line with "{previous}" in {path}', file=sys.stderr)
        sys.exit(WINDOW_NO_PREVIOUS_MARKER)
    stop = next((n for n in range(start + 1, len(lines)) if end in lines[n]), None)
    if stop is None:
        print(f'no line with "{end}" after "{previous}" in {path}', file=sys.stderr)
        sys.exit(WINDOW_NO_END_MARKER)
    with open(out, 'w', encoding='utf-8') as handle:
        handle.writelines(message(line) + '\n' for line in lines[start + 1:stop])
    print(stop - start - 1)


REFUSAL = '[fixture-ota] error code=E_UPDATES_REFUSED '
PARTS = re.compile(r'^parts=(\d+)$')


def message_text(lines, at, rest):
    """The message of an error line: `message=<text>` inline, or `parts=<n>` and then the lines
    `[fixture-ota] error-part <i> <text>` for i = 1..n, the next n part lines of the app (the device logs cut a long
    line: os_log near 1 KB, logcat near 4 KB; the OTA spike app wrote a long message in parts). None when the
    parts are not complete or not in order."""
    if rest.startswith('message='):
        return rest[len('message='):]
    count = PARTS.match(rest)
    if not count:
        return None
    want = int(count.group(1))
    parts = [l for l in lines[at + 1:] if l.startswith('[fixture-ota] error-part ')][:want]
    text = ''
    for number, part in enumerate(parts, 1):
        prefix = f'[fixture-ota] error-part {number} '
        if not part.startswith(prefix):
            return None
        text += part[len(prefix):]
    return text if len(parts) == want else None


def refusal(lines, status, kind, expected):
    """The one refusal line of the app (E_UPDATES_REFUSED): its message is the JSON {"status", "body"} of the
    launcher (design 5c, section 10, change 4), inline or in parts (message_text). refusal-json: the body is JSON
    with key == value (expected `key=value`). refusal-body: the body is the text of the file `expected`. Returns
    (ok, text)."""
    found = [(n, l) for n, l in enumerate(lines) if l.startswith(REFUSAL)]
    if len(found) != 1:
        return False, f'{kind}: {len(found)} refusal lines (want 1)'
    at, line = found[0]
    text = message_text(lines, at, line[len(REFUSAL):])
    if text is None:
        return False, f'{kind}: the message is not complete (its parts are missing or out of order): {line[:160]}'
    try:
        message = json.loads(text)
    except ValueError as error:
        return False, f'{kind}: the message is not JSON ({error})'
    if not isinstance(message, dict) or sorted(message) != ['body', 'status']:
        return False, f'{kind}: the message is not {{"status", "body"}}: {text[:160]}'
    if message['status'] != status or not isinstance(message['body'], str):
        return False, f'{kind}: status {message["status"]!r} (want {status}), body {type(message["body"]).__name__}'
    body = message['body']
    if kind == 'refusal-json':
        key, _, value = expected.partition('=')
        try:
            parsed = json.loads(body)
        except ValueError as error:
            return False, f'refusal-json: the body is not JSON ({error}): {body[:160]}'
        got = parsed.get(key) if isinstance(parsed, dict) else None
        return got == value, f'refusal-json: status {status}, body.{key} = {json.dumps(got)} (want {json.dumps(value)})'
    with open(expected, encoding='utf-8') as handle:
        want = handle.read()
    size = len(body.encode('utf-8'))
    return body == want, (f'refusal-body: status {status}, the body is {size} bytes'
                          f' (want the {len(want.encode("utf-8"))} bytes of {os.path.basename(expected)})')


OSLOG_ESCAPE = re.compile(rb'\\([0-7]{3})')


def cmd_oslog_decode(source, out):
    """`log show` and `log stream` of macOS write a backslash as \\134 and some other bytes as octal escapes (a
    backslash of the message is always escaped, so each \\ooo is one byte). The decoded file has the bytes that the
    app wrote."""
    with open(source, 'rb') as handle:
        data = handle.read()
    with open(out, 'wb') as handle:
        handle.write(OSLOG_ESCAPE.sub(lambda m: bytes([int(m.group(1), 8)]), data))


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
        elif kind == 'last':
            select_pattern, _, must = rest.partition('::')
            chosen = [l for l in lines if re.search(select_pattern, l)]
            ok = bool(chosen) and re.search(must, chosen[-1]) is not None
            report(ok, f'the last line /{select_pattern}/ matches /{must}/'
                   + (f' (last: {chosen[-1][:160]})' if chosen else ' (no such line)'))
        elif kind == 'error':
            code, _, pattern = rest.partition(':')
            prefix = f'[fixture-ota] error code={code} '
            texts = [message_text(lines, n, l[len(prefix):]) for n, l in enumerate(lines) if l.startswith(prefix)]
            hit = next((t for t in texts if t is not None and re.search(pattern, t)), None)
            report(hit is not None, f'an error {code} whose message matches /{pattern}/'
                   + (f' -> {hit[:160]}' if hit else f' ({len(texts)} lines of {code})'))
        elif kind in ('refusal-json', 'refusal-body'):
            status, _, expected = rest.partition(':')
            report(*refusal(lines, int(status), kind, expected))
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
    return CHECK_FAILED if failed else 0


# The exit code of `check` when every check was evaluated and one failed (a Python error exits 1).
CHECK_FAILED = 3


def main():
    command, *args = sys.argv[1:]
    if command == 'wait':
        guards = [float(a[len('--guard='):]) for a in args if a.startswith('--guard=')]
        cmd_wait(*[a for a in args if not a.startswith('--guard=')], guard=guards[-1] if guards else None)
    elif command == 'window':
        cmd_window(*args)
    elif command == 'check':
        sys.exit(cmd_check(args[0], args[1], args[2:]))
    elif command == 'oslog-decode':
        cmd_oslog_decode(*args)
    else:
        print(__doc__, file=sys.stderr)
        sys.exit(2)


if __name__ == '__main__':
    main()
