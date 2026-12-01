"""Drive shortcut deletion choices through the real keyboard TUI and IPC."""
import errno
import fcntl
import os
import pathlib
import pty
import select
import signal
import struct
import subprocess
import sys
import termios
import time

executable, directory, choice = sys.argv[1:]
root = pathlib.Path(directory)
runtime = root / "runtime"
runtime.mkdir(mode=0o700)
env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / "state"),
           SYNCJETTY_SHORTCUT_DELETION_TUI_CHILD=str(root),
           SYNCJETTY_SHORTCUT_DELETION_TUI_CHOICE=choice)
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 60, 220, 0, 0))
process = subprocess.Popen(
    [executable, "--exact", "actual_keyboard_tui_resolves_shortcut_deletion_with_reviewed_target_ids", "--nocapture"],
    stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True,
)
os.close(slave)
buffer = b""


def expect(text):
    global buffer
    needle = text.encode()
    deadline = time.monotonic() + 12
    while needle not in buffer:
        if time.monotonic() >= deadline:
            raise AssertionError(f"Missing visible {text!r}; terminal tail: {buffer[-10000:]!r}")
        if select.select([master], [], [], 0.1)[0]:
            try:
                data = os.read(master, 65536)
            except OSError as error:
                if error.errno == errno.EIO:
                    raise AssertionError(f"TUI exited before {text!r}: {buffer[-10000:]!r}") from error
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


try:
    expect("C conflicts")
    key(b"C")
    expect("DELETION VERSUS EDIT")
    expect("LOCAL | name: original-link")
    expect("DRIVE | name: edited-remote-link")
    expect("SHORTCUT TARGETS | local intent: target | reviewed Drive target: new-target")
    expect("Target files and folders are never deleted or rewritten.")
    key(b"f")
    expect("SHORTCUT TARGETS | local intent: target | reviewed Drive target: new-target")
    expect("Target files and folders are never deleted or rewritten.")
    key(choice.encode())
    expect("DELETE BOTH:" if choice == "x" else "KEEP EDITED FILE ON BOTH:")
    expect("y explicitly confirms THESE states")
    key(b"\x1b")
    expect("choice opens a separate confirmation")
    key(choice.encode())
    expect("y explicitly confirms THESE states")
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 10, 72, 0, 0))
    os.killpg(process.pid, signal.SIGWINCH)
    expect("approval disabled")
    key(b"y")
    expect("approval disabled")
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 60, 220, 0, 0))
    os.killpg(process.pid, signal.SIGWINCH)
    expect("SHORTCUT TARGETS | local intent: target | reviewed Drive target: new-target")
    expect("Target files and folders are never deleted or rewritten.")
    expect("DELETE BOTH:" if choice == "x" else "KEEP EDITED FILE ON BOTH:")
    expect("y explicitly confirms THESE states")
    key(b"y")
    expect("No pending conflicts. Unrelated synchronization continues.")
    key(b"q")
    process.wait(timeout=8)
    if process.returncode:
        raise AssertionError(f"Rust shortcut state/target assertions failed: {process.returncode}")
finally:
    if process.poll() is None:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=5)
        subprocess.run(["fusermount3", "-u", "-z", str(root / "drive")], check=False)
    os.close(master)
