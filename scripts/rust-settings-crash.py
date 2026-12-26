#!/usr/bin/env -S python3 -I
"""Check settings, Restore and fork commit cuts in disposable Linux x86-64 registries."""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import platform
import runpy
import subprocess
import tempfile
import tomllib
import uuid


def interrupt(base, env, command, leaf, *, workspace_marker=None, publication=None, move_backup=False):
    # Stop at syscall return. rename uses RSI for the destination; renameat
    # and renameat2 use R10. Match a named commit, never a guessed call count.
    script = base / 'cut.gdb'
    refused = 'if $_exitcode == 1\nquit 0\nend' if move_backup else ''
    script.write_text(f'''set confirm off
set disable-randomization off
set language c
catch syscall rename renameat renameat2
commands
silent
if $rax == 0
  set $dst = (char *)($orig_rax == 82 ? $rsi : $r10)
  python
addr = int(gdb.parse_and_eval("$dst"))
mem = gdb.selected_inferior().read_memory
name = bytes(mem(addr, 1))
while name[-1] and len(name) < 4096:
    name += bytes(mem(addr + len(name), 1))
marker = {str(workspace_marker) if workspace_marker else ''!r}
dest = b"{leaf}"
if marker:
    try:
        with open(marker, "rb") as fp:
            dest = fp.read(37)
    except FileNotFoundError:
        dest = b""
matched = bool(dest) and name.split(b"/")[-1] == dest + b"\\0"
publication = {publication!r}
if matched and publication:
    parent, prefix = publication
    matched = name.split(b"/")[-2:-1] == [parent]
    if matched and prefix:
        with open(name[:-1], "rb") as fp:
            matched = fp.read(len(prefix)) == prefix
gdb.set_convenience_variable("matched", int(matched))
  end
  if $matched
    echo completed publication\\n
    {"python import os; os.rename('previous', 'displaced')" if move_backup else "kill"}
    {"continue" if move_backup else "quit 0"}
  end
end
continue
end
run
{refused}
quit 1
''')
    result = subprocess.run(['gdb', '-nx', '-batch', '-iex', 'set auto-load off', '-x', script,
                             '--args', *command], cwd=base, env=env, capture_output=True,
                            text=True, timeout=20)
    expected = 'sealed input changed' in result.stderr if move_backup else 'killed' in result.stdout
    if result.returncode or 'completed publication' not in result.stdout or not expected:
        raise RuntimeError((leaf, result.stdout, result.stderr))


def exercise(bay, base, rename, leaf, committed):
    root = base / 'registry'
    env = dict(HOME=str(base), BAY_HOME=str(root), PATH='/usr/bin:/bin', LC_ALL='C', DEBUGINFOD_URLS='')

    def run(*args, refused=None):
        result = subprocess.run([bay, *args], cwd=base, env=env, text=True, capture_output=True, timeout=10)
        if result.returncode != int(refused is not None) or (refused and refused not in result.stderr):
            raise RuntimeError((args, result.returncode, result.stdout, result.stderr))
        return result.stdout.strip()

    def publish(text):
        source = base / 'editor'
        source.write_text(text)
        pin = run('profile', 'diff-file', '--channel', 'daily', '--mode', 'managed',
                  '--to', '.vimrc', source).split()[-1]
        assert run('profile', 'publish', '--channel', 'daily', '--approve-scope', pin) == pin
        return pin

    run('init')
    expected_pin = publish('before')
    ident = run('enroll', 'before', '--empty', '--profile', 'daily', '--yes')
    ws = root / 'workspaces' / ident
    history = run('checkpoint', 'list', '--id', ident)
    rc = ws / 'home/.vimrc'
    if rename is None:
        rc.chmod(0o600)
        rc.write_text('private edit')
        repair = ['profile', 'repair', '.vimrc', '--id', ident]
        preview = json.loads(run(*repair, '-n'))
        saved = ws / preview['preserved']
        confirm = [*repair, '--confirm', preview['plan_id']]
        interrupt(base, env, [bay, *confirm], leaf)
        assert (ws / 'profiles.repair').read_text() == '1'
        assert rc.read_text() == ('before' if committed else 'private edit')
        assert saved.exists() == (leaf != 'profiles.repair')
        if saved.exists():
            assert saved.read_text() == 'private edit' and saved.stat().st_mode & 0o777 == 0o600
        if committed:
            run(*confirm, refused='managed file already matches')
        else:
            run(*confirm, refused='invalid or stale review')
            retry = json.loads(run(*repair, '-n'))
            assert retry['preserved'] != preview['preserved']
            run(*repair, '--confirm', retry['plan_id'])
            assert (ws / retry['preserved']).read_text() == 'private edit'
        assert rc.read_text() == 'before' and rc.stat().st_mode & 0o777 == 0o400
        assert run('checkpoint', 'list', '--id', ident) == history
        return
    if rename:
        interrupt(base, env, [bay, 'rename', 'after', '--id', ident], leaf)
        assert (ws / 'migrating').exists()
        receipts = json.loads(run('migrate', 'receipts', '--id', ident))
        assert len(receipts) == int(committed) and not (ws / 'migrating').exists()
        name = 'after' if committed else 'before'
        for file in ('bay.toml', 'bay.lock'):
            settings = tomllib.loads((ws / file).read_text())
            assert settings['name'] == name and settings['id'] == ident
        assert run('checkpoint', 'list', '--id', name) == history
        assert not json.loads(run('config', 'explain', '--id', ident, '--sources'))['pending']
    else:
        approved_pin = publish('approved')
        if committed:
            expected_pin = approved_pin
        refresh = ['config', 'refresh', '--id', ident]
        approval = run(*refresh, '-n').split('Review ID: ')[1].split()[0]
        interrupt(base, env, [bay, *refresh, '--confirm', approval], leaf)
        assert (ws / 'updating').exists()
        run(*refresh, '-n', refused='configuration update incomplete')
        publish('later')
        (root / 'defaults.toml').write_text('[network]\nmode="off"\n')
        before = rc.read_bytes()
        recover = ['config', 'recover', '--id', ident]
        review = json.loads(run(*recover, '-n'))
        assert rc.read_bytes() == before and review['recovery']['result_generation'] == 1 + committed
        confirm = [*recover, '--confirm', review['plan_id']]
        if leaf == '.vimrc':
            rc.chmod(0o600)
            rc.write_text('private')
            run(*confirm, refused='profile conflict at .vimrc')
            assert rc.read_text() == 'private'
            rc.write_bytes(before)
            rc.chmod(0o400)
        run(*confirm)
        run(*confirm, refused='no interrupted configuration update')
        assert not any((ws / p).exists() for p in ('updating', 'profiles.pending'))
        assert rc.read_text() == ('approved' if committed else 'before')
        assert json.loads(run('plan', ident))['settings_review'] == 'pending'
    lock = tomllib.loads((ws / 'bay.lock').read_text())
    assert lock['generation'] == 1 + committed and lock['network']['mode'] == 'balanced'
    assert lock['pins'] == ['daily@' + expected_pin]
    profile, = json.loads((ws / 'profiles.lock').read_bytes())['profiles']
    assert profile['name'] == 'daily' and profile['digest'] == expected_pin
    assert run('checkpoint', 'list', '--id', ident) == history


def overlapping_preview(bay, base, env, plan):
    # Pause the preview when it opens the archive. Publish and release the
    # name in another process before letting the original preview finish.
    (base / 'bay').symlink_to(bay)
    script = base / 'concurrent.gdb'
    script.write_text(f'''set confirm off
set disable-randomization off
set language c
catch syscall openat openat2
commands
silent
if $rax >= 0
  python
import os
fd = int(gdb.parse_and_eval("$rax"))
path = os.readlink("/proc/%s/fd/%s" % (gdb.selected_inferior().pid, fd))
gdb.set_convenience_variable("archive", int(path == os.path.abspath("archive")))
  end
  if $archive
    disable 1
    shell ./bay fork restored --key key archive --confirm {plan} > winner && ./bay rename kept --id "$(cat winner)"
  end
end
continue
end
run fork restored --key key archive -n >preview 2>diagnostic
quit $_exitcode
''')
    result = subprocess.run(['gdb', '-nx', '-batch', '-iex', 'set auto-load off', '-x', script,
                             bay], cwd=base, env=env, capture_output=True,
                            text=True, timeout=20)
    assert result.returncode == 1 and not (base / 'preview').read_bytes(), result
    assert 'fork review expired' in (base / 'diagnostic').read_text()
    return (base / 'winner').read_text().strip()


def fork_cut(bay, base, committed):
    root = base / 'registry'
    env = dict(HOME=str(base), BAY_HOME=str(root), PATH='/usr/bin:/bin', LC_ALL='C', DEBUGINFOD_URLS='')

    def run(*args):
        return subprocess.run([bay, *args], cwd=base, env=env, text=True, capture_output=True,
                              check=True, timeout=10).stdout.strip()

    run('init')
    source = run('enroll', 'source', '--empty', '--yes')
    workspaces = root / 'workspaces'
    (workspaces / source / 'project/file').write_text('durable')
    run('keygen', 'key')
    run('export', '--id', source, '--key', 'key', '--out', 'archive')
    fork = ['fork', 'restored', '--key', 'key', 'archive']
    plan = json.loads(run(*fork, '-n'))['plan_id']
    marker = root / ('fork-review-' + sha256(b'"restored"').hexdigest())
    assert not marker.exists()
    if committed is None:
        winner = overlapping_preview(bay, base, env, plan)
        assert json.loads(run('plan', 'kept'))['id'] == winner
        assert json.loads(run(*fork, '-n'))['plan_id'] != plan
        return
    command = [bay, *fork, '--confirm', plan]
    interrupt(base, env, command, marker.name, workspace_marker=marker if committed else None)
    ident = marker.read_text()
    target = workspaces / ident
    assert {p.name for p in workspaces.iterdir()} == ({source, ident} if committed else {source})
    backfill = ['registry', 'backfill']
    review = json.loads(run(*backfill, '-n'))
    if committed:
        assert review['missing'] == [[ident, 'restored', 1]]
        assert json.loads((target / 'fork.json').read_text())['source'] == source
        assert (target / 'project/file').read_text() == 'durable'
        run(*backfill, '--confirm', review['plan_id'])
        assert json.loads(run(*backfill, '-n'))['missing'] == []
        run('ancestry', '--id', ident, '--verify')
        run('checkpoint', 'verify', '--all', '--id', ident)
        run('rename', 'kept', '--id', ident)
    else:
        assert not review['missing'] and not (root / 'registrations' / ident).exists()
    stale = subprocess.run(command, cwd=base, env=env, text=True, capture_output=True, timeout=10)
    assert stale.returncode == 1 and not stale.stdout and 'fork review expired' in stale.stderr
    assert marker.read_text() == ident and len(list(workspaces.iterdir())) == 1 + committed
    fresh = json.loads(run(*fork, '-n'))['plan_id']
    assert fresh != plan
    new = run(*fork, '--confirm', fresh)
    assert new != ident and (workspaces / new / 'project/file').read_text() == 'durable'


def kit_cut(bay, base, cut):
    root = base / 'registry'
    env = dict(HOME=str(base), BAY_HOME=str(root), PATH='/usr/bin:/bin', LC_ALL='C', DEBUGINFOD_URLS='')

    def run(*args, refused=False):
        result = subprocess.run([bay, *args], cwd=base, env=env, text=True, capture_output=True, timeout=10)
        assert result.returncode == int(refused), (args, result)
        return result.stdout.strip()

    run('init')
    key, signing, archive = (base / name for name in ('key', 'signing', 'kit'))
    run('keygen', key)
    signer = run('profile', 'keygen', '--out', signing)
    editor = base / 'editor'
    editor.write_text('approved')
    digest = run('profile', 'diff-file', '--channel', 'daily', '--mode', 'managed',
                 '--to', '.vimrc', editor).split()[-1]
    run('profile', 'publish', '--channel', 'daily', '--approve-scope', digest)
    source = run('enroll', 'source', '--empty', '--profile', 'daily', '--yes')
    ws = root / 'workspaces' / source
    (ws / 'project/canary').write_text('never recreate this')
    export = ['kit', 'export', '--id', source, '--key', key, '--sign-key', signing, '--out', archive]
    approval = json.loads(run(*export, '-n'))['plan_id']
    if cut in ('kit-export', 'kit'):
        interrupt(base, env, [bay, *export, '--confirm', approval], cut)
        assert archive.exists() == (cut == 'kit')
        if archive.exists():
            run('kit', 'verify', archive, '--key', key, '--signer', signer)
            archive.rename(base / 'saved')
        run(*export, '--confirm', approval, refused=True)
        assert not archive.exists()
        if cut == 'kit-export':
            approval = json.loads(run(*export, '-n'))['plan_id']
    if cut == 'kit':
        archive = base / 'saved'
    else:
        run(*export, '--confirm', approval)
    env['BAY_HOME'] = str(base / 'cold')
    cold = Path(env['BAY_HOME'])
    run('init')
    restore = ['kit', 'restore', 'restored', archive, '--key', key, '--signer', signer]
    plan = json.loads(run(*restore, '-n'))['plan_id']
    ident = plan.split(':')[0]
    destination = cold / 'workspaces' / ident
    if cut in ('inventory.json', 'workspace'):
        interrupt(base, env, [bay, *restore, '--confirm', plan], ident if cut == 'workspace' else cut)
        assert destination.exists() == (cut == 'workspace')
        if cut == 'workspace':
            missing = json.loads(run('registry', 'backfill', '-n'))
            assert missing['missing'] == [[ident, 'restored', 1]]
            run('registry', 'backfill', '--confirm', missing['plan_id'])
            run('rename', 'retained', '--id', ident)
            run(*restore, '--confirm', plan, refused=True)
        else:
            assert not list((cold / 'workspaces').iterdir())
    if not destination.exists():
        assert run(*restore, '--confirm', plan) == ident
    assert len(list((cold / 'workspaces').iterdir())) == 1
    assert (destination / 'home/.vimrc').read_text() == 'approved'
    assert not list((destination / 'project').iterdir())
    assert (ws / 'project/canary').read_text() == 'never recreate this'
    run('checkpoint', 'verify', '--all', '--id', ident)
    run('exec', ident, '--', '/bin/sh', '-ec', 'test "$(cat ~/.vimrc)" = approved && test ! -e canary')


def journal_fixture(bay, base):
    root = base / 'registry'
    env = dict(HOME=str(base), BAY_HOME=str(root), PATH='/usr/bin:/bin', LC_ALL='C', DEBUGINFOD_URLS='')

    def run(*args):
        return subprocess.check_output([bay, *args], cwd=base, env=env, text=True,
                                       stderr=subprocess.PIPE, timeout=10).strip()

    run('init')
    wid = run('enroll', 'journal', '--empty', '--network', 'off', '--entry', 'pi',
              '--pi-binary', '/usr/bin/true', '--yes')
    ws = root / 'workspaces' / wid
    session = '00000000-0000-4000-8000-000000000001'
    journals = ws / 'home/.pi/agent/sessions'
    journals.mkdir(parents=True)
    journal = journals / f'source_{session}.jsonl'
    journal.write_text(json.dumps(dict(type='session', version=3, id=session,
                                       cwd='/work/repo', timestamp='2026-01-01T00:00:00.000Z')) + '\n')
    run('entry', 'select', session, '--id', wid)
    assert json.loads(run('entry', 'verify', '--id', wid))['id'] == session
    return env, run, wid, ws, session


def transfer_sync_cut(bay, base):
    env, run, wid, ws, _ = journal_fixture(bay, base)
    (ws / 'project/data').write_bytes(os.urandom(2 << 20))
    run('keygen', 'copy-key')
    run('export', '--id', wid, '--key', 'copy-key', '--out', 'archive')
    archive = (base / 'archive').read_bytes()
    args = ['transfer', '--key', 'copy-key', '--out', 'destination', 'archive',
            '--sha256', sha256(archive).hexdigest()]
    first = json.loads(run(*args, '--through-chunk', '1'))
    ident = first['transfer_id']
    resume = [*args, '--resume', ident]
    ceiling = [*resume, '--through-chunk', '2']
    script = base / 'sync.gdb'

    def interrupt_sync(command, target=None, move=False):
        # Kill on syscall entry. For replay, fail the sync without flushing
        # the real descriptor; require an error and no progress response.
        commands = ("""catch syscall fdatasync
run
echo before data sync\\n
kill
quit 0""" if target is None else f"""catch syscall fsync
commands
silent
if $rax == -38
  python
import os
fd = int(gdb.parse_and_eval('$rdi'))
path = os.readlink('/proc/%s/fd/%s' % (gdb.selected_inferior().pid, fd))
matched = path == {str(target)!r}
if matched and {move!r}:
    os.rename(path, 'displaced-journal')
gdb.set_convenience_variable('matched', int(matched))
  end
  if $matched
    echo interrupted sync\\n
    if {int(not move)}
      set $rdi=-1
    end
  end
end
continue
end
run
if $_exitcode == 1
  quit 0
end
quit 1""")
        script.write_text('set confirm off\nset disable-randomization off\n' + commands + '\n')
        result = subprocess.run(['gdb', '-nx', '-batch', '-iex', 'set auto-load off', '-x', script,
                                 '--args', bay, *command], cwd=base, env=env, text=True,
                                capture_output=True, timeout=20)
        assert not result.returncode and 'verified_bytes' not in result.stdout, result
        assert ('before data sync' if target is None else 'interrupted sync') in result.stdout, result

    fresh = str(uuid.uuid4())
    journal = base / f'.bay-transfer-{fresh}'
    other = [*args]
    other[other.index('destination')] = 'other'
    interrupt(base, env, [bay, *other, '--begin', fresh], journal.name)
    retry_begin = [*other, '--begin', fresh]
    cancel = [*other, '--resume', fresh, '--cancel']
    interrupt_sync(retry_begin, base)
    interrupt_sync(cancel, base)
    assert json.loads(run(*retry_begin))['verified_bytes'] == 0
    assert json.loads(run(*cancel))['phase'] == 'cancelled'
    interrupt_sync(retry_begin, journal, move=True)
    (base / 'displaced-journal').rename(journal)
    assert json.loads(run(*retry_begin))['phase'] == 'cancelled'

    interrupt_sync(ceiling)
    payload = base / f'.bay-transfer-{ident}/payload'
    assert payload.stat().st_size == 2 << 20
    for cmd in (ceiling, [*resume, '--inspect'], [*args, '--begin', ident]):
        interrupt_sync(cmd, payload)
        assert not (base / 'destination').exists()
    retry = json.loads(run(*ceiling))
    assert retry['verified_chunks'] == 2 and not retry['copied_bytes']
    assert json.loads(run(*resume))['phase'] == 'complete'
    interrupt_sync([*resume, '--inspect'], base)
    interrupt_sync([*resume, '--inspect'], payload.parent)
    assert json.loads(run(*resume, '--inspect'))['phase'] == 'complete'
    assert (base / 'destination').read_bytes() == archive


def transfer_cut(bay, base, change):
    # Resume one chunk, then change an already verified input at the
    # destination data-sync boundary, before Bay can report a paused copy.
    env, run, wid, ws, _ = journal_fixture(bay, base)
    (ws / 'project/data').write_bytes(os.urandom(3 << 20))
    run('keygen', 'copy-key')
    run('export', '--id', wid, '--key', 'copy-key', '--out', 'archive')
    (base / 'current').symlink_to(base)
    (base / 'alternate').mkdir(mode=0o700)
    args = ['transfer', '--key', 'copy-key', '--out', 'current/destination', 'archive',
            '--sha256', sha256((base / 'archive').read_bytes()).hexdigest()]
    first = json.loads(run(*args, '--max-chunks', '1'))
    ident = first['transfer_id']
    journal = base / f'.bay-transfer-{ident}'
    args.extend(['--resume', ident])
    script = base / 'progress.gdb'
    script.write_text(f'''set confirm off
set disable-randomization off
catch syscall fdatasync
commands
silent
if $rax == 0
  python
from pathlib import Path
stage = Path({str(journal)!r})
payload = stage / 'payload'
change = {change!r}
assert payload.stat().st_size == 2 << 20
if change == 'prefix':
    with payload.open('r+b') as fp:
        byte = fp.read(1)
        fp.seek(0)
        fp.write(bytes([byte[0] ^ 1]))
elif change == 'key':
    Path('copy-key').rename('original')
    Path('copy-key').write_bytes(bytes(32))
    Path('copy-key').chmod(0o600)
elif change == 'journal':
    stage.rename('original')
    stage.mkdir(mode=0o700)
elif change == 'collision':
    Path('destination').write_bytes(b'keep')
elif change == 'parent':
    Path('current').unlink()
    Path('current').symlink_to('alternate')
elif change == 'cancelled':
    (stage / 'cancelled').touch(mode=0o600)
else:
    (stage / change).rename('original')
    (stage / change).write_bytes(b'keep')
    (stage / change).chmod(0o600)
  end
  echo interrupted progress\\n
end
continue
end
run
if $_exitcode == 1
  quit 0
end
quit 1
''')
    result = subprocess.run(['gdb', '-nx', '-batch', '-iex', 'set auto-load off', '-x', script,
                             '--args', bay, *args, '--max-chunks', '1'],
                            cwd=base, env=env, text=True, capture_output=True, timeout=20)
    assert not result.returncode and 'interrupted progress' in result.stdout, result
    assert 'verified_bytes' not in result.stdout and 'bay:' in result.stderr, result
    original = base / 'original'
    if change == 'collision':
        assert (base / 'destination').read_bytes() == b'keep'
        (base / 'destination').unlink()
    elif change == 'parent':
        assert not list((base / 'alternate').iterdir())
        (base / 'current').unlink()
        (base / 'current').symlink_to(base)
    elif change == 'cancelled':
        (journal / 'cancelled').unlink()
    elif change == 'journal':
        journal.rmdir()
        original.rename(journal)
    elif change == 'key':
        original.replace(base / 'copy-key')
    elif change == 'prefix':
        args.append('--repair')
    else:
        assert (journal / change).read_bytes() == b'keep'
        original.replace(journal / change)
    assert not (base / 'destination').exists()
    assert json.loads(run(*args))['phase'] == 'complete'
    assert (base / 'destination').read_bytes() == (base / 'archive').read_bytes()


def rotation_cut(bay, base, phase):
    env, run, wid, ws, _ = journal_fixture(bay, base)
    root = Path(env['BAY_HOME'])
    key_dir = root / 'session-keys' / wid
    old, new, outer, archive = [base / name for name in ('previous', 'next', 'outer', 'kit')]
    first = run('checkpoint', '--id', wid)
    export = ['checkpoint', 'key', '--id', wid, '--out', old]
    run(*export, '--confirm', json.loads(run(*export, '-n'))['plan_id'])
    run('keygen', new)
    rotate = ['checkpoint', 'key', 'rotate', '--id', wid, '--previous', old, '--next', new]
    plan = json.loads(run(*rotate, '-n'))['plan_id']
    command = [bay, *rotate, '--confirm', plan]
    target = {'cursor': (b'key-reviews', b''), 'pending': (b'key-identities', b'rotating-v1:'),
              'committed': (b'key-identities', b'rotated-v1:')}
    displaced = phase == 'displaced'
    interrupt(base, env, command, 'key' if phase == 'installed' else wid,
              publication=target.get('pending' if displaced else phase), move_backup=displaced)
    if displaced:
        assert not old.exists() and (key_dir / 'key.next').read_bytes() == new.read_bytes()
        (base / 'displaced').rename(old)
    assert (key_dir / 'key').read_bytes() == (new if phase in ('installed', 'committed') else old).read_bytes()
    stale = subprocess.run(command, cwd=base, env=env, capture_output=True, timeout=10)
    assert stale.returncode == 1 and not stale.stdout
    run('checkpoint', 'verify', first, '--id', wid, '--key', old)
    if phase != 'committed':
        fresh = json.loads(run(*rotate, '-n'))
        assert fresh['plan_id'] != plan and fresh['review']['resume'] == (phase != 'cursor')
        run(*rotate, '--confirm', fresh['plan_id'])
    assert [p.name for p in key_dir.iterdir()] == ['key']
    assert (key_dir / 'key').read_bytes() == new.read_bytes()
    second = run('checkpoint', '--id', wid)
    run('checkpoint', 'verify', second, '--id', wid, '--key', new)
    run('keygen', outer)
    run('export', '--id', wid, '--key', outer, '--out', archive)
    # Destroy the disposable source, including every local key, before opening the kit.
    import shutil
    shutil.rmtree(root)
    run('init')
    fork = ['fork', 'offline', '--key', outer, archive]
    recovered = run(*fork, '--confirm', json.loads(run(*fork, '-n'))['plan_id'])
    assert recovered != wid and not ws.exists()
    verified = json.loads(run('checkpoint', 'verify', '--all', '--ancestry', '--id', recovered,
                              '--key', new, '--point-key', f'{first}={old}'))
    assert verified['source'] == wid and verified['verified_sessions'] == 2
    imported = set()
    for point, key, wrong in [(first, old, new), (second, new, old)]:
        args = ['restore', point, '--id', recovered, '--session-only', '--ancestry', '--key']
        denied = subprocess.run([bay, *args, wrong, '-n'], cwd=base, env=env, capture_output=True, timeout=10)
        assert denied.returncode == 1 and not denied.stdout and b'authentication failed' in denied.stderr, denied
        review = json.loads(run(*args, key, '-n'))
        result = json.loads(run(*args, key, '--confirm', review['plan_id']))
        assert result['imported'] == review['new_id'] and not result['files_restored']
        imported.add(result['imported'])
    assert len(imported) == 2 and not (root / 'session-keys').exists()


def entry_restore_cut(bay, base):
    env, run, wid, ws, session = journal_fixture(bay, base)
    client = runpy.run_path(str(Path(__file__).with_name('rust-adapter.py')))
    inspect = dict(op='inspect', workspace=wid)
    with client['connect'](bay, env) as pipe:
        target = client['call'](pipe, inspect)[0]['target']
    (ws / 'project/unfinished').write_text('uncommitted')
    restore = ['restore', 'origin', '--id', wid]
    plan = json.loads(run(*restore, '-n'))['plan_id']
    interrupt(base, env, [bay, *restore, '--confirm', plan], 'restore-stage')
    stage = ws / 'history/restore-stage'
    assert (stage / 'unfinished').read_text() == 'uncommitted' and not list((ws / 'project').iterdir())

    def evidence():
        return {p: (p.stat().st_ino, p.stat().st_mtime_ns, p.read_bytes() if p.is_file() else None)
                for p in ws.rglob('*')}

    before = evidence()
    for op in ('verify', 'status'):
        result = subprocess.run([bay, 'entry', op, '--id', wid], cwd=base, env=env,
                                capture_output=True, timeout=5)
        assert result.returncode and b'pending recovery' in result.stderr
        assert not result.stdout and before == evidence()
    with client['connect'](bay, env) as pipe:
        for request in (inspect, dict(op='download', target=target, path='unfinished'),
                        dict(op='run', target=target, task=dict(kind='checkpoint'),
                             operation='00000000-0000-4000-8000-000000000002')):
            reply, out, err = client['call'](pipe, request)
            assert reply['state'] == 'cleanup_pending' and not out and not err, reply
            assert before == evidence()
        run('checkpoint', 'list', '--id', wid)
        assert client['call'](pipe, inspect)[0]['target'] == target
    assert not stage.exists()
    assert json.loads(run('entry', 'verify', '--id', wid))['id'] == session


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bay', type=Path, required=True)
    parser.add_argument('--sha256', required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--rotation', action='store_true', help='only interrupt managed key rotation')
    mode.add_argument('--transfer', action='store_true', help='only interrupt transfer acknowledgments')
    args = parser.parse_args()
    if not __debug__ or not os.getuid() or platform.system() != 'Linux' or platform.machine() != 'x86_64':
        parser.error('requires unprivileged Linux x86-64 without -O')
    bay = args.bay.resolve(strict=True)
    if sha256(bay.read_bytes()).hexdigest() != args.sha256:
        parser.error('unexpected host digest')
    os.umask(0o077)
    if args.transfer:
        with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
            transfer_sync_cut(bay, Path(tmp))
        print('transfer withheld replay progress on failed sync', flush=True)
        for change in ('prefix', 'key', 'journal', 'manifest', 'payload', 'collision', 'parent', 'cancelled'):
            with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
                transfer_cut(bay, Path(tmp), change)
            print('transfer', change, 'refused stale progress and recovered', flush=True)
        return
    if args.rotation:
        for phase in ('cursor', 'pending', 'displaced', 'installed', 'committed'):
            with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
                rotation_cut(bay, Path(tmp), phase)
            print('rotation', phase, 'recovered both generations without source custody', flush=True)
        return
    with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
        entry_restore_cut(bay, Path(tmp))
    print('entry status and verify refused interrupted Restore without recovery')
    for rename, cuts in [(True, [('migrating', False), ('bay.lock', True), ('bay.toml', True)]),
                         (False, [('updating', False), ('profiles.pending', False), ('.vimrc', False),
                                  ('profiles.lock', True), ('bay.lock', True)])]:
        for leaf, committed in cuts:
            with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
                exercise(bay, Path(tmp), rename, leaf, committed)
            print('rename' if rename else 'profile', leaf, 'settled generation', 1 + committed, flush=True)
    for cut in ('kit-export', 'kit', 'inventory.json', 'workspace'):
        with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
            kit_cut(bay, Path(tmp), cut)
        print('configuration kit', cut, 'recovered into a clean offline shell')
    for leaf in ('profiles.repair', '1', '.vimrc'):
        with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
            exercise(bay, Path(tmp), None, leaf, leaf == '.vimrc')
        print('managed repair', leaf, 'preserved private bytes and history')
    with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
        fork_cut(bay, Path(tmp), None)
    print('fork overlapping publication and rename invalidated the in-flight preview')
    for committed in (False, True):
        with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
            fork_cut(bay, Path(tmp), committed)
        print('fork', 'published and registered' if committed else 'not published', 'stale approval refused')


if __name__ == '__main__':
    main()
