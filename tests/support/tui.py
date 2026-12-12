"""PTY acceptance: real TUI/IPC/SQLite/FUSE, controlled Drive and isolated opener.

The opener proves mounted-file reads, not default desktop application behavior.
Set SYNCJETTY_SKIP_FUSE=1 only for an explicitly metadata-only CI run.
"""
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

executable, directory = sys.argv[1:]
root = pathlib.Path(directory)
runtime = root / "runtime"
runtime.mkdir(mode=0o700)
populated = root / "populated"
populated.mkdir()
(populated / "keep.txt").write_bytes(b"untouched user contents")
fixture_bin = root / "bin"
fixture_bin.mkdir()
opener = fixture_bin / "xdg-open"
opener.write_text("#!" + sys.executable + "\n" + '''import os, pathlib, sys
path = pathlib.Path(sys.argv[1])
contents = path.read_bytes()
assert contents == b"streamed bytes\\0not metadata\\n", contents
root = pathlib.Path(os.environ["SYNCJETTY_OPENER_ROOT"])
(root / "opened-bytes").write_bytes(contents)
(root / "opened-path").write_text(str(path))
''')
opener.chmod(0o700)
env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / "state"),
           PATH=str(fixture_bin) + os.pathsep + os.environ["PATH"], SYNCJETTY_OPENER_ROOT=str(root))
exercise_fuse = os.environ.get("SYNCJETTY_SKIP_FUSE") != "1"


def launch():
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 160, 0, 0))
    process = subprocess.Popen([executable, "--exact", "keyboard_onboarding_browsing_and_restart_on_real_terminal", "--nocapture"], stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)
    os.close(slave)
    return master, process


def resize(rows, columns):
    global buffer
    while select.select([master], [], [], 0)[0]:
        os.read(master, 65536)
    buffer = b""
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
    os.killpg(process.pid, signal.SIGWINCH)


master, process = launch()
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
    # Discard queued earlier frames so expectations observe the next action.
    while select.select([master], [], [], 0)[0]:
        os.read(master, 65536)
    buffer = b""
    os.write(master, data)


def close():
    key(b"q")
    process.wait(timeout=8)
    if process.returncode:
        raise AssertionError(f"Rust TUI child failed with {process.returncode}")
    os.close(master)


try:
    expect("Syncjetty | My Drive")
    expect("Backspace parent")
    expect("No connected accounts")
    key(b"c")
    expect("Authorizing:")
    key(b"\x1b")
    expect("Authorization cancelled")
    key(b"c")
    expect("Google is unavailable")
    key(b"c")
    expect("PENDING ACTIVATION")
    expect("名前-é-Alice")
    expect("permanent and automatic")
    resize(10, 80)
    expect("approval is disabled")
    key(b"y")
    expect("approval is disabled")
    resize(48, 160)
    expect("PENDING ACTIVATION")
    key(b"m\x15" + str(populated).encode() + b"\r")
    key(b"y")
    expect("Mount location is populated")
    key(b"m\x15" + str(root / "名前-é-drive").encode() + b"\r")
    key(b"b\x152\r")
    expect("Evictable cache budget: 2 GiB")
    key(b"y")
    expect("Loading metadata")
    expect("Documents")
    expect("available (n)")
    key(b"n")
    expect("Complete discovery")
    expect("second-page.txt")
    key(b"\r")
    expect("cloud-only")
    if exercise_fuse:
        expect("Mounted - U safely unmounts")
        key(b"\r")
        expect("read failed:")
        key(b"\r")
        expect("cached: 28 bytes")
        deadline = time.monotonic() + 8
        while not (root / "opened-bytes").exists() and time.monotonic() < deadline:
            time.sleep(0.05)
        assert (root / "opened-bytes").read_bytes() == b"streamed bytes\0not metadata\n"
        assert (root / "opened-path").read_text() == str(root / "名前-é-drive" / "Documents" / "nested.txt")
        mounted_file = root / "名前-é-drive" / "Documents" / "nested.txt"
        # Edit a mounted account without reactivation or changing its mount.
        resize(10, 80)
        key(b"B\x150\r")
        expect("Cache budget must be positive whole GiB")
        key(b"\x158589934592\r")
        expect("Cache budget must be positive whole GiB")
        key(b"\x153\r")
        expect("Budget: 3221225472 bytes")
        expect("Evictable: 28 bytes")
        expect("Protected: 0 bytes")
        key(b"\x1b")
        expect("Account 1/1:")
        resize(48, 160)
        expect("Mounted - U safely unmounts")
        key(b"o")
        expect("Work offline - o reconnects network")
        assert mounted_file.read_bytes() == b"streamed bytes\0not metadata\n"
        with mounted_file.open("rb", buffering=0) as held:
            key(b"E")
            expect("Retained in use: 28 bytes")
            assert held.read() == b"streamed bytes\0not metadata\n"
        key(b"E")
        expect("Evictable: 0 bytes")
        expect("Protected: 0 bytes")
        key(b"\x1b")
        expect("Account 1/1:")
        try:
            mounted_file.read_bytes()
        except OSError as error:
            assert error.errno == errno.ENETDOWN, error
        else:
            raise AssertionError("Cleaned cache remained readable offline")
        assert mounted_file.exists(), "Cache cleanup removed the cloud entry"
        key(b"o")
        expect("Online - o works offline")
        assert mounted_file.read_bytes() == b"streamed bytes\0not metadata\n"
        key(b"o")
        expect("Work offline - o reconnects network")
        uncached = root / "名前-é-drive" / "second-page.txt"
        started = time.monotonic()
        try:
            uncached.read_bytes()
        except OSError as error:
            assert error.errno == errno.ENETDOWN, error
        else:
            raise AssertionError("Uncached offline file returned contents")
        assert time.monotonic() - started < 1
        with mounted_file.open("wb") as saved:
            saved.write(b"durable TUI save\0exact bytes\n")
            saved.flush()
            os.fsync(saved.fileno())
        expect("Pending upload")
        key(b"E")
        expect("Protected: 29 bytes")
        assert mounted_file.read_bytes() == b"durable TUI save\0exact bytes\n"
        key(b"\x1b")
        expect("Account 1/1:")
        resize(10, 100)
        expect("Work offline - o reconnects network")
        expect("Pending upload")
        resize(48, 160)
        key(b"o")
        expect("Online - o works offline")
        expect("upload failed: Google is unavailable")
        assert mounted_file.read_bytes() == b"durable TUI save\0exact bytes\n"
        resize(10, 80)
        expect("Pending upload")
        expect("> [file] nested.txt")
        resize(48, 160)
        (root / "authorization-revoked").touch()
        key(b"s")
        expect("Authorization paused")
        resize(10, 100)
        expect("Authorization paused")
        assert mounted_file.read_bytes() == b"durable TUI save\0exact bytes\n"
        key(b"r")
        expect("Online - o works offline")
        resize(48, 160)
        (root / "allow-upload").touch()
        key(b"s")
        expect("Uploaded")
        assert (root / "remote-bytes").read_bytes() == b"durable TUI save\0exact bytes\n"
        (root / "allow-upload").unlink()
        with mounted_file.open("wb") as saved:
            saved.write(b"keep this conflicting local save\n")
            saved.flush()
            os.fsync(saved.fileno())
        expect("upload failed: Google is unavailable")
        (root / "remote-version").write_text("external-edit-v3")
        (root / "allow-upload").touch()
        key(b"s")
        expect("Pending conflict")
        assert mounted_file.read_bytes() == b"keep this conflicting local save\n"
        assert (root / "remote-bytes").read_bytes() == b"durable TUI save\0exact bytes\n"
        key(b"E")
        expect("Protected: 66 bytes")  # saved file plus immutable attempted-upload snapshot
        assert mounted_file.read_bytes() == b"keep this conflicting local save\n"
        assert (root / "remote-bytes").read_bytes() == b"durable TUI save\0exact bytes\n"
        key(b"\x1b")
        expect("Account 1/1:")
        expect("Mounted - U safely unmounts")
        key(b"U")
        expect("Unmounted - M mounts")
        key(b"m\x15" + str(root / "reapproved-drive").encode() + b"\r")
        expect("PENDING ACTIVATION")
        key(b"y")
        expect("Mounted - U safely unmounts")
    key(b"\x1b[B")
    expect("Held from mount:")
    expect("nested.txt")
    key(b"\r")
    expect("> [file] viewport-first.txt")
    resize(10, 80)
    expect("alice@example.test")
    expect("> [file] viewport-first.txt")
    key(b"\x1b[B")
    expect("> [file] viewport-second.txt")
    key(b"\x1b[A")
    expect("> [file] viewport-first.txt")
    key(b"\x7f")
    expect("> [file] nested.txt")
    resize(48, 160)
    expect("nested.txt")
    key(b"\x7f")
    expect("second-page.txt")
    key(b"U")
    expect("Unmounted - M mounts")
    key(b"o")
    expect("Work offline - o reconnects network")
    close()
    master, process = launch()
    buffer = b""
    expect("alice@example.test")
    expect("second-page.txt")
    expect("Work offline - o reconnects network")
    key(b"B")
    expect("Budget: 3221225472 bytes" if exercise_fuse else "Budget: 2147483648 bytes")
    key(b"\x1b")  # Cancel editing without changing persisted budget.
    expect("CACHE SETTINGS | b edit GiB | E clean | Esc back")
    key(b"\x1b")  # Return to the browser.
    expect("Account 1/1:")  # Cache settings also show mode; wait for actual browser exit.
    expect("Work offline - o reconnects network")
    key(b"o")
    expect("Status: Working online.")
    expect("Online - o works offline")
    (root / "discovery-denied").touch()
    key(b"f")
    expect("Discovery paused")
    expect("Fixture access revoked")
    resize(10, 100)
    expect("Discovery paused")
    (root / "discovery-denied").unlink()
    resize(48, 160)
    key(b"f")
    expect("Complete discovery")
    if exercise_fuse:
        expect("Mounted - U safely unmounts")
        expect("Pending conflict")
        key(b"\r")
        expect("Pending conflict")
        assert (root / "reapproved-drive" / "Documents" / "nested.txt").read_bytes() == b"keep this conflicting local save\n"
        key(b"C")
        expect("CONFLICT RESOLUTION")
        expect("LOCAL | name: nested.txt")
        expect("DRIVE | name: nested.txt")
        expect("external-edit-v3")
        key(b"l")
        expect("KEEP LOCAL")
        key(b"\x1b")
        expect("l local / d Drive / b both")
        key(b"d")
        expect("KEEP DRIVE")
        key(b"\x1b")
        expect("l local / d Drive / b both")
        key(b"b")
        expect("KEEP BOTH")
        key(b"\x1b")
        expect("l local / d Drive / b both")
        assert (root / "remote-bytes").read_bytes() == b"durable TUI save\0exact bytes\n"
        resize(10, 80)
        expect("CONFLICT RESOLUTION")
        key(b"l")
        expect("approval disabled")
        key(b"y")
        expect("approval disabled")
        assert (root / "remote-bytes").read_bytes() == b"durable TUI save\0exact bytes\n"
        resize(48, 160)
        expect("KEEP LOCAL")
        (root / "remote-version").write_text("newer-unreviewed-v4")
        (root / "remote-bytes").write_bytes(b"newer unseen Drive edit\n")
        key(b"y")
        expect("newer-unreviewed-v4")
        assert (root / "remote-bytes").read_bytes() == b"newer unseen Drive edit\n"
        assert (root / "reapproved-drive" / "Documents" / "nested.txt").read_bytes() == b"keep this conflicting local save\n"
        key(b"l")
        expect("KEEP LOCAL")
        key(b"y")
        expect("No pending conflicts")
        assert (root / "remote-bytes").read_bytes() == b"keep this conflicting local save\n"
        assert (root / "reapproved-drive" / "Documents" / "nested.txt").read_bytes() == b"keep this conflicting local save\n"
        key(b"C")
    key(b"U")
    expect("Unmounted - M mounts")
    close()
    print("Observed real TUI: cancellation, provider failure, activation review, persistent account cache budget, pagination, held-name metadata browsing, close/restart retention")
    if exercise_fuse:
        print("Real FUSE/TUI evidence: opener retry and exact bytes; durable saves and uploads; persistent conflict after restart; C panel reviewed local/Drive identity and versions; Escape cancelled; 10x80 approval blocked; stale choice refreshed newer Drive state without overwrite; explicit keep-local synchronized exact bytes; safe unmount/remount. Not live Google/default desktop proof.")
        print("Real FUSE/TUI evidence: offline toggle/restart retention, cached bytes and pending saves, prompt ENETDOWN for uncached open, narrow-screen offline/auth pause, browser reconnect control and recovered upload; opener retry, exact remote bytes, persistent conflict; safe unmount/remount. Not live Google or default desktop application proof.")
        print("Real FUSE/TUI cache evidence: 10x80 mounted-budget edit and validation; persisted budget after restart; cleanup reported retained open handles, retained cloud entries, forced offline ENETDOWN and exact online redownload; pending saves and conflicts survived cleanup. Not live Google proof.")
    else:
        print("SKIPPED mounted-file/opener evidence: SYNCJETTY_SKIP_FUSE=1")
finally:
    if process.poll() is None:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait()
        os.close(master)
