"""Local control evidence must not survive a failed cleanup or mixed inputs."""
import argparse
import contextlib
import io
import json
import os
from pathlib import Path
import runpy
import shutil
import socket
import subprocess
import sys
import threading
import tempfile
import unittest
import traceback


card = runpy.run_path(str(Path(__file__).resolve().parents[2] / 'scripts/rust_daily_card.py'))


daily = runpy.run_path(str(Path(__file__).resolve().parents[2] / 'scripts/rust-daily.py'))
attempt = runpy.run_path(str(Path(__file__).resolve().parents[2] / 'scripts/rust-daily-attempt.py'))


class DailyCard(unittest.TestCase):
    def setUp(self):
        storage = tempfile.TemporaryDirectory()
        self.addCleanup(storage.cleanup)
        self.base = Path(storage.name)
        self.host = self.base / 'bay'
        self.host.write_text('bay')
        self.digest = card['sha'](self.host)

    def record(self, name):
        def observe():
            inputs = dict(bay=card['sha'](self.host), omp='1' * 64, runner='2' * 64,
                          git='3' * 64, bwrap='4' * 64)
            if name != 'withdrawal-only':
                inputs['herdr'] = '5' * 64
            if name in card['MODEL']:
                inputs.update(model='6' * 64, server='7' * 64, libraries='8' * 64)
            if name in ('delegation-only', 'tracked-edit-only'):
                inputs.update(cc='9' * 64, make='a' * 64)
            return inputs, {'memory.max': '5368709120', 'memory.swap.max': '0', 'pids.max': '512',
                            'cpu.max': '400000 100000', 'affinity': '0,2,4,6',
                            'kernel': 'linux', 'architecture': 'x86_64', 'python': '3.13.0'}

        self.receipt = self.base / (name + '.jsonl')
        return card['record'](self.receipt, self.digest, name, observe)

    def test_failed_graceful_stop_reaps_both_helpers(self):
        lab = object.__new__(daily['DailyLab'])
        lab.stopping = threading.Event()
        lab.guard_error = lab.guard = lab.desktop = None
        lab.stores = {name: self.base / name for name in ('s', 'd')}
        lab.sock = self.base / 'test.sock'
        lab.herd = [self.base / 'missing']
        lab.env = {}
        lab.registry = 's'
        lab.root = self.base
        lab.model_lock = lock = self.host.open('rb')
        lab.log = io.StringIO()
        lab.lock = threading.Lock()
        lab.start = 0
        with socket.socket(socket.AF_UNIX) as sock, subprocess.Popen(['/bin/sleep', '8']) as one, \
                subprocess.Popen(['/bin/sleep', '8']) as two:
            sock.bind(str(lab.sock))
            lab.herdr, lab.model = one, two
            with self.assertRaisesRegex(RuntimeError, 'Herdr shutdown'):
                lab.close()
            self.assertIsNotNone(one.returncode)
            self.assertIsNotNone(two.returncode)
            self.assertTrue(lock.closed)

    def test_inflight_guard_rejection_survives_clean_teardown(self):
        lab = object.__new__(daily['Lab'])
        lab.stopping = threading.Event()
        lab.stores = {name: self.base / name for name in ('s', 'd')}
        lab.guard_failure = lab.guard_error = None
        lab.herdr = lab.model = lab.desktop = lab.model_lock = None
        lab.log = io.StringIO()
        lab.lock = threading.Lock()
        lab.start = 0
        entered = threading.Event()

        def late_sample():
            entered.set()
            if not lab.stopping.wait(2):
                raise TimeoutError()
            return dict(available_mib=8000, disk_free_mib=8000, memory_full_avg10=1.5)

        def monitor():
            with contextlib.suppress(RuntimeError):
                lab.admit()

        lab.resources = late_sample
        lab.guard = threading.Thread(target=monitor)
        lab.guard.start()
        self.assertTrue(entered.wait(2))
        lab.close()
        self.assertFalse(lab.guard.is_alive())
        self.assertEqual(lab.guard_failure[0], 'watchdog')
        with self.assertRaisesRegex(RuntimeError, 'pressure gate'):
            lab.verify_guard()
        self.assertIn('"errors": []', lab.log.getvalue())

    def test_oom_after_last_monitor_tick_invalidates_receipt(self):
        lab = object.__new__(daily['DailyLab'])
        lab.guard_failure = None
        lab.resources = lambda: {'scope_oom_kills': 1}
        with self.assertRaisesRegex(RuntimeError, 'scope OOM'):
            lab.final_admission()
        self.assertIn('scope OOM', lab.guard_reason)
        self.assertEqual(lab.guard_failure, ('foreground', {'scope_oom_kills': 1}))
        lab.guard_failure = None
        lab.resources = lambda: {}
        with self.assertRaisesRegex(RuntimeError, 'final resource check unavailable'):
            lab.final_admission()
        self.assertEqual(lab.guard_failure, ('foreground', {}))

    def test_library_contents_and_names_pin_the_model_runtime(self):
        path = self.base / 'libmodel.so.1'
        path.write_bytes(b'one')
        one = card['libraries'](self.base)
        path.write_bytes(b'two')
        two = card['libraries'](self.base)
        path.rename(self.base / 'libmodel.so.2')
        self.assertEqual(len({one, two, card['libraries'](self.base)}), 3)

    def test_failure_is_private_and_cannot_be_replaced(self):
        with self.assertRaises(RuntimeError), self.record('withdrawal-only'):
            raise RuntimeError('private failure details')
        path = self.receipt
        self.assertEqual(path.stat().st_mode & 0o077, 0)
        contents = path.read_bytes()
        self.assertNotIn(b'private failure details', contents)
        self.assertEqual(json.loads(contents.splitlines()[1])['result'], 'failed')
        with self.assertRaises(FileExistsError), self.record('withdrawal-only'):
            self.fail('ran over an existing receipt')
        self.assertEqual(path.read_bytes(), contents)

    def test_guard_stop_keeps_only_numeric_readings_and_never_passes(self):
        for source, name, cleanup in [('foreground', 'tracked-edit-only', 'complete'),
                                      ('watchdog', 'session-continuation-only', 'unverified')]:
            lab = object.__new__(daily['Lab'])
            lab.resources = lambda: dict(memory_full_avg10=1.07, available_mib=13671, disk_free_mib=8096,
                                         scope_oom_kills=0, scope_memory_mib=1909, pane='private')
            lab.note = lambda *args, **kw: None
            lab.guard_failure = lab.guard = None
            def admit():
                with contextlib.suppress(RuntimeError):
                    lab.admit()
            if source == 'watchdog':
                lab.guard = threading.Thread(target=admit)
                lab.guard.start()
                lab.guard.join()
            else:
                admit()
            lab.refuse('foreground', {'scope_oom_kills': 1}, 'later OOM')
            with self.assertRaises(ValueError), self.record(name) as outcome:
                outcome.guard = lab.guard_failure
                outcome.guard_reason = lab.guard_reason
                message = outcome.admission_message()
                self.assertIn(source, message)
                self.assertIn('PSI avg10 must be below 1%', message)
                self.assertIn('Host: available_mib=13671', message)
                self.assertIn('Scope: scope_memory_mib=1909', message)
                self.assertNotIn('private', message)
                outcome.cleanup = cleanup
            data = self.receipt.read_bytes()
            self.assertNotIn(b'private', data)
            result = json.loads(data.splitlines()[1])
            self.assertEqual((result['failure'], result['source'], result['cleanup']),
                             ('admission', source, cleanup))
            self.assertEqual(result['measurements']['memory_full_avg10'], 1.07)
            self.assertEqual(result['measurements']['scope_oom_kills'], 0)
            with self.assertRaisesRegex(ValueError, 'not verified'):
                card['aggregate']([self.receipt], self.digest)

    def test_private_guard_and_cleanup_failure_keep_reconciliation_evidence(self):
        lab = object.__new__(daily['DailyLab'])
        lab.stopping = threading.Event()
        lab.guard_failure = lab.guard = None
        lab.owned = {}
        lab.log = io.StringIO()
        def fail():
            raise OSError('private measurement sentinel')
        lab.resources = lab.close = fail
        endpoint = threading.Event()
        endpoint.shutdown = endpoint.set
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            try:
                with self.record('withdrawal-only') as outcome, daily['daily_root'](outcome) as root:
                    self.addCleanup(shutil.rmtree, root)
                    try:
                        lab.admit()
                    finally:
                        daily['finish_daily'](lab, endpoint, outcome)
            except RuntimeError:
                traceback.print_exc()
        self.assertTrue(endpoint.is_set())
        self.assertTrue(Path(root).is_dir())
        self.assertIn('resource check unavailable', stderr.getvalue())
        self.assertIn('Shutdown unverified', stderr.getvalue())
        self.assertNotIn('private measurement sentinel', stderr.getvalue())
        result = json.loads(self.receipt.read_bytes().splitlines()[1])
        self.assertEqual((result['failure'], result['cleanup'], result['measurements']),
                         ('admission', 'unverified', {}))

    def test_resource_boundaries_and_private_measurement_error(self):
        lab = object.__new__(daily['Lab'])
        lab.note = lambda *args, **kw: None
        lab.cg = self.base
        lab.fleet = True
        lab.desktop = lab.guard = None
        sample = dict(available_mib=5120, disk_free_mib=4096, memory_full_avg10=0.99,
                      scope_memory_mib=5120-901, scope_oom_kills=0)
        limits = {'memory.max': str(5120 << 20), 'memory.swap.max': '0', 'pids.max': '4096'}
        for key, value in limits.items():
            (self.base / key).write_text(value)
        lab.resources = lambda: sample
        self.assertEqual(lab.admit(), sample)
        for key, value, expected in [
            ('scope_memory_mib', 5120-900, 'exceed 900'),
            ('scope_oom_kills', 1, 'OOM kill'),
            ('memory_full_avg10', 1.0, 'PSI'),
            ('available_mib', 5119, '5120 MiB'),
            ('disk_free_mib', 4095, '4096 MiB'),
            ('memory.max', str((19 << 30) + 1), 'MemoryMax'),
            ('memory.swap.max', '1', 'MemorySwapMax'),
            ('pids.max', '4097', 'TasksMax'),
            ('memory.max', None, 'unavailable'),
        ]:
            with self.subTest(key=key, value=value):
                lab.guard_failure = None
                if key in limits:
                    path = self.base / key
                    if value is None:
                        path.unlink()
                    else:
                        path.write_text(value)
                lab.resources = lambda: {**sample, key: value} if key in sample else sample
                with self.assertRaises((OSError, RuntimeError)):
                    lab.admit()
                self.assertIn(expected, lab.guard_reason)
                self.assertNotIn(str(self.base), lab.guard_reason)
                if key in limits:
                    path.write_text(limits[key])

    def test_only_retired_labs_are_removed_on_failure(self):
        for retired, name in [(False, 'delegation-only'), (True, 'withdrawal-only')]:
            with self.assertRaises(RuntimeError), self.record(name) as outcome, \
                    contextlib.redirect_stderr(io.StringIO()), daily['daily_root'](outcome) as root:
                witness = Path(root) / 'registry'
                witness.write_text('private')
                if retired:
                    outcome.cleanup = 'retired'
                else:
                    self.addCleanup(shutil.rmtree, root)
                raise RuntimeError('private')
            result = json.loads(self.receipt.read_bytes().splitlines()[1])
            self.assertEqual(result['failure'], 'scenario')
            self.assertEqual(result['cleanup'], 'complete' if retired else 'unverified')
            self.assertEqual(witness.exists(), not retired)
            self.assertNotIn(b'private', self.receipt.read_bytes())

    def test_changed_host_and_missing_scores_never_pass(self):
        with self.assertRaises(ValueError), self.record('daily-v3') as outcome:
            outcome.cleanup = 'complete'
            outcome.scores['parent'] = True
        with self.assertRaises(ValueError), self.record('journal-cut-only') as outcome:
            outcome.cleanup = 'complete'
            self.host.write_text('replaced')
        with self.assertRaises(ValueError), self.record('withdrawal-only'):
            self.fail('ran with mismatched candidate')
        self.assertFalse(self.receipt.exists())

    def test_blocked_summary_keeps_candidate_and_does_not_replay_bad_inputs(self):
        with self.record('withdrawal-only') as outcome:
            outcome.cleanup = 'complete'
        with self.assertRaises(ValueError), self.record('daily-v3') as outcome:
            outcome.cleanup = 'complete'
            outcome.guard = ('foreground', dict(memory_full_avg10=1.37, scope_oom_kills=0))
            outcome.scores['parent'] = True
        with self.assertRaises(RuntimeError), self.record('journal-cut-only'):
            raise RuntimeError('private')
        paths = sorted(self.base.glob('*.jsonl'))
        def inspect():
            return card['aggregate'](paths, self.digest, status=True)
        report = inspect()
        self.assertEqual(report['status'], 'blocked')
        self.assertEqual(report['passed'], ['withdrawal-only'])
        self.assertEqual(report['model_correct'], {})
        self.assertEqual(report['failed']['daily-v3']['measurements']['memory_full_avg10'], 1.37)
        self.assertEqual(report['failed']['journal-cut-only']['cleanup'], 'unverified')
        self.assertEqual(report['missing'], list(card['MODEL'][1:]))
        daily = self.base / 'daily-v3.jsonl'
        header, result = map(json.loads, daily.read_text().splitlines())
        for key, value in [('scope_pids', True), ('available_mib', 'private'), ('unknown', 1),
                           ('memory_full_avg10', float('nan'))]:
            fields = dict(result['measurements'], **{key: value})
            daily.write_text(json.dumps(header) + '\n' + json.dumps(dict(result, measurements=fields)) + '\n')
            with self.assertRaisesRegex(ValueError, 'invalid admission receipt'):
                inspect()
        header['inputs']['runner'] = 'd' * 64
        daily.write_text(json.dumps(header) + '\n' + json.dumps(result) + '\n')
        with self.assertRaisesRegex(ValueError, 'mixed'):
            inspect()

    def test_status_exit_codes_and_missing_receipt_privacy(self):
        cli = [sys.executable, '-IB', card['__file__'], '--status', '--sha256', self.digest]
        missing = subprocess.run([*cli, self.base / 'private-sentinel'], capture_output=True, timeout=4)
        self.assertEqual(missing.returncode, 2)
        self.assertNotIn(b'private-sentinel', missing.stderr)
        self.assertIn(b'cannot read receipt', missing.stderr)
        with self.record('withdrawal-only') as outcome:
            outcome.cleanup = 'complete'
        partial = subprocess.run([*cli, self.receipt], capture_output=True, timeout=4)
        self.assertEqual(partial.returncode, 1)
        self.assertEqual(json.loads(partial.stdout)['missing'], list(card['CONTROLS'][1:]))

    def bound_attempt(self, raw, *, failed=None, pins=None):
        header = attempt['header'](self.digest, '2' * 64, False, attempt['digest'](attempt['encode'](pins)))
        lines = [attempt['encode'](header)]
        for i, receipt in enumerate(raw):
            for fields in (dict(state='started'), dict(receipt=receipt, exit=int(failed == i))):
                event = attempt['event'](header, i, attempt['digest'](lines[-1]), **fields)
                lines.append(attempt['encode'](event))
        return header['attempt'], lines

    @unittest.skipUnless(Path('/usr/bin/bwrap').exists() and Path('/usr/bin/cc').exists()
                         and Path('/usr/bin/make').exists(), 'requires daily Linux fixture tools')
    def test_changed_inputs_seal_prior_results_before_the_next_start(self):
        args = argparse.Namespace(bay=self.host, sha256=self.digest, omp=self.base / 'omp',
                                  archive=self.base / 'archive', qwen3=self.base / 'model',
                                  scripted_only=False, pins=self.base / 'pins',
                                  withdrawal_only=False, tracked_edit_only=True, delegation_only=False)
        shell = self.base / 'shell.tar'
        herdr = self.base / 'bin/herdr'
        server = self.base / 'llama/llama-server'
        library = self.base / 'llama/one.so'
        files = [args.omp, shell, args.archive, args.qwen3, herdr, server, library]
        for path in files:
            path.parent.mkdir(exist_ok=True)
            path.write_bytes(path.name.encode())
        inputs = card['inputs'](args, self.base)
        args.runner = inputs['runner']
        with self.record('withdrawal-only') as outcome:
            outcome.cleanup = 'complete'
        start, end = self.receipt.read_text().splitlines()
        control = json.loads(start)
        control['limits'].update(attempt['GUARD'])
        control['inputs'] = {k: inputs[k] for k in control['inputs']}
        self.receipt.write_text(json.dumps(control) + '\n' + end + '\n')
        pins = dict(protocol='bay-daily-pins-1', coordinator=card['sha'](Path(attempt['__file__'])),
                    inputs=inputs, archive=card['sha'](args.archive), shell=card['sha'](shell),
                    limits=control['limits'])
        args.pins.write_bytes(attempt['encode'](pins))
        args.pins.chmod(0o600)
        args.pins_sha256 = card['sha'](args.pins)
        head = attempt['header'](self.digest, args.runner, False, args.pins_sha256)
        lines = [attempt['encode'](head)]

        def decide(i):
            return attempt['admission'](head, i, attempt['digest'](lines[-1]), args, self.base)

        first, approved = decide(0)
        lines.append(attempt['encode'](first))
        result = attempt['result'](head, 0, attempt['digest'](lines[-1]), 0, self.receipt, approved)
        lines.append(attempt['encode'](result))
        prior = b''.join(lines)
        for path in [*files, self.host, args.pins]:
            original = path.read_bytes()
            for change in ('replace', 'missing', 'unreadable'):
                if change == 'unreadable' and not os.getuid():
                    continue
                with self.subTest(path=path.name, change=change):
                    if change == 'missing':
                        path.unlink()
                    elif change == 'replace':
                        replacement = self.base / 'replacement'
                        replacement.write_bytes(b'unapproved')
                        replacement.chmod(0o600)
                        replacement.replace(path)
                    else:
                        path.chmod(0)
                    blocked, approval = decide(1)
                    self.assertIsNone(approval)
                    ledger = prior + attempt['encode'](blocked)
                    report = attempt['inspect'](ledger, self.digest, head['attempt'])
                    self.assertEqual(report['blocked_before'], 'journal-cut-only')
                    self.assertEqual(report['passed'], ['withdrawal-only'])
                    self.assertEqual(report['status'], 'blocked')
                    self.assertIsNone(report['interrupted'])
                    if path.exists():
                        path.chmod(0o600)
                    path.write_bytes(original)
                    path.chmod(0o600)
                    resumed = attempt['event'](head, 1, attempt['digest'](ledger.splitlines(True)[-1]),
                                               state='started')
                    with self.assertRaises(ValueError):
                        attempt['inspect'](ledger + attempt['encode'](resumed), self.digest, head['attempt'])
        self.assertEqual(decide(1)[0]['state'], 'started')

    def test_unapproved_completed_control_is_not_a_launcher_interruption(self):
        with self.record('withdrawal-only') as outcome:
            outcome.cleanup = 'complete'
        raw = self.receipt.read_text()
        receipt = json.loads(raw.splitlines()[0])
        for key, field in [('inputs', 'bay'), ('inputs', 'omp'), ('limits', 'affinity')]:
            with self.subTest(field=field):
                pins = json.loads(raw.splitlines()[0])
                pins[key][field] = 'e' * 64 if key == 'inputs' else '1'
                head = attempt['header'](pins['inputs']['bay'], receipt['inputs']['runner'], False,
                                         attempt['digest'](attempt['encode'](pins)))
                prefix = attempt['encode'](head)
                start = attempt['encode'](attempt['event'](head, 0, attempt['digest'](prefix), state='started'))
                row = attempt['result'](head, 0, attempt['digest'](start), 0, self.receipt, pins)
                self.assertEqual(row['receipt'], raw)
                with self.assertRaisesRegex(ValueError, 'differs from approved'):
                    attempt['inspect'](prefix + start + attempt['encode'](row), head['host'], head['attempt'])

    def test_evidence_check_rejects_consistently_wrong_fixtures_and_guard(self):
        evidence = Path(attempt['__file__']).with_name('rust-daily-evidence.py')
        shell = self.base / 'shell.tar'
        shell.write_bytes(b'shell')
        archive = self.base / 'archive'
        archive.write_bytes(b'archive')
        ledger, manifest = self.base / 'ledger', self.base / 'pins'
        raw = []
        for name in card['CONTROLS']:
            with self.record(name) as outcome:
                outcome.cleanup = 'complete'
                if name == 'daily-v3':
                    outcome.scores.update(parent=False, nested=True)
            start, end = self.receipt.read_text().splitlines()
            head = json.loads(start)
            head['limits'].update({'memory.max': str(10 << 30), 'pids.max': '2048'})
            if name == 'tracked-edit-only':
                pins = dict(protocol='bay-daily-pins-1', inputs=head['inputs'], limits=head['limits'],
                            shell=card['sha'](shell), archive=card['sha'](archive),
                            coordinator=card['sha'](Path(attempt['__file__'])))
            raw.append(json.dumps(head) + '\n' + end + '\n')
        ident, lines = self.bound_attempt(raw, pins=pins)
        ledger.write_bytes(b''.join(lines))
        ledger.chmod(0o600)

        def check(expected, status, digest=None):
            manifest.write_bytes(attempt['encode'](expected))
            manifest.chmod(0o600)
            result = subprocess.run([sys.executable, '-IB', evidence, 'check', ledger,
                                     '--attempt', ident, '--pins', manifest, '--kit', self.base,
                                     '--archive', archive, '--pins-sha256', digest or card['sha'](manifest)],
                                    capture_output=True, timeout=5)
            self.assertEqual(result.returncode, status, result.stderr)
            if status == 2:
                self.assertFalse(result.stdout)
                self.assertNotIn(str(self.base).encode(), result.stderr)
            else:
                report = json.loads(result.stdout)
                self.assertFalse(report['release_approved'])
                self.assertEqual(report['inputs_complete'], status == 0)
                self.assertEqual(report['ledger_sha256'], card['sha'](ledger))
                return report

        verdict = check(pins, 0)
        self.assertEqual(verdict['model_correct'], dict(parent=False, nested=True))
        self.assertEqual(verdict['quality_status'], 'incorrect')
        ledger.write_bytes(b''.join(lines[:5]))
        self.assertEqual(check(pins, 1)['quality_status'], 'not_observed')
        ledger.write_bytes(b''.join(lines))
        check(pins, 2, '0' * 64)
        for field in pins['inputs']:
            check(dict(pins, inputs={**pins['inputs'], field: 'f' * 64}), 2)
        for field in pins['limits']:
            check(dict(pins, limits={**pins['limits'], field: 'other'}), 2)
        for field in ('coordinator', 'shell', 'archive'):
            check({**pins, field: 'f' * 64}, 2)
        ledger.write_bytes(b''.join(lines[:-1]))
        self.assertEqual(check(pins, 1)['status'], 'blocked')
        ledger.write_bytes(b''.join(lines[:-1])[:-1])
        check(pins, 2)
        raw[2] = raw[2].replace('"parent": false', '"parent": true')
        ident, lines = self.bound_attempt(raw, pins=pins)
        ledger.write_bytes(b''.join(lines))
        self.assertEqual(check(pins, 0)['quality_status'], 'correct')

    def test_attempt_rejects_pooled_controls_even_when_all_inner_bytes_match(self):
        raw = []
        for name in card['CONTROLS']:
            with self.record(name) as outcome:
                outcome.cleanup = 'complete'
                if name == 'daily-v3':
                    outcome.scores.update(parent=False, nested=True)
            raw.append(self.receipt.read_text())
        ident, first = self.bound_attempt(raw)
        other, second = self.bound_attempt(raw)

        def inspect(lines):
            return attempt['inspect'](b''.join(lines), self.digest, ident)

        self.assertNotEqual(ident, other)
        self.assertEqual(inspect(first)['status'], 'evaluation-only')
        self.assertEqual(inspect(first)['model_correct'], dict(parent=False, nested=True))
        for index in range(len(first)):
            with self.subTest(position=index), self.assertRaises(ValueError):
                inspect(first[:index] + [second[index]] + first[index + 1:])
        for invalid in (second, first[:3] + first[1:], first[:3] + first[5:],
                        first + first[-2:], first + second, first[:-1] + [first[-1][:-1]]):
            with self.assertRaises(ValueError):
                inspect(invalid)
        for n in range(1, len(first)):
            status = inspect(first[:n])
            self.assertEqual(status['status'], 'blocked')
            self.assertEqual(status['interrupted'], card['CONTROLS'][n // 2 - 1] if n % 2 == 0 else None)
        ident, failed = self.bound_attempt(raw, failed=1)
        report = inspect(failed[:5])
        self.assertEqual(report['status'], 'blocked')
        self.assertEqual(report['passed'], ['withdrawal-only'])
        self.assertEqual(report['failed']['journal-cut-only'], dict(failure='launcher', exit=1))
        self.assertEqual(report['launcher_exit'], {'journal-cut-only': 1})
        with self.assertRaises(ValueError):
            inspect(failed)

    def test_attempt_header_only_interruption_keeps_prior_control(self):
        with self.record('withdrawal-only') as outcome:
            outcome.cleanup = 'complete'
        ident, lines = self.bound_attempt([self.receipt.read_text()])
        head = json.loads(lines[0])
        lines.append(attempt['encode'](attempt['event'](
            head, 1, attempt['digest'](lines[-1]), state='started')))
        with self.record('journal-cut-only') as outcome:
            outcome.cleanup = 'complete'
        partial = self.receipt.read_bytes().splitlines(keepends=True)[0]
        self.receipt.write_bytes(partial)
        row = attempt['result'](head, 1, attempt['digest'](lines[-1]), -9, self.receipt, {})
        report = attempt['inspect'](b''.join(lines) + attempt['encode'](row), self.digest, ident)
        self.assertEqual(report['passed'], ['withdrawal-only'])
        self.assertEqual(report['status'], 'blocked')
        self.assertEqual(report['interrupted'], 'journal-cut-only')
        self.assertEqual(report['launcher_exit'], {'journal-cut-only': -9})
        self.assertEqual(self.receipt.read_bytes(), partial)

    def test_attempt_preserves_failure_without_retry_or_relabeling(self):
        with self.assertRaises(ValueError), self.record('withdrawal-only') as outcome:
            outcome.guard = ('foreground', {'memory_full_avg10': 1.37})
            outcome.cleanup = 'complete'
        raw = self.receipt.read_text()
        ident, lines = self.bound_attempt([raw], failed=0)
        ledger = self.base / 'attempt.jsonl'
        ledger.write_bytes(b''.join(lines))
        ledger.chmod(0o400)
        cli = [sys.executable, '-IB', attempt['__file__'], 'status', ledger, '--sha256', self.digest,
               '--attempt', ident]
        result = subprocess.run(cli, capture_output=True, timeout=4)
        self.assertEqual(result.returncode, 1, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report['failed']['withdrawal-only']['measurements']['memory_full_avg10'], 1.37)
        self.assertEqual(report['missing'], list(card['CONTROLS'][1:]))
        for invalid in (cli[:-1] + ['a' * 64], cli[:4] + [self.receipt] + cli[5:]):
            self.assertEqual(subprocess.run(invalid, capture_output=True, timeout=4).returncode, 2)
        self.assertEqual(ledger.read_bytes(), b''.join(lines))

    def test_compare_only_matching_complete_controls(self):
        for name in card['CONTROLS']:
            with self.record(name) as outcome:
                outcome.cleanup = 'complete'
                if name == 'daily-v3':
                    outcome.scores.update(parent=False, nested=True)
        paths = sorted(self.base.glob('*.jsonl'))
        compare = card['aggregate']
        host = self.digest
        self.assertEqual(compare(paths, host)['model_correct'], {'parent': False, 'nested': True})
        complete = compare(paths, host, status=True)
        self.assertEqual(complete['status'], 'evaluation-only')
        self.assertEqual(complete['passed'], list(card['CONTROLS']))
        self.assertEqual(complete['model_correct'], {'parent': False, 'nested': True})
        for files in (paths[:-1], paths + paths[:1]):
            with self.assertRaises(ValueError):
                compare(files, host)
        for name, field in [('tracked-edit-only', 'cc'), ('delegation-only', 'make'),
                            ('session-continuation-only', 'challenge')]:
            path = self.base / (name + '.jsonl')
            original = path.read_text()
            head, end = map(json.loads, original.splitlines())
            if field == 'challenge':
                head[field] = [120] * 6
            else:
                head['inputs'][field] = 'b' * 64
            path.write_text(json.dumps(head) + '\n' + json.dumps(end) + '\n')
            with self.assertRaises(ValueError):
                compare(paths, host)
            path.write_text(original)
        daily = self.base / 'daily-v3.jsonl'
        source = daily.read_text()
        for change in ('runner', 'model', 'libraries', 'bay', 'omp', 'cleanup', 'limits', 'scores', 'duplicate', 'truncated'):
            head, end = map(json.loads, source.splitlines())
            if change in head['inputs']:
                head['inputs'][change] = 'a' * 64
            elif change == 'cleanup':
                end['cleanup'] = 'unverified'
            elif change == 'limits':
                head['limits']['memory.max'] = '123'
            elif change == 'scores':
                end['scores']['parent'] = 1
            data = json.dumps(head) + '\n' + json.dumps(end) + '\n'
            if change == 'duplicate':
                data = data.replace('"result":', '"result":"failed","result":')
            if change == 'truncated':
                data = data.splitlines()[0] + '\n'
            daily.write_text(data)
            with self.subTest(change=change), self.assertRaises(ValueError):
                compare(paths, host)


if __name__ == '__main__':
    unittest.main()
