#!/usr/bin/env python3
"""files-server.py — the test server of the flows `files` and `files-save` of e2e-native/run.sh (plan native-modules).

  files-server.py [--host <host>] [--big-size <bytes>] [--pace-ms <ms>]
      Binds two origins, A and B, on 127.0.0.1, each on a port that the system gives (port 0). Prints one JSON line on
      stdout (the ready line, below) and serves until SIGTERM or SIGINT. <host> is the host that the device uses for
      the host's loopback (default 127.0.0.1; 10.0.2.2 on the Android emulator): the URLs of the ready line and the
      absolute redirect targets use it. Each request gives one line on stderr.
  files-server.py --self-test
      Checks each path of the two origins in this process, with real loopback sockets and ports from the system, and
      the ready line of a real server process. No outside network. Prints `self-test ok`.

The ready line (A also serves it as /info):
  {"event": "ready", "a": "http://<host>:<port A>", "b": "http://<host>:<port B>",
   "big": {"size", "sha256"}, "small": {"size", "sha256"}, "gzip": {"size", "sha256", "encodedSize"},
   "slow": {"size", "first"}}

Paths of A:
  /big           <big-size> bytes (default 300 MiB) of a seeded generator, streamed with Content-Length. The sha256
                 of the ready line is computed at the start by one pass of the same generator.
  /small         1 MiB + 3 bytes of another seed.
  /gzip          a text body, sent gzip-coded (Content-Encoding: gzip, Content-Length of the coded bytes). The ready
                 line gives the size and sha256 of the decoded text.
  /slow          Content-Length 64 MiB; the first 1 MiB at once, then 1 KiB each <pace-ms> (default 1000) so that the
                 client's read timeout never acts. It never ends by itself: the client closes it, or /slow-stop does.
  /slow-state    {"open": <slow bodies that are sending>, "started": <slow bodies started>}.
  /slow-stop     closes each open slow body (the client sees a body shorter than its Content-Length), and answers
                 {"open": 0} when none is open.
  /redir-same    302 to `/echo` (a relative Location: the same origin).
  /redir-cross   307 to B/echo.
  /redir-round   301 to B/bounce, which is 308 to A/echo: back on A after a visit to B.
  /chain/<n>     302 to /chain/<n-1>; /chain/0 is /small. So /chain/10 is 10 redirects, /chain/11 is 11.
  /missing       404.
  /echo          (A and B) the request as JSON: {"origin": "a"|"b", "path", "headers": [[name, value], ...]}.
Each answer sets the cookie `ferrobase-test=1`, so /echo shows whether a client sends cookies back. Every other path
is 404; every method other than GET is 405.
"""
import gzip
import hashlib
import http.client
import json
import os
import random
import signal
import socket
import struct
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MIB = 1 << 20
BIG_SIZE = 300 * MIB
BIG_SEED = 94
SMALL_SIZE = MIB + 3
SMALL_SEED = 95
SLOW_SIZE = 64 * MIB
SLOW_FIRST = MIB
SLOW_STEP = 1024
SLOW_SEED = 96
BLOCK = MIB
# A guard against a hang of the self-test only: no check depends on it.
HANG_GUARD = 120


def blocks(size, seed):
    """The body of a seed: 1 MiB blocks, each the seed's random block with its index in the first 8 bytes."""
    base = random.Random(seed).randbytes(BLOCK)
    index = 0
    left = size
    while left > 0:
        block = struct.pack('>Q', index) + base[8:]
        yield block[:left]
        left -= len(block)
        index += 1


def digest(size, seed):
    hasher = hashlib.sha256()
    for block in blocks(size, seed):
        hasher.update(block)
    return hasher.hexdigest()


def gzip_text():
    return b''.join(b'ferrobase gzip line %06d\n' % n for n in range(80000))


class State:
    """What the handlers of the two origins share: the facts of the ready line and the open slow bodies."""

    def __init__(self, host, big_size, pace, quiet):
        self.host = host
        self.quiet = quiet
        self.big_size = big_size
        self.pace = pace
        self.small = b''.join(blocks(SMALL_SIZE, SMALL_SEED))
        self.gzip_plain = gzip_text()
        self.gzip_coded = gzip.compress(self.gzip_plain, mtime=0)
        self.slow_first = next(blocks(SLOW_FIRST, SLOW_SEED))
        self.lock = threading.Condition()
        self.open = 0
        self.started = 0
        self.generation = 0
        self.slow_sockets = set()
        self.ports = {}
        self.ready = {
            'event': 'ready',
            'big': {'size': big_size, 'sha256': digest(big_size, BIG_SEED)},
            'small': {'size': SMALL_SIZE, 'sha256': hashlib.sha256(self.small).hexdigest()},
            'gzip': {'size': len(self.gzip_plain), 'sha256': hashlib.sha256(self.gzip_plain).hexdigest(),
                     'encodedSize': len(self.gzip_coded)},
            'slow': {'size': SLOW_SIZE, 'first': SLOW_FIRST},
        }

    def url(self, origin):
        return f'http://{self.host}:{self.ports[origin]}'

    def stop_slow(self):
        """Ends each open slow body: its pace wait wakes, and a write that blocks (a client that does not read) fails."""
        with self.lock:
            self.generation += 1
            for sock in self.slow_sockets:
                try:
                    sock.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
            self.lock.notify_all()

    def wait_open(self, count, guard):
        """True when the number of open slow bodies is <count> (for the self-test and /slow-stop)."""
        with self.lock:
            return self.lock.wait_for(lambda: self.open == count, timeout=guard)


def handler_of(state, origin):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = 'HTTP/1.1'

        def log_message(self, format, *args):
            if state.quiet:
                return
            print(f'{origin} {self.address_string()} {format % args}', file=sys.stderr, flush=True)

        def head(self, status, length, extra=()):
            self.send_response(status)
            self.send_header('Content-Length', str(length))
            self.send_header('Set-Cookie', 'ferrobase-test=1; Path=/')
            for name, value in extra:
                self.send_header(name, value)
            self.end_headers()

        def answer(self, status, body=b'', content_type='application/octet-stream', extra=()):
            self.head(status, len(body), [('Content-Type', content_type), *extra])
            self.wfile.write(body)

        def answer_json(self, value):
            self.answer(200, json.dumps(value).encode(), 'application/json')

        def redirect(self, status, location):
            self.answer(status, extra=[('Location', location)])

        def not_found(self):
            self.answer(404, b'not found\n', 'text/plain')

        def refuse(self):
            self.answer(405, b'only GET\n', 'text/plain', [('Allow', 'GET')])

        do_POST = do_PUT = do_DELETE = do_PATCH = do_HEAD = do_OPTIONS = refuse

        def do_GET(self):
            path = self.path.split('?', 1)[0]
            if path == '/echo':
                self.answer_json({'origin': origin, 'path': path, 'headers': [list(item) for item in self.headers.items()]})
            elif origin == 'b' and path == '/bounce':
                self.redirect(308, f'{state.url("a")}/echo')
            elif origin == 'b':
                self.not_found()
            elif path == '/info':
                self.answer_json(state.ready)
            elif path == '/big':
                self.head(200, state.big_size, [('Content-Type', 'application/octet-stream')])
                try:
                    for block in blocks(state.big_size, BIG_SEED):
                        self.wfile.write(block)
                except OSError as error:
                    # The client went (a cancel or a limit): one line, not a stack.
                    self.log_message('/big ended early: %s', error)
                    self.close_connection = True
            elif path == '/small':
                self.answer(200, state.small)
            elif path == '/gzip':
                self.answer(200, state.gzip_coded, extra=[('Content-Encoding', 'gzip')])
            elif path == '/slow':
                self.slow()
            elif path == '/slow-state':
                with state.lock:
                    value = {'open': state.open, 'started': state.started}
                self.answer_json(value)
            elif path == '/slow-stop':
                state.stop_slow()
                state.wait_open(0, None)
                self.answer_json({'open': 0})
            elif path == '/redir-same':
                self.redirect(302, '/echo')
            elif path == '/redir-cross':
                self.redirect(307, f'{state.url("b")}/echo')
            elif path == '/redir-round':
                self.redirect(301, f'{state.url("b")}/bounce')
            elif path == '/chain/0':
                self.answer(200, state.small)
            elif path.startswith('/chain/') and path[len('/chain/'):].isdigit():
                self.redirect(302, f'/chain/{int(path[len("/chain/"):]) - 1}')
            else:
                self.not_found()

        def slow(self):
            """The first 1 MiB at once, then a paced trickle until the client goes or /slow-stop."""
            with state.lock:
                state.open += 1
                state.started += 1
                state.slow_sockets.add(self.connection)
                mine = state.generation
            try:
                self.head(200, SLOW_SIZE, [('Content-Type', 'application/octet-stream')])
                self.wfile.write(state.slow_first)
                self.wfile.flush()
                sent = SLOW_FIRST
                while sent < SLOW_SIZE:
                    with state.lock:
                        if state.lock.wait_for(lambda: state.generation != mine, timeout=state.pace):
                            break
                    self.wfile.write(b'\0' * min(SLOW_STEP, SLOW_SIZE - sent))
                    self.wfile.flush()
                    sent += SLOW_STEP
            except OSError:
                pass
            finally:
                # The body is short (or complete): this connection takes no next request.
                self.close_connection = True
                with state.lock:
                    state.open -= 1
                    state.slow_sockets.discard(self.connection)
                    state.lock.notify_all()

    return Handler


def start(host='127.0.0.1', big_size=BIG_SIZE, pace=1.0, quiet=False):
    """Starts the two origins (each in its own thread). Gives the state and a function that stops both."""
    state = State(host, big_size, pace, quiet)
    servers = {}
    for origin in ('a', 'b'):
        server = ThreadingHTTPServer(('127.0.0.1', 0), handler_of(state, origin))
        server.daemon_threads = True
        servers[origin] = server
        state.ports[origin] = server.server_address[1]
    state.ready['a'] = state.url('a')
    state.ready['b'] = state.url('b')
    threads = [threading.Thread(target=server.serve_forever, daemon=True) for server in servers.values()]
    for thread in threads:
        thread.start()

    def stop():
        state.stop_slow()
        for server in servers.values():
            server.shutdown()
            server.server_close()

    return state, stop


# --- The self-test ---

class Checks:
    def __init__(self):
        self.failed = []
        self.count = 0

    def check(self, name, ok, detail=''):
        self.count += 1
        if not ok:
            self.failed.append(f'{name}: {detail}')
            print(f'  FAIL {name} {detail}', file=sys.stderr)


def request(state, origin, path, headers=None, method='GET'):
    """One request to the bound port of an origin (always 127.0.0.1): the status, the headers and the body."""
    connection = http.client.HTTPConnection('127.0.0.1', state.ports[origin], timeout=HANG_GUARD)
    try:
        connection.request(method, path, headers=headers or {})
        response = connection.getresponse()
        return response.status, response.headers, response.read()
    finally:
        connection.close()


def json_of(body):
    """The JSON object of an answer; {} when the body is not one."""
    try:
        record = json.loads(body)
    except ValueError:
        return {}
    return record if isinstance(record, dict) else {}


def echo_names(body):
    return {name.lower() for name, _ in json_of(body).get('headers', [])}


CALLER = {'Authorization': 'Bearer fixture-token', 'X-Ferrobase-Test': 'fixture-1'}


def check_paths(c, state):
    ready = state.ready
    c.check('A and B have different ports', state.ports['a'] != state.ports['b'], str(state.ports))
    c.check('the URL of A', ready['a'] == f'http://127.0.0.1:{state.ports["a"]}', ready['a'])

    status, headers, body = request(state, 'a', '/info')
    c.check('/info is the ready line', status == 200 and json_of(body) == ready, f'{status} {body[:80]!r}')

    status, headers, body = request(state, 'a', '/big')
    want = b''.join(blocks(state.big_size, BIG_SEED))
    c.check('/big: 200 with Content-Length', status == 200 and headers['Content-Length'] == str(state.big_size),
            f'{status} {headers["Content-Length"]}')
    c.check('/big: the bytes of the generator', body == want, f'{len(body)} bytes')
    c.check('/big: the sha256 of the ready line', hashlib.sha256(body).hexdigest() == ready['big']['sha256'])
    c.check('/big: two blocks differ', want[:BLOCK] != want[BLOCK:2 * BLOCK])
    c.check('/big: a cookie is set', headers['Set-Cookie'] == 'ferrobase-test=1; Path=/', str(headers['Set-Cookie']))

    status, headers, body = request(state, 'a', '/small')
    c.check('/small: size and sha256', status == 200 and len(body) == SMALL_SIZE
            and hashlib.sha256(body).hexdigest() == ready['small']['sha256'], f'{status} {len(body)}')

    status, headers, body = request(state, 'a', '/gzip')
    c.check('/gzip: coded', status == 200 and headers['Content-Encoding'] == 'gzip'
            and headers['Content-Length'] == str(ready['gzip']['encodedSize']) == str(len(body)),
            f'{status} {headers["Content-Encoding"]} {headers["Content-Length"]} {len(body)}')
    plain = gzip.decompress(body) if status == 200 else b''
    c.check('/gzip: the decoded text', len(plain) == ready['gzip']['size'] > ready['gzip']['encodedSize']
            and hashlib.sha256(plain).hexdigest() == ready['gzip']['sha256'], f'{len(plain)}')

    status, _, _ = request(state, 'a', '/missing')
    c.check('/missing is 404', status == 404, str(status))
    status, _, _ = request(state, 'a', '/nothing-here')
    c.check('another path is 404', status == 404, str(status))
    status, _, _ = request(state, 'a', '/big', method='POST')
    c.check('POST is 405', status == 405, str(status))

    status, headers, _ = request(state, 'a', '/redir-same', CALLER)
    c.check('/redir-same: 302 to /echo', status == 302 and headers['Location'] == '/echo', f'{status} {headers["Location"]}')
    status, _, body = request(state, 'a', '/echo', {**CALLER, 'Cookie': 'ferrobase-test=1'})
    record = json_of(body)
    c.check('A /echo: the origin and the path', record.get('origin') == 'a' and record.get('path') == '/echo', str(record)[:120])
    c.check('A /echo: the headers', {'authorization', 'x-ferrobase-test', 'cookie'} <= echo_names(body)
            and ['Authorization', 'Bearer fixture-token'] in record.get('headers', []), str(record)[:200])

    status, headers, _ = request(state, 'a', '/redir-cross', CALLER)
    c.check('/redir-cross: 307 to B/echo', status == 307 and headers['Location'] == f'{ready["b"]}/echo', f'{status} {headers["Location"]}')
    status, _, body = request(state, 'b', '/echo')
    c.check('B /echo: the origin, no caller header', status == 200 and json_of(body).get('origin') == 'b'
            and not {'authorization', 'x-ferrobase-test', 'cookie'} & echo_names(body), f'{status} {body[:200]!r}')

    status, headers, _ = request(state, 'a', '/redir-round')
    c.check('/redir-round: 301 to B/bounce', status == 301 and headers['Location'] == f'{ready["b"]}/bounce', f'{status} {headers["Location"]}')
    status, headers, _ = request(state, 'b', '/bounce')
    c.check('B /bounce: 308 to A/echo', status == 308 and headers['Location'] == f'{ready["a"]}/echo', f'{status} {headers["Location"]}')

    hops = []
    path = '/chain/2'
    while True:
        status, headers, body = request(state, 'a', path)
        if status != 302:
            break
        path = headers['Location']
        hops.append(path)
    c.check('/chain/2: two redirects, then /small', hops == ['/chain/1', '/chain/0'] and status == 200
            and len(body) == SMALL_SIZE, f'{hops} {status}')
    status, headers, _ = request(state, 'a', '/chain/11')
    c.check('/chain/11: 302 to /chain/10', status == 302 and headers['Location'] == '/chain/10', f'{status} {headers["Location"]}')
    for bad in ('/chain/-1', '/chain/x', '/chain/'):
        status, _, _ = request(state, 'a', bad)
        c.check(f'{bad} is 404', status == 404, str(status))


def check_slow(c, state):
    # A client that closes: the server sees it at its next write (the pace), and the body is no longer open.
    connection = http.client.HTTPConnection('127.0.0.1', state.ports['a'], timeout=HANG_GUARD)
    connection.request('GET', '/slow')
    response = connection.getresponse()
    first = response.read(SLOW_FIRST)
    c.check('/slow: 200, Content-Length 64 MiB', response.status == 200 and response.headers['Content-Length'] == str(SLOW_SIZE),
            f'{response.status} {response.headers["Content-Length"]}')
    c.check('/slow: the first 1 MiB at once', first == state.slow_first, f'{len(first)} bytes')
    _, _, body = request(state, 'a', '/slow-state')
    c.check('/slow-state: one open', json_of(body) == {'open': 1, 'started': 1}, body.decode())
    connection.close()
    c.check('/slow: a close of the client ends the body', state.wait_open(0, HANG_GUARD))

    # /slow-stop: the open body ends short of its Content-Length.
    connection = http.client.HTTPConnection('127.0.0.1', state.ports['a'], timeout=HANG_GUARD)
    connection.request('GET', '/slow')
    response = connection.getresponse()
    response.read(SLOW_FIRST)
    status, _, body = request(state, 'a', '/slow-stop')
    c.check('/slow-stop: none open', status == 200 and json_of(body) == {'open': 0}, f'{status} {body!r}')
    try:
        rest = response.read()
        short = False
    except http.client.IncompleteRead as error:
        rest = error.partial
        short = True
    connection.close()
    c.check('/slow-stop: the body ends short', short and len(rest) < SLOW_SIZE - SLOW_FIRST, f'{short} {len(rest)}')
    _, _, body = request(state, 'a', '/slow-state')
    c.check('/slow-state after the stop', json_of(body) == {'open': 0, 'started': 2}, body.decode())

    # A client that reads nothing: the server's write of the first 1 MiB blocks, and /slow-stop still ends it.
    idle = socket.create_connection(('127.0.0.1', state.ports['a']), timeout=HANG_GUARD)
    idle.sendall(b'GET /slow HTTP/1.1\r\nHost: a\r\n\r\n')
    with state.lock:
        started = state.lock.wait_for(lambda: state.started == 3, timeout=HANG_GUARD)
    status, _, body = request(state, 'a', '/slow-stop')
    idle.close()
    c.check('/slow-stop ends a body whose write blocks', started and status == 200 and json_of(body) == {'open': 0},
            f'{started} {status} {body!r}')


def check_process(c):
    """The real server process: its ready line, its public host, and a clean end at SIGTERM."""
    process = subprocess.Popen([sys.executable, '-I', os.path.abspath(__file__), '--host', '10.0.2.2', '--big-size', '1000'],
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        line = process.stdout.readline()
        ready = json.loads(line) if line else {}
        c.check('the process prints the ready line', ready.get('event') == 'ready'
                and ready['big'] == {'size': 1000, 'sha256': digest(1000, BIG_SEED)}, line[:200])
        c.check('the URLs use the public host', ready.get('a', '').startswith('http://10.0.2.2:')
                and ready.get('b', '').startswith('http://10.0.2.2:') and ready.get('a') != ready.get('b'), line[:200])
        if ready.get('a'):
            port = int(ready['a'].rsplit(':', 1)[1])
            connection = http.client.HTTPConnection('127.0.0.1', port, timeout=HANG_GUARD)
            connection.request('GET', '/redir-cross')
            response = connection.getresponse()
            response.read()
            connection.close()
            c.check('an absolute Location uses the public host', response.headers['Location'] == f'{ready["b"]}/echo',
                    str(response.headers['Location']))
        process.send_signal(signal.SIGTERM)
        code = process.wait(timeout=HANG_GUARD)
        c.check('SIGTERM ends the process with 0', code == 0, str(code))
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        process.stdout.close()
        process.stderr.close()


def self_test():
    c = Checks()
    state, stop = start(big_size=3 * MIB + 5, pace=0.01, quiet=True)
    try:
        check_paths(c, state)
        check_slow(c, state)
    finally:
        stop()
    check_process(c)
    if c.failed:
        print(f'error: self-test: {len(c.failed)} of {c.count} checks failed', file=sys.stderr)
        return 1
    print(f'self-test ok ({c.count} checks)')
    return 0


def parse(argv):
    options = {'host': '127.0.0.1', 'big_size': BIG_SIZE, 'pace': 1.0}
    names = {'--host': 'host', '--big-size': 'big_size', '--pace-ms': 'pace'}
    if len(argv) % 2:
        return None
    for flag, value in zip(argv[::2], argv[1::2]):
        if flag not in names:
            return None
        if flag == '--host':
            options['host'] = value
        elif not value.isdigit():
            return None
        elif flag == '--big-size':
            options['big_size'] = int(value)
        else:
            options['pace'] = int(value) / 1000
    return options


def main(argv):
    if argv == ['--self-test']:
        return self_test()
    options = parse(argv)
    if options is None:
        print('usage: files-server.py [--host <host>] [--big-size <bytes>] [--pace-ms <ms>] | --self-test', file=sys.stderr)
        return 2
    state, stop = start(**options)
    done = threading.Event()
    for number in (signal.SIGTERM, signal.SIGINT):
        signal.signal(number, lambda *_: done.set())
    print(json.dumps(state.ready), flush=True)
    done.wait()
    stop()
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
