#!/usr/bin/env -S python3 -IB
"""One fresh, ordered daily attempt. No resume, receipt import, or model retries."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import stat
import subprocess
import sys
import tempfile


HERE = Path(__file__).resolve()
CARD = runpy.run_path(str(HERE.with_name('rust_daily_card.py')))
CONTROLS = CARD['CONTROLS']
PROTOCOL = 'bay-daily-attempt-1'
MAX = 256 << 10
INPUTS = {'bay', 'omp', 'runner', 'git', 'bwrap', 'herdr', 'model', 'server', 'libraries', 'cc', 'make'}
GUARD = {'memory.max': str(10 << 30), 'memory.swap.max': '0', 'pids.max': '2048'}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def valid(value):
    return isinstance(value, str) and re.fullmatch('[0-9a-f]{64}', value) is not None


def encode(value):
    return (json.dumps(value, allow_nan=False, sort_keys=True, separators=(',', ':')) + '\n').encode()


def read(path, limit):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, 'rb') as fp:
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or info.st_nlink != 1 or info.st_mode & 0o077 or info.st_size > limit):
            raise ValueError('unsafe or oversized daily evidence')
        data = fp.read(limit + 1)
        if len(data) != info.st_size or not data.endswith(b'\n'):
            raise ValueError('incomplete daily evidence')
        return data


class Receipt:
    """Let the frozen v2 validator read the exact bytes embedded in this attempt."""
    def __init__(self, data):
        self.data = data

    def open(self, mode):
        if mode != 'rb':
            raise ValueError('read-only receipt')
        return io.BytesIO(self.data)


def validate(pins):
    if (not isinstance(pins, dict) or pins.keys() != {'protocol', 'coordinator', 'archive', 'shell', 'inputs', 'limits'}
            or pins['protocol'] != 'bay-daily-pins-1' or pins['coordinator'] != CARD['sha'](HERE)
            or not all(valid(pins[k]) for k in ('archive', 'shell'))
            or not isinstance(pins['inputs'], dict) or pins['inputs'].keys() != INPUTS
            or not all(valid(v) for v in pins['inputs'].values())):
        raise ValueError('invalid candidate or fixture pins')
    limits = pins['limits']
    if (not isinstance(limits, dict) or limits.keys() != {*CARD['LIMITS'], 'affinity', 'kernel', 'architecture', 'python'}
            or not all(isinstance(v, str) and v for v in limits.values())
            or any(limits[k] != v for k, v in GUARD.items())):
        raise ValueError('unexpected resource guard')


def approved(path, expected):
    data = read(path, 16384)
    if digest(data) != expected:
        raise ValueError('unexpected pin file')
    pins = json.loads(data, object_pairs_hook=CARD['unique'])
    validate(pins)
    return pins


def header(host, runner, scripted, pins_sha256):
    if not all(map(valid, (host, runner, pins_sha256))):
        raise ValueError('expected host, runner and approved manifest SHA-256')
    return dict(protocol=PROTOCOL, attempt=secrets.token_hex(32), host=host, runner=runner,
                coordinator=CARD['sha'](HERE), controls=list(CONTROLS), scripted=scripted,
                pins_sha256=pins_sha256)


def preflight(args, fixtures):
    pins = approved(args.pins, args.pins_sha256)
    if (args.bay.name != 'bay' or pins['inputs']['bay'] != args.sha256
            or pins['inputs']['runner'] != args.runner or not fixtures.is_absolute()):
        raise ValueError('unexpected candidate or fixture directory')
    # Rehash all fixtures even before withdrawal. A scripted-only rehearsal
    # never needs to open the model, its server or the server libraries.
    shell = args.bay.with_name('shell.tar')
    files = [args.archive, shell, args.bay, args.omp, fixtures / 'bin/herdr',
             *(CARD['ROOT'] / source for source in CARD['SOURCES'])]
    if args.qwen3:
        files.extend((args.qwen3, fixtures / 'llama/llama-server'))
    if not all(path.is_file() for path in files):
        raise ValueError('missing or invalid fixture')
    options = argparse.Namespace(bay=args.bay, omp=args.omp, qwen3=args.qwen3,
                                 withdrawal_only=False, tracked_edit_only=True, delegation_only=False)
    observed = CARD['inputs'](options, fixtures)
    expected = pins['inputs'].copy()
    if args.scripted_only:
        for field in ('model', 'server', 'libraries'):
            del expected[field]
    if (observed != expected or CARD['sha'](shell) != pins['shell']
            or CARD['sha'](args.archive) != pins['archive']):
        raise ValueError('candidate or fixtures changed')
    return pins


def event(head, index, previous, **fields):
    return dict(attempt=head['attempt'], control=CONTROLS[index], previous=previous, **fields)


def inspect(data, host, attempt):
    if not data.endswith(b'\n') or len(data) > MAX:
        raise ValueError('truncated or oversized attempt')
    lines = data.splitlines(keepends=True)
    records = [json.loads(line, object_pairs_hook=CARD['unique']) for line in lines]
    head = records[0]
    if (not isinstance(head, dict) or head.keys() != {'protocol', 'attempt', 'host', 'runner', 'coordinator', 'controls', 'scripted', 'pins_sha256'}
            or not valid(head['pins_sha256'])
            or head['protocol'] != PROTOCOL or head['controls'] != list(CONTROLS)
            or type(head['scripted']) is not bool or head['coordinator'] != CARD['sha'](HERE)
            or not valid(host) or head['host'] != host or not valid(attempt) or head['attempt'] != attempt
            or not valid(head['runner'])):
        raise ValueError('wrong attempt, host, coordinator or protocol')
    receipts = []
    active = None
    stopped = False
    launcher = {}
    blocked_before = None
    count = len(CARD['SCRIPTED']) if head['scripted'] else len(CONTROLS)
    for pos, row in enumerate(records[1:], 1):
        index = len(receipts)
        if stopped or index >= count or not isinstance(row, dict):
            raise ValueError('unexpected control after stop or completion')
        link = event(head, index, digest(lines[pos - 1]))
        if active is None:
            if row == dict(link, state='inputs-blocked'):
                stopped = True
                blocked_before = CONTROLS[index]
                continue
            if row != dict(link, state='started'):
                raise ValueError('mixed, duplicate or out-of-order control')
            active = CONTROLS[index]
            continue
        if row.get('state') == 'approval-mismatch':
            raise ValueError('receipt differs from approved inputs or limits')
        if (type(row.get('exit')) is int
                and row == dict(link, state='interrupted', exit=row['exit'])):
            launcher[active] = row['exit']
            stopped = True
            continue
        if (row.keys() != link.keys() | {'exit', 'receipt'} or type(row['exit']) is not int
                or any(row[k] != v for k, v in link.items()) or not isinstance(row['receipt'], str)):
            raise ValueError('mixed or malformed control result')
        raw = row['receipt'].encode()
        parts = raw.splitlines()
        if len(parts) != 2:
            raise ValueError('truncated control result')
        start, end = [json.loads(p, object_pairs_hook=CARD['unique']) for p in parts]
        if not isinstance(start, dict) or start.get('scenario') != active or not isinstance(end, dict):
            raise ValueError('receipt does not match its control')
        if row['exit'] != 0:
            launcher[active] = row['exit']
        receipts.append(Receipt(raw))
        active = None
        stopped = row['exit'] != 0 or end.get('result') != 'passed'
    report = CARD['aggregate'](receipts, host, status=True)
    if receipts and report['runner'] != head['runner']:
        raise ValueError('unexpected daily runner')
    report['launcher_exit'] = launcher
    for control in launcher:
        if control in report['passed']:
            report['passed'].remove(control)
            report['failed'][control] = dict(failure='launcher', exit=launcher[control])
            if control == 'daily-v3':
                report['model_correct'] = {}
    report.update(attempt=attempt, coordinator=head['coordinator'], interrupted=active,
                  pins_sha256=head['pins_sha256'], blocked_before=blocked_before,
                  scripted=head['scripted'], stopped=stopped)
    if stopped or active or head['scripted']:
        report['status'] = 'blocked'
    return report


def result(head, index, previous, code, path, pins):
    try:
        raw = read(path, 16384)
        start = json.loads(raw.splitlines()[0], object_pairs_hook=CARD['unique'])
        if (not isinstance(start, dict) or not isinstance(start.get('inputs'), dict)
                or not valid(start['inputs'].get('bay'))):
            raise ValueError('invalid receipt header')
        CARD['aggregate']([Receipt(raw)], start['inputs']['bay'], status=True)
    except (OSError, ValueError, RecursionError):
        return event(head, index, previous, exit=code, state='interrupted')
    if (start['scenario'] != CONTROLS[index] or start['limits'] != pins['limits']
            or any(pins['inputs'][key] != value for key, value in start['inputs'].items())):
        return event(head, index, previous, exit=code, state='approval-mismatch', receipt=raw.decode('utf-8'))
    return event(head, index, previous, exit=code, receipt=raw.decode('utf-8'))


def admission(head, index, previous, args, fixtures):
    try:
        pins = preflight(args, fixtures)
    except (OSError, ValueError, RecursionError):
        return event(head, index, previous, state='inputs-blocked'), None
    return event(head, index, previous, state='started'), pins


def launch(args):
    if not __debug__ or not os.getuid():
        raise ValueError('run unprivileged without -O')
    head = header(args.sha256, args.runner, args.scripted_only, args.pins_sha256)
    fixtures = Path(os.environ.get('BAY_E2E_FIXTURES', ''))
    args.out.mkdir(mode=0o700)
    ledger = args.out / 'attempt.jsonl'
    fd = os.open(ledger, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_APPEND, 0o400)
    with os.fdopen(fd, 'wb') as fp:
        def append(row):
            data = encode(row)
            fp.write(data)
            fp.flush()
            os.fsync(fp.fileno())
            return digest(data)

        previous = append(head)
        for directory in (args.out, args.out.parent):
            handle = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(handle)
            finally:
                os.close(handle)
        print('Daily attempt:', head['attempt'], flush=True)
        for index, name in enumerate(CARD['SCRIPTED'] if args.scripted_only else CONTROLS):
            decision, pins = admission(head, index, previous, args, fixtures)
            previous = append(decision)
            if pins is None:
                return inspect(read(ledger, MAX), args.sha256, head['attempt'])
            # Only this invocation can create the raw receipt. A process cut
            # leaves a started record, never an invitation to fill that slot.
            tmp = Path(tempfile.mkdtemp(dir=args.out))
            path = tmp / 'control.jsonl'
            command = ['systemd-run', '--user', '--scope', '--quiet', '-p', 'Delegate=yes',
                       '-p', 'MemoryMax=10G', '-p', 'MemorySwapMax=0', '-p', 'TasksMax=2048',
                       sys.executable, '-IB', HERE.with_name('rust-daily.py'), '--bay', args.bay,
                       '--omp', args.omp, '--sha256', args.sha256, '--receipt', path, '--' + name]
            if name in CARD['MODEL']:
                command.extend(['--qwen3', args.qwen3])
            code = subprocess.run(command).returncode
            bound = result(head, index, previous, code, path, pins)
            previous = append(bound)
            if 'state' not in bound:
                path.unlink()
                tmp.rmdir()
            report = inspect(read(ledger, MAX), args.sha256, head['attempt'])
            if report['stopped']:
                break
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='verb', required=True)
    run = commands.add_parser('run')
    run.add_argument('--out', type=Path, required=True, help='new private attempt directory')
    run.add_argument('--bay', type=Path, required=True)
    run.add_argument('--omp', type=Path, required=True)
    run.add_argument('--runner', required=True)
    run.add_argument('--pins', type=Path, required=True)
    run.add_argument('--pins-sha256', required=True)
    run.add_argument('--archive', type=Path, required=True)
    mode = run.add_mutually_exclusive_group(required=True)
    mode.add_argument('--scripted-only', action='store_true', help='two controls, always incomplete')
    mode.add_argument('--qwen3', type=Path)
    status = commands.add_parser('status')
    status.add_argument('ledger', type=Path)
    status.add_argument('--attempt', required=True)
    for cmd in (run, status):
        cmd.add_argument('--sha256', required=True)
    args = parser.parse_args()
    try:
        if args.verb == 'run':
            report = launch(args)
        else:
            report = inspect(read(args.ledger, MAX), args.sha256, args.attempt)
        print(json.dumps(report, sort_keys=True))
        return int(report['status'] != 'evaluation-only')
    except (OSError, ValueError, RecursionError) as error:
        parser.error(f'cannot validate daily attempt ({type(error).__name__}); keep evidence, do not resume')


if __name__ == '__main__':
    sys.exit(main())
