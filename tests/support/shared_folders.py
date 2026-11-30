"""Real PTY regression for shared navigation, account isolation and permissions."""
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
runtime = root / "runtime"
runtime.mkdir(mode=0o700)
env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / "state"),
           SYNCJETTY_OPENER_ROOT=str(root))
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 160, 0, 0))
process = subprocess.Popen([executable, "--exact", "keyboard_onboarding_browsing_and_restart_on_real_terminal", "--nocapture"],
                           stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)
os.close(slave)
buffer = b""


def expect(text):
    global buffer
    needle = text.encode()
    deadline = time.monotonic() + 12
    while needle not in buffer:
        if time.monotonic() >= deadline:
            raise AssertionError(f"Missing visible {text!r}; terminal tail: {buffer[-7000:]!r}")
        if select.select([master], [], [], 0.1)[0]:
            try:
                data = os.read(master, 65536)
            except OSError as error:
                if error.errno == errno.EIO:
                    raise AssertionError(f"TUI exited before {text!r}: {buffer[-7000:]!r}") from error
                raise
            if not data:
                raise AssertionError(f"TUI EOF before {text!r}")
            buffer += data
    buffer = buffer[buffer.index(needle) + len(needle):]


def key(data):
    global buffer
    while select.select([master], [], [], 0)[0]:
        os.read(master, 65536)
    buffer = b""
    os.write(master, data)


def resize(rows, columns):
    global buffer
    buffer = b""
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
    os.killpg(process.pid, signal.SIGWINCH)

def settled():
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        with socket.socket(socket.AF_UNIX) as control:
            control.connect(str(runtime / "syncjetty/control.sock"))
            control.sendall(b'"Snapshot"\n')
            def exact(size):
                data = b""
                while len(data) < size:
                    chunk = control.recv(size - len(data))
                    if not chunk:
                        raise AssertionError("Incomplete public status response")
                    data += chunk
                return data
            response = b""
            while True:
                size = struct.unpack(">I", exact(4))[0]
                if not size:
                    break
                response += exact(size)
        snapshot = json.loads(response)["Ok"]
        if not any(listing["state"] == "Loading" for account in snapshot["accounts"] for listing in account["listings"]):
            return
        time.sleep(0.02)
    raise AssertionError("Discovery did not settle before account connection")


try:
    expect("No connected accounts")
    key(b"c")
    expect("Authorizing:")
    key(b"\x1b")
    expect("Authorization cancelled")
    key(b"c")
    expect("Google is unavailable")
    key(b"c")
    expect("PENDING ACTIVATION")
    expect("My Drive plus Shared with you folders")
    key(b"m\x15" + str(root / "shared-drive").encode() + b"\r")
    key(b"y")
    expect("Documents")
    key(b"h")
    expect("Folder: Shared with you")
    expect("owner@example.test")
    expect("Can edit and add children")
    expect("> [folder] Shared writable")
    key(b"\r")
    expect("Folder: Shared with you / Shared writable")
    expect("> [folder] Shared nested")
    key(b"\r")
    expect("> [file] shared-note.txt")
    key(b"\x7f")
    expect("> [folder] Shared nested")
    key(b"\x7f")
    expect("> [folder] Shared writable")
    key(b"\x1b[B")
    expect("Read-only; pin later")
    expect("Ask owner for edit/add permission")
    expect("> [folder] Shared read-only")
    resize(10, 80)
    expect("alice@example.test")
    expect("Ask owner for edit/add permission")
    expect("owner@example.test")
    expect("> [folder] Shared read-only")
    key(b"\r")
    expect("> [folder] Shared nested")
    key(b"\x7f")
    expect("> [folder] Shared writable")
    key(b"\x7f")
    expect("> [folder] Shared writable")
    resize(48, 160)
    expect("Folder: Shared with you | stable ID: syncjetty:shared-with-you")
    key(b"h")
    expect("Folder: My Drive")
    expect("Permissions unknown")
    expect("Documents")
    key(b"h\r")
    expect("Folder: Shared with you / Shared writable")
    expect("Shared nested")
    # A newly connected account starts at My Drive; returning to Alice keeps
    # Alice's shared-folder breadcrumb instead of borrowing Bob's root.
    settled()
    key(b"c")
    expect("Account authorized. Review activation")
    key(b"\t")
    expect("bob@example.test")
    expect("PENDING ACTIVATION")
    key(b"\t")
    expect("alice@example.test")
    expect("Folder: Shared with you / Shared writable")
    expect("Shared nested")
    key(b"h")
    expect("Folder: My Drive")
    expect("Documents")
    key(b"q")
    process.wait(timeout=8)
    assert process.returncode == 0, process.returncode
    print("Observed shared PTY navigation, nested enter/backspace, account isolation, owners, capability advice, and narrow-screen selected names")
finally:
    if process.poll() is None:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait()
    os.close(master)
