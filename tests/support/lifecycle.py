"""Controlled real-daemon/FUSE/PTY acceptance; no Google or desktop credentials."""
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import signal
import struct
import subprocess
import sys
import termios
import time
import uuid

binary, seed_binary, directory = sys.argv[1:]
root = Path(directory).resolve()
runtime = root / "runtime"
runtime.mkdir(mode=0o700)
env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / "state"),
           HOME=str(root / "home"), XDG_CONFIG_HOME=str(root / "config"),
           XDG_DATA_HOME=str(root / "data"), TERM="xterm-256color")
for name in ("home", "config", "data"):
    (root / name).mkdir()
subprocess.run([seed_binary, "--exact", "seed_isolated_background_state", "--nocapture"],
               env=dict(env, SYNCJETTY_LIFECYCLE_SEED=str(root)), check=True, timeout=45)

expected_bytes = {account: b"durable local edit\0\xfe" if account == "alice" else account.encode()
                  for account in ("alice", "bob", "carol", "dave")}


def command(*args, check=True, timeout=10):
    return subprocess.run([binary, *args], env=env, capture_output=True, check=check, timeout=timeout)


def status():
    result = command("status", check=False)
    return json.loads(result.stdout) if result.returncode == 0 else None


def until(predicate, seconds=10):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.05)
    raise AssertionError("lifecycle condition timed out")


def mounted():
    snapshot = status()
    return snapshot if snapshot and len(snapshot["accounts"]) == 4 and all(a["mount"] == "Mounted" for a in snapshot["accounts"]) else None


def assert_recovered():
    snapshot = until(mounted)
    by_id = {a["identity"]["id"]: a for a in snapshot["accounts"]}
    for account_id in ("alice", "bob", "carol", "dave"):
        expected = expected_bytes[account_id]
        assert (root / account_id / "file.bin").read_bytes() == expected
        account = by_id[account_id]
        assert account["work_offline"] and account["paused"]
        assert any(u["entry_id"] == "file" and u["state"] != "Uploaded" for u in account["uploads"])
    assert any(c["entry_id"] == "file" for c in by_id["alice"]["conflicts"])


def start_tui():
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 180, 0, 0))
    process = subprocess.Popen([binary, "tui"], env=env, stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
    os.close(slave)
    return master, process


def expect(master, process, text, seconds=10):
    buffer = b""
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if select.select([master], [], [], 0.1)[0]:
            try:
                buffer += os.read(master, 65536)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
        if text.encode() in buffer:
            return
        if process.poll() is not None:
            break
    raise AssertionError(f"missing TUI {text!r}: {buffer[-6000:]!r}")


def wait_tui_exit(master, process, seconds):
    # A real terminal continuously consumes output. Leaving the PTY unread
    # after a key can block a full redraw before the TUI handles Quit's reply.
    output = bytearray()
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if select.select([master], [], [], 0.05)[0]:
            try:
                output.extend(os.read(master, 65536))
                if len(output) > 16000:
                    del output[:-16000]
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
        if process.poll() is not None:
            assert process.returncode == 0, f"TUI exited {process.returncode}: {bytes(output)!r}"
            return
    raise AssertionError(f"TUI did not exit within {seconds}s; terminal output: {bytes(output)!r}; daemon status: {status()!r}")


daemon = None
tui = None
master = None
service_name = f"syncjetty-acceptance-{uuid.uuid4().hex}.service"
service_started = False
try:
    # The actual program auto-starts its background daemon; q closes only controls.
    master, tui = start_tui()
    expect(master, tui, "Q Quit app")
    assert_recovered()
    os.write(master, b"q")
    wait_tui_exit(master, tui, 5)
    os.close(master)
    master = None
    assert_recovered()
    duplicate = command("daemon", check=False)
    assert duplicate.returncode != 0 and b"already owns" in duplicate.stderr
    # A different runtime socket must still fail the durable-state ownership lock.
    other = root / "other-runtime"
    other.mkdir(mode=0o700)
    duplicate = subprocess.run([binary, "daemon"], env=dict(env, XDG_RUNTIME_DIR=str(other)), capture_output=True, timeout=5)
    assert duplicate.returncode != 0 and b"already owns" in duplicate.stderr
    wait_absent = subprocess.run([binary, "quit", "--wait"], env=dict(env, XDG_RUNTIME_DIR=str(other)), capture_output=True, timeout=5)
    assert wait_absent.returncode == 0
    assert not (other / "syncjetty" / "control.sock").exists(), "quit --wait must never start a daemon"

    with (root / "dave/file.bin").open("rb") as busy:
        refused = command("quit", check=False)
        assert refused.returncode != 0 and b"dave" in refused.stderr and b"remains running" in refused.stderr
        assert status() is not None
        assert busy.read() == b"dave"
        master, tui = start_tui()
        expect(master, tui, "Q Quit app")
        os.write(master, b"Q")
        expect(master, tui, "Quit refused")
        assert tui.poll() is None and status() is not None
    os.write(master, b"Q")
    wait_tui_exit(master, tui, 8)
    os.close(master)
    master = None
    until(lambda: status() is None)
    assert all(not list((root / account).iterdir()) for account in ("alice", "bob", "carol", "dave"))

    daemon = subprocess.Popen([binary, "daemon"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    assert_recovered()
    # Kill only this Popen-owned isolated production daemon, after an actual
    # new mounted write+fsync acknowledgement, while Alice's conflict persists.
    expected_bytes["bob"] = b"acknowledged immediately before daemon crash\0\xfc"
    with (root / "bob/file.bin").open("wb") as saved:
        saved.write(expected_bytes["bob"])
        saved.flush()
        os.fsync(saved.fileno())
    before_crash = status()
    assert any(c["entry_id"] == "file" for c in next(a for a in before_crash["accounts"] if a["identity"]["id"] == "alice")["conflicts"])
    daemon.kill()
    assert daemon.wait(timeout=5) == -signal.SIGKILL
    daemon = None
    until(lambda: status() is None)
    for account_id in expected_bytes:
        try:
            (root / account_id).stat()
        except OSError as error:
            assert error.errno == errno.ENOTCONN, error
        else:
            raise AssertionError("abrupt death must leave the fixture's FUSE mount disconnected")
    # No test-side unmount: the restarted program must recover only its dead
    # approved mounts, retain identities/conflicts, and expose exact saved bytes.
    daemon = subprocess.Popen([binary, "daemon"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    assert_recovered()
    recovered = {a["identity"]["id"]: a for a in status()["accounts"]}
    for account in before_crash["accounts"]:
        retained = recovered[account["identity"]["id"]]
        assert retained["identity"] == account["identity"]
        assert retained["conflicts"] == account["conflicts"]
        assert retained["uploads"] == account["uploads"]
    # A working directory, independently of ordinary open file handles, is busy.
    cwd_process = subprocess.Popen(["sleep", "30"], cwd=root / "dave", env=env)
    try:
        os.kill(daemon.pid, signal.SIGTERM)
        until(lambda: (status() or {}).get("notice", "").startswith("Quit refused"))
        assert daemon.poll() is None
    finally:
        cwd_process.terminate()
        cwd_process.wait(timeout=3)
    os.kill(daemon.pid, signal.SIGTERM)
    assert daemon.wait(timeout=8) == 0
    until(lambda: status() is None)
    daemon = None

    absent = command("quit", "--wait")
    assert absent.returncode == 0 and status() is None
    installed = root / "home/.local/bin/syncjetty"
    packaging = Path(__file__).resolve().parents[2] / "packaging"
    subprocess.run(["sh", str(packaging / "install-user-service.sh"), binary], env=env, check=True, capture_output=True, timeout=5)
    assert subprocess.run([str(installed), "status"], env=env, capture_output=True, timeout=5).returncode != 0
    if os.environ.get("SYNCJETTY_TEST_USER_SERVICE") == "1":
        # Never enable/start/stop the installed service or modify the user's
        # manager environment. Only this unique transient unit is controlled.
        unit = (root / "config/systemd/user/syncjetty.service").read_text()
        service = unit.split("[Service]", 1)[1].split("[Install]", 1)[0]
        properties = []
        for line in service.splitlines():
            line = line.strip()
            if line and not line.startswith("#") and not line.startswith(("ExecStart=", "ExecStop=")):
                properties.append("--property=" + line)
        subprocess.run(["systemd-run", "--user", f"--unit={service_name}",
                        *properties, f"--property=ExecStop={installed} quit --wait",
                        *[f"--setenv={key}={env[key]}" for key in ("XDG_RUNTIME_DIR", "XDG_STATE_HOME", "HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME")],
                        str(installed), "daemon"], check=True, capture_output=True, timeout=10)
        service_started = True
        assert_recovered()
        with (root / "dave/file.bin").open("rb") as busy:
            stop = subprocess.Popen(["systemctl", "--user", "stop", service_name], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            try:
                until(lambda: (status() or {}).get("notice", "").startswith("Quit refused"))
                state = subprocess.run(["systemctl", "--user", "show", service_name, "--property=ActiveState", "--value"], capture_output=True, check=True, timeout=5).stdout.strip()
                assert state == b"deactivating", state
                assert stop.poll() is None, "systemd stop must wait, not kill a refused busy mount"
                assert busy.read() == b"dave"
            finally:
                busy.close()
            assert stop.wait(timeout=10) == 0
        until(lambda: status() is None)
        service_started = False
        subprocess.run(["systemctl", "--user", "reset-failed", service_name], capture_output=True, timeout=5)
        print("Observed isolated rootless user-service start, busy stop refusal, release and safe completion")
    else:
        print("PENDING user-service evidence: rerun with SYNCJETTY_TEST_USER_SERVICE=1")
    print("Observed actual daemon startup, four-account recovery, acknowledged-save/conflict crash recovery, duplicate ownership refusal, q continuity, CLI/TUI Quit refusal/retry and signal refusal")
finally:
    if tui is not None and tui.poll() is None:
        tui.terminate()
        tui.wait(timeout=5)
    if master is not None:
        os.close(master)
    command("quit", check=False)
    if daemon is not None:
        daemon.wait(timeout=8)
    if service_started:
        subprocess.run(["systemctl", "--user", "stop", service_name], capture_output=True, timeout=10)
    subprocess.run(["systemctl", "--user", "reset-failed", service_name], capture_output=True, timeout=5)
