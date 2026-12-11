#!/usr/bin/env python3
"""relay.py <target file>

The address of the server of the flow `queue` (e2e-native/run.sh): a TCP relay on 127.0.0.1 that holds its port for
the whole run. It binds port 0 at once and prints the port that the system gave it (one line on stdout), so the build
can inline the address before any server runs, and no other process can take the port in between.

For each new connection it reads the target file: when the file holds a port, the relay connects to 127.0.0.1:<port>
and copies the bytes both ways until one side ends; else it closes the connection at once, as a host with no server
does. The runner writes the port of the real server into the file when that server is ready, and deletes the file
when it stops it. The relay runs until it is killed.
"""
import socket
import sys
import threading


def target_port(path):
    try:
        with open(path, encoding='utf-8') as handle:
            text = handle.read().strip()
    except FileNotFoundError:
        return None
    return int(text) if text.isdigit() else None


def copy(source, sink):
    try:
        while True:
            data = source.recv(65536)
            if not data:
                break
            sink.sendall(data)
    except OSError:
        pass
    finally:
        for end in (source, sink):
            try:
                end.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass


def serve(client, path):
    port = target_port(path)
    if port is None:
        client.close()
        return
    try:
        upstream = socket.create_connection(('127.0.0.1', port))
    except OSError:
        client.close()
        return
    threading.Thread(target=copy, args=(client, upstream), daemon=True).start()
    threading.Thread(target=copy, args=(upstream, client), daemon=True).start()


def main(argv):
    if len(argv) != 2:
        print('usage: relay.py <target file>', file=sys.stderr)
        return 2
    listener = socket.socket()
    listener.bind(('127.0.0.1', 0))
    listener.listen(64)
    print(listener.getsockname()[1], flush=True)
    while True:
        client, _ = listener.accept()
        serve(client, argv[1])


if __name__ == '__main__':
    sys.exit(main(sys.argv))
