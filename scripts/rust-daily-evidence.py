#!/usr/bin/env -S python3 -IB
"""Compare a private daily attempt to separately reviewed, pre-run inputs. Never launch controls."""
import argparse
import json
import os
from pathlib import Path
import runpy
import sys


attempt = runpy.run_path(str(Path(__file__).resolve().with_name('rust-daily-attempt.py')))
card = attempt['CARD']
PROTOCOL = 'bay-daily-pins-1'
INPUTS = attempt['INPUTS']
GUARD = attempt['GUARD']


def prepare(args):
    # The two edit/delegation scenarios include every fixture used by the other controls.
    limits = card['limits']()
    if any(limits[k] != v for k, v in GUARD.items()):
        raise ValueError('unexpected resource guard')
    options = argparse.Namespace(bay=args.kit / 'bay', omp=args.omp, qwen3=args.qwen3,
                                 withdrawal_only=False, tracked_edit_only=True, delegation_only=False)
    pins = dict(protocol=PROTOCOL, coordinator=card['sha'](Path(attempt['__file__'])),
                archive=card['sha'](args.archive), shell=card['sha'](args.kit / 'shell.tar'),
                inputs=card['inputs'](options, args.fixtures), limits=limits)
    attempt['validate'](pins)
    data = attempt['encode'](pins)
    fd = os.open(args.out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o400)
    with os.fdopen(fd, 'wb') as fp:
        fp.write(data)
        fp.flush()
        os.fsync(fp.fileno())
    return dict(pins_sha256=attempt['digest'](data), status='review-required')


def check(args):
    pins = attempt['approved'](args.pins, args.pins_sha256)
    if (card['sha'](args.kit / 'bay') != pins['inputs']['bay'] or card['sha'](args.kit / 'shell.tar') != pins['shell']
            or card['sha'](args.archive) != pins['archive']):
        raise ValueError('candidate changed')
    ledger = attempt['read'](args.ledger, attempt['MAX'])
    report = attempt['inspect'](ledger, pins['inputs']['bay'], args.attempt)
    lines = ledger.splitlines()
    if (json.loads(lines[0])['runner'] != pins['inputs']['runner']
            or report['pins_sha256'] != args.pins_sha256):
        raise ValueError('unexpected attempt runner or approval')
    seen = set()
    # inspect() has validated structure, unique fields, order, and the exact
    # expected input subset for each scenario. Compare the same immutable bytes.
    for line in lines[2::2]:
        receipt = json.loads(line).get('receipt')
        if receipt is None:
            continue
        start = json.loads(receipt.splitlines()[0])
        if start['limits'] != pins['limits'] or any(pins['inputs'][k] != v for k, v in start['inputs'].items()):
            raise ValueError('attempt differs from approved inputs')
        seen.update(start['inputs'])
    complete = report['status'] == 'evaluation-only'
    if complete and seen != INPUTS:
        raise ValueError('not all fixtures observed')
    scores = report['model_correct']
    quality = 'not_observed' if not scores else ('correct' if all(scores.values()) else 'incorrect')
    return dict(status=report['status'], attempt=args.attempt, ledger_sha256=attempt['digest'](ledger),
                pins_sha256=args.pins_sha256, blocked_before=report['blocked_before'],
                controls=report['passed'], model_correct=report['model_correct'],
                quality_status=quality, inputs_complete=complete, release_approved=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='verb', required=True)
    prepare_cmd = commands.add_parser('prepare')
    for name in ('archive', 'kit', 'omp', 'qwen3', 'fixtures', 'out'):
        prepare_cmd.add_argument('--' + name, required=True, type=Path)
    check_cmd = commands.add_parser('check')
    check_cmd.add_argument('ledger', type=Path)
    check_cmd.add_argument('--archive', type=Path, required=True)
    check_cmd.add_argument('--kit', type=Path, required=True)
    check_cmd.add_argument('--pins', type=Path, required=True)
    check_cmd.add_argument('--pins-sha256', required=True)
    check_cmd.add_argument('--attempt', required=True)
    args = parser.parse_args()
    if not __debug__ or not os.getuid():
        parser.error('run unprivileged without -O')
    try:
        result = prepare(args) if args.verb == 'prepare' else check(args)
    except (ValueError, OSError, RecursionError):
        parser.error('invalid or mismatched evidence, inputs or guard; preserve the originals')
    print(json.dumps(result, sort_keys=True))
    return int(result['status'] == 'blocked')


if __name__ == '__main__':
    sys.exit(main())
