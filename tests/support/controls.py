"""Account controls through real terminal keys, IPC and a controlled provider."""
import errno
import fcntl
import json
import os
import pathlib
import pty
import re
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
runtime = root / "runtime"
runtime.mkdir(mode=0o700)
env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / "state"),
           SYNCJETTY_OPENER_ROOT=str(root))
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 180, 0, 0))
process = subprocess.Popen([executable, "--exact", "pause_offline_and_sync_are_independent_on_real_terminal", "--nocapture"],
                           stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)
os.close(slave)
buffer = b""


def expect(text):
    global buffer
    needle = text.encode()
    deadline = time.monotonic() + 5
    while needle not in buffer:
        if time.monotonic() >= deadline:
            raise AssertionError(f"Missing visible {text!r}: {buffer[-12000:]!r}")
        if select.select([master], [], [], .05)[0]:
            try:
                part = os.read(master, 65536)
            except OSError as error:
                if error.errno == errno.EIO:
                    raise AssertionError(f"TUI exited: {buffer[-12000:]!r}") from error
                raise
            assert part, "TUI EOF"
            buffer += part
    buffer = buffer[buffer.index(needle) + len(needle):]


def key(data):
    global buffer
    while select.select([master], [], [], 0)[0]:
        os.read(master, 65536)
    buffer = b""
    os.write(master, data)


def snapshot():
    global buffer
    with socket.socket(socket.AF_UNIX) as control:
        control.connect(str(runtime / "syncjetty/control.sock"))
        control.sendall(b'"Snapshot"\n')

        def exact(size):
            global buffer
            data = b""
            while len(data) < size:
                readable, _, _ = select.select([control, master], [], [], 5)
                assert readable, "Public status timed out"
                if master in readable:
                    buffer += os.read(master, 65536)
                if control in readable:
                    part = control.recv(size - len(data))
                    assert part, "Incomplete public status"
                    data += part
            return data

        response = b""
        while True:
            size = struct.unpack(">I", exact(4))[0]
            if not size:
                break
            response += exact(size)
    return json.loads(response)["Ok"]["accounts"]


def settled(predicate):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        accounts = snapshot()
        if predicate(accounts):
            return accounts
        time.sleep(.02)
    raise AssertionError(f"Public status did not settle: {accounts!r}")


def calls(account):
    path = root / f"checks-account-{account}"
    return int(path.read_text()) if path.exists() else 0


try:
    expect("No connected accounts")
    for number in (1, 2):
        (root / "browser-account").write_text(f"account-{number}")
        mount = root / f"mount-{number}"
        mount.mkdir()
        key(b"c")
        if number == 2:
            expect("Account authorized. Review activation")
            key(b"\t")
        expect("PENDING ACTIVATION")
        key(b"m\x15" + str(mount).encode() + b"\r")
        expect(f"Mount location (dedicated empty directory): {mount}")
        key(b"y")
        expect("Same folder")
    key(b"\t")
    expect("account-1@example.test")
    key(b"b")
    expect("Paused - b Resume")
    accounts = settled(lambda a: a[0]["paused"] and not a[0]["checking"])
    assert not accounts[1]["paused"] and not accounts[1]["work_offline"]
    # Explicit Sync now checks while paused and exposes in-flight state.
    (root / "hold-account-1").touch()
    before = calls(1)
    key(b"s")
    expect("Checking metadata")
    settled(lambda a: a[0]["checking"])
    assert calls(1) > before
    (root / "hold-account-1").unlink()
    accounts = settled(lambda a: not a[0]["checking"] and a[0]["last_successful_check"] is not None)
    success = accounts[0]["last_successful_check"]
    expect(f"Last successful check (Unix seconds): {success}")
    assert accounts[0]["paused"]
    # Failure retains the successful timestamp and gives an actionable visible error.
    (root / "fail-account-1").touch()
    key(b"s")
    expect("Check failed:")
    expect("restore permission and retry")
    accounts = settled(lambda a: a[0]["check_error"] is not None and not a[0]["checking"])
    assert accounts[0]["last_successful_check"] == success
    (root / "fail-account-1").unlink()
    key(b"o")
    expect("Work offline")
    settled(lambda a: a[0]["work_offline"])
    offline_calls = calls(1)
    key(b"s")
    expect("Work offline is enabled. Turn it off before Sync now")
    accounts = settled(lambda a: not a[0]["checking"])
    assert calls(1) == offline_calls
    assert accounts[0]["last_successful_check"] == success
    # Resume cannot silently enable networking.
    key(b"b")
    expect("Background active - b Pause")
    accounts = settled(lambda a: not a[0]["paused"] and a[0]["work_offline"])
    assert calls(1) == offline_calls
    key(b"b")
    expect("Paused - b Resume")
    # Online cannot silently resume background work.
    key(b"o")
    expect("Online - o works offline")
    accounts = settled(lambda a: a[0]["paused"] and not a[0]["work_offline"])
    assert not accounts[1]["paused"] and not accounts[1]["work_offline"]
    # Pending and overview expose the same account-specific mode.
    key(b"P")
    expect("PENDING WORK / OFFLINE PINS")
    expect("Paused - b Resume")
    key(b"P")
    expect("Account 1/2:")
    key(b"A")
    expect("ACCOUNTS OVERVIEW")
    expect("Paused - b Resume")
    key(b"2")
    expect("Selected account 2/2: account-2@example.test")
    key(b"s")
    accounts = settled(lambda a: a[1]["last_successful_check"] is not None and not a[1]["checking"])
    assert accounts[0]["paused"] and not accounts[1]["paused"]
    assert calls(2) > 0
    # Small browsing view must retain mode and successful-check state.
    key(b"1\r")
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 16, 80, 0, 0))
    os.killpg(process.pid, signal.SIGWINCH)
    expect("Paused - b Resume")
    expect("Last successful check")
    key(b"b")
    expect("Background active - b Pause")
    settled(lambda a: not a[0]["paused"] and not a[0]["work_offline"])
    key(b"q")
    assert process.wait(timeout=5) == 0
finally:
    if process.poll() is None:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=5)
    os.close(master)
