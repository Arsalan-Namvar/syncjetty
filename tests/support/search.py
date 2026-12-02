"""Filename search through the actual TUI, control socket and isolated desktop opener."""
import errno
import fcntl
import json
import os
import pathlib
import pty
import select
import signal
import socket
import struct
import subprocess
import sys
import termios
import time

executable, directory = sys.argv[1:]
root = pathlib.Path(directory)
runtime = root / 'runtime'
runtime.mkdir(mode=0o700)
(root / 'bin').mkdir()
opener = root / 'bin' / 'xdg-open'
opener.write_text('#!/bin/sh\nprintf "%s\\n" "$1" >> "$SYNCJETTY_OPENER_ROOT/opened"\n')
opener.chmod(0o700)
env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / 'state'),
           SYNCJETTY_OPENER_ROOT=str(root), PATH=str(root / 'bin') + ':' + os.environ['PATH'])
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 52, 200, 0, 0))
process = subprocess.Popen([executable, '--exact', 'cross_account_filename_search_on_real_terminal', '--nocapture'],
                           stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)
os.close(slave)


def expect(*texts):
    buffer = b''
    deadline = time.monotonic() + 10
    while not all(text.encode() in buffer for text in texts):
        if time.monotonic() > deadline:
            raise AssertionError(repr(texts) + '\n' + buffer.decode(errors='replace'))
        if select.select([master], [], [], .05)[0]:
            try:
                part = os.read(master, 65536)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                part = b''
            if not part:
                raise AssertionError(buffer.decode(errors='replace'))
            buffer += part


def key(data):
    os.write(master, data)


def request(command):
    with socket.socket(socket.AF_UNIX) as control:
        control.settimeout(5)
        control.connect(str(runtime / 'syncjetty/control.sock'))
        control.sendall(json.dumps(command).encode() + b'\n')
        def exact(count):
            data = b''
            while len(data) < count:
                part = control.recv(count - len(data))
                assert part, 'Incomplete control response'
                data += part
            return data
        data = b''
        while True:
            size = struct.unpack('>I', exact(4))[0]
            if not size:
                break
            data += exact(size)
        response = json.loads(data)
        assert 'Ok' in response, response
        return response['Ok']


def observed(predicate):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        if predicate():
            return
        # Drain PTY while waiting so the terminal cannot block the daemon.
        if select.select([master], [], [], .02)[0]:
            os.read(master, 65536)
    raise AssertionError('Expected consumer outcome was not observed')


def opened():
    path = root / 'opened'
    return path.read_text().splitlines() if path.exists() else []


def query(text):
    key(b'/\x15' + text.encode() + b'\r')
    expect('Query: ' + text, '/ edit query')


try:
    expect('/ search filenames')
    key(b'/same searcz\x7fh\r')
    expect('2 matching filenames', 'account-1@example.test', 'account-2@example.test',
           'Cloud-only', 'Work offline; last-known metadata', 'Location: My Drive', 'Search fixture metadata unavailable')
    assert not list(root.glob('downloaded-*')), 'Search must not download cloud-only matches'
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 72, 0, 0))
    os.killpg(process.pid, signal.SIGWINCH)
    key(b'\x1b[B')
    expect('> same search.txt | account-2@example.test', 'PageUp/PageDown scroll')
    key(b'\x1b[A')
    # Long Unicode query context must not displace every result row. The
    # ideographic whitespace trims for matching but remains visible context.
    key(b'/\x15' + ('\u3000' * 1000 + 'same').encode() + b'\r')
    expect('> same search.txt | account-1@example.test')
    key(b'\x1b[B')
    expect('> same search.txt | account-2@example.test')
    key(b'/\x15same\r')
    expect('> same search.txt | account-1@example.test')
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack('HHHH', 52, 200, 0, 0))
    os.killpg(process.pid, signal.SIGWINCH)
    # The same entry ID and filename belong to distinct origin accounts.
    key(b'\x1b[Bp')
    expect('Pin queued')
    accounts = request('Snapshot')['accounts']
    assert not accounts[0]['pins']
    assert accounts[1]['pins'][0]['entry_id'] == 'same-file'
    assert not list(root.glob('downloaded-*')), 'Offline pin must remain queued'
    key(b'u')
    observed(lambda: not request('Snapshot')['accounts'][1]['pins'])
    key(b'\x1b[A')
    expect('> same search.txt | account-1@example.test')
    if os.environ.get('SYNCJETTY_SKIP_FUSE') != '1':
        key(b'v')
        observed(lambda: str(root / 'mount-1') in opened())
        assert not list(root.glob('downloaded-*')), 'Reveal must not download file contents'
        (root / 'deny-download').touch()
        key(b'\r')
        expect('Search download access revoked by owner')
        assert str(root / 'mount-1' / 'same search.txt') not in opened()
        (root / 'deny-download').unlink()
        key(b'\r')
        observed(lambda: str(root / 'mount-1' / 'same search.txt') in opened())
        assert (root / 'mount-1' / 'same search.txt').read_bytes() == b'account-1 bytes\n'
    query('Browser')
    expect('Browser-only; no Syncjetty offline editing or file pinning', 'p pin: disabled')
    key(b'p')
    expect('Action unavailable: Browser-only')
    assert all(not account['pins'] for account in request('Snapshot')['accounts'])
    if os.environ.get('SYNCJETTY_SKIP_FUSE') != '1':
        key(b'\r')
        observed(lambda: 'https://docs.google.com/document/d/doc/edit' in opened())
    query('Shared')
    expect('Read-only', 'Shared search report.txt')
    key(b'p')
    expect('Pinned: available offline')
    assert (root / 'downloaded-account-1-readonly').exists()
    key(b'u')
    observed(lambda: not request('Snapshot')['accounts'][0]['pins'])
    query('same')
    expect('2 matching filenames')
    (root / 'renamed').touch()
    request({'SyncNow': {'account_id': 'account-1'}})
    expect('1 matching filenames', '> same search.txt | account-2@example.test')
    query('renamed')
    expect('renamed search.txt', 'account-1@example.test')
    (root / 'removed').touch()
    request({'SyncNow': {'account_id': 'account-1'}})
    expect('0 matching filenames')
    key(b'\x1b')
    expect('/ search filenames')
    key(b'/')
    expect('Query: renamed_', '0 matching filenames')
    key(b'\x15missing\r')
    expect('0 matching filenames', 'account-1@example.test', 'account-2@example.test')
    key(b'q')
    assert process.wait(timeout=5) == 0
finally:
    if process.poll() is None:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait()
    os.close(master)
