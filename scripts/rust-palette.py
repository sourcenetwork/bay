#!/usr/bin/env -S python3 -I
"""Opt-in action palette rehearsal; only fresh offline Drafts, never start a run."""
import argparse
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import struct
import subprocess
import tempfile
import termios
import time


CLEAR = b'\x1b[2J'
SGR = re.compile(rb'\x1b\[[\d;]*m')
MOVE = re.compile(rb'\x1b\[(\d+);(\d+)H')
ESC = b'\x1b'
ENTER = b'\r'
BACK = b'Esc back'
QUIT = b'q quit'


class Console:
    def __init__(self, bay, base, env, *args):
        self.master, self.slave = pty.openpty()
        self.resize(90, 13)
        self.initial = termios.tcgetattr(self.slave)
        self.captured = bytearray()
        self.process = subprocess.Popen([bay, '-i', *args], cwd=base, env=env, stdin=self.slave,
                                        stdout=self.slave, stderr=self.slave)

    def resize(self, width, height):
        self.width, self.height = width, height
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack('HHHH', height, width, 0, 0))

    def send(self, keys):
        self.captured.clear()
        os.write(self.master, keys)

    def read(self, deadline):
        left = deadline - time.monotonic()
        if left <= 0 or not select.select([self.master], [], [], left)[0]:
            return False
        self.captured.extend(os.read(self.master, 65536))
        return True

    def step(self, keys, *parts):
        if keys:
            self.send(keys)
        deadline = time.monotonic() + 3
        while True:
            frame = self.captured.rsplit(CLEAR, 1)[-1]
            if all(part in frame for part in parts):
                return bytes(frame)
            if not self.read(deadline):
                raise AssertionError((parts, self.captured[-1400:]))

    def palette(self, keys, *parts):
        # A one-letter shortcut can already focus the requested action.
        # Wait for the entire input burst, even when the prefix matches.
        if keys.startswith(b':') and keys.isascii():
            parts += (keys[-6:] + b'_',)
        frame = self.step(keys, b'BAY / Actions', BACK, *parts)
        assert not SGR.search(frame), frame
        # In plain mode every cell is one printable byte. No wrapped result
        # or warning may shift the mouse targets or hide the footer.
        positions = list(MOVE.finditer(frame))
        assert positions and int(positions[-1][1]) == self.height, frame
        for i, pos in enumerate(positions):
            row, col = map(int, pos.groups())
            end = positions[i + 1].start() if i + 1 < len(positions) else len(frame)
            line = frame[pos.end():end]
            assert all(32 <= byte < 127 for byte in line), line
            assert 1 <= row <= self.height and col + len(line) <= self.width, line
        return frame

    def quiet(self, keys=b''):
        self.send(keys)
        deadline = time.monotonic() + 0.28
        while self.read(deadline):
            assert CLEAR not in self.captured, self.captured[-1400:]

    def close(self):
        try:
            self.send(b'q')
            assert self.process.wait(timeout=3) == 0
            assert termios.tcgetattr(self.slave) == self.initial
        finally:
            self.abort()

    def abort(self):
        if self.process.poll() is None:
            self.process.kill()
            self.process.wait()
        os.close(self.master)
        os.close(self.slave)


def mux_review(bay, base, env, ident, provider, flags, *, focus=False, refuse=False):
    """Drive a full approval without ever writing to the multiplexer PTY."""
    ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', ident, *flags)
    try:
        ui.step(None, QUIT)
        ui.resize(100, 24)
        key = b':focus existing' if focus else b':open in ' + provider.lower()
        ui.palette(key, provider + b' target:', b'Draft: private copy')
        prompt = b'Confirm focus-pane' if focus else b'Confirm ' + provider.lower() + b'-new'
        frame = ui.step(ENTER, prompt, ident.encode(), b'Destination: ' + provider, b'Socket:', b'Client:')
        if focus:
            assert b'Pane:' in frame
        ui.step(ESC, provider + b' action cancelled')
        ui.step(b'F' if focus else b'H', prompt)
        ui.step(b'y', provider + (b' not confirmed' if refuse else b' pane focused'))
        ui.close()
    except BaseException:
        ui.abort()
        raise


def review_times(ui, ident):
    # Scripted PTY turnaround, not a claim about human typing speed.
    for keys in (b'c', b':checkpoint\r'):
        start = time.monotonic_ns()
        ui.step(keys, b'Confirm checkpoint?', ident)
        assert b'\x1b[?1003l' in ui.captured or keys == b'c'
        ui.step(ESC, QUIT, ident)
        elapsed = (time.monotonic_ns() - start) / 1e6
        print(f'Checkpoint review + cancel ({len(keys) + 1} keys): {elapsed:.1f} ms')


def pointer(ui, ident):
    ui.palette(b':', b'Review joining', b'Open', b'Inspect', b'Changes')
    assert b'\x1b[?1003h' in ui.captured
    ui.quiet()
    # SGR motion previews Start without stealing keyboard focus from Open.
    over_start = b'\x1b[<35;6;4M'
    ui.palette(over_start, b'* Preview', b'Review starting')
    ui.quiet(over_start)
    ui.palette(ENTER, b'Review joining')
    ui.palette(over_start, b'* Preview', b'Review starting')
    ui.palette(b'\x1b[<35;6;1M', b'Review joining')
    ui.palette(b'\x1b[B', b'Review starting')
    ui.palette(b'\x1b[<35;6;6M', b'Unsaved memory', b'Disabled: Already stopped')
    ui.palette(b'\x1b[<0;6;6M', b'Unsaved memory', b'Disabled: Already stopped')
    ui.quiet(ENTER)
    # Clicking Plan selects but cannot leave the palette. Only Enter opens it.
    ui.palette(b'\x1b[<0;6;7M', b'Preview the next open')
    ui.step(ENTER, b'BAY / Next open', ident, BACK)
    assert b'\x1b[?1003l' in ui.captured
    ui.step(ESC, QUIT, ident)


def history_pointer(ui, ident):
    ui.step(b'h', b'BAY / History   1/2', b'Protected')
    frame = ui.step(b'w', b'Saved workspace files', b'saved-path', BACK)
    assert b'saved-body' not in frame
    ui.step(ESC, b'BAY / History   1/2')
    frame = ui.step(b'x', b'Read saved workspace text', b'Private data', b'Esc cancels')
    assert b'saved-body' not in frame
    ui.step(ESC, b'BAY / History   1/2')
    ui.step(b'x', b'Read saved workspace text')
    frame = ui.step(b'saved-path\r', b'Saved workspace text', br'1 | saved-body\u{1b}[31m\n',
                    br'2 | next\u{202e}', BACK)
    assert b'saved-body\x1b' not in frame and '\u202e'.encode() not in frame
    ui.step(ESC, b'BAY / History   1/2')
    ui.quiet(b'\x1b[<35;6;5M\x1b[<0;6;3M\x1b[<0;6;6M')
    ui.step(b'\x1b[<0;6;5M', b'BAY / History   2/2', b'ID: origin')
    ui.quiet(b'\x1b[<0;6;5m\x1b[<0;6;5M')
    ui.step(b'\x1b[<64;6;5M', b'BAY / History   1/2')
    ui.step(b'\x1b[<65;6;4M', b'BAY / History   2/2', b'ID: origin')
    ui.step(b'\x1b[H', b'BAY / History   1/2')
    ui.step(b'\x1b[F', b'BAY / History   2/2', b'ID: origin')
    ui.step(b'f', b'BAY / History   1/1', b'ID: origin')
    ui.quiet(b'\x1b[<0;6;5M\x1b[<65;6;4M')
    ui.resize(55, 10)
    ui.step(b'\x1b[<0;6;4M', b'History read only')
    ui.resize(90, 13)
    ui.step(b'r', b'BAY / History   1/1', b'ID: origin')
    ui.step(ESC, QUIT, ident)
    assert b'\x1b[?1003l' in ui.captured


def protection_change(bay, base, env, run):
    original = base / 'linked'
    original.mkdir()
    (original / 'note').write_text('first')
    ident = run('enroll', 'bound', '--from', original, '--allow-exchange', '--quiesced', '--yes')
    file = base / 'state/workspaces' / ident.decode() / 'project/note'
    file.write_text('latest')
    ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', ident)
    try:
        ui.step(None, QUIT)
        ui.step(b'hP', b'Protected checkpoint', b'ID: origin')
        ui.step(b't', b'Project-relative path')
        apply = ('apply', '--id', ident)
        plan = json.loads(run(*apply, '--path', 'note', '-n', '--json'))
        run(*apply, '--confirm', plan['plan_id'])
        ui.step(b'note' + ENTER, b'Protection changed', b'apply-matched')
        assert file.read_text() == 'latest' and (original / 'note').read_text() == 'latest'
        assert not json.loads(run('checkpoint', 'receipts', '--id', ident))
        ui.step(b'B', b'Beginning of this history', b'ID: origin')
        for _ in range(3):
            run('checkpoint', '--id', ident)
        ui.step(b'R', b'Beginning expired', b'Showing all')
        ui.step(ESC, QUIT)
    except BaseException:
        ui.abort()
        raise
    ui.close()


def history_pages(bay, base, env, run):
    ident = run('enroll', 'pages', '--empty', '--network', 'off', '--yes')
    listing = ('checkpoint', 'list', '--id', ident)
    for i in range(7):
        run('checkpoint', '--id', ident, '--label', f'saved-{i}')
        point = json.loads(run(*listing))[0]['id']
        pin = ('checkpoint', 'pin', point, '--id', ident)
        run(*pin, '--confirm', json.loads(run(*pin, '-n'))['plan_id'])
    before = run(*listing)
    ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', ident)
    try:
        ui.step(None, QUIT)
        ui.resize(60, 12)
        ui.step(b'?', b'BAY / Keys', b'Esc back', b'1/')
        assert b'\x1b[?1003h' in ui.captured
        ui.quiet(b'\x1b[<35;6;5M\x1b[<0;6;5M\x1b[<64;6;4M\x1b[<65;6;1M\x1b[<65;6;11M')
        ui.step(b'\x1b[<65;6;4M', b'Esc back', b' 2/')
        ui.step(b'\x1b[<64;6;4M', b'Esc back', b' 1/')
        ui.step(b'\x1b[O\x1b[<65;6;4M\x1b[I', b'Esc back', b' 1/')
        ui.step(b'j', b'Esc back', b' 2/')
        ui.resize(39, 6)
        ui.step(b'j', b'Resize')
        assert b'\x1b[?1003l' in ui.captured
        ui.resize(60, 12)
        ui.step(b'j', b'Esc back', b' 2/')
        ui.step(ESC, QUIT)
        assert b'\x1b[?1003l' in ui.captured
        ui.step(b'h', b'History   1/8')
        ui.step(b'P', b'Protected checkpoint', b'1/1', b'ID: origin')
        ui.step(b'm', b'Manual saves', b'1/7')
        ui.step(b'B', b'Beginning of this history', b'ID: origin')
        ui.step(b'I', b'Pinned checkpoints', b'1/7')
        ui.step(b'g', b'No retained automatic saves', b'1/8')
        ui.step(b'\x1b[F', b'History   8/8', b'ID: origin')
        ui.quiet(b'\x1b[<0;6;8M\x1b[<65;6;4M')
        ui.step(b'\x1b[OryY\x1b[<0;6;4M\x1b[I', b'History   8/8', b'ID: origin')
        assert b'confirm restore' not in ui.captured
        ui.step(b'\x1b[<64;6;4M', b'History   7/8', b'saved-0')
        ui.step(b'\x1b[<64;6;4M', b'History   6/8', b'saved-1')
        ui.step(b'\x1b[<65;6;4M', b'History   7/8', b'saved-0')
        ui.step(ESC, QUIT)
        assert run(*listing) == before
    except BaseException:
        ui.abort()
        raise
    ui.close()


def cancellation(ui, ident):
    ui.palette(b':S', b'Unsaved memory', b'Disabled: Already stopped')
    ui.palette(b'\x7fs', b'Review starting')
    ui.step(ESC, b'/other', QUIT, ident)
    ui.palette(b':apply', b'HOST folder', b'Disabled: Exchange disabled')
    ui.quiet(ENTER)
    ui.step(ESC, b'/other', QUIT, ident)
    for cancel in (ESC, b'\x03', b'\x1b[200~\ry\x1b[201~', b'\x1b[O\ry\x1b[I'):
        ui.palette(b':checkpoint', b'Review saving files')
        ui.step(cancel, b'/other', QUIT, ident)
        assert b'Confirm checkpoint?' not in ui.captured
        assert b'\x1b[?1003l' in ui.captured
    ui.palette(b':checkpoint' + '界'.encode(), b'No actions match')
    ui.quiet(ENTER)
    ui.palette(b'\x7f', b'Review saving files')
    ui.step(ENTER, b'Confirm checkpoint?', ident)
    # A held Enter must not approve a save, even on terminals which report
    # repeats as fresh key presses.
    ui.step(ENTER, QUIT, ident)
    ui.palette(b':resources', b'host headroom', b'minute of samples')
    ui.step(ESC, QUIT, ident)
    ui.palette(b':r', b'Inspect service grants')
    ui.step(ENTER, b'BAY / Service routes', BACK, ident)
    ui.step(ESC, QUIT, ident)
    ui.palette(b':broker audit', b'Check journal space')
    ui.step(ENTER, b'BAY / Broker audit', b'Journal: absent', b'No local journal', ident, BACK)
    ui.step(ESC, QUIT, ident)
    ui.step(b'A', b'BAY / Broker audit', b'Unknown outcomes: 0', ident, BACK)
    ui.step(ESC, QUIT, ident)
    ui.palette(b':sealed inputs', b'Check local ciphertext')
    ui.step(ENTER, b'BAY / Sealed inputs', b'Local revisions: 0', ident, BACK)
    ui.step(ESC, QUIT, ident)
    ui.step(b'K', b'BAY / Sealed inputs', b'Missing completed: 0', ident, BACK)
    ui.step(ESC, QUIT, ident)
    ui.palette(b':transitions', b'Inspect past changes')
    ui.step(ENTER, b'BAY / Transitions', b'rename', b'no archive pin', ident, BACK)
    ui.step(ESC, QUIT, ident)
    ui.step(b'T', b'BAY / Transitions', b'rename', b'no archive pin', ident, BACK)
    ui.step(ESC, QUIT, ident)


def compact(ui, ident):
    ui.palette(b':checkpoint', b'Review saving files')
    ui.resize(34, 7)
    ui.step(ENTER, QUIT, b'Read only')
    assert b'Confirm checkpoint?' not in ui.captured
    ui.palette(b':checkpoint', b'Checkpoint', b'Disabled: Enlarge to 60x12', b'expire.')
    ui.quiet(ENTER)
    ui.step(ESC, QUIT)
    ui.palette(b':z', b'Disabled: Enlarge to 50x8')
    ui.step(ESC, QUIT)
    ui.palette(b':' + b'x' * 48 + b'ending', b'No actions match')
    ui.step(ESC, QUIT)
    for width in (60, 78):
        ui.resize(width, 12)
        ui.step(b'R', QUIT)
        for key, field, effect in ((b':rename', b'New name', ident), (b':label', b'Label', b'conversation.')):
            ui.palette(key, b'Enter select')
            prompt = ui.step(ENTER, effect, field, b'Esc cancels', b' > ')
            assert all(len(line) < width for line in SGR.sub(b'', MOVE.sub(b'', prompt)).splitlines())
            frame = ui.step(b'review-only' + ENTER, b'BAY / Review', ident, b'Esc')
            pages = [frame]
            while b'Page Down' in frame:
                assert len(pages) < 10
                frame = ui.step(b'\x1b[6~', b'BAY / Review', ident, b'Esc')
                pages.append(frame)
            assert b'Confirm ' in frame and field + b': "review-only"' in b''.join(pages)
            ui.step(ESC, QUIT)
        ui.step(b'h', b'BAY / History')
        ui.step(b't', b'Project-relative path', b'disappear.')
        ui.step(ESC, b'Cancelled')
        ui.step(ESC, QUIT)
        ui.step(b'l', b'Name checkpoint')
        ui.step('界'.encode(), b'\\u{754c}')
        ui.quiet(b'\x1b[O\ry')
        ui.step(b'\x1b[I', QUIT)
        ui.step(b'N', ident, b'New name')
        ui.resize(width - 1, 11)
        # This PTY has no foreground process group. The next key must
        # detect the size change even without a delivered SIGWINCH.
        ui.step(b'x', QUIT, b'Read only')
        assert b'Confirm rename' not in ui.captured
    ui.resize(54, 10)
    ui.step(b'R', QUIT)
    ui.palette(b':settings', b'Compare proposed', b'Enter select')
    ui.step(ENTER, b'BAY / Settings', BACK, ident)
    ui.step(ESC, QUIT)
    ui.resize(90, 13)
    ui.step(b'R', QUIT, ident)
    ui.step(b'f', b'No matches', QUIT)
    ui.palette(b':history', b'No workspace selected', b'Disabled: Select a workspace')
    ui.quiet(ENTER)
    ui.step(ESC, b'No matches', QUIT)
    ui.palette(b':help', b'Enter select')
    ui.step(ENTER, b'BAY / Keys', BACK)
    ui.step(ESC, b'No matches', QUIT)


def plain(bay, base, env, ids, run):
    for term, flags in [('xterm', ['--plain', '--id', ids[1]]), ('dumb', ['--id', ids[1]])]:
        ui = Console(bay, base, dict(env, TERM=term), *flags)
        try:
            def step(keys, *parts):
                frame = ui.step(keys, b'| q > ', *parts)
                assert ESC not in ui.captured
                return frame
            step(None, ids[0], ids[1], b'Read-only')
            if flags[0] == '--plain':
                step(b'transitions\r', ids[1], b'No recorded transitions')
            run('rename', 'z-shell', '--id', ids[1])
            step(b'r\r', b'z-shell')
            frame = step(b'/SHELL\r', b'Name: [shell]', b'Entry: [shell]', b'> ' + ids[1])
            assert frame.index(ids[1]) < frame.index(ids[0]), frame
            run('rename', 'atlas-other', '--id', ids[1])
            step(b'/\r', b'> ' + ids[1])
            step(b'r\r', b'atlas-other', b'> ' + ids[1])
            step(b'plan\r', ids[1], b'Edits stay in this copy')
            step(b'settings\r', ids[1], b'Approved generation', b'bay config refresh --id ' + ids[1])
            prefs = Path(env['BAY_HOME']) / 'workspaces' / ids[1].decode() / 'bay.toml'
            original = prefs.read_bytes()
            try:
                prefs.write_bytes(b'private-argument = [')
                frame = step(b'settings\r', b'Approved only', b'Proposed settings unavailable',
                             b'updates.approval: individual', b'bay config explain --id ' + ids[1])
                assert b'private-argument' not in frame and b'No pending changes' not in frame
            finally:
                prefs.write_bytes(original)
            step(b'git\r', ids[1], b'Not Git')
            step(b'resources\r', ids[1], b'Host available', b'No running scope')
            step(b'storage\r', ids[1], b'Apparent', b'Allocated', b'Draft copy', b'Shared tools')
            step(b'routes\r', ids[1], b'No saved service routes.')
            step(b'audit\r', ids[1], b'Journal: absent', b'Unknown outcomes: 0')
            step(b'sealed\r', ids[1], b'Local revisions: 0', b'Missing completed: 0')
            assert b'z-shell' not in step(b'transitions\r', ids[1], b'rename', b'no archive pin')
            step(b'stop\r', b'cannot launch')
            point = json.loads(run('checkpoint', 'list', '--id', ids[1]))[0]['id'].encode()
            step(b'history\r', b'index only, not verified', point, b'Protected', b'"Pinned + encrypted session"')
            for view in (b'sessions', b'issues'):
                assert point not in step(b'history ' + view + ENTER, b'No matching checkpoints')
            for kind in (b'protected', b'beginning'):
                assert point not in step(b'history ' + kind + ENTER, b'ID: origin')
            assert b'ID: origin' not in step(b'history manual\r', point)
            for kind in (b'pinned', b'automatic'):
                step(b'history ' + kind + ENTER, b'No matching checkpoints')
            step(b'history reset\r', b'cannot launch')
            step(b'm\r', b'm:Draft', b'> ' + ids[1])
            step(b'v\r', b'm:Draft v:process', b'> ' + ids[1])
            step(b'f\r', b'f:running', b'No matching')
            step(b'history\r', b'No selection')
            step(b'r\r', b'f:running', b'No matching')
            step(b'/other\r', b'No matching')
            step(b'/\r', ids[0], ids[1])
            step(b'/absent\r', b'No matching')
            step(b'plan\r', b'No selection')
            assert ids[1] not in step(b'/' + ids[0] + ENTER, ids[0])
            run('rename', 'atlas-new', '--id', ids[0])
            step(b'plan\r', b'Cannot inspect')
            step(b'transitions\r', b'Cannot inspect')
            step(b'git\r', b'Cannot inspect')
            assert point not in step(b'history\r', b'Cannot inspect')
            step(b'r\r', ids[0], b'atlas-new')
            step(b'transitions\r', b'rename', b'no archive pin', ids[0])
            step(b'plan\r', ids[0], b'atlas-new')
            run('rename', 'archive-' + ids[1].decode(), '--id', ids[0])
            step(b'r\r', b'archive-')
            assert b'archive-' not in step(b'/' + ids[1] + ENTER, b'> ' + ids[1])
            step(b'plan\r', b'Selected: ' + ids[1])
            missing = b'00000000-0000-4000-8000-000000000000'
            run('rename', 'archive-' + missing.decode(), '--id', ids[0])
            step(b'r\r', b'> ' + ids[1])
            step(b'/' + missing + ENTER, b'No matching')
            step(b'r\r', b'No matching')
            step(b'plan\r', b'No selection')
            run('rename', 'atlas', '--id', ids[0])
            step(b'/other\r', b'> ' + ids[1])
            run('rename', 'gone', '--id', ids[1])
            step(b'r\r', b'No matching')
            step(b'plan\r', b'No selection')
            run('rename', 'atlas-other', '--id', ids[1])
            lock = base / 'state/workspaces' / ids[1].decode() / 'bay.lock'
            hidden = lock.with_suffix('.aside')
            lock.rename(hidden)
            try:
                step(b'r\r', b'No matching')
                step(b'/' + ids[1] + ENTER, b'Unavailable', b'> ' + ids[1])
                step(b'plan\r', b'Inspection unavailable')
            finally:
                hidden.rename(lock)
            ui.send(b'q\r' if flags[0] == '--plain' else b'\x04')
            assert ui.process.wait(timeout=3) == 0
            assert termios.tcgetattr(ui.slave) == ui.initial
        finally:
            ui.abort()
    declined = subprocess.run([bay, '-i', '--plain'], env=env, cwd=base,
                              stdin=subprocess.DEVNULL, capture_output=True, timeout=3)
    assert declined.returncode and not declined.stdout and b'needs a terminal' in declined.stderr


def narrow_exchange(bay, base, env, run):
    for key, destination, message in ((b'a', b'HOST', b'Applied to host'), (b'b', b'DRAFT', b'Absorbed into Draft')):
        source = base / ('exchange-' + key.decode() * 80)
        source.mkdir()
        (source / 'example').write_text('before\n')
        ident = run('enroll', 'transfer-' + key.decode(), '--from', source, '--allow-exchange', '--quiesced', '--yes')
        project = base / 'state/workspaces' / ident.decode() / 'project'
        incoming, target = (project, source) if key == b'a' else (source, project)
        (incoming / 'example').write_text('after\n')
        item = target / 'example'
        ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', ident)
        try:
            ui.step(None, QUIT)
            ui.resize(60, 12)
            def screen(keys, *expect):
                frame = ui.step(keys, *expect)
                lines = frame.splitlines()
                assert len(lines) <= 12 and all(len(line) < 60 for line in lines), frame
                return frame
            def review(keys, action):
                for _ in range(15):
                    frame = screen(keys, b'Destination: ' + destination, b'Esc cancels')
                    if action + b' confirm ' in frame:
                        return
                    assert b'Page Down' in frame
                    keys = b'\x1b[6~'
                raise AssertionError('missing exchange confirmation')
            screen(key, b'> example')
            screen(ENTER, b'Page Down', b'Esc cancels')
            ui.step(key.upper(), b'Cancelled')
            assert item.read_text() == 'before\n'
            screen(key, b'> example')
            screen(ENTER, b'Esc cancels')
            screen(b'd', b'Local text diff', b'-before', b'+after', b'Esc cancels')
            screen(ENTER, b'Esc cancels')
            review(b'i', key.upper())
            ui.step(key.upper(), message)
            assert item.read_text() == 'after\n'
            receipt = json.loads(run('exchange', 'receipts', '--id', ident))[0]['id'].encode()
            listed = screen(b'e', b'Exchange receipts', b'Esc back')
            assert any(line.endswith(b'1 planned write') for line in listed.splitlines()), listed
            assert receipt in b''.join(listed.split())
            review(b'u', b'U')
            ui.step(b'U', b'Undo committed')
            assert item.read_text() == 'before\n' and (incoming / 'example').read_text() == 'after\n'
            reversal = json.loads(run('exchange', 'receipts', '--id', ident))[0]['id'].encode()
            undo = screen(b'e', b'Undo of:', b'Esc back')
            assert b'Undoof:' + receipt in b''.join(undo.split())
            old = screen(b'j', b'Reversed by:', b'Esc back')
            assert b'Reversedby:' + reversal in b''.join(old.split())
            ui.step(ESC, QUIT)
            (incoming / 'example').unlink()
            item.write_text('independent edit\n')
            screen(key, b'> example')
            for i in range(12):
                frame = screen(ENTER if not i else b'\x1b[6~', b'Esc cancels')
                if b'No write. Resolve edits separately.' in frame:
                    break
                assert b'Page Down' in frame
            else:
                raise AssertionError('missing delete-versus-edit conflict')
            ui.step(key.upper(), b'No changes applied')
            assert item.read_text() == 'independent edit\n' and not (incoming / 'example').exists()
        finally:
            ui.abort()


def narrow_recovery(bay, base, env, run):
    for width, live in ((60, True), (78, False)):
        source = base / ('host-' + 'z' * 64 + str(width))
        source.mkdir()
        name = 'long-' + 'a' * 160 + '-last'
        (source / name).write_text('original')
        mode = ['--live'] if live else ['--allow-exchange']
        ident = run('enroll', f'case-{width}', '--from', source, *mode, '--quiesced', '--yes')
        project = source if live else base / 'state/workspaces' / ident.decode() / 'project'
        item = project / name
        item.write_text('edited')
        if not live:
            save = ('checkpoint', 'create', '--id', ident, '--scope', 'paired', '--quiesced')
            run(*save, '--confirm', json.loads(run(*save, '-n'))['plan_id'])
            item.write_text('unsaved')
        warning = b'LIVE: replace host folder' if live else b'DRAFT: replace private project'
        ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', ident)
        try:
            ui.step(None, QUIT)
            ui.resize(width, 12)
            ui.step(b'h', b'BAY / History')
            if not live:
                frame = ui.step(b'D', b'Parent origin -> selected', b'CHANGE  long-', b'No Apply or Restore')
                assert b'unsaved' not in frame and b'confirm restore' not in frame
                ui.step(b'Y', b'BAY / History')
                ui.step(b'X', b'Read saved host text', b'Esc cancels')
                frame = ui.step(name.encode() + ENTER, b'Saved host text', b'1 | original', BACK)
                assert b'edited' not in frame and b'unsaved' not in frame
                ui.step(ESC, b'BAY / History')
                ui.step(b'x', b'Read saved workspace text', b'Esc cancels')
                frame = ui.step(name.encode() + ENTER, b'Saved workspace text', b'1 | edited', BACK)
                assert b'original' not in frame and b'unsaved' not in frame
                ui.step(ESC, b'BAY / History')
                assert item.read_text() == 'unsaved'
                item.write_text('edited')
                ui.step(b'j', b'ID: origin')
                frame = ui.step(b'd', b'Saved host -> saved Draft', b'Any key returns', b'No Apply or Restore')
                assert all(len(line) < width for line in frame.splitlines())
                ui.step(b'Y', b'BAY / History')
                assert item.read_text() == 'edited'
            def pages(keys, digest=None):
                frames = []
                for _ in range(20):
                    frame = ui.step(keys, warning, b'other key')
                    lines = frame.replace(b'\r', b'').splitlines()
                    assert len(lines) <= 11 and all(len(line) < width for line in lines), frame
                    if digest:
                        assert digest in b''.join(line.strip() for line in lines), frame
                    counts = next(i for i, line in enumerate(lines) if line.startswith(b' +'))
                    frames.extend(line.removeprefix(b'   | ') for line in lines[counts + 1:-1])
                    if b'Y confirm restore' in frame:
                        return b''.join(frames)
                    assert b'Space next page' in frame
                    keys = b' '
                raise AssertionError('missing final restore approval')
            ui.step(b'r', warning, b'Space next page')
            ui.step(b'Y', b'Cancelled')
            assert item.read_text() == 'edited'
            digest = json.loads(run('restore', 'origin', '--id', ident, '--path', name, '-n'))['plan_id']
            frame = pages(b't' + name.encode() + ENTER, digest.encode())
            assert b'CHANGE  ' + name.encode() in frame, frame
            if live:
                assert str(source).encode() in frame
            ui.step(b'Y', b'Restored path')
            assert item.read_text() == 'original'
            pages(b'u')
            ui.step(b'Y', b'Undid restore')
            assert item.read_text() == 'edited'
            assert (source / name).read_text() == ('edited' if live else 'original')
            ui.step(ESC, QUIT)
        finally:
            ui.abort()


def history_reset(bay, base, env, run):
    ident = run('enroll', 'reset-review', '--empty', '--yes')
    project = Path(env['BAY_HOME']) / 'workspaces' / ident.decode() / 'project'

    def cp(*args):
        return run('checkpoint', *args, '--id', ident)

    saved = cp('--label', 'retiring')
    before = cp('list')
    ui = Console(bay, base, env, '--id', ident)

    def review():
        digest = cp('reset', '-n').rsplit(b'Review ID: ', 1)[1]
        pages = [ui.step(b'Z', b'BAY / Reset review', b'Space next page')]
        while b'Space next page' in pages[-1]:
            pages.append(ui.step(b' ', b'BAY / Reset review', b'any other key cancels'))
        assert b'Y confirm reset review' in pages[-1]
        text = b''.join(word for frame in pages
                        for line in frame.replace(b'\r', b'').splitlines()[2:-1]
                        for word in line.split())
        assert saved in text and digest in text and b'Independentbackupnotverified' in text, pages
        ui.step(b'Y', b'Type reset and Enter')
    try:
        ui.step(None, QUIT)
        ui.resize(60, 12)
        ui.step(b'h', b'BAY / History', saved)
        lock = os.open(project.parent / 'history', os.O_RDONLY | os.O_DIRECTORY)
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            ui.step(b's', b'History busy', b'retry s')
        finally:
            os.close(lock)
        ui.step(b's', b'Any key returns except: L budget  Z reset')
        ui.step(b'z', b'BAY / History', saved)
        ui.step(b's', b'Any key returns except: L budget  Z reset')
        ui.step(b'Z', b'Space next page')
        ui.step(b'Y', b'Cancelled')
        review()
        ui.step(b'reset' + ESC, b'Cancelled')
        review()
        ui.step(ESC + b'[200~reset' + ESC + b'[201~', b'Cancelled')
        review()
        updating = project.parent / 'updating'
        updating.write_text('interrupted')
        try:
            ui.step(b'reset' + ENTER, b'Reset unconfirmed')
            ui.step(b'Z', b'Reset unconfirmed')
        finally:
            updating.unlink()
        assert cp('list') == before
        review()
        (project / 'new').write_text('unsaved')
        ui.step(b'reset' + ENTER, b'Reset unconfirmed')
        assert cp('list') == before
        review()
        allocation = json.loads(cp('usage'))['allocated_bytes']
        frame = ui.step(b'reset' + ENTER, b'New Beginning protected', b'origin')
        change = json.loads(cp('usage'))['allocated_bytes'] - allocation
        assert f'History {change:+} B'.encode() in frame, frame
        points = json.loads(cp('list'))
        assert len(points) == 1 and points[0]['protected'] and points[0]['id'] == 'origin'
        assert (project / 'new').read_text() == 'unsaved'
        cp('verify', 'origin')
    finally:
        ui.abort()


    source = base / 'no-exchange'
    source.mkdir()
    ident = run('enroll', 'no-exchange', '--from', source, '--quiesced', '--yes')
    saved = cp('--label', 'older')
    cp('--label', 'newer')
    ui = Console(bay, base, env, '--id', ident)
    try:
        ui.step(None, QUIT)
        ui.step(b'h', b'1/3')
        ui.step(b'm', b'1/2')
        ui.step(b'j', b'2/2', saved)
        ui.step(b'Z', b'Reset blocked', b'2/2', saved)
    finally:
        ui.abort()


def history_budget(bay, base, env, run):
    ident = run('enroll', 'budget-review', '--empty', '--yes')

    def cp(*args):
        return run('checkpoint', *args, '--id', ident)

    def usage():
        return json.loads(cp('usage'))

    floor = str(usage()['protected_and_pinned_bytes']).encode()
    saved = cp('--label', 'x' * 50 + ' Expire: origin')
    ui = Console(bay, base, env, '--id', ident)

    def review():
        ui.step(b'L', b'Enter previews')
        pages = [ui.step(floor + ENTER, b'BAY / Budget', b'Space next page')]
        while b'Space next page' in pages[-1]:
            pages.append(ui.step(b' ', b'BAY / Budget', b'any other key cancels'))
        assert b'Y confirm budget' in pages[-1]
        combined = b''.join(pages)
        assert saved in combined and b'| Expire: origin' in combined and b'\n Expire: origin' not in combined
    try:
        ui.step(None, QUIT)
        ui.resize(60, 12)
        ui.step(b'h', b'BAY / History', saved)
        for verb in ('pin', 'unpin'):
            preview = json.loads(cp(verb, saved, '-n'))
            frame = ui.step(b'p', b'History / ' + verb.encode(), b'y confirm', saved)
            assert preview['plan_id'].encode() in b''.join(frame.split())
            ui.step(b'y', b'Saved: ' + verb.encode(), saved)
            assert json.loads(cp('list'))[0]['pinned'] == (verb == 'pin')
        ui.step(b's', b'Any key returns except: L budget  Z reset')
        review()
        later = cp('--label', 'later')
        ui.step(b'Y', b'Budget not confirmed')
        assert usage()['max_storage'] is None and later in cp('list')
        review()
        ui.step(b'Y', b'Budget saved. Expired: 2', b'origin')
        assert usage()['max_storage'] == int(floor)
        assert [point['id'] for point in json.loads(cp('list'))] == ['origin']
    finally:
        ui.abort()


def mixed_history(bay, base, env, run):
    # Stage a local executable only to enroll. Never launch it or a model.
    tool = base / 'program'
    shutil.copy('/usr/bin/true', tool)
    ident = run('enroll', 'coverage', '--empty', '--entry', 'pi', '--pi-binary', tool,
                '--network', 'off', '--yes')
    sessions = base / 'state/workspaces' / ident.decode() / 'home/.pi/agent/sessions'
    sessions.mkdir(parents=True)
    sid = '00000000-0000-4000-8000-000000000001'
    path = sessions / f'2026-01-01T00-00-00-000Z_{sid}.jsonl'
    header = dict(type='session', version=3, cwd='/work/repo', id=sid, timestamp='2026-01-01T00:00:00.000Z')
    record = dict(type='message', id='a', parentId=None, message=dict(role='user', content='private-canary'))
    failed = dict(type='message', id='b', parentId='a', message=dict(
        role='assistant', content='private-prefix', stopReason='error', errorMessage='private-503'))
    path.write_text(''.join(json.dumps(row) + '\n' for row in (header, record, failed)))
    run('entry', 'select', sid, '--id', ident)
    project = base / 'state/workspaces' / ident.decode() / 'project'
    marker = project / 'note'
    marker.write_text('before')
    verified = run('entry', 'verify', '--id', ident)
    assert json.loads(verified)['recorded_stop_reason'] == 'error' and b'private-' not in verified
    # The host terminal may still be in another Bay's bound folder.
    other = base / 'other-bound'
    other.mkdir()
    neighbor = run('enroll', 'neighbor', '--from', other, '--quiesced', '--network', 'off', '--yes')
    panel = Console(bay, other, env, '--id', ident)
    try:
        panel.step(None, QUIT)
        panel.resize(116, 44)
        frame = panel.step(b'p', b'bay entry verify --id ' + ident, b'Last turn: outcome unknown', BACK)
        assert neighbor not in frame and b'private-prefix' not in frame and b'private-503' not in frame
        assert b'J journal' in frame and b'Recorded stop reason:' not in frame
        frame = panel.step(b'J', b'Next open / Current journal', sid.encode(),
                           b'Recorded stop reason: error', b'Saved: no checkpoint made', BACK)
        assert b'private-' not in frame and neighbor not in frame
        panel.step(ESC, b'BAY / Next open', b'J journal', BACK)
        assert not (base / 'state/session-keys' / ident.decode() / 'key').exists()
        second = '00000000-0000-4000-8000-000000000002'
        another = sessions / f'2026-01-01T00-00-00-000Z_{second}.jsonl'
        another.write_text(path.read_text().replace(sid, second))
        run('entry', 'select', second, '--id', ident)
        frame = panel.step(b'J', b'Conversation changed', QUIT)
        assert b'Recorded stop reason' not in frame and second.encode() not in frame
        run('entry', 'select', sid, '--id', ident)
        another.unlink()
        panel.step(b'p', b'BAY / Next open', b'J journal', BACK)
        lock = os.open(project.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            frame = panel.step(b'J', b'Journal unavailable', QUIT)
            assert os.fsencode(base) not in frame and b'/workspaces/' not in frame
        finally:
            os.close(lock)
    finally:
        panel.abort()
    saved = run('checkpoint', '--id', ident, '--label', 'covered')
    preview = run('restore', saved, '--session-only', '--id', ident, '-n')
    assert json.loads(preview)['recorded_stop_reason'] == 'error' and b'private-' not in preview
    path.rename(base / 'withheld')
    report = run('checkpoint', 'browse', saved, '--conversation', '--id', ident)
    assert json.loads(report)['recorded_stop_reason'] == 'error' and b'private-' not in report
    panel = Console(bay, other, dict(env, NO_COLOR='1'), '--id', ident)
    try:
        panel.step(None, QUIT)
        panel.resize(100, 40)
        frame = panel.step(b'p', saved, b'Saved in latest: encrypted conversation recorded', BACK)
        assert b'private-' not in frame and b'covered' not in frame
        panel.step(ESC, QUIT)
        panel.resize(60, 12)
        panel.step(b'h', b'BAY / History', saved)
        usage = json.loads(run('checkpoint', 'usage', '--id', ident))
        minimum = f"Protected + pinned minimum: {usage['protected_and_pinned_bytes']}".encode()
        storage = panel.step(b's', minimum, b'Rolling only:', b'Any key returns except: L budget  Z reset')
        assert len(storage.splitlines()) <= 12 and all(len(line) < 60 for line in storage.splitlines())
        panel.step(ESC, b'BAY / History', saved)
        settings = project.parent / 'bay.toml'
        before_settings = settings.read_bytes()
        try:
            settings.write_bytes(before_settings + b'\n[checkpoints]\nretain=1\n')
            for plain in (False, True):
                flags = ['--plain'] if plain else []
                check = Console(bay, other, env, *flags, '--id', ident)
                try:
                    check.step(None, b'| q > ' if plain else QUIT)
                    frame = check.step(b'settings\r' if plain else b'i', b'Adoption deletes nothing',
                                       b'Expiring by count: 1', b'With encrypted sessions: 1',
                                       b'checkpoints.retain --id', b'| q > ' if plain else BACK)
                    assert saved not in frame and b'covered' not in frame
                    if not plain:
                        check.step(ESC, QUIT)
                        lock = os.open(project.parent / 'history', os.O_RDONLY | os.O_DIRECTORY)
                        try:
                            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                            held = check.step(b'i', b'Expiry not checked', BACK)
                            assert b'Expiring by count' not in held and saved not in held
                        finally:
                            os.close(lock)
                finally:
                    check.abort()
        finally:
            settings.write_bytes(before_settings)
        floor = str(usage['protected_and_pinned_bytes']).encode()
        proposed = json.loads(run('checkpoint', 'budget', floor, '--id', ident, '-n'))
        loss = proposed['usage']['expiring_details'][saved.decode()]
        assert loss == dict(cause='manual', label='covered', coverage='workspace', session=True)
        panel.step(b'L', b'Checkpoint budget', b'Enter previews')
        frame = panel.step(floor + ENTER, b'BAY / Budget', b'Space next page')
        pages = [frame]
        while b'Space next page' in pages[-1]:
            pages.append(panel.step(b' ', b'BAY / Budget', b'any other key cancels'))
        assert b'Y confirm budget' in pages[-1]
        assert all(part in b''.join(pages) for part in [saved, b'encrypted session', b'covered'])
        panel.step(b'y', b'Cancelled', saved)
        assert json.loads(run('checkpoint', 'usage', '--id', ident))['max_storage'] is None
        frame = panel.step(b'J', b'Saved journal', b'Recorded stop reason: error',
                           b'Last turn: outcome unknown', b'Changed files: not checked', BACK)
        assert b'private-' not in frame and neighbor not in frame and sid.encode() not in frame
        panel.step(ESC, b'BAY / History', saved)
        lock = os.open(project.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            frame = panel.step(b'J', b'Journal unavailable')
            assert os.fsencode(base) not in frame and b'/workspaces/' not in frame
            frame = panel.step(b'v', b'Workspace busy', b'retry v')
            assert os.fsencode(base) not in frame and b'Verification failed' not in frame
            fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
            panel.step(b'v', b'Verified checkpoint ' + saved)
        finally:
            os.close(lock)
        lock = os.open(project.parent / 'history', os.O_RDONLY | os.O_DIRECTORY)
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            frame = panel.step(b'v', b'History busy', b'retry v')
            assert os.fsencode(base) not in frame and b'Verification failed' not in frame
        finally:
            os.close(lock)
        panel.step(b'v', b'Verified checkpoint ' + saved)
        approved = project.parent / 'bay.lock'
        mode = approved.stat().st_mode & 0o777
        try:
            approved.chmod(0o666)
            frame = panel.step(b'v', b'Workspace changed or unavailable', b'Refresh the list')
            assert os.fsencode(base) not in frame and b'/workspaces/' not in frame
        finally:
            approved.chmod(mode)
        panel.step(b'v', b'Verified checkpoint ' + saved)
    finally:
        panel.abort()
    assert not path.exists() and not list(sessions.glob('*.jsonl'))
    missed = run('checkpoint', '--id', ident, '--label', 'missing')
    marker.write_text('after')
    latest = json.loads(run('checkpoint', 'list', '--latest', '--id', ident))
    assert len(latest) == 1 and latest[0]['id'].encode() == missed and latest[0]['session_issue']
    panel = Console(bay, other, env, '--id', ident)
    try:
        panel.step(None, QUIT)
        panel.resize(100, 40)
        frame = panel.step(b'p', missed, b'Saved in latest: no conversation recorded', BACK)
        assert b'encrypted conversation recorded' not in frame
    finally:
        panel.abort()
    before = run('checkpoint', 'list', '--id', ident)
    ui = Console(bay, base, dict(env, TERM='dumb'), '--id', ident)
    try:
        prompt = b'| q > '
        ui.step(None, prompt)
        both = ui.step(b'history\r', saved, missed, b'Protected', prompt)
        good = ui.step(b'history sessions\r', saved, b'+ encrypted session "covered"', prompt)
        bad = ui.step(b'history issues\r', missed, b'! conversation not saved "missing"', b'Issue:', prompt)
        assert missed not in good and saved not in bad
        assert all(b'private-canary' not in frame and ESC not in frame for frame in (both, good, bad))
        ui.send(b'q\r')
        assert ui.process.wait(timeout=3) == 0
        assert before == run('checkpoint', 'list', '--id', ident)
    finally:
        ui.abort()
    selection = run('entry', 'status', '--id', ident)
    ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', ident)
    try:
        ui.step(None, QUIT)
        ui.resize(60, 12)
        ui.step(b'h', b'BAY / History')
        ui.step(b'j', saved)
        choice = ui.step(b'r', b'Workspace only', b'Conversation only', b'Esc cancels')
        off, on = b'\x1b[?1003l', b'\x1b[?1003h'
        assert 0 <= ui.captured.find(off) < ui.captured.rfind(on)
        assert all(len(line) < 60 for line in choice.splitlines())
        ui.step(ESC, saved, on)
        assert 0 <= ui.captured.find(off) < ui.captured.rfind(on)
        assert marker.read_text() == 'after'
        ui.step(b'r', b'Workspace only')
        ui.step(ENTER, b'CHANGE  note', b'Y confirm restore')
        ui.step(b'Y', b'Restored project')
        assert marker.read_text() == 'before' and not any(sessions.iterdir())
        assert selection == run('entry', 'status', '--id', ident)
        ui.step(b'r', b'> Workspace only', b'Esc cancels')
        for title in (b'Everything', b'Conversation only', b'Open as a new Bay'):
            choice = ui.step(b'j', b'> ' + title, b'Esc cancels')
            assert len(choice.splitlines()) <= 12
            assert all(len(line) < 60 for line in choice.splitlines())
        ui.step(b'k', b'> Conversation only')
        ui.step(ENTER, b'Private home only', b'Space next page')
        ui.step(b'Y', b'Cancelled')
        assert not any(sessions.iterdir())
        ui.step(b'rjj', b'> Conversation only')
        key = ENTER
        reason_seen = False
        for _ in range(12):
            frame = ui.step(key, b'Private home only', b'other key')
            reason_seen |= b'Journal stop reason: error' in frame
            assert b'restore files second' not in frame and b'If requested' not in frame
            assert all(line.strip() != b'.' for line in frame.splitlines())
            assert b'private-prefix' not in frame and b'private-503' not in frame
            assert all(len(line) < 60 for line in frame.splitlines())
            if b'Y confirm restore' in frame:
                break
            key = b' '
        else:
            raise AssertionError('missing session confirmation')
        assert reason_seen
        ui.step(b'Y', b'not selected')
        assert len(list(sessions.rglob('*.jsonl'))) == 1
        assert selection == run('entry', 'status', '--id', ident)
        ui.step(b'rjj', b'> Conversation only')
        duplicate = ui.step(ENTER, b'Restore / Occupied ID', b'bay entry status', BACK)
        assert b'Fresh conversation' not in duplicate and b'Y confirm' not in duplicate
        assert b'private-' not in duplicate
        assert next(sessions.rglob('*.jsonl')).stem.split('_')[-1].encode() in duplicate
        assert b'J journal' in duplicate and b'bay entry inspect' in duplicate
        existing = ui.step(b'J', b'Restore / Existing journal', b'Recorded stop reason: error',
                           b'Selection unchanged', BACK)
        assert b'private-' not in existing and b'Y confirm' not in existing
        ui.step(ESC, b'Import refused')
        assert len(list(sessions.rglob('*.jsonl'))) == 1
        receipts = run('checkpoint', 'receipts', '--id', ident)
        ui.step(b'rj', b'> Everything')
        key = ENTER
        for _ in range(12):
            frame = ui.step(key, b'DRAFT: files match', b'other key')
            assert b'replace private project' not in frame
            if b'Y confirm restore' in frame:
                break
            key = b' '
        else:
            raise AssertionError('missing Everything confirmation')
        ui.step(b'Y', b'Files unchanged', b'not selected')
        assert len(list(sessions.rglob('*.jsonl'))) == 2
        assert receipts == run('checkpoint', 'receipts', '--id', ident)
        assert selection == run('entry', 'status', '--id', ident)
        ui.step(b'c', b'History / Save', b'Esc cancels')
        ui.step(ENTER, b'Include session if available', b'Esc cancels')
        ui.step(b'j', b'> Files only')
        ui.step(ENTER, b'Private Draft only', b'other key')
        ui.step(ESC, b'Cancelled')
        assert before == run('checkpoint', 'list', '--id', ident)
    finally:
        ui.abort()


def channel_review(bay, base, env, run, ids):
    root = Path(env['BAY_HOME'])
    for ident, peer, direction, limit in ((ids[0], ids[1], 'out', 512), (ids[1], ids[0], 'in', 384)):
        path = root / 'workspaces' / ident.decode() / 'bay.toml'
        with path.open('a') as out:
            out.write(f'''
[peers]
direction = "{direction}"
[[peers.channels]]
peer = "{peer.decode()}"
channel = "build"
type = "note.v1"
review = "each"
direction = "both"
max_bytes = {limit}
ttl_seconds = 120
[peers.channels.transform]
module_sha256 = "{'a' * 64}"
engine_sha256 = "{'b' * 64}"
''')
        args = ['config', 'refresh', '--id', ident]
        plan = run(*args, '-n').split(b'Review ID: ')[1].split()[0]
        run(*args, '--confirm', plan)
    assert not (root / 'peers').exists()
    ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', ids[0])
    try:
        ui.step(None, QUIT)
        ui.resize(90, 18)
        ui.palette(b':peer channels', b'Compare local policies')
        frame = ui.step(ENTER, b'BAY / Peer channels', b'Matched: Out | 384 bytes / 120s', ids[1],
                        b'Pinned transform required; no raw notes', BACK)
        assert b'a' * 16 not in frame and b'b' * 16 not in frame
        ui.step(ESC, QUIT)
        ui.resize(46, 10)
        ui.step(b'o', b'BAY / Peer channels', BACK)
        ui.step(ESC + b'[F', b'Matched: Out', BACK)
        ui.step(ESC, QUIT)
    finally:
        ui.abort()
    plain_ui = Console(bay, base, env, '--plain', '--id', ids[1])
    try:
        plain_ui.step(None, b'| q > ')
        frame = plain_ui.step(b'channels' + ENTER, b'Matched: In | 384 bytes / 120s', ids[0],
                              b'Pinned transform required; no raw notes', b'| q > ')
        assert ESC not in frame and b'a' * 16 not in frame and b'b' * 16 not in frame
        plain_ui.send(b'q' + ENTER)
        assert plain_ui.process.wait(3) == 0
    finally:
        plain_ui.abort()
    assert not (root / 'peers').exists()


def peer_queue(bay, base, env, run):
    root = Path(env['BAY_HOME'])
    a, b = [run('enroll', name, '--empty', '--yes') for name in ('send', 'receive')]
    for actor, peer, direction in [(a, b, 'out'), (b, a, 'in')]:
        path = root / 'workspaces' / actor.decode() / 'bay.toml'
        with path.open('a') as out:
            out.write(f'''
[peers]
direction = "{direction}"
[[peers.channels]]
peer = "{peer.decode()}"
direction = "{direction}"
channel = "build"
type = "note.v1"
review = "each"
max_bytes = 512
ttl_seconds = 120
''')
        args = ['config', 'refresh', '--id', actor]
        run(*args, '--confirm', run(*args, '-n').split(b'Review ID: ')[1].split()[0])
    secret = b'private-note-not-for-display'
    offer = json.loads(subprocess.run([bay, 'peer', '--id', a, 'note', b, 'build'], input=secret,
                                      env=env, cwd=base, check=True, capture_output=True, timeout=5).stdout)
    token = offer['exchange_id'].encode()

    def journal():
        return {f: f.read_bytes() for f in (root / 'peers').rglob('*') if f.is_file()}

    def confirm(ui, key=b'O'):
        frame = ui.step(key, b'BAY / Peer check', b'Y confirm peer check')
        disclosure = b' '.join(frame.split())
        assert b'including with other peers' in disclosure
        assert b'erase saved device status answers and receipts' in disclosure
        assert secret not in frame and token not in frame

    def snapshot(actor, *tokens):
        ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', actor)
        try:
            ui.step(None, QUIT)
            ui.resize(90, 20)
            confirm(ui)
            frame = ui.step(b'Y', b'BAY / Peer queue', BACK, *tokens)
            assert secret not in frame and offer['plan_id'].encode() not in frame
            return frame
        finally:
            ui.abort()

    ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', a)
    try:
        ui.step(None, QUIT)
        ui.resize(60, 12)
        before = journal()
        assert before
        ui.palette(b':peer queue', b'Can retire offers')
        confirm(ui, ENTER)
        ui.step(ESC, b'Cancelled')
        for cancel in (b'y', ESC + b'[200~Y' + ESC + b'[201~', ESC + b'[OY' + ESC + b'[I'):
            confirm(ui)
            ui.step(cancel, b'Cancelled')
        assert journal() == before
    finally:
        ui.abort()
    assert token not in snapshot(b, b'Visible decisions: 0')
    lock = os.open(root / 'workspaces' / b.decode(), os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        assert token not in snapshot(a, b'Incomplete', b'Unavailable: ' + b)
    finally:
        os.close(lock)
    snapshot(a, b'To ' + b, token, b'release -n', b'Expires:')
    run('peer', '--id', a, 'release', b, token, '--confirm', offer['plan_id'])
    snapshot(b, b'From ' + a, token, b'receive -n')
    assert token not in snapshot(a, b'Visible decisions: 0')
    assert json.loads(run('peer', '--id', b, 'pending'))['pending'][0]['exchange_id'] == offer['exchange_id']

    # A status receipt with an independent synthetic device must survive
    # cancellation but not confirmed observation of a revoked local endpoint.
    other = dict(env, BAY_HOME=str(base / 'remote'))
    def device(environment, *args, packet=b'', refused=False):
        result = subprocess.run([bay, *args], input=packet, env=environment, cwd=base,
                                capture_output=True, timeout=8)
        assert (result.returncode != 0) == refused and result.returncode >= 0, result.stderr
        return result.stdout.strip()

    device(other, 'init')
    c = device(other, 'enroll', 'remote', '--empty', '--yes')
    for local, me, remote, peer, direction in [(other, c, env, b, 'out'), (env, b, other, c, 'in')]:
        public = json.loads(device(remote, 'peer', 'identity', '--id', peer))
        settings = Path(local['BAY_HOME']) / 'workspaces' / me.decode() / 'bay.toml'
        with settings.open('a') as out:
            if me == c:
                out.write('\n[peers]\ndirection="out"\n')
            out.write(f'''
[[peers.channels]]
peer = "{peer.decode()}"
peer_key = "{public['peer_key']}"
channel = "work"
direction = "{direction}"
type = "status.v1"
review = "automatic"
max_bytes = 1024
ttl_seconds = 120
''')
        args = ['config', 'refresh', '--id', me]
        plan = device(local, *args, '-n').split(b'Review ID: ')[1].split()[0]
        device(local, *args, '--confirm', plan)
    request = device(env, 'peer', 'request', c, 'work', '--id', b)
    answer = device(other, 'peer', 'answer', b, 'work', '--id', c, packet=request)
    accepted = device(env, 'peer', 'accept', c, 'work', '--id', b, packet=answer)
    lookup = ('peer', 'receipt', c, 'work', '--id', b)
    original = settings.read_bytes()
    for approved in (False, True):
        settings.write_bytes(original + b'\n# changed approval\n')
        try:
            if approved:
                snapshot(a, b'Unavailable: ' + b)
            else:
                ui = Console(bay, base, env, '--id', a)
                try:
                    ui.step(None, QUIT)
                    confirm(ui)
                    ui.step(ESC, b'Cancelled')
                finally:
                    ui.abort()
        finally:
            settings.write_bytes(original)
        receipt = device(env, *lookup, packet=answer, refused=approved)
        if not approved:
            assert receipt == accepted


def group_review(bay, base, env, run, ids):
    def create(name, *members):
        args = ('group', 'create', name, *members)
        plan = json.loads(run(*args, '-n'))
        return json.loads(run(*args, '--confirm', plan['plan_id']))['id'].encode()

    ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', ids[0])
    try:
        ui.step(None, QUIT)
        ui.step(b'G', b'No local group memberships', BACK)
        ui.step(ESC, QUIT)
        shared = create('paired-team', *ids[:2])
        other = create('other-team', ids[1])
        ui.palette(b':groups', b'List local selections')
        frame = ui.step(ENTER, b'Group memberships', shared, b'paired-team', b'revision 1', BACK)
        assert other not in frame and ids[1] not in frame
        ui.step(ESC, QUIT)
    finally:
        ui.abort()
    ui = Console(bay, base, env, '--plain', '--id', ids[1])
    try:
        ui.step(None, b'| q > ')
        frame = ui.step(b'groups' + ENTER, shared, other, b'not verified backups', b'| q > ')
        assert ids[0] not in frame
    finally:
        ui.abort()


def trial_review(bay, base, env, run):
    def approve(*args):
        draft = json.loads(run('trial', *args, '-n'))
        return run('trial', *args, '--confirm', draft['plan_id'])

    children = []
    private = 'trial-private-input'
    for name in ('attempts-west', 'attempts-east'):
        folder = base / name
        folder.mkdir()
        (folder / private).write_text('trial-secret-data')
        parent = run('enroll', name, '--from', folder, '--quiesced', '--yes')
        attempt = approve('create', '--id', parent, '--from', 'origin', '--path', private)
        children.append((parent, attempt))
    (parent, child), (_, other) = children
    promoted = approve('promote', child, '--name', 'trial-promoted')
    before = run('trial', 'inspect', child)
    for flags in ([], ['--plain']):
        ui = Console(bay, base, dict(env, NO_COLOR='1'), *flags, '--id', parent)
        try:
            end = b'| q > ' if flags else QUIT
            ui.step(None, end, parent)
            if flags:
                frame = ui.step(b'trials' + ENTER, end, child, promoted, b'Base: origin')
            else:
                ui.resize(100, 22)
                ui.palette(b':trials', b'Inspect retained attempts')
                frame = ui.step(ENTER, b'BAY / Trials', parent, child, promoted, BACK)
                ui.step(ESC, QUIT)
                ui.step(b't', b'BAY / Trials', child, b'Base: origin', BACK)
                ui.step(ESC, QUIT)
            assert other not in frame and private.encode() not in frame and b'trial-secret-data' not in frame
        finally:
            ui.abort()
    assert run('trial', 'inspect', child) == before
    for _, attempt in children:
        approve('discard', attempt)


def profile_settings(bay, base, env, run):
    folder = base / 'curated-settings'
    folder.mkdir()
    src = folder / 'host-not-for-console'
    src.write_text('old private rules')
    channel = ('--channel', 'daily')
    published = run('profile', 'diff-tree', *channel, '--mode', 'managed', folder).split()[-1]
    run('profile', 'publish', *channel, '--approve-scope', published)
    track = ('profile', 'track-tree', *channel, '--file', src.name, folder)
    run(*track, '--confirm', run(*track, '-n').split()[-1])
    follower = run('enroll', 'follows', '--empty', '--profile', '@daily', '--yes')
    fixed = run('enroll', 'fixed', '--empty', '--profile', published, '--yes')
    src.write_text('new private rules')

    def inspect(ident, *expect, plain=False):
        flags = ['--plain'] if plain else []
        ui = Console(bay, base, dict(env, NO_COLOR='1'), *flags, '--id', ident)
        try:
            if plain:
                ui.step(None, b'| q > ')
                frame = ui.step(b'settings\r', b'| q > ', *expect)
            else:
                ui.step(None, QUIT)
                ui.resize(98, 23)
                frame = ui.step(b'i', b'BAY / Settings', BACK, *expect)
            assert src.name.encode() not in frame and b'private rules' not in frame
            return frame
        finally:
            ui.abort()

    for plain in (True, False):
        inspect(follower, b'Approved profiles', b'following', published, b'@daily source changed', plain=plain)
        assert b'Host check' not in inspect(fixed, b'pinned', published, plain=plain)
    update = ('profile', 'update', *channel)
    run(*update, '--confirm', run(*update, '-n').split()[-1])
    new = run('profile', 'resolve', '@daily')
    for plain in [True, False]:
        frame = inspect(follower, b'Pending changes', b'Approved profiles', b'Proposed profiles',
                        published, new, plain=plain)
        assert frame.index(published) < frame.index(new)
        assert new not in inspect(fixed, b'pinned', published, plain=plain)
    lock = Path(env['BAY_HOME']) / 'workspaces' / follower.decode() / 'bay.lock'
    original = lock.read_bytes()
    try:
        for replacement in [b'daily@/private/path-canary', b'other@' + published]:
            lock.write_bytes(original.replace(b'daily@' + published, replacement, 1))
            for plain in (True, False):
                frame = inspect(follower, b'Revision unavailable', plain=plain)
                assert b'path-canary' not in frame and b'@other' not in frame
    finally:
        lock.write_bytes(original)
    assert (Path(env['BAY_HOME']) / 'workspaces' / follower.decode() / 'home' / src.name).read_text() == 'old private rules'


def exercise(bay, base):
    state = base / 'state'
    env = dict(HOME=str(base), BAY_HOME=str(state), PATH='/usr/bin:/bin', TERM='xterm-256color')

    def run(*args):
        return subprocess.run([bay, *args], cwd=base, env=env, check=True, timeout=12,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout.strip()

    run('init')
    ui = Console(bay, base, env, '--plain')
    try:
        screen = ui.step(None, b'No workspaces yet', b'| q > ')
        assert b'No matching' not in screen and ESC not in screen
        ui.send(b'q\r')
        assert ui.process.wait(timeout=3) == 0
    finally:
        ui.abort()
    ids = [run('enroll', name, '--empty', '--network', 'off', '--yes')
           for name in ('atlas', 'atlas-other')]
    target = ids[1]
    saved_path = state / 'workspaces' / target.decode() / 'project/saved-path'
    saved_path.write_text('saved-body\x1b[31m\nnext\u202e')
    run('checkpoint', '--id', target, '--label', 'Pinned + encrypted session')
    saved_path.unlink()
    before = [run('checkpoint', 'list', '--id', ident) for ident in ids]
    plain(bay, base, env, ids, run)
    run('rename', 'z-shell', '--id', target)
    ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', ids[0])
    try:
        ui.step(None, b'ID: ' + ids[0], QUIT)
        frame = ui.step(b'/SHELL\r', b'Entry: [shell]', b'ID: ' + ids[0], QUIT)
        assert frame.index(b'z-shell') < frame.index(b'atlas'), frame
        ui.step(b'k', b'Name: [shell]', b'ID: ' + target, QUIT)
        ui.step(b'R', b'Name: [shell]', b'ID: ' + target, QUIT)
        ui.step(b'/atlas', b'Name: [atlas]', b'Esc cancel')
        ui.step(ESC, b'Name: [shell]', b'ID: ' + target, QUIT)
        ui.step(b'j', b'Entry: [shell]', b'ID: ' + ids[0], QUIT)
        ui.step(b'k', b'ID: ' + target, QUIT)
        ui.step(b'/' + target[:8] + ENTER, b'ID: [' + target[:8] + b']', b'ID: ' + target, QUIT)
    except BaseException:
        ui.abort()
        raise
    ui.close()
    run('rename', 'atlas-other', '--id', target)
    # The selected name contains the complete UUID of a different Draft.
    # Filtering by UUID must remove the decoy, not just prefer another row.
    run('rename', 'archive-' + target.decode(), '--id', ids[0])
    ui = Console(bay, base, dict(env, NO_COLOR='1'), '--id', ids[0])
    try:
        ui.step(None, b'ID: ' + ids[0], QUIT)
        ui.step(b'/' + target.upper() + ENTER, b'1/2  /', b'ID: ' + target, QUIT)
        ui.step(b'R', b'1/2  /', b'ID: ' + target, QUIT)
        ui.step(b'p', b'BAY / Next open', target, BACK)
        ui.step(ESC, b'ID: ' + target, QUIT)
        missing = b'00000000-0000-4000-8000-000000000000'
        run('rename', 'archive-' + missing.decode(), '--id', ids[0])
        ui.step(b'R', b'ID: ' + target, QUIT)
        ui.step(b'/' + missing + ENTER, b'No matches', QUIT)
        ui.step(ESC, b'2/2', QUIT)
        ui.step(b'/' + target.replace(b'-', b'') + ENTER, b'No matches', QUIT)
    except BaseException:
        ui.abort()
        raise
    ui.close()
    run('rename', 'atlas', '--id', ids[0])
    ui = Console(bay, base, dict(env, NO_COLOR='1'))
    try:
        ui.step(None, b'2/2', QUIT)
        ui.step(b'/other\r', b'1/2  /other', target, QUIT)
        review_times(ui, target)
        pointer(ui, target)
        history_pointer(ui, target)
        cancellation(ui, target)
        compact(ui, target)
    except BaseException:
        ui.abort()
        raise
    ui.close()

    ui = Console(bay, base, dict(env, NO_COLOR=''))
    try:
        ui.step(None, b'2/2', QUIT)
        ui.step(b'/other\r', target, QUIT)
        frame = ui.step(b':checkpoint', b':checkpoint_', b'Review saving files', BACK)
        assert SGR.search(frame)
        # A changed row cannot silently redirect review to a neighboring Bay.
        run('rename', 'atlas-renamed', '--id', target)
        ui.step(ENTER, b'Workspace changed', QUIT)
        assert b'Confirm checkpoint?' not in ui.captured
        ui.step(b'R', b'No matches', QUIT)
    except BaseException:
        ui.abort()
        raise
    ui.close()
    for ident, suffix in zip(ids, ('west', 'east')):
        run('rename', 'x' * 60 + suffix, '--id', ident)
    ui = Console(bay, base, dict(env, NO_COLOR='1'))
    try:
        ui.step(None, QUIT)
        ui.resize(60, 12)
        for ident, suffix in zip(ids, (b'west', b'east')):
            ui.step(b'/' + suffix + ENTER, QUIT, suffix)
            ui.palette(b':', suffix, ident[:8])
            ui.step(ESC, QUIT)
            ui.step(ESC, QUIT, b'2/2')
    except BaseException:
        ui.abort()
        raise
    ui.close()
    assert [run('checkpoint', 'list', '--id', ident) for ident in ids] == before
    assert all(not (state / 'workspaces' / ident.decode() / 'control.sock').exists() for ident in ids)
    channel_review(bay, base, env, run, ids)
    group_review(bay, base, env, run, ids)
    history_budget(bay, base, env, run)
    history_reset(bay, base, env, run)
    mixed_history(bay, base, env, run)
    narrow_recovery(bay, base, env, run)
    narrow_exchange(bay, base, env, run)
    history_pages(bay, base, env, run)
    protection_change(bay, base, env, run)
    trial_review(bay, base, env, run)
    profile_settings(bay, base, env, run)
    peer_queue(bay, base, env, run)
    print('Palette: keyboard, pointer, cancellation, resize, compact, stale row and read-only mixed History passed')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bay', type=Path, default=Path(__file__).resolve().parents[1] / 'target/debug/bay')
    args = parser.parse_args()
    if not __debug__ or os.getuid() == 0:
        parser.error('run unprivileged without -O')
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir='/tmp', prefix='bay-palette-') as tmp:
        exercise(args.bay.resolve(strict=True), Path(tmp))
