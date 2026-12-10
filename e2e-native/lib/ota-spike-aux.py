#!/usr/bin/env python3
"""ota-spike-aux.py — the second test server of e2e-native/ota-spike.sh (the extra device proofs of the launcher
patch, design 5c section 10; Task 20 deletes it with the spike harness). Not part of the build path.

  ota-spike-aux.py --root DIR --port N --log FILE [--barrier PATH --barrier-count N]
  ota-spike-aux.py --expected-body

- GET /endless/<anything>: 426 (application/json, chunked) with a body that never ends: "xy", then "€" again
  and again (3 bytes each). The launcher must read at most 4097 bytes of it, use the first 4096 cut at a
  character, and stop the request. Log lines: `<time> GET <path> 426 begin` when the answer starts, and
  `<time> GET <path> 426 closed sent=<bytes>` when the client has closed the connection.
- GET <PATH> of --barrier: each request waits until --barrier-count requests for that path have come (the proof
  that two fetches of one id run at the same time). Log lines: `barrier <PATH> waiting <n>` at each arrival before
  the count, `barrier <PATH> released after <n> requests` once. Then as any file.
- Any other GET: the file under --root (the spike server's root): 200 application/octet-stream, 404 when absent,
  400 for a path with "..". Log line: `<time> GET <path> <status> <bytes> <ms>ms` (the form of the spike server).
- --expected-body: prints the body text that the launcher must give for the endless refusal (4094 bytes: the
  character at bytes 4095 to 4097 is cut by byte 4096).
The first line on stderr, `ota-spike-aux: …`, says that the port is bound.
"""
import argparse
import os
import sys
import threading
import time
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HEAD = b'xy'
UNIT = '€'.encode('utf-8')
LAUNCHER_LIMIT = 4096
ARGS = None
LOG_LOCK = threading.Lock()


def expected_body():
    data = HEAD + UNIT * (LAUNCHER_LIMIT // len(UNIT) + 1)
    end = LAUNCHER_LIMIT
    # A character that byte 4096 cuts is left out (it starts before the limit and ends after it).
    while end > 0 and data[end] & 0xC0 == 0x80:
        end -= 1
    return data[:end]


def now():
    return datetime.now(timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.%f')[:-3] + 'Z'


def log(line):
    with LOG_LOCK, open(ARGS.log, 'a', encoding='utf-8') as handle:
        handle.write(line + '\n')


class Barrier:
    def __init__(self, path, count):
        self.path, self.count, self.arrived = path, count, 0
        self.condition = threading.Condition()

    def enter(self):
        with self.condition:
            self.arrived += 1
            if self.arrived == self.count:
                log(f'barrier {self.path} released after {self.count} requests')
                self.condition.notify_all()
                return
            log(f'barrier {self.path} waiting {self.arrived}')
            while self.arrived < self.count:
                self.condition.wait()


BARRIER = None


class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *args):
        pass

    def endless(self, path):
        self.send_response(426)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Transfer-Encoding', 'chunked')
        self.end_headers()
        log(f'{now()} GET {path} 426 begin')
        chunk = HEAD + UNIT * 21_844
        sent = 0
        try:
            while True:
                self.wfile.write(f'{len(chunk):x}\r\n'.encode() + chunk + b'\r\n')
                self.wfile.flush()
                sent += len(chunk)
                chunk = UNIT * 21_845
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True
            log(f'{now()} GET {path} 426 closed sent={sent}')

    def do_GET(self):
        started = time.time()
        path = self.path.split('?')[0]
        if path.startswith('/endless/'):
            return self.endless(path)
        if '..' in path:
            return self.answer(path, 400, b'', started)
        if BARRIER and path == BARRIER.path:
            BARRIER.enter()
        file = os.path.join(ARGS.root, path.lstrip('/'))
        if not os.path.isfile(file):
            return self.answer(path, 404, b'', started)
        with open(file, 'rb') as handle:
            return self.answer(path, 200, handle.read(), started)

    def answer(self, path, status, body, started):
        self.send_response(status)
        self.send_header('Content-Type', 'application/octet-stream' if status == 200 else 'text/plain')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)
        log(f'{now()} GET {path} {status} {len(body)} {int((time.time() - started) * 1000)}ms')


def main():
    global ARGS, BARRIER
    if sys.argv[1:] == ['--expected-body']:
        sys.stdout.buffer.write(expected_body())
        return
    parser = argparse.ArgumentParser()
    parser.add_argument('--root', required=True)
    parser.add_argument('--port', type=int, required=True)
    parser.add_argument('--log', required=True)
    parser.add_argument('--barrier')
    parser.add_argument('--barrier-count', type=int, default=2)
    ARGS = parser.parse_args()
    if ARGS.barrier:
        BARRIER = Barrier(ARGS.barrier, ARGS.barrier_count)
    server = ThreadingHTTPServer(('127.0.0.1', ARGS.port), Handler)
    print(f'ota-spike-aux: {ARGS.root} on http://127.0.0.1:{ARGS.port}, log {ARGS.log}', file=sys.stderr, flush=True)
    server.serve_forever()


if __name__ == '__main__':
    main()
