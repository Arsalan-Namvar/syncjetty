"""Exercise actual TUI keys and mounted shortcut traversal with isolated state."""
import fcntl
import os
import pathlib
import pty
import select
import struct
import subprocess
import sys
import termios
import time

executable, directory = sys.argv[1:]
root = pathlib.Path(directory)
for name in ("runtime", "data", "config"):
    (root / name).mkdir(mode=0o700)
(root / "bin").mkdir()
opener = root / "bin" / "xdg-open"
opener.write_text('#!/bin/sh\nprintf "%s\\n" "$1" >> "$SYNCJETTY_SHORTCUT_ROOT/opened"\n')
opener.chmod(0o700)
env = dict(
    os.environ,
    XDG_RUNTIME_DIR=str(root / "runtime"),
    XDG_STATE_HOME=str(root / "state"),
    XDG_DATA_HOME=str(root / "data"),
    XDG_CONFIG_HOME=str(root / "config"),
    SYNCJETTY_SHORTCUT_ROOT=str(root),
    SYNCJETTY_SHORTCUT_CHILD="1",
    PATH=str(root / "bin") + os.pathsep + os.environ["PATH"],
)
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 180, 0, 0))
process = subprocess.Popen(
    [executable, "--exact", "shortcut_tui_enter_follows_folder_and_p_pins_target", "--nocapture"],
    env=env, stdin=slave, stdout=slave, stderr=slave,
)
os.close(slave)
buffer = b""


def drain():
    global buffer
    if select.select([master], [], [], 0.1)[0]:
        try:
            data = os.read(master, 65536)
        except OSError as error:
            raise AssertionError(("PTY child exited unexpectedly", process.poll(), buffer[-8000:])) from error
        if not data:
            raise AssertionError(("PTY closed", process.poll(), buffer[-8000:]))
        buffer += data


def expect(text):
    global buffer
    expected = text.encode()
    deadline = time.monotonic() + 8
    while expected not in buffer:
        if time.monotonic() > deadline:
            raise AssertionError((text, buffer[-8000:]))
        drain()
    buffer = buffer[buffer.index(expected) + len(expected):]


try:
    expect("folder-link")
    os.write(master, b"p")
    deadline = time.monotonic() + 8
    while not (root / "pinned").exists():
        if time.monotonic() > deadline:
            raise AssertionError(("p did not pin the shortcut target", buffer[-8000:]))
        drain()
    os.write(master, b"\r")
    expect("child-exact.bin")
    # A real filesystem read follows the mounted symlink, independently of TUI text.
    link = root / "mount" / "folder-link"
    assert link.is_symlink(), link
    assert ".syncjetty-targets" in os.readlink(link), os.readlink(link)
    assert (link / "child-exact.bin").read_bytes() == b"target bytes\0not shortcut metadata\xff\n"
    os.write(master, b"\r")
    deadline = time.monotonic() + 8
    while not (root / "opened").exists():
        if time.monotonic() > deadline:
            raise AssertionError(("Enter did not open ordinary shortcut child", buffer[-8000:]))
        drain()
    child_path = root / "mount" / ".syncjetty-targets" / "folder-link" / "child-exact.bin"
    assert (root / "opened").read_text().splitlines() == [str(child_path)]
    assert child_path.read_bytes() == b"target bytes\0not shortcut metadata\xff\n"
    (root / "open-native").touch()
    deadline = time.monotonic() + 8
    while not (root / "native-opened").exists():
        if time.monotonic() > deadline:
            raise AssertionError(("Mounted native shortcut opening did not finish", buffer[-8000:]))
        drain()
    assert (root / "mount" / "native-link").is_symlink()
    assert (root / "opened").read_text().splitlines() == [
        str(child_path), "https://docs.google.com/document/d/native/edit", "https://docs.google.com/document/d/native/edit",
        "https://docs.google.com/document/d/native-child/edit", "https://docs.google.com/document/d/native-child/edit",
    ]
    os.write(master, b"q")
    process.wait(timeout=5)
    assert process.returncode == 0, buffer[-8000:]
    print("Actual PTY p pinned exact My Drive target bytes; Enter opened an internal shortcut child through its mounted portal; native mounted shortcuts opened validated URLs and rejected an external symlink.")
finally:
    if process.poll() is None:
        os.write(master, b"q")
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
    os.close(master)
