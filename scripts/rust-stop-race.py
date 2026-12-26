#!/usr/bin/env -S python3 -I
"""Linux x86-64: interrupt the Stop client, never fake a supervisor reply."""
import argparse
import fcntl
import json
import os
from pathlib import Path
import platform
import pty
import select
import signal
import socket
import struct
import subprocess
import tempfile


def exercise(bay, base, timer):
    root = base / 'state'
    env = dict(HOME=str(base), BAY_HOME=str(root), PATH='/usr/bin:/bin',
               TERM='xterm', LC_ALL='C', DEBUGINFOD_URLS='')

    def run(*args, ok=True):
        p = subprocess.run([bay, *args], cwd=base, env=env, capture_output=True, text=True, timeout=12)
        assert p.returncode == (0 if ok else 1), (args, p.stdout, p.stderr)
        return (p.stdout if ok else p.stderr).strip()

    run('init')
    ident = run('enroll', 'race', '--empty', '--network', 'off', '--yes')
    ws = root / 'workspaces' / ident
    project = ws / 'project'
    edit = project / 'edit'
    receipt = ws / 'stop-proof'

    def points():
        return json.loads(run('checkpoint', 'list', '--id', ident))

    def cut(first, damage='', explicit=True):
        # At connect entry the client already selected its run. Alternatively
        # lose the first byte of the real response at read(2) return.
        hook = f'''catch syscall connect
commands
silent
shell touch {project}/release
''' if first else '''set $connections = 0
set $socket = -1
catch syscall connect
commands
silent
if $rax == 0
  set $connections = $connections + 1
  set $socket = $rdi
end
continue
end
catch syscall read recvfrom
commands
silent
if $connections != 1 || $rdi != $socket || $rax != 1
  continue
end
set $rax = 0
'''
        script = base / 'cut.gdb'
        script.write_text(f'''set confirm off
set disable-randomization off
set language c
{hook}disable breakpoints
shell flock -w 10 {ws} sh -ec 'test ! -e {ws}/scope; printf newer > {edit}; {damage} touch settled'
echo reached cut\\n
continue
end
run
quit $_exitcode
''')
        result = subprocess.run(['gdb', '-nx', '-batch', '-iex', 'set auto-load off', '-x', script,
                                 '--args', bay, 'stop', '--id', ident, *(['--checkpoint'] if explicit else [])],
                                cwd=base, env=env, capture_output=True, text=True, timeout=25)
        assert 'reached cut' in result.stdout and (base / 'settled').exists(), result
        (base / 'settled').unlink()
        assert edit.read_text() == 'newer'
        return result

    def shell():
        master, slave = pty.openpty()
        client = subprocess.Popen([bay, 'open', '--id', ident], cwd=base, env=env,
                                  stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)
        screen = bytearray()
        try:
            for expected, keys in [(b'Ctrl-]', b'printf original > edit; echo READY=$((9*7)); '
                                    b'while ! test -e release; do sleep .05; done; exit\r'),
                                   (b'READY=63', b'')]:
                while expected not in screen:
                    assert select.select([master], [], [], 8)[0], screen[-300:]
                    screen.extend(os.read(master, 4096))
                if keys:
                    os.write(master, keys)
            return client, master
        except BaseException:
            os.close(master)
            client.kill()
            client.wait()
            raise

    def queued_stop():
        # Let the real one-minute timer become due while an abandoned
        # connection, status request and the actual Stop client are queued.
        (project / 'release').unlink()
        settings = ws / 'bay.toml'
        original = settings.read_text()
        settings.write_text(original + '\n[checkpoints]\ninterval_minutes=1\n')
        refresh = ['config', 'refresh', '--id', ident]
        approval = run(*refresh, '-n').split('Review ID: ')[1].split()[0]
        run(*refresh, '--confirm', approval)
        before = points()
        client, master = shell()
        try:
            endpoint = str(ws / 'control.sock')
            with socket.socket(socket.AF_UNIX) as peer:
                peer.connect(endpoint)
                pid, uid, _ = struct.unpack('3i', peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
                fd = os.pidfd_open(pid)
                try:
                    proc = Path('/proc') / str(pid)
                    assert uid == os.getuid() and (proc / 'exe').samefile(bay)
                    assert (proc / 'cmdline').read_bytes().split(b'\0')[1:] == [b'__serve', ident.encode(), b'']
                    assert b'BAY_HOME=' + bytes(root) in (proc / 'environ').read_bytes().split(b'\0')
                    signal.pidfd_send_signal(fd, signal.SIGSTOP)
                    try:
                        peer.close()
                        with socket.socket(socket.AF_UNIX) as status:
                            status.settimeout(10)
                            status.connect(endpoint)
                            status.sendall(b'status\n')
                            with subprocess.Popen([bay, 'stop', ident, '--checkpoint'], cwd=base, env=env,
                                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE) as stop:
                                try:
                                    stop.wait(timeout=61)
                                    raise AssertionError(stop.communicate())
                                except subprocess.TimeoutExpired:
                                    pass
                                finally:
                                    signal.pidfd_send_signal(fd, signal.SIGCONT)
                                assert status.makefile('rb').readline() == b'running\n'
                                output = stop.communicate(timeout=10)
                                assert stop.returncode == 0, output
                    finally:
                        try:
                            signal.pidfd_send_signal(fd, signal.SIGCONT)
                        except ProcessLookupError:
                            pass
                finally:
                    os.close(fd)
            assert client.wait(timeout=8) == 0
        finally:
            os.close(master)
            if client.poll() is None:
                client.kill()
                client.wait()
        after = points()
        assert after[0]['explicit_stop'] and after[1:] == before, (before, after)
        settings.write_text(original)
        approval = run(*refresh, '-n').split('Review ID: ')[1].split()[0]
        run(*refresh, '--confirm', approval)
        print('Queued CLI Stop waited through timer deadline without an intervening save')

    try:
        # Explicit Stop wins while the last shell is alive. Then let the
        # shell exit first, before the selected client connects.
        for first in (False, True):
            before = points()
            client, master = shell()
            try:
                result = cut(first)
                assert client.wait(timeout=8) == 0
            finally:
                os.close(master)
                if client.poll() is None:
                    client.kill()
                    client.wait()
            after = points()
            assert after[1:] == before and after[0]['cause'] == 'stop'
            assert after[0]['explicit_stop'] == (not first)
            assert after[0]['reason'] == ('empty' if first else 'operator')
            assert result.returncode == int(first) and after[0]['id'] in result.stdout + result.stderr, result
            assert ('Already stopped by empty' if first else 'Recovered the lost reply') in result.stderr, result
            assert 'Already stopped' in run('stop', ident, ok=False)
            assert points() == after and edit.read_text() == 'newer'
            run('checkpoint', 'verify', '--all', '--id', ident)
            print('last shell first' if first else 'Stop first', 'one committed point; later edit preserved')
        if timer:
            queued_stop()
        fd = os.open(ws, os.O_DIRECTORY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX)
            assert 'Stop unconfirmed' in run('stop', ident, ok=False)
        finally:
            os.close(fd)
        previous = receipt.read_bytes()
        (base / 'old').write_bytes(previous)
        for damage in [f'rm {receipt};', f'cp old {receipt};', f'printf invalid > {receipt};']:
            run('start', ident)
            result = cut(False, damage)
            assert result.returncode == 1 and 'Stop unconfirmed' in result.stderr, result
            assert 'Already stopped' in run('stop', ident, ok=False)
        run('start', ident)
        receipt.unlink()
        result = cut(False)
        assert result.returncode == 1 and 'Stop unconfirmed' in result.stderr, result
        assert json.loads(receipt.read_text())['request'] is None
        run('start', ident)
        before = receipt.read_bytes()
        os.mkfifo(project / 'unsupported')
        assert 'special file' in run('stop', ident, '--checkpoint', ok=False)
        assert receipt.read_bytes() == before and json.loads(run('terminals', '--id', ident))['shutdown']
        (project / 'unsupported').unlink()
        edit.write_text('repaired')
        run('stop', ident, '--checkpoint')
        assert edit.read_text() == 'repaired' and points()[0]['explicit_stop']
        print('missing, stale and malformed receipts unconfirmed; failed checkpoint kept run usable')
        settings = ws / 'bay.toml'
        settings.write_text(settings.read_text() + '\n[checkpoints]\nfrequency=\"manual\"\n')
        refresh = ['config', 'refresh', '--id', ident]
        approval = run(*refresh, '-n').split('Review ID: ')[1].split()[0]
        run(*refresh, '--confirm', approval)
        before = points()
        run('start', ident)
        result = cut(False, explicit=False)
        assert result.returncode == 0 and 'no new checkpoint' in result.stdout and points() == before, result
        print('Manual without a save recovered its exact receipt; timeline unchanged')
    finally:
        if (ws / 'control.sock').exists():
            run('emergency-stop', ident)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bay', type=Path, required=True)
    parser.add_argument('--timer', action='store_true', help='also wait through a real one-minute timer')
    args = parser.parse_args()
    if not __debug__ or os.getuid() == 0 or platform.machine() != 'x86_64':
        raise SystemExit('use unprivileged x86-64 Python without -O')
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir='/tmp', prefix='bay-stop-') as temp:
        exercise(args.bay.resolve(strict=True), Path(temp), args.timer)
