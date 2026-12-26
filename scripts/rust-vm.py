#!/usr/bin/env -S python3 -I
"""Exercise the Rust CLI with one live KVM guest at a time, no accounts.

    python3 -I scripts/rust-vm.py --bay target/debug/bay

Requires a user systemd manager, the paired Rust shell image, and pinned MSB.
All homes, keys and disks are disposable. Keep only the command/resource log.
"""
import argparse
import hashlib
import json
import os
import fcntl
import pty
import select
import struct
import subprocess
import termios
import time
from pathlib import Path
import shutil
import signal
import stat
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / '.build'
sys.dont_write_bytecode = True
sys.path.insert(0, str(ROOT / 'tests/e2e'))
from lab import Lab, digest, pin, require


def stopped(lab, dest, project):
    status = json.loads(lab.bay('status', project, '--json', dest=dest).stdout)
    p = status['project']
    require(status['runtime'] == p['phase'] == 'stopped' and p['network'] == 'off',
            'expected a stopped, network-off VM in registry and native census')
    return p


def terminal(lab, project, resume=False, agent=None, change_dir=False):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 30, 115, 0, 0))
    p = subprocess.Popen([lab.bin, 'open', project], cwd=lab.root, env=lab.env,
                         stdin=slave, stdout=slave, stderr=slave)
    os.close(slave)
    screen = bytearray()

    def wait_for(needle):
        deadline = time.monotonic() + 15
        while needle not in screen:
            require(select.select([master], [], [], max(0, deadline - time.monotonic()))[0],
                    f'terminal did not show {needle!r}: {screen[-300:]!r}')
            try:
                screen.extend(os.read(master, 4096))
            except OSError as e:
                raise RuntimeError(screen[-300:]) from e

    try:
        wait_for(b'[bay]')
        if agent:
            wait_for(b'qwen')
            os.write(master, b'\x02d')
            wait_for(b'detached')
            require(p.wait(timeout=10) == 0, 'native detach failed')
            return
        if not resume:
            second = subprocess.run([lab.bin, 'open', project], cwd=lab.root, env=lab.env,
                                    stdin=master, stdout=master, stderr=subprocess.PIPE, timeout=5)
            require(second.returncode and b'primary VM terminal busy' in second.stderr,
                    'second writer was not refused')
        if resume:
            os.write(master, b'echo restored=$session_value\r')
            wait_for(b'restored=77')
        else:
            os.write(master, b'echo checked > from-terminal; session_value=$((7*11)); echo result=$session_value\r')
            wait_for(b'result=77')
        if change_dir:
            os.write(master, b'mkdir deeper && cd deeper && echo destination=$PWD\r')
            wait_for(b'destination=/work/repo/nested/deeper')
        os.write(master, b'\x1b[17~')
        wait_for(b'detached')
        code = p.wait(timeout=10)
        require(code == 0, f'detach returned {code}: {screen[-200:]!r}')
    finally:
        os.close(master)
        if p.poll() is None:
            p.kill()
            p.wait()


def refresh_config(lab, ws, text):
    (ws / 'bay.toml').write_text(text)
    cmd = ['config', 'refresh', '--id', ws.name]
    approval = lab.bay(*cmd, '-n').stdout.split('Review ID: ')[1].splitlines()[0]
    lab.bay(*cmd, '--confirm', approval)


def manual_entry(lab, ws):
    initial = (ws / 'bay.toml').read_text()
    ident = ws.name
    for kind in ('exec', 'none'):
        text = initial + f'\n[entry]\nkind="{kind}"\n'
        if kind == 'exec':
            text += 'argv=["/bin/sh", "-c", "echo once >> receipt"]\n'
        refresh_config(lab, ws, text)
        for _ in range(2 if kind == 'exec' else 1):
            lab.admit()
            terminal(lab, ident)
            lab.admit()
            lab.stop(ident)
            require((ws / 'project/receipt').read_text() == 'once\n',
                    'entry was skipped or silently replayed')
    refresh_config(lab, ws, initial)
    lab.note('manual-entry', project=ident)


def cross_barrier_note(lab, vm, ws):
    src = lab.root / 'reviewer-seed'
    src.mkdir(mode=0o700)
    peer = lab.bay('enroll', lab.prefix + '-reviewer', '--from', src, '--quiesced',
                   '--network', 'off', '--yes').stdout.strip()
    configs = {}
    bridge = ''
    if os.getenv('BAY_PINC_BIN') or os.getenv('BAY_VERA_BIN'):
        helpers = lab.stores['s'] / 'helpers'
        helpers.mkdir(mode=0o700, exist_ok=True)
        bridge = '[peers.channels.bridge]\n'
        for tool in ('pinc', 'vera'):
            path = helpers / ('bay-' + tool)
            shutil.copyfile(os.environ['BAY_' + tool.upper() + '_BIN'], path)
            path.chmod(0o500)
            bridge += f'{tool}_sha256="{digest(path)}"\n'

    def refresh(actor, text):
        refresh_config(lab, ws.parent / actor, text)

    for actor, other, direction in [(vm, peer, 'out'), (peer, vm, 'in')]:
        configs[actor] = (ws.parent / actor / 'bay.toml').read_text()
        refresh(actor, configs[actor] + f'''
[peers]
direction="{direction}"
[[peers.channels]]
peer="{other}"
direction="{direction}"
channel="build"
type="note.v1"
max_bytes=1024
ttl_seconds=600
review="each"
{bridge}''')
    send = ['peer', '--id', vm]
    recv = ['peer', '--id', peer]
    note = json.loads(lab.bay(*send, 'note', peer, 'build', data='build passed').stdout)
    exchange = note['exchange_id']
    lab.bay(*send, 'release', peer, exchange, '--confirm', note['plan_id'])
    review = json.loads(lab.bay(*recv, 'receive', vm, exchange, '-n').stdout)
    require(review['escaped_text'] == 'build passed', 'wrong note delivered')
    accept = [*recv, 'receive', vm, exchange, '--confirm', review['plan_id']]
    lab.bay(*accept)
    require(lab.bay(*accept, expect=False).returncode, 'replayed receipt')
    require(lab.bay(*recv, 'note', vm, 'build', data='reply', expect=False).returncode,
            'one-way note enabled reverse channel')
    for actor, original in configs.items():
        refresh(actor, original)
    lab.note('cross-barrier-note', bridge=bool(bridge), sender=vm, receiver=peer)


def manual_migration(lab, key, image):
    src = lab.root / 'manual-source'
    (src / 'nested').mkdir(parents=True)
    (lab.stores['s'] / 'defaults.toml').write_text('[entry]\nkind="none"\ncwd="project:/nested"\n')
    ident = lab.bay('enroll', lab.prefix + '-draft', '--from', src, '--quiesced',
                    '--network', 'off', '--yes').stdout.strip()
    ws = lab.stores['s'] / 'workspaces' / ident
    nested = ws / 'project/nested'
    options = ['migrate', '--id', ident, '--key', key, '--barrier']

    def refused(args, reason):
        result = lab.bay(*args, expect=False)
        require(result.returncode > 0 and reason in result.stderr, result.stderr)

    refused([*options, 'fullvm', '--image', image, '--out', lab.root / 'full.bay', '-n'],
            'Full VM requires the default shell')
    guest_shell = ['/bin/sh', '-i']
    for target in ('microvm', 'process'):
        lab.admit()
        out = lab.root / f'{target}.bay'
        move = [*options, target, '--out', out]
        if target == 'microvm':
            move.extend(['--image', image])
            nested.rmdir()
            refused([*move, '-n'], 'working directory must be an existing directory')
            nested.symlink_to('.')
            refused([*move, '-n'], 'working directory must be an existing directory')
            nested.unlink()
            nested.mkdir()
            state = ws / 'home/.bay'
            state.mkdir(exist_ok=True)
            state.chmod(0o775)
            refused([*move, '-n'], 'unsafe or oversized entry metadata')
            state.chmod(0o700)
        review = json.loads(lab.bay(*move, '-n').stdout)
        details = review['transition']
        require(details['entry']['kind'] == 'none' and details['entry']['cwd'] == 'project:/nested'
                and details['open_command'] == dict(before=[] if target == 'microvm' else guest_shell,
                                                    after=guest_shell if target == 'microvm' else []),
                'manual entry changed or projected the wrong terminal')
        confirm = [*move, '--confirm', review['plan_id']]
        if target == 'process':
            refused(confirm, 'startup files held at source')
        startup = details['startup_review']
        if startup:
            confirm.extend(['--approve-startup', startup['review_id']])
        require(not out.exists(), 'unapproved backup')
        receipt = json.loads(lab.bay(*confirm).stdout)
        require(receipt['open_command'] == details['open_command'] and out.is_file(),
                'missing opening receipt or backup')
        if target == 'microvm':
            lab.admit()
            terminal(lab, ident)
            terminal(lab, ident, resume=True, change_dir=True)
            lab.admit()
            lab.stop(ident)
    again = [*options, 'microvm', '--image', image, '--out', lab.root / 'again.bay', '-n']
    preview = json.loads(lab.bay(*again).stdout)['transition']
    require(preview['guest_resume_directory'] == '/work/repo/nested/deeper', 'wrong saved cwd')
    (nested / 'deeper').rmdir()
    refused(again, 'saved guest directory unavailable')
    require((nested / 'from-terminal').read_text() == 'checked\n'
            and not (src / 'nested/from-terminal').exists(), 'wrong guest working directory or host write')
    master, slave = pty.openpty()
    try:
        reopened = subprocess.run([lab.bin, 'open', ident], cwd=lab.root, env=lab.env,
                                  stdin=slave, stdout=slave, stderr=slave, timeout=10)
        require(reopened.returncode == 0 and select.select([master], [], [], 2)[0]
                and b'no entry configured' in os.read(master, 4096), 'return started a command')
    finally:
        os.close(master)
        os.close(slave)
        lab.stop(ident)
    lab.bay('checkpoint', 'verify', '--all', '--id', ident)
    lab.note('manual-migration', project=ident)


def migration(lab, key, image, guest='microvm'):
    name = lab.prefix + '-draft'
    src = lab.root / 'seed'
    src.mkdir()
    src.chmod(0o755)
    (src / 'hello').write_text('local\n')
    ident = lab.bay('enroll', name, '--from', src, '--allow-exchange', '--quiesced', '--network', 'off', '--yes').stdout.strip()
    ws = lab.stores['s'] / 'workspaces' / ident
    require(stat.S_IMODE(src.stat().st_mode) == 0o755
            and stat.S_IMODE((ws / 'project').stat().st_mode) == 0o755
            and stat.S_IMODE(ws.stat().st_mode) == 0o700,
            'copy exposed the Draft or changed host permissions')
    lab.bay('checkpoint', '--id', ident, '--label', 'before migration')
    history = json.loads(lab.bay('checkpoint', 'list', '--id', ident).stdout)
    for barrier in [guest, 'process']:
        lab.admit()
        switch = ['migrate', '--id', ident, '--barrier', barrier, '--key', key,
                  '--out', lab.root / (barrier + '.bay')]
        if barrier == guest:
            switch.extend(['--image', image])
        review = json.loads(lab.bay(*switch, '-n').stdout)
        startup = review['transition']['startup_review']
        extra = ['--approve-startup', startup['review_id']] if startup else []
        if barrier == 'process':
            require(startup and lab.bay(*switch, '--confirm', review['plan_id'], expect=False).returncode,
                    'private-kernel downgrade bypassed startup review')
        lab.bay(*switch, '--confirm', review['plan_id'], *extra)
        plan = json.loads(lab.bay('plan', ident).stdout)
        require(plan['id'] == ident and plan['barrier'] == barrier and plan['network'] == 'off',
                'wrong provider after reviewed migration')
        if barrier == guest:
            lab.admit()
            if guest == 'fullvm':
                lab.guest(ident, 'sh', '-ec', 'test "$(id -u)" = 1000; test "$(ls /sys/class/net)" = lo; test -b /dev/vda')
            require(lab.guest(ident, 'sh', '-ec', 'cat hello; echo guest > hello; '
                              'echo private > ~/note; sync') == 'local\n', 'missing guest seed')
            require(lab.bay('checkpoint', 'list', '--id', ident, expect=False).returncode,
                    'stale host tree used during guest custody')
            require(lab.bay(*switch, '-n', expect=False).returncode, 'switch allowed while active')
            terminal(lab, ident)
            terminal(lab, ident, resume=True)
            lab.bay('emergency-stop', ident)
            lab.admit()
            require(lab.guest(ident, 'cat', 'hello') == 'guest\n', 'reopen lost guest edits')
            if guest == 'fullvm':
                require(lab.guest(ident, 'cat', 'from-terminal') == 'checked\n',
                        'acknowledged terminal edit lost on power cut')
            lab.guest(ident, 'mkfifo', 'transient')
            lab.admit()
            refused = lab.bay('stop', ident, '--checkpoint', expect=False)
            require(refused.returncode and (ws / 'machine.json').exists(),
                    'unsupported guest data lost its recovery disk')
            if guest == 'fullvm':
                require('Q35 capture refused' in refused.stderr, refused.stderr)
            lab.admit()
            lab.guest(ident, 'unlink', 'transient')
            lab.admit()
            lab.bay('stop', ident, '--checkpoint')
            require(not (ws / 'machine.json').exists(), 'VM retained writer authority')
            current = json.loads(lab.bay('checkpoint', 'list', '--id', ident).stdout)
            require(current[1:] == history, 'history changed or duplicate stop receipt')
            require(current[0]['cause'] == 'stop' and current[0]['reason'] == 'operator'
                    and current[0]['explicit_stop'], 'missing explicit stop marker')
            require(lab.bay('stop', ident, '--checkpoint', expect=False).returncode,
                    'already stopped guest acknowledged a second capture')
            cross_barrier_note(lab, ident, ws)
            if guest == 'microvm':
                manual_entry(lab, ws)
    require((ws / 'project/hello').read_text() == 'guest\n'
            and stat.S_IMODE((ws / 'project').stat().st_mode) == 0o755
            and (ws / 'home/note').read_text() == 'private\n'
            and (ws / 'project/from-terminal').read_text() == 'checked\n'
            and (src / 'hello').read_text() == 'local\n', 'cold VM round trip changed data')
    apply = ['apply', '--id', ident, '--path', 'hello', '--json']
    require(lab.bay(*apply, '-n', expect=False).returncode, 'migration inherited host privileges')
    enable = ['exchange', 'enable', '--id', ident]
    review = json.loads(lab.bay(*enable, '-n').stdout)
    lab.bay(*enable, '--confirm', review['plan_id'])
    require((src / 'hello').read_text() == 'local\n', 'approval implicitly applied files')
    reviewed = json.loads(lab.bay(*apply, '-n').stdout)
    lab.bay('apply', '--id', ident, '--confirm', reviewed['plan_id'])
    require((src / 'hello').read_text() == 'guest\n' and not (src / 'from-terminal').exists(),
            'Apply lost the original comparison base or exceeded approved paths')
    lab.note('migration', workspace=ident, barriers=['process', guest, 'process'])


def compatibility(lab, legacy, key, archive, moved, library, alpha, beta):
    """Only a disposable third registry is writable by the reference CLI."""
    lab.stores['legacy'] = lab.root / 'legacy'
    reference, sha = pin(legacy.resolve(strict=True), lab.root / 'reference', executable=True)

    def old(*args, **kwargs):
        return lab.cmd([reference, *args], dest='legacy', **kwargs)

    for path in [archive, moved, library]:
        inventory = json.loads(old('verify', '--key', key, path).stdout)
        require(inventory == json.loads(lab.bay('verify', '--key', key, path).stdout),
                'reference CLI and Rust disagree about the archive')
    require(not lab.stores['legacy'].exists(), 'offline verify created a legacy registry')
    old('init')
    prefix = lab.prefix + '-old-'
    lab.admit()
    old('import', '--fork-prefix', prefix, '--key', key, library)
    again = lab.root / 'legacy.bay'
    old('export', '--all', '--key', key, '--out', again)
    review = json.loads(lab.bay('verify', '--key', key, again).stdout)
    require(sorted(review['projects']) == sorted([prefix + alpha, prefix + beta]),
            'legacy library inventory differs')
    lab.admit()
    back = lab.prefix + '-round-'
    lab.bay('import', '--vm', '--fork-prefix', back, '--key', key, again)
    for name, expected in [(alpha, 'untracked'), (beta, 'local-change')]:
        lab.admit()
        project = back + prefix + name
        observed = lab.guest(project, 'sh', '-ec', 'git show :tracked; cat tracked extra ~/note')
        require(observed.splitlines() == ['indexed', 'dirty', expected, 'private'],
                'cross-client round trip changed work')
        lab.stop(project)
    # The Go client retires its own writer. Exercise the reverse direction
    # with an owner-bound archive, not just a set of independent forks.
    successor = lab.bay('owner').stdout.strip()
    move = lab.root / 'legacy-move.bay'
    member = prefix + beta
    old('move', '--to', successor, '--key', key, '--out', move, member)
    retired = lab.projects(dest='legacy')[member]
    require(retired['phase'] == 'retired' and retired['destination'] == successor,
            'legacy source did not retire')
    require(old('start', member, expect=False).returncode, 'legacy writer reopened')
    require(lab.bay('start', member, dest='legacy', expect=False).returncode,
            'Rust client reopened a Go-retired writer')
    lab.admit()
    lab.bay('import', '--vm', '--handoff', '--key', key, move)
    transferred = stopped(lab, 's', member)
    require(transferred['generation'] == retired['generation']
            and transferred['owner'] == successor, 'legacy handoff changed ownership')
    lab.admit()
    require(lab.guest(member, 'cat', 'extra') == 'local-change\n', 'legacy handoff lost data')
    lab.stop(member)
    upgrade(lab, prefix + alpha, key, reference)
    lab.note('compatibility', reference_sha256=sha, members=review['projects'])


def upgrade(lab, member, key, reference):
    def run(*args, **kwargs):
        return lab.bay(*args, dest='legacy', **kwargs)

    archive = lab.root / 'before-upgrade.bay'
    name = lab.prefix + '-adopted'
    switch = ['upgrade', member, '--as', name, '--key', key, '--out', archive]
    review = json.loads(run(*switch, '-n').stdout)
    require(not archive.exists(), 'upgrade preview published an archive')
    require(run(*switch, '--confirm', '0' * 64, expect=False).returncode,
            'stale upgrade approval accepted')
    lab.admit()
    workspaces = lab.stores['legacy'] / 'workspaces'
    workspaces.mkdir(mode=0o700, exist_ok=True)
    workspaces.chmod(0o500)
    try:
        failed = run(*switch, '--confirm', review['plan_id'], expect=False)
        require(failed.returncode and not (workspaces / review['upgrade']['to']).exists(),
                'publication occurred in a read-only registry')
    finally:
        workspaces.chmod(0o700)
    require(lab.projects(dest='legacy')[member]['phase'] == 'retired',
            'publication failure did not leave the old writer fenced: ' + failed.stderr)
    retry = json.loads(run(*switch, '-n').stdout)
    require(retry['resume'] == review['upgrade']['to'] and retry['plan_id'] == review['plan_id'],
            'publication recovery selected another workspace')
    ident = run(*switch, '--confirm', review['plan_id']).stdout.strip()
    require(ident == review['upgrade']['to'], 'different UUID adopted')
    require(json.loads(run('verify', '--key', key, archive).stdout)['projects'] == [member],
            'missing cold backup')
    require(run('start', member, expect=False).returncode, 'old VM restarted')
    require(lab.cmd([reference, 'start', member], dest='legacy', expect=False).returncode,
            'old CLI ignored retirement')
    require(run(*switch, '--confirm', review['plan_id'], expect=False).returncode,
            'upgrade replayed')
    lab.admit()
    result = lab.guest(ident, 'sh', '-ec', 'git show :tracked; cat tracked extra ~/note', dest='legacy')
    require(result.splitlines() == ['indexed', 'dirty', 'untracked', 'private'],
            'adoption lost index, local changes or home')
    lab.admit()
    lab.stop(ident, dest='legacy')
    run('checkpoint', 'verify', 'origin', '--id', ident)
    lab.note('upgrade', source=member, workspace=ident)


def historical(lab, legacy, name, key, archive, image):
    """Create a real v1 guest and restore its opaque backup with its own client."""
    reference, _ = pin(legacy.resolve(strict=True), lab.root / 'reference', executable=True)

    def old(*args):
        return lab.cmd([reference, *args])

    old('image', 'add', '--sha256', image, lab.image)
    lab.admit()
    old('enroll', '--image', image, '--entry', 'shell', name)
    lab.admit()
    old('exec', name, '--', 'sh', '-ec', 'echo staged > item; git add item; '
        'echo dirty > item; echo extra > other; echo home > ~/proof')
    old('stop', name)
    record = lab.stores['s'] / 'projects' / (name + '.json')
    original = digest(record)
    args = ['export', name, '--key', key, '--out', archive]
    require(lab.bay(*args, expect=False).returncode and not archive.exists(),
            'unpaired image passed normal backup validation')
    lab.admit()
    lab.bay(*args, '--preserve-guest')
    require(digest(record) == original, 'preservation changed source ownership')
    expected = {'kind': 'backup', 'projects': [name]}
    for client in (old, lab.bay):
        require(json.loads(client('verify', '--key', key, archive).stdout) == expected,
                'unexpected historical inventory')
    target = lab.prefix + '-historical'

    def destination(*args):
        return lab.cmd([reference, *args], dest='d')

    destination('init')
    lab.admit()
    destination('import', '--fork', target, '--key', key, archive)
    lab.admit()
    result = destination('exec', target, '--', 'sh', '-ec', 'git show :item; cat item other ~/proof')
    require(result.stdout.splitlines() == ['staged', 'dirty', 'extra', 'home'],
            'historical guest did not recover private work')
    destination('stop', target)
    lab.note('historical-recovery', source=name, restored=target)
    shell = BUILD / 'rust-guest-image/shell.tar'
    pin_id = digest(shell)
    lab.bay('image', 'add', '--sha256', pin_id, shell)
    out = lab.root / 'upgrade.bay'
    switch = ['upgrade', name, '--as', lab.prefix + '-draft', '--out', out, '--key', key]
    require(lab.bay(*switch, '-n', expect=False).returncode, 'unpaired guest implicitly selected')
    switch.extend(['--image', pin_id])
    review = json.loads(lab.bay(*switch, '-n').stdout)
    require(review['upgrade']['image'] == pin_id and review['upgrade']['source_image'] == image
            and not out.exists() and digest(record) == original, 'incorrect historical preview')
    lab.admit()
    ident = lab.bay(*switch, '--confirm', review['plan_id']).stdout.strip()
    require(ident == review['upgrade']['to'], 'upgrade changed identity')
    require(lab.cmd([reference, 'start', name], expect=False).returncode, 'old guest reopened')
    lab.admit()
    work = lab.guest(ident, 'sh', '-ec', 'git show :item; cat item other ~/proof')
    require(work.splitlines() == result.stdout.splitlines(), 'historical conversion lost private files')
    lab.stop(ident)
    lab.bay('checkpoint', 'verify', 'origin', '--id', ident)
    lab.note('historical-conversion', source=name, draft=ident)


def native_entry(lab, project, image, agent):
    from workload import configure_model
    other = 'omp' if agent == 'pi' else 'pi'
    for args in [['--entry', other, project],
                 ['--entry', agent, project, '--', agent, '--continue'],
                 ['--entry', 'exec', project]]:
        result = lab.bay('enroll', '--image', image, *args, expect=False)
        require(result.returncode and not lab.projects(), 'invalid native enrollment published')
    vimrc = lab.root / 'vimrc'
    vimrc.write_text('set number\n')
    profile = lab.bay('profile', 'diff-file', '--channel', 'native', '--mode', 'managed',
                      '--to', '.vimrc', vimrc).stdout.split('digest ')[-1].strip()
    lab.bay('profile', 'publish', '--channel', 'native', '--approve-scope', profile)
    lab.admit()
    lab.bay('enroll', '--image', image, '--profile', '@native', '--entry', agent, project,
            '--', '--model', 'bench/qwen')
    require(lab.projects()[project]['profile'] == profile, 'unreviewed channel retained')
    require(lab.guest(project, 'cat', '/home/dev/.vimrc') == 'set number\n', 'missing profile')
    require(lab.bay('entry', '--preset', 'shell', project, expect=False).returncode,
            'changed entry on an active VM')
    lab.admit()
    version = lab.guest(project, agent, '--version')
    require(('19.4.11' if agent == 'omp' else '1.9.1') in version, 'wrong harness release')
    lab.guest(project, 'mkdir', '-p', f'/home/dev/.{agent}/agent')
    configure_model(lab, project, agent)
    session = None
    for _ in range(2):
        lab.admit()
        terminal(lab, project, agent=agent)
        record = json.loads(lab.guest(project, 'cat', '/home/dev/.bay/terminal.json'))
        active = record['ID']
        require(active and (not session or active == session), 'idle session identity changed')
        session = active
        pid = lab.guest(project, 'tmux', '-S', '/home/dev/.bay/tmux.sock',
                        'display-message', '-p', '-t', '=bay:', '#{pane_pid}').strip()
        argv = lab.guest(project, 'cat', f'/proc/{int(pid)}/cmdline').split('\0')
        require(session in argv and '--session-id' in argv, 'wrong native process selection')
        lab.stop(project)
        stopped(lab, 's', project)
    import uuid
    chosen, alternate = str(uuid.uuid4()), str(uuid.uuid4())
    root = f'/home/dev/.{agent}/agent/sessions'
    lab.guest(project, 'mkdir', '-p', root)
    for n, ident in enumerate([chosen, alternate]):
        filename = f'{root}/2026-01-0{n+1}T00-00-00-000Z_{ident}.jsonl'
        header = dict(type='session', version=3, id=ident, timestamp='2026-01-01T00:00:00Z',
                      cwd='/work/repo')
        lab.guest(project, 'sh', '-ec', 'cat > "$1"', 'sh', filename,
                  data=json.dumps(header) + '\n')
    lab.stop(project)
    change = ['entry', '--preset', agent]
    require(lab.bay(*change, '--resume-id', 'latest', project, expect=False).returncode,
            'ambiguous resume selected')
    lab.bay(*change, '--resume-id', chosen, project, '--', '--model', 'bench/qwen')
    lab.bay('entry', '--preset', 'shell', project)
    lab.bay(*change, project, '--', '--model', 'bench/qwen')
    lab.admit()
    terminal(lab, project, agent=agent)
    pid = lab.guest(project, 'tmux', '-S', '/home/dev/.bay/tmux.sock',
                    'display-message', '-p', '-t', '=bay:', '#{pane_pid}').strip()
    argv = lab.guest(project, 'cat', f'/proc/{int(pid)}/cmdline').split('\0')
    flag = '--resume' if agent == 'omp' else '--session'
    require(flag in argv and argv[argv.index(flag)+1].endswith(chosen + '.jsonl'),
            'selected transcript replaced by a competing history')
    lab.stop(project)
    require(stopped(lab, 's', project)['conversation'] == chosen, 'wrong selection persisted')
    lab.note('native-cold-open', agent=agent, project=project)
    selected = f'{root}/2026-01-01T00-00-00-000Z_{chosen}.jsonl'
    guest = '/usr/local/bin/bay-guest'
    intact = lab.guest(project, 'cat', selected)
    unsupported = [json.dumps(dict(type='session', version=4, id=chosen, cwd='/work/repo')) + '\n']
    if agent == 'pi':
        unsupported.append('{"type":"title","v":1}\n' + intact)
    for data in unsupported:
        lab.guest(project, 'sh', '-ec', 'cat > "$1"', 'sh', selected, data=data)
        refused = lab.bay('exec', project, '--', guest, 'ensure', expect=False, timeout=15)
        require(refused.returncode and 'unsupported format' in refused.stderr
                and lab.guest(project, 'cat', selected) == data, 'unsupported native format started or changed')
        require(json.loads(lab.guest(project, guest, 'inspect'))['conversation'] == chosen,
                'unsupported format blocked inspection')
    damaged = intact + '{"text":"private-tail'
    lab.guest(project, 'sh', '-ec', 'cat > "$1"', 'sh', selected, data=damaged)
    for action in ('ensure', 'open'):
        refusal = lab.bay('exec', project, '--', guest, action, expect=False, timeout=15)
        require(refusal.returncode and 'unfinished native journal record' in refusal.stderr
                and 'private-tail' not in refusal.stderr, f'{agent} {action} did not refuse the broken journal')
    status = json.loads(lab.guest(project, guest, 'inspect'))
    require(not status['live'] and status['conversation'] == chosen
            and lab.guest(project, 'cat', selected) == damaged, 'cold refusal changed pane or transcript')
    lab.stop(project)
    require(stopped(lab, 's', project)['conversation'] == chosen, 'Stop lost interrupted selection')
    lab.bay(*change, '--resume-id', alternate, project, '--', '--model', 'bench/qwen')
    lab.admit()
    terminal(lab, project, agent=agent)
    status = json.loads(lab.guest(project, guest, 'inspect'))
    require(status['live'] and status['conversation'] == alternate
            and lab.guest(project, 'cat', selected) == damaged, 'explicit recovery rewrote the damaged transcript')
    lab.stop(project)
    require(stopped(lab, 's', project)['conversation'] == alternate, 'explicit selection not durable')
    lab.note('native-torn-refusal', agent=agent, project=project)


def draft_entry(lab, key, image, agent):
    from workload import configure_model
    ident = lab.bay('enroll', lab.prefix + '-draft', '--empty', '--network', 'off', '--yes').stdout.strip()
    ws = lab.stores['s'] / 'workspaces' / ident
    switch = ['migrate', '--id', ident, '--barrier', 'microvm', '--key', key,
              '--out', lab.root / 'entry.bay', '--image', image]
    review = json.loads(lab.bay(*switch, '-n').stdout)
    lab.admit()
    lab.bay(*switch, '--confirm', review['plan_id'])
    path = ws / 'bay.toml'
    initial = path.read_text()
    cmd = ['config', 'refresh', '--id', ident]
    for kind in ['omp' if agent == 'pi' else 'pi', agent]:
        text = initial + f'\n[entry]\nkind="{kind}"\nargv=["{kind}", "--model", "bench/qwen"]\n'
        if kind != agent:
            path.write_text(text)
            require(lab.bay(*cmd, '-n', expect=False).returncode, 'wrong guest harness accepted')
            continue
        refresh_config(lab, ws, text)
    lab.admit()
    lab.guest(ident, 'mkdir', '-p', f'/home/dev/.{agent}/agent')
    configure_model(lab, ident, agent)
    session = None
    for turn in range(3):
        lab.admit()
        terminal(lab, ident, agent=agent)
        lab.admit()
        lab.stop(ident)
        record = json.loads((ws / 'home/.bay/terminal.json').read_text())
        require(record['ID'] and (not session or session == record['ID']), 'cold Draft changed native session')
        point = json.loads(lab.bay('checkpoint', 'list', '--id', ident).stdout)[0]
        if turn == 0:
            require(record['IdleStopped'] and not record['Verified'] and not point.get('session')
                    and not point.get('session_issue'), 'idle reservation treated as a saved conversation')
            session = record['ID']
            # Install a synthetic journal only after the idle guest has stopped.
            # The next real guest must resolve and resume it before Stop.
            sessions = ws / f'home/.{agent}/agent/sessions'
            sessions.mkdir(parents=True, exist_ok=True)
            journal = sessions / f'2026-01-01T00-00-00-000Z_{session}.jsonl'
            with journal.open('x') as out:
                print(json.dumps(dict(type='session', version=3, id=session,
                                      timestamp='2026-01-01T00:00:00Z', cwd='/work/repo')), file=out)
            continue
        require(point.get('session'), f"guest journal not captured: {point.get('session_issue')}")
        verify = lab.bay('checkpoint', 'verify', point['id'], '--include-session', '--id', ident)
        require(json.loads(verify.stdout)['verified_sessions'] == 1, 'guest journal verification failed')
        restore = ['restore', point['id'], '--session-only', '--id', ident]
        preview = json.loads(lab.bay(*restore, '-n').stdout)
        require(preview['conversation'] == preview['selected'] == record['ID'], 'guest selection drifted')
        result = json.loads(lab.bay(*restore, '--confirm', preview['plan_id']).stdout)
        require(result['imported'] != record['ID'] == result['selected'], 'import replaced guest selection')
        for options in (['-n'], ['--confirm', preview['plan_id']]):
            denied = lab.bay(*restore, *options, expect=False)
            require(denied.returncode and not denied.stdout and result['imported'] in denied.stderr
                    and 'Guest selection: ' + record['ID'] in denied.stderr
                    and 'bay entry status' not in denied.stderr, 'incorrect guest collision guidance')
        inspected = json.loads(lab.bay('entry', 'inspect', result['imported'], '--id', ident).stdout)
        require(inspected['id'] == result['imported'] and not inspected['private_notes']
                and not inspected['saved'], 'wrong cold guest journal inspected')
        require(json.loads((ws / 'home/.bay/terminal.json').read_text()) == record,
                'duplicate import changed guest selection')
        session = record['ID']
    lab.note('draft-native-cold-open', agent=agent, project=ident)


def refuse_open_checkpoint(lab, ident, kind):
    """A provisioned disk cannot take custody until on-open capture commits."""
    ws = lab.stores['d'] / 'workspaces' / ident

    def budget(value):
        args = ['checkpoint', 'budget', value, '--id', ident]
        plan = json.loads(lab.bay(*args, '-n', dest='d').stdout)
        require(not plan['usage']['expiring'], 'fixture budget would expire prior history')
        lab.bay(*args, '--confirm', plan['plan_id'], dest='d')

    lab.admit()
    budget('1MiB')
    before = lab.bay('checkpoint', 'list', '--id', ident, dest='d').stdout
    pad = ws / 'project/pending'
    pad.write_bytes(os.urandom(1536 * 1024))
    pin = digest(pad)
    failed = lab.bay('exec', ident, '--', '/bin/sh', '-c', 'echo wrong > fallback',
                     dest='d', expect=False)
    require(failed.returncode and 'checkpoint budget' in failed.stderr, failed.stderr)
    require(not (ws / 'machine.json').exists() and not (ws / 'project/fallback').exists()
            and digest(pad) == pin and (ws / 'project/work').read_text() == kind
            and (ws / 'home/note').read_text() == 'home', 'failed capture lost cold state')
    require(lab.bay('checkpoint', 'list', '--id', ident, dest='d').stdout == before,
            'rejected on-open save rotated history')
    budget('unlimited')
    return pin


def private_group(lab, key, micro, full, boot):
    """Use distinct cold disks. An offline fork never owns its parent's runtime."""
    (lab.stores['s'] / 'defaults.toml').write_text('[checkpoints]\non_open=true\non_stop=false\n')
    lab.bay('image', 'add', '--sha256', micro, lab.image)
    members = {}
    for kind, pin, suffix in [('microvm', micro, '-draft'), ('fullvm', full, '-reviewer')]:
        lab.admit()
        ident = lab.bay('enroll', lab.prefix + suffix, '--empty', '--network', 'off', '--yes').stdout.strip()
        members[ident] = kind
        move = ['migrate', '--id', ident, '--barrier', kind, '--image', pin,
                '--key', key, '--out', lab.root / (kind + '.bay')]
        review = json.loads(lab.bay(*move, '-n').stdout)
        startup = review['transition']['startup_review']
        extra = ['--approve-startup', startup['review_id']] if startup else []
        lab.bay(*move, '--confirm', review['plan_id'], *extra)
        lab.guest(ident, '/bin/sh', '-ec', 'printf %s "$1" > work; printf home > ~/note', 'seed', kind)
        lab.stop(ident)
    create = ['group', 'create', 'disks', *members]
    lab.bay(*create, '--confirm', json.loads(lab.bay(*create, '-n').stdout)['plan_id'])
    kit = lab.root / 'disks.bay'
    backup = ['group', 'backup', 'disks', '--key', key, '--out', kit]
    plan = json.loads(lab.bay(*backup, '-n').stdout)
    receipt = json.loads(lab.bay(*backup, '--confirm', plan['plan_id']).stdout)
    require(digest(kit) == receipt['backup_sha256'], 'group archive digest mismatch')
    fork = ['group', 'fork', '--out', lab.stores['d'], '--key', key, '--sha256', digest(kit), kit]
    require(lab.bay(*fork, '-n', expect=False).returncode and not lab.stores['d'].exists(),
            'unexpected private image installation')
    fork.append('--defer-images')
    review = json.loads(lab.bay(*fork, '-n').stdout)
    result = json.loads(lab.bay(*fork, '--confirm', review['plan_id']).stdout)
    require({m['source'] for m in result['members']} == set(members), 'incomplete group recovery')
    for item in result['members']:
        new = item['id']
        before = lab.bay('checkpoint', 'list', '--id', new, dest='d').stdout
        require(lab.bay('exec', new, '--', '/bin/sh', '-c', 'echo wrong > fallback',
                        dest='d', expect=False).returncode, 'missing image launched')
        ws = lab.stores['d'] / 'workspaces' / new
        require(not (ws / 'machine.json').exists() and not (ws / 'project/fallback').exists(),
                'missing image left an active disk or fallback execution')
        require(lab.bay('checkpoint', 'list', '--id', new, dest='d').stdout == before,
                'missing image rotated checkpoint history')
    lab.bay('image', 'add', '--sha256', micro, lab.image, dest='d')
    require(lab.bay('image', 'add', '--qemu', boot, dest='d').stdout.strip() == full, 'boot pin changed')
    for item in result['members']:
        old, new = item['source'], item['id']
        kind = members[old]
        require(new not in members and json.loads(lab.bay('plan', new, dest='d').stdout)['barrier'] == kind,
                'group fork reused an ID or changed barrier')
        pin = refuse_open_checkpoint(lab, new, kind)
        for marker in [kind, 'new']:
            lab.admit()
            lab.guest(new, '/bin/sh', '-ec', 'test "$(cat work)" = "$1"; test "$(cat ~/note)" = home; '
                      'printf new > work', 'check', marker, dest='d')
            lab.stop(new, dest='d')
            require(digest(lab.stores['d'] / 'workspaces' / new / 'project/pending') == pin,
                    'pending write changed after retry')
        points = json.loads(lab.bay('checkpoint', 'list', '--id', new, dest='d').stdout)
        require(sum(p['cause'] == 'open' for p in points) == 2, 'cold checkpoint count mismatch')
        source = lab.stores['s'] / 'workspaces' / old
        require((source / 'project/work').read_text() == kind and not (source / 'machine.json').exists(),
                'fork changed original state')
        lab.note('private-group-fork', barrier=kind, cold_reopens=1, source_unchanged=True)
        print(kind + ': missing image and over-budget open refused; retry and cold reopen passed', flush=True)


def exercise(lab, scenario, legacy):
    src, dst = lab.stores['s'], lab.stores['d']
    alpha, beta = lab.prefix + '-source', lab.prefix + '-fork'
    archive, key, wrong = (lab.root / name for name in ('cold.bay', 'key', 'wrong'))
    binding = lab.root / 'shortcut'
    binding.mkdir()
    lab.bin, binary = pin(lab.bin, lab.root / 'bay', executable=True)
    image = digest(lab.image)
    lab.note('artifacts', bay_sha256=binary, image_sha256=image)
    lab.bay('init')
    lab.bay('keygen', key)
    lab.bay('keygen', wrong)
    if scenario == 'historical':
        historical(lab, legacy, alpha, key, archive, image)
        return
    if scenario in ('qemu', 'routes', 'group'):
        for name in ('BAY_QEMU', 'BAY_QEMU_LIB'):
            if os.getenv(name):
                lab.env[name] = os.environ[name]
        boot = Path(os.environ['BAY_QEMU_BOOT']).resolve(strict=True)
        pinned = lab.bay('image', 'add', '--qemu', boot).stdout.strip()
        if scenario == 'group':
            private_group(lab, key, image, pinned, boot)
        elif scenario == 'routes':
            sys.path.insert(0, str(ROOT / 'scripts'))
            from rust_routes import routes
            routes(lab, key, image, pinned)
        else:
            migration(lab, key, pinned, 'fullvm')
        return
    lab.bay('image', 'add', '--sha256', image, lab.image)
    if scenario in ('draft-omp', 'draft-pi'):
        draft_entry(lab, key, image, scenario.removeprefix('draft-'))
        return
    if scenario in ('omp', 'pi'):
        native_entry(lab, alpha, image, scenario)
        draft_entry(lab, key, image, scenario)
        return
    if scenario == 'manual-migration':
        manual_migration(lab, key, image)
        return
    if scenario == 'migration':
        migration(lab, key, image)
        return
    if scenario == 'upgrade':
        lab.stores['legacy'] = lab.root / 'legacy'
        reference, _ = pin(legacy.resolve(strict=True), lab.root / 'reference', executable=True)
        lab.bay('init', dest='legacy')
        lab.bay('image', 'add', '--sha256', image, lab.image, dest='legacy')
        lab.admit()
        lab.bay('enroll', '--image', image, alpha, dest='legacy')
        lab.admit()
        lab.guest(alpha, 'sh', '-ec', 'echo indexed >tracked; git add tracked; echo dirty >tracked; '
                  'echo untracked >extra; echo private >~/note', dest='legacy')
        lab.stop(alpha, dest='legacy')
        upgrade(lab, alpha, key, reference)
        return
    lab.admit()
    lab.bay('enroll', '--image', image, '--memory', '384', '--bind', binding, alpha)
    lab.admit()
    lab.guest(alpha, 'sh', '-ec', 'echo indexed >tracked; git add tracked; '
              'echo dirty >tracked; echo untracked >extra; echo private >"$HOME/note"')
    export = ['export', alpha, '--key', key, '--out', archive]
    require(lab.bay(*export, expect=False).returncode and not archive.exists(),
            'export accepted a running VM')
    lab.stop(alpha)
    before = stopped(lab, 's', alpha)
    git = json.loads(lab.bay('status', alpha, '--json').stdout)['git']
    require(git['source'] == 'cached' and git['kind'] == 'git' and git['dirty'] == 2,
            'missing or stale stopped VM Git observation: ' + repr(git))
    row = json.loads(lab.bay('list', '--git', '--json').stdout)[0]
    require('last: Git · 2 dirty' in row['git'], 'stopped VM missing from Git dashboard')
    require(row['git_observed_at'] == git['observed_at'], 'cached status was retimestamped')
    registration = src / 'projects' / (alpha + '.json')
    original = digest(registration)
    lab.bay(*export)
    sealed = digest(archive)
    require(stat.S_IMODE(archive.stat().st_mode) == 0o600, 'backup not private')
    require(lab.bay(*export, expect=False).returncode and digest(archive) == sealed,
            'backup overwritten')
    bad = lab.bay('verify', '--key', wrong, archive, dest='d', expect=False)
    require(bad.returncode and not bad.stdout, 'wrong key yielded an inventory')
    info = lab.bay('verify', '--key', key, archive, dest='d')
    require(json.loads(info.stdout) == {'kind': 'backup', 'projects': [alpha]} and not dst.exists(),
            'verification failed or initialized the destination')
    lab.bay('init', dest='d')

    def restore(project, decryption_key, expect):
        lab.admit()
        result = lab.bay('import', '--vm', '--as', project, '--key', decryption_key,
                         archive, expect=expect, dest='d')
        require((result.returncode == 0) == expect, 'unexpected VM import outcome')

    restore(alpha, key, False)
    restore(beta, wrong, False)
    require(not lab.projects(dest='d') and not (dst / 'runtime').exists(),
            'refused import touched destination VM state')
    restore(beta, key, True)
    fork = stopped(lab, 'd', beta)
    require(before['owner'] != fork['owner'] and before['vm'] != fork['vm']
            and fork['id'] == beta and fork['generation'] == 1 and not fork.get('binding')
            and fork['image'] == image and before['revision'] == fork['revision'],
            'restored registration lost its pin or inherited authority')
    lab.admit()
    work = lab.guest(beta, 'sh', '-ec', 'git show :tracked; cat tracked extra "$HOME/note"; '
                     'echo local-change >extra', dest='d')
    require(work.splitlines() == ['indexed', 'dirty', 'untracked', 'private'],
            'restored checkout, index or private home differs')
    lab.stop(beta, dest='d')
    restore(beta, key, False)
    lab.admit()
    require(lab.guest(beta, 'cat', 'extra', dest='d') == 'local-change\n',
            'replay replaced later destination work')
    lab.stop(beta, dest='d')
    lab.bay('export', beta, '--key', key, '--out', lab.root / 'next.bay', dest='d')
    require(digest(registration) == original, 'source registration changed')
    lab.note('cold-fork', bytes=archive.stat().st_size, sha256=sealed,
             source=alpha, restored=beta, network=fork['network'])

    moved = lab.root / 'move.bay'
    move = ['move', alpha, '--key', key, '--to']
    require(lab.bay(*move, before['owner'], '--out', moved, expect=False).returncode
            and not moved.exists() and digest(registration) == original, 'self-move changed source')
    lab.bay(*move, fork['owner'], '--out', moved)
    retry = lab.root / 'retry.bay'
    require(lab.bay(*move, 'c' * 32, '--out', retry, expect=False).returncode
            and not retry.exists(), 'handoff retargeted')
    lab.bay(*move, fork['owner'], '--out', retry)
    require(lab.bay('start', alpha, expect=False).returncode, 'retired source restarted')
    transfer = ['import', '--vm', '--handoff', '--key', key, moved]
    require(lab.bay(*transfer, expect=False).returncode, 'wrong registry accepted a handoff')
    lab.admit()
    lab.bay(*transfer, dest='d')
    new = stopped(lab, 'd', alpha)
    require(new['generation'] == before['generation'] + 1 and new['owner'] == fork['owner']
            and not new.get('binding') and new['vm'] != before['vm'], 'wrong successor')
    require(lab.bay(*transfer, expect=False, dest='d').returncode, 'handoff replayed')
    lab.admit()
    require(lab.guest(alpha, 'cat', 'extra', dest='d') == 'untracked\n', 'handoff lost work')
    lab.stop(alpha, dest='d')
    lab.note('handoff', project=alpha, generation=new['generation'], network=new['network'])
    library = lab.root / 'library.bay'
    lab.bay('export', '--all', '--key', key, '--out', library, dest='d')
    summary = json.loads(lab.bay('verify', '--key', key, library).stdout)
    require(sorted(summary['projects']) == sorted([alpha, beta]), 'missing library members')
    prefix = lab.prefix + '-copy-'
    recover = ['import', '--vm', '--fork-prefix', prefix, '--key', key, library]
    lab.admit()
    lab.bay(*recover)
    for name, expected in [(alpha, 'untracked\n'), (beta, 'local-change\n')]:
        lab.admit()
        stopped(lab, 's', prefix + name)
        require(lab.guest(prefix + name, 'cat', 'extra') == expected, 'wrong restored VM')
        lab.stop(prefix + name)
    lab.note('library', members=summary['projects'], bytes=library.stat().st_size)
    if legacy:
        compatibility(lab, legacy, key, archive, moved, library, alpha, beta)
    if scenario == 'all':
        migration(lab, key, image)


def cleanup(lab):
    lab.stop_guard()
    for dest, root in lab.stores.items():
        if not (root / 'projects').exists():
            continue
        for project, row in lab.projects(dest=dest).items():
            if row.get('version') == 2:
                allowed = ('-adopted',) if dest == 'legacy' else ('-draft', '-reviewer')
                require(row['name'] in {lab.prefix + suffix for suffix in allowed},
                        'unexpected Draft in test home')
                require(not (root / 'workspaces' / project / 'scope').exists(),
                        'Process scope still present at shutdown')
                marker = root / 'workspaces' / project / 'machine.json'
                if marker.exists():
                    lab.bay('emergency-stop', project, dest=dest)
                lab.note('draft-shutdown', project=project, runtime='stopped')
                continue
            require(project.startswith(lab.prefix + '-'), 'unexpected registration in test home')
            if row['phase'] == 'retired':
                status = json.loads(lab.bay('status', project, '--json', dest=dest).stdout)
                require(status['runtime'] == 'stopped', 'retired guest still active')
            else:
                if row['phase'] != 'stopped':
                    lab.stop(project, dest=dest)
                stopped(lab, dest, project)
            lab.note('shutdown-census', registry=dest, project=project, runtime='stopped')
        token = hashlib.sha256(f'{os.geteuid()}:{root}'.encode()).hexdigest()[:16]
        alias = Path('/tmp') / ('b' + token)
        if alias.exists():
            m = alias.lstat()
            require(stat.S_ISDIR(m.st_mode) and m.st_uid == os.geteuid()
                    and (alias / 'm').readlink() == root / 'runtime', 'unexpected runtime alias')
            (alias / 'm').unlink()
            alias.rmdir()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bay', type=Path, default=ROOT / 'target/debug/bay')
    parser.add_argument('--case', choices=['all', 'backup', 'migration', 'manual-migration', 'upgrade', 'historical',
                                           'omp', 'pi', 'draft-omp', 'draft-pi', 'qemu', 'routes', 'group'],
                        default='all')
    parser.add_argument('--legacy', type=Path, help='also round-trip a library through this Go CLI')
    parser.add_argument('--msb', type=Path, default=os.environ.get('BAY_MSB', BUILD / 'runtime/msb'))
    parser.add_argument('--image', type=Path, default=BUILD / 'rust-guest-image/shell.tar')
    parser.add_argument('--in-scope', action='store_true', help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.legacy and args.case == 'migration':
        parser.error('--legacy is not used for the migration-only case')
    if not args.legacy and args.case in ('upgrade', 'historical'):
        parser.error('--case upgrade and historical require --legacy')
    if not args.in_scope:
        os.execv('/usr/bin/systemd-run', ['systemd-run', '--user', '--scope', '--quiet',
                 '-p', 'MemoryMax=6G', '-p', 'MemorySwapMax=0', '-p', 'TasksMax=512',
                 sys.executable, '-I', __file__, '--in-scope', *sys.argv[1:]])
    os.umask(0o077)
    BUILD.mkdir(exist_ok=True)
    proof = Path(tempfile.mkdtemp(prefix='rust-vm-', dir=BUILD))
    base = Path(tempfile.mkdtemp(prefix='bay-vm-', dir='/tmp'))
    os.environ['BAY_E2E_RUN_ROOT'] = str(base)
    args.scenario, args.work_pilot = 'rust-vm', False
    lab = Lab(args)
    lab.fleet = True  # Require the shared harness's stricter scope checks too.
    lab.env['BAY_MSB'] = str(args.msb.resolve())

    def interrupted(signum, frame):
        raise RuntimeError(lab.guard_error or f'interrupted by signal {signum}')

    signal.signal(signal.SIGTERM, interrupted)
    passed = cleaned = False
    try:
        try:
            lab.begin_guard()
            exercise(lab, args.case, args.legacy)
        finally:
            cleanup(lab)
            cleaned = True
        lab.verify_guard()
        passed = True
    finally:
        lab.note('result', passed=passed, cleaned=cleaned)
        lab.log.close()
        shutil.copyfile(lab.evidence / 'events.jsonl', proof / 'events.jsonl')
        if cleaned:
            shutil.rmtree(base)
        else:
            print('Unconfirmed shutdown; preserved disposable home:', base, file=sys.stderr)
        print('Saved evidence:', proof)


if __name__ == '__main__':
    main()
