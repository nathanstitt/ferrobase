#!/usr/bin/env python3
"""update-server.py --root DIR --port N --log FILE

A test server for One.Updates (spike 2, Tasks 4 to 6). Not part of the build path.

- Serves the files under DIR: <platform>/<runtimeVersion>/manifest.json and assets/<hash>.
- Writes one line for each request to FILE: time (UTC, ms), method, path, status, body bytes, duration ms.
- Reads DIR/_faults.json at each request, so a script can change the behaviour with no restart:
    manifest_delay, asset_delay   seconds before the answer
    asset_bps                     send asset bodies at this many bytes per second
    asset_cut_after               send this many bytes of an asset, then close the connection
    manifest_type, asset_type     the Content-Type header
    corrupt_assets                change one byte of each asset body (hash mismatch)
    manifest_status               answer the manifest with this status and an empty body
- Task 6: the app reports its bytecode version and fingerprint in the path:
  /hbc-<bytecode version>/<platform>/<runtimeVersion = fingerprint>/manifest.json. When the directory
  DIR/hbc-<n>/<platform>/<fingerprint> does not exist (no bundle for that pair), the answer is 426 with a JSON body
  {"error":"update-app","bytecodeVersion":..,"fingerprint":..,"message":..}. When it exists with no manifest: 404.
"""
import argparse
import json
import os
import re
import sys
import time
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ARGS = None


def now():
    return datetime.now(timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.%f')[:-3] + 'Z'


def faults():
    try:
        with open(os.path.join(ARGS.root, '_faults.json')) as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *a):
        pass

    def record(self, status, size, started, note=''):
        line = f'{now()} {self.command} {self.path} {status} {size} {int((time.time() - started) * 1000)}ms{note}\n'
        with open(ARGS.log, 'a') as f:
            f.write(line)

    def answer(self, status, body, ctype, started, f=None, note=''):
        f = f or {}
        self.send_response(status)
        self.send_header('Content-Type', ctype)
        cut = f.get('asset_cut_after')  # only asset answers pass the faults
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        sent = 0
        try:
            bps = f.get('asset_bps')
            if cut is not None:
                self.wfile.write(body[:cut])
                self.wfile.flush()
                self.close_connection = True
                self.record(status, cut, started, ' CUT')
                return
            if bps:
                chunk = max(1, int(bps) // 10)
                while sent < len(body):
                    self.wfile.write(body[sent:sent + chunk])
                    self.wfile.flush()
                    sent += chunk
                    time.sleep(0.1)
            else:
                self.wfile.write(body)
                sent = len(body)
        except (BrokenPipeError, ConnectionResetError):
            self.record(status, sent, started, ' CLIENT-CLOSED')
            return
        self.record(status, len(body), started, note)

    def do_GET(self):
        started = time.time()
        f = faults()
        path = self.path.split('?')[0]
        if '..' in path:
            return self.answer(400, b'', 'text/plain', started)
        is_manifest = path.endswith('/manifest.json')
        pair = re.match(r'^/hbc-([^/]+)/(ios|android)/([^/]+)/manifest\.json$', path)
        if pair and not os.path.isdir(os.path.join(ARGS.root, f'hbc-{pair[1]}', pair[2], pair[3])):
            body = json.dumps({
                'error': 'update-app',
                'bytecodeVersion': pair[1],
                'fingerprint': pair[3],
                'message': 'This server has no bundle for this app binary. Install the current version of the app.',
            }).encode()
            return self.answer(426, body, 'application/json', started)
        file = os.path.join(ARGS.root, path.lstrip('/'))
        if is_manifest:
            if f.get('manifest_delay'):
                time.sleep(f['manifest_delay'])
            if f.get('manifest_status'):
                return self.answer(int(f['manifest_status']), b'', 'text/plain', started)
        elif f.get('asset_delay'):
            time.sleep(f['asset_delay'])
        if not os.path.isfile(file):
            return self.answer(404, b'', 'text/plain', started)
        with open(file, 'rb') as fh:
            body = fh.read()
        if is_manifest:
            return self.answer(200, body, f.get('manifest_type', 'application/json'), started)
        if f.get('corrupt_assets') and body:
            body = bytes([body[0] ^ 0xFF]) + body[1:]
        return self.answer(200, body, f.get('asset_type', 'application/octet-stream'), started, f)


def main():
    global ARGS
    p = argparse.ArgumentParser()
    p.add_argument('--root', required=True)
    p.add_argument('--port', type=int, required=True)
    p.add_argument('--log', required=True)
    ARGS = p.parse_args()
    server = ThreadingHTTPServer(('127.0.0.1', ARGS.port), Handler)
    print(f'update-server: {ARGS.root} on http://127.0.0.1:{ARGS.port}, log {ARGS.log}', file=sys.stderr, flush=True)
    server.serve_forever()


if __name__ == '__main__':
    main()
