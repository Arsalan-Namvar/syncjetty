"""Real PTY confirmation of Keep Drive / Keep Both; Rust checks saved bytes."""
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
           SYNCJETTY_CONFLICT_TUI_CHILD=str(root), SYNCJETTY_CONFLICT_TUI_CHOICE=choice)
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 60, 180, 0, 0))
process = subprocess.Popen(
    [executable, "--exact", "actual_keyboard_tui_applies_keep_drive_and_keep_both_to_real_mounted_files", "--nocapture"],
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


try:
    expect("existing.bin")
    key(b"C")
    expect("LOCAL | name: existing.bin")
    expect("DRIVE | name: existing.bin")
    expect("choice opens a separate confirmation")
    key(choice.encode())
    expect("KEEP DRIVE:" if choice == "d" else "KEEP BOTH:")
    expect("y explicitly confirms THESE states")
    key(b"y")
    expect("No pending conflicts. Unrelated synchronization continues.")
    key(b"q")
    process.wait(timeout=8)
    if process.returncode:
        raise AssertionError(f"Rust byte assertions after actual keyboard {choice} choice failed: {process.returncode}")
finally:
    if process.poll() is None:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=5)
        # Only this isolated child's mount can remain after an abrupt failure.
        subprocess.run(["fusermount3", "-u", "-z", str(root / "drive")], check=False)
    os.close(master)
