#!/usr/bin/env -S python3 -I
"""Exercise a real Process PTY under saturated terminal fan-out in a delegated scope."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import tempfile
import time


def exercise(bay, base):
    state = base / 'state'
    env = {'HOME': str(base), 'BAY_HOME': str(state), 'PATH': '/usr/bin:/bin', 'TERM': 'xterm-256color'}

    def run(*args):
        return subprocess.run([bay, *args], cwd=base, env=env, capture_output=True,
                              text=True, timeout=10, check=True).stdout.strip()

    run('init')
    ident = run('enroll', 'atlas', '--empty', '--network', 'off', '--yes')
    ws = state / 'workspaces' / ident

    def census():
        return json.loads(run('terminals', '--id', ident))

    def attach(op):
        s = stack.enter_context(socket.socket(socket.AF_UNIX))
        s.settimeout(6)
        s.connect(str(ws / 'control.sock'))
        s.sendall(op + b'\n')
        with s.makefile('rb', buffering=0) as stream:
            line = stream.readline(1024)
        assert line.startswith(b'attached '), line
        return s, line.split()[1]

    def send(s, data):
        s.sendall(struct.pack('!BI', 1, len(data)) + data)

    def receive(s, marker):
        data = bytearray()
        while marker not in data:
            chunk = s.recv(65536)
            assert chunk and len(data) < 4000000, data[-100:]
            data.extend(chunk)
        return data

    try:
        run('start', ident)
        with ExitStack() as stack:
            writer, lease = attach(b'open')
            writer.sendall(struct.pack('!BHH', 0, 100, 28))
            send(writer, b"stty -echo; PS1=''; printf 'ready=%s' 731\r")
            receive(writer, b'ready=731')
            extra, shell_id = attach(b'separate ' + lease)
            reference, _ = attach(b'watch')
            stalled = [attach(b'watch')[0] for _ in range(15)]
            assert census()['viewers'] == 16
            burst = b'head -c 1048576 /dev/zero; printf "\\033[2J\\033[Hsame=%s" $$; '
            start = time.monotonic()
            send(writer, burst + b"printf ' %s' 'current-frame'\r")
            output = receive(reference, b'current-frame')
            elapsed = time.monotonic() - start
            assert output.count(0) == 1048576 and elapsed < 3, elapsed
            screen = output.split(b'same=')[-1].split(b' current-frame')[0]
            assert screen.isdigit(), screen
            info = census()
            assert info['primary'] and not info['writer'] and info['viewers'] == 1, info
            for client in stalled + [writer]:
                client.close()
            resumed, _ = attach(b'open')
            frame = receive(resumed, b'current-frame')
            assert frame.count(b'same=' + screen) == 1 and not frame.count(0)
            send(resumed, b"printf ' %s' one-input; printf 1 >> count\r")
            receive(reference, b'one-input')
            receive(resumed, b'one-input')
            send(extra, b'stty -echo; ' + burst + b"printf ' extra-%s' 809; touch finished\r")
            deadline = time.monotonic() + 6
            while not (ws / 'project/finished').exists():
                assert time.monotonic() < deadline
                time.sleep(.02)
            assert not census()['shells'][0]['attached']
            recovered, _ = attach(b'attach ' + shell_id)
            receive(recovered, b'extra-809')
            send(recovered, b"head -c 262144 /dev/zero; printf 'final-%s' 924; exit\r")
            assert receive(recovered, b'final-924').count(0) == 262144
            assert run('stop', ident).startswith('stopped')
            assert (ws / 'project/count').read_bytes() == b'1'
            points = json.loads(run('checkpoint', 'list', '--id', ident))
            assert [p['cause'] for p in points] == ['stop', 'beginning']
            print(f'15 stalled viewers + writer: {elapsed:.3f}s to complete reference; same PTY, single input, extra shell tail and Stop passed')
    finally:
        if (ws / 'control.sock').exists():
            run('emergency-stop', ident)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bay', required=True, type=Path)
    args = parser.parse_args()
    if not __debug__ or os.getuid() == 0:
        raise SystemExit('run unprivileged without -O')
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir='/tmp', prefix='bay-stall-') as directory:
        exercise(args.bay.resolve(strict=True), Path(directory))
