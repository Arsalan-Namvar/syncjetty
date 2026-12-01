"""Four-account acceptance through the real keyboard TUI, IPC and mounted files."""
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
exercise_fuse = os.environ.get("SYNCJETTY_SKIP_FUSE") != "1"


def launch():
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 180, 0, 0))
    process = subprocess.Popen([executable, "--exact", "four_accounts_are_independent_on_real_terminal", "--nocapture"],
                               stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)
    os.close(slave)
    return master, process


master, process = launch()
buffer = b""


def expect(text, regex=False):
    global buffer
    needle = re.compile(text.encode() if regex else re.escape(text.encode()))
    deadline = time.monotonic() + 5
    while not needle.search(buffer):
        if time.monotonic() >= deadline:
            raise AssertionError(f"Missing visible {text!r}: {buffer[-10000:]!r}")
        if select.select([master], [], [], .05)[0]:
            try:
                part = os.read(master, 65536)
            except OSError as error:
                if error.errno == errno.EIO:
                    raise AssertionError(f"TUI exited: {buffer[-10000:]!r}") from error
                raise
            if not part:
                raise AssertionError("TUI EOF")
            buffer += part
    match = needle.search(buffer)
    buffer = buffer[match.end():]
    return match.group().decode()


def key(data):
    global buffer
    while select.select([master], [], [], 0)[0]:
        os.read(master, 65536)
    buffer = b""
    os.write(master, data)


def snapshot():
    with socket.socket(socket.AF_UNIX) as control:
        control.connect(str(runtime / "syncjetty/control.sock"))
        control.sendall(b'"Snapshot"\n')

        def exact(size):
            global buffer
            data = b""
            while len(data) < size:
                readable, _, _ = select.select([control, master], [], [], 5)
                if not readable:
                    raise AssertionError("Public status response timed out")
                if master in readable:
                    buffer += os.read(master, 65536)
                if control in readable:
                    part = control.recv(size - len(data))
                    if not part:
                        raise AssertionError("Incomplete public status response")
                    data += part
            return data

        response = b""
        while True:
            size = struct.unpack(">I", exact(4))[0]
            if not size:
                break
            response += exact(size)
    return json.loads(response)["Ok"]


def settled(predicate):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        result = snapshot()
        if predicate(result["accounts"]):
            return result["accounts"]
        time.sleep(.02)
    raise AssertionError(f"Public status did not settle: {result!r}")


def selected(number):
    key(str(number).encode())
    expect(f"Selected account {number}/4: account-{number}@example.test")


def close():
    key(b"q")
    assert process.wait(timeout=5) == 0
    os.close(master)


try:
    expect("No connected accounts")
    for number in range(1, 5):
        account = f"account-{number}"
        mount = root / f"mount-{number}"
        mount.mkdir()
        (root / "browser-account").write_text(account)
        key(b"c")
        if number > 1:
            expect("Account authorized. Review activation")
            key(b"\t")
        expect(f"Account {number}/{number}: {account}@example.test")
        expect("PENDING ACTIVATION")
        expect("permanent and automatic")
        key(b"m\x15" + str(mount).encode() + b"\r")
        expect(f"Mount location (dedicated empty directory): {mount}")
        key(b"b\x15" + str(number).encode() + b"\r")
        expect(f"Evictable cache budget: {number} GiB")
        key(b"y")
        expect("Same folder")
        if exercise_fuse:
            expect("Mounted - U safely unmounts")
        key(b"\r")
        expect("same.txt")
        if exercise_fuse:
            mounted_file = mount / "Same folder" / "same.txt"
            assert mounted_file.read_bytes() == f"{account} bytes\n".encode()
    accounts = settled(lambda accounts: len(accounts) == 4 and all(account["activated"] for account in accounts))
    assert [account["cache_bytes"] for account in accounts] == [1073741824, 2147483648, 3221225472, 4294967296]
    assert len({account["mount_path"] for account in accounts}) == 4
    assert all(account["identity"]["root_id"] == "same-root" for account in accounts)

    key(b"c")
    expect("At most four accounts can be connected")
    assert len(snapshot()["accounts"]) == 4
    key(b"A")
    expect("ACCOUNTS OVERVIEW")
    for number in range(1, 5):
        expect(f"{number}. account-{number}@example.test")
        expect("Progress:")
        expect(r"Last successful check \(Unix seconds\): [0-9]+", regex=True)
    # Compact overview must retain actionable rejection and identity explanations.
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
    os.killpg(process.pid, signal.SIGWINCH)
    key(b"c")
    expect("At most four accounts can be connected")
    selected(3)
    (root / "browser-account").write_text("account-4")
    key(b"r")
    expect("different Google account")
    assert [account["identity"]["id"] for account in snapshot()["accounts"]] == [f"account-{number}" for number in range(1, 5)]
    selected(4)
    key(b"\x1b[F")
    expect("Last successful check (Unix seconds):")
    expect("Other accounts:")
    key(b"\x1b[H")
    expect("Selected account 4/4: account-4@example.test")
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 180, 0, 0))
    os.killpg(process.pid, signal.SIGWINCH)
    selected(2)
    key(b"o")
    expect("Work offline")
    accounts = settled(lambda accounts: accounts[1]["work_offline"])
    assert [account["work_offline"] for account in accounts] == [False, True, False, False]
    if exercise_fuse:
        assert (root / "mount-2/Same folder/same.txt").read_bytes() == b"account-2 bytes\n"
        key(b"U")
        expect("Unmounted - M mounts streamed drive")
        accounts = settled(lambda accounts: accounts[1]["mount"] == "Unmounted")
        assert [account["mount"] for account in accounts] == ["Mounted", "Unmounted", "Mounted", "Mounted"]
        key(b"M")
        expect("Mounted - U safely unmounts")

    selected(3)
    (root / "revoked-account-3").touch()
    key(b"s")
    expect("Authorization paused")
    accounts = settled(lambda accounts: accounts[2]["needs_reconnect"])
    assert [account["needs_reconnect"] for account in accounts] == [False, False, True, False]
    (root / "browser-account").write_text("account-3")
    key(b"r")
    settled(lambda accounts: not accounts[2]["needs_reconnect"])
    expect("Selected account 3/4: account-3@example.test")
    key(b"\x1b[Z")
    expect("Selected account 2/4: account-2@example.test")
    key(b"\t")
    expect("Selected account 3/4: account-3@example.test")
    # Closing the overview preserves the selected account's own folder stack.
    key(b"\r")
    expect("Account 3/4: account-3@example.test")
    expect("Folder: My Drive / Same folder | stable ID: same-folder")
    expect("same.txt")
    key(b"P")
    expect("account-3@example.test")
    key(b"\x1b")
    close()

    master, process = launch()
    buffer = b""
    expect("Account 1/4: account-1@example.test")
    key(b"A")
    expect("ACCOUNTS OVERVIEW")
    selected(2)
    expect("Work offline")
    accounts = settled(lambda accounts: len(accounts) == 4)
    assert [account["work_offline"] for account in accounts] == [False, True, False, False]
    assert [account["cache_bytes"] for account in accounts] == [1073741824, 2147483648, 3221225472, 4294967296]
    assert [account["mount_path"] for account in accounts] == [str(root / f"mount-{number}") for number in range(1, 5)]
    if exercise_fuse:
        settled(lambda accounts: all(account["mount"] == "Mounted" for account in accounts))
        for number in range(1, 5):
            assert (root / f"mount-{number}/Same folder/same.txt").read_bytes() == f"account-{number} bytes\n".encode()
    close()
    print("Observed four browser-connected activation reviews, distinct paths/settings, same remote IDs/names, fifth rejection, account overview/progress/checks, targeted offline/mount/reconnect, selection and restart persistence")
    if not exercise_fuse:
        print("SKIPPED four mounted-drive reads: SYNCJETTY_SKIP_FUSE=1")
finally:
    if process.poll() is None:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait()
        os.close(master)
