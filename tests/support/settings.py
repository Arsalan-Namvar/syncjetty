"""Opt-in real GTK/AT-SPI + IPC + FUSE acceptance, on each available GDK backend.

Only Google and credential storage are controlled in the Rust child. All widget
operations use the desktop accessibility interfaces; no GTK objects are injected.
Missing accessibility/display/FUSE prerequisites fail an explicitly opted-in run.
"""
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

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib


EXE, DIRECTORY = sys.argv[1:]
BASE = pathlib.Path(DIRECTORY)
GIB = 1024 ** 3
TIMEOUT = 8


def until(description, predicate, timeout=TIMEOUT):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        while GLib.MainContext.default().pending():
            GLib.MainContext.default().iteration(False)
        try:
            value = predicate()
            if value:
                return value
        except (GLib.Error, ConnectionError, FileNotFoundError) as error:
            last = error
        time.sleep(0.04)
    raise AssertionError(f"Timed out: {description}; last transient error: {last}")


def request(root, command="Snapshot"):
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(3)
        stream.connect(str(root / "runtime/syncjetty/control.sock"))
        stream.sendall(json.dumps(command).encode() + b"\n")

        def read_exact(count):
            result = bytearray()
            while len(result) < count:
                part = stream.recv(count - len(result))
                if not part:
                    raise ConnectionError("IPC closed during response")
                result.extend(part)
            return bytes(result)

        chunks = []
        while True:
            count = struct.unpack(">I", read_exact(4))[0]
            if not count:
                break
            chunks.append(read_exact(count))
        response = json.loads(b"".join(chunks))
        assert "Ok" in response, response
        return response["Ok"]


def account(root, identity):
    return next(value for value in request(root)["accounts"] if value["identity"]["id"] == identity)


def wait_account(root, identity, predicate):
    return until(f"{identity} engine state", lambda: (value if predicate(value) else None)
                 if (value := account(root, identity)) else None)


def walk(node, depth=0):
    if node is None or depth > 18:
        return
    yield node
    for index in range(node.get_child_count()):
        yield from walk(node.get_child_at_index(index), depth + 1)


def text(node):
    interface = node.get_text_iface()
    return Atspi.Text.get_text(interface, 0, -1) if interface else node.get_name()


class Window:
    def __init__(self, process):
        self.process = process
        self.root = until("Syncjetty Settings accessible window", self.locate)

    def locate(self):
        assert self.process.poll() is None, "GTK process exited before exposing its window"
        desktop = Atspi.get_desktop(0)
        for app in (desktop.get_child_at_index(i) for i in range(desktop.get_child_count())):
            if app.get_process_id() == self.process.pid:
                for node in walk(app):
                    if node.get_name() == "Syncjetty Settings":
                        return node
        return None

    def find(self, name):
        return until(f"accessible control {name!r}", lambda: next(
            (node for node in walk(self.root) if (node.get_name() == name or node.get_description() == name)
             and node.get_role() != Atspi.Role.TABLE_CELL
             and (name not in ("Mount location", "Cache budget (GiB)") or node.get_editable_text_iface())), None))

    def click(self, name):
        def activate():
            node = self.find(name)
            if not node.get_state_set().contains(Atspi.StateType.SENSITIVE):
                return False
            action = node.get_action_iface()
            assert action and action.get_n_actions(), f"{name!r} has no accessible action"
            assert action.do_action(0), f"Accessible action failed: {name!r}"
            return True
        until(f"enabled action {name!r}", activate)

    def fill(self, name, value):
        node = self.find(name)
        editable = node.get_editable_text_iface()
        assert editable, f"{name!r} does not expose editable text"
        assert Atspi.EditableText.set_text_contents(editable, str(value)), f"Failed to fill {name!r}"
        try:
            until(f"entry {name!r} reads back", lambda: text(self.find(name)) == str(value))
        except AssertionError as error:
            raise AssertionError(f"{name!r}: wanted {value!r}, read {text(self.find(name))!r}") from error

    def check(self, name, checked):
        node = self.find(name)
        if node.get_state_set().contains(Atspi.StateType.PRESSED) != checked:
            self.click(name)
        until(f"{name!r} checked={checked}", lambda:
              self.find(name).get_state_set().contains(Atspi.StateType.PRESSED) == checked)

    def select_account(self, identity):
        email = identity + "@example.test"

        def select_row():
            for node in walk(self.root):
                if email not in node.get_name():
                    continue
                row = node
                while row and row != self.root:
                    parent = row.get_parent()
                    if row.get_role() == Atspi.Role.LIST_ITEM:
                        selection = parent.get_selection_iface()
                        assert selection, "Account list must expose accessible selection"
                        return selection.select_child(row.get_index_in_parent())
                    row = parent
            return False
        until(f"select account {email}", select_row)
        until(f"selected detail heading {email}", lambda:
              email in text(self.find("Selected account")))


    def label_contains(self, label, fragment):
        return until(f"{label!r} contains {fragment!r}", lambda:
                     fragment.lower() in text(self.find(label)).lower())

    def close(self):
        self.click("Close settings")
        assert self.process.wait(timeout=TIMEOUT) == 0, "Closing settings failed"


def launch(env, role, log, terminal=False):
    command = [EXE, "--exact", "graphical_settings_on_real_desktop", "--nocapture"]
    child_env = dict(env, SYNCJETTY_SETTINGS_CHILD=role)
    if terminal:
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 180, 0, 0))
        process = subprocess.Popen(command, env=child_env, stdin=slave, stdout=slave,
                                   stderr=slave, start_new_session=True)
        os.close(slave)
        return process, master
    return subprocess.Popen(command, env=child_env, stdin=subprocess.DEVNULL,
                            stdout=log, stderr=log, start_new_session=True)


def terminal_cache(env, log, expected_budget):
    process, master = launch(env, "tui", log, terminal=True)
    buffer = bytearray()

    def expect(needle):
        target = needle.encode()

        def received():
            if select.select([master], [], [], 0.02)[0]:
                try:
                    buffer.extend(os.read(master, 65536))
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
            assert process.poll() is None, f"TUI exited: {buffer!r}"
            if target in buffer:
                del buffer[:buffer.index(target) + len(target)]
                return True
            return False
        until(f"TUI shows {needle!r}", received)

    try:
        expect("alice@example.test")
        os.write(master, b"B")
        expect(f"Budget: {expected_budget} bytes")
        os.write(master, b"b\x154\r")
        expect(f"Budget: {4 * GIB} bytes")
        os.write(master, b"\x1b")
        expect("Account 1/")
        os.write(master, b"q")
        assert process.wait(timeout=TIMEOUT) == 0
    finally:
        if process.poll() is None:
            os.killpg(process.pid, signal.SIGTERM)
            process.wait(timeout=TIMEOUT)
        os.close(master)


def exercise(backend):
    root = BASE / backend
    root.mkdir()
    (root / "runtime").mkdir(mode=0o700)
    populated = root / "populated"
    populated.mkdir()
    (populated / "keep.txt").write_bytes(b"untouched user contents")
    binary = root / "bin"
    binary.mkdir()
    opener = binary / "xdg-open"
    opener.write_text("#!" + sys.executable + "\nimport os,pathlib,sys\n"
                      "pathlib.Path(os.environ['SYNCJETTY_SETTINGS_ROOT'], 'opened-path').write_text(sys.argv[1])\n")
    opener.chmod(0o700)
    env = dict(os.environ, GDK_BACKEND=backend, GTK_A11Y="atspi", NO_AT_BRIDGE="0",
               XDG_RUNTIME_DIR=str(root / "runtime"), XDG_STATE_HOME=str(root / "state"),
               SYNCJETTY_SETTINGS_ROOT=str(root), PATH=str(binary) + os.pathsep + os.environ["PATH"])
    if backend == "wayland":
        display = pathlib.Path(os.environ["WAYLAND_DISPLAY"])
        env["WAYLAND_DISPLAY"] = str(display if display.is_absolute() else pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / display)
    processes = []
    log_path = root / "desktop.log"
    try:
        with log_path.open("wb") as log:
            daemon = launch(env, "daemon", log)
            processes.append(daemon)
            until("isolated IPC daemon", lambda: request(root))
            window_process = launch(env, "window", log)
            processes.append(window_process)
            window = Window(window_process)

            def authorize(identity):
                (root / "next-identity").write_text(identity)
                window.click("Connect Google")

            authorize("cancel")
            until("authorization pending", lambda: request(root)["authorizing"])
            window.click("Cancel sign-in")
            until("authorization cancellation", lambda: not request(root)["authorizing"])
            window.label_contains("Notice", "cancel")
            assert request(root)["accounts"] == []
            authorize("unavailable")
            window.label_contains("Notice", "unavailable")
            assert request(root)["accounts"] == []
            authorize("alice")
            until("alice connected", lambda: any(a["identity"]["id"] == "alice" for a in request(root)["accounts"]))
            window.select_account("alice")
            # Activation review must expose the actual irreversible-deletion policy.
            until("permanent automatic deletion warning", lambda: any(
                "permanent and automatic" in text(node) for node in walk(window.root)
                if node.get_text_iface()))
            window.fill("Mount location", populated)
            window.fill("Cache budget (GiB)", "2")
            activation = window.find("Activate account")
            if activation.get_state_set().contains(Atspi.StateType.SENSITIVE):
                window.click("Activate account")
                window.label_contains("Action error", "deletion")
            assert not account(root, "alice")["activated"], "Deletion acknowledgement was bypassed"
            window.check("I understand permanent automatic deletion", True)
            window.click("Activate account")
            window.label_contains("Action error", "populated")
            assert not account(root, "alice")["activated"]
            assert (populated / "keep.txt").read_bytes() == b"untouched user contents"
            alice_mount = root / "名前-é-alice-drive"
            window.fill("Mount location", alice_mount)
            window.click("Activate account")
            wait_account(root, "alice", lambda a: a["mount"] == "Mounted")
            assert account(root, "alice")["cache_bytes"] == 2 * GIB
            window.label_contains("Account status", "mounted")
            mounted_file = alice_mount / "file.bin"
            assert until("actual alice streamed bytes", lambda: mounted_file.read_bytes()) == "alice: streamed bytes\0ÿ\n".encode()
            window.click("Open streamed storage")
            until("storage opener received mounted path", lambda: (root / "opened-path").exists())
            assert (root / "opened-path").read_text() == str(alice_mount)

            window.fill("Cache budget (GiB)", "0")
            window.click("Save cache budget")
            window.label_contains("Action error", "positive")
            assert account(root, "alice")["cache_bytes"] == 2 * GIB
            window.fill("Cache budget (GiB)", "3")
            window.click("Save cache budget")
            wait_account(root, "alice", lambda a: a["cache_bytes"] == 3 * GIB)
            # Another real interface observes the same budget and edits it back.
            terminal_cache(env, log, 3 * GIB)
            wait_account(root, "alice", lambda a: a["cache_bytes"] == 4 * GIB)
            until("GTK reflects TUI cache edit", lambda: text(window.find("Cache budget (GiB)")) == "4")

            for identity in ("bob", "carol", "dave"):
                authorize(identity)
                until(f"{identity} connected", lambda: any(a["identity"]["id"] == identity for a in request(root)["accounts"]))
            authorization_log = (root / "authorizations").read_bytes()
            connect = window.find("Connect Google")
            if connect.get_state_set().contains(Atspi.StateType.SENSITIVE):
                authorize("eve")
                window.label_contains("Notice", "four")
            assert len(request(root)["accounts"]) == 4
            assert (root / "authorizations").read_bytes() == authorization_log, "Fifth sign-in reached Google"
            window.select_account("bob")
            bob_mount = root / "bob-drive"
            window.fill("Mount location", bob_mount)
            window.fill("Cache budget (GiB)", "1")
            window.check("I understand permanent automatic deletion", True)
            window.click("Activate account")
            wait_account(root, "bob", lambda a: a["mount"] == "Mounted")
            assert until("actual bob streamed bytes", lambda: (bob_mount / "file.bin").read_bytes()) == b"bob: streamed bytes\0\xc3\xbf\n"
            window.check("Pause background work", True)
            wait_account(root, "bob", lambda a: a["paused"])
            assert not account(root, "alice")["paused"]
            assert account(root, "alice")["cache_bytes"] == 4 * GIB
            assert account(root, "bob")["cache_bytes"] == GIB
            assert not account(root, "carol")["activated"]

            window.select_account("alice")
            (root / "revoked-alice").touch()
            window.click("Sync now")
            wait_account(root, "alice", lambda a: a["needs_reconnect"])
            window.label_contains("Account status", "reconnect")
            (root / "next-identity").write_text("alice")
            window.click("Reconnect Google")
            wait_account(root, "alice", lambda a: not a["needs_reconnect"] and not request(root)["authorizing"])
            assert len(request(root)["accounts"]) == 4
            assert account(root, "alice")["mount_path"] == str(alice_mount)
            assert account(root, "bob")["mount_path"] == str(bob_mount)
            window.click("Safely unmount")
            wait_account(root, "alice", lambda a: a["mount"] == "Unmounted")
            old_mount = alice_mount
            # A previously approved path is not a permanent approval of whatever
            # later occupies that location. Reapprove a new dedicated directory
            # through the real review instead of changing engine state directly.
            (old_mount / "keep.txt").write_bytes(b"new unrelated contents after unmount")
            alice_mount = root / "alice-reapproved-drive"
            window.fill("Mount location", alice_mount)
            window.check("I understand permanent automatic deletion", True)
            window.click("Activate account")
            wait_account(root, "alice", lambda a: a["mount"] == "Mounted" and a["mount_path"] == str(alice_mount))
            assert account(root, "alice")["cache_bytes"] == 4 * GIB
            assert (old_mount / "keep.txt").read_bytes() == b"new unrelated contents after unmount"
            assert not os.path.ismount(old_mount)
            mounted_file = alice_mount / "file.bin"
            assert until("reapproved mount serves account bytes", lambda: mounted_file.read_bytes()) == b"alice: streamed bytes\0\xc3\xbf\n"
            window.click("Safely unmount")
            wait_account(root, "alice", lambda a: a["mount"] == "Unmounted")
            window.click("Mount drive")
            wait_account(root, "alice", lambda a: a["mount"] == "Mounted")

            window.check("Work offline", True)
            wait_account(root, "alice", lambda a: a["work_offline"])
            assert not account(root, "bob")["work_offline"]
            pending = b"durable settings-close pending bytes\0\xff"
            with mounted_file.open("wb") as saved:
                saved.write(pending)
                saved.flush()
                os.fsync(saved.fileno())
            wait_account(root, "alice", lambda a: any(u["state"] != "Uploaded" for u in a["uploads"]))
            window.label_contains("Account status", "Pending uploads: 1")
            window.click("Clean evictable cache")
            assert mounted_file.read_bytes() == pending, "Cache cleanup discarded pending bytes"
            window.close()
            assert daemon.poll() is None, "Closing GTK terminated the daemon"
            assert account(root, "alice")["mount"] == "Mounted"
            assert mounted_file.read_bytes() == pending
            assert any(u["state"] != "Uploaded" for u in account(root, "alice")["uploads"])
            window_process = launch(env, "window", log)
            processes.append(window_process)
            window = Window(window_process)
            window.select_account("alice")
            window.label_contains("Account status", "Pending uploads: 1")
            assert window.find("Work offline").get_state_set().contains(Atspi.StateType.PRESSED)
            assert mounted_file.read_bytes() == pending
            window.close()
            # Shutdown is test cleanup, never an action attributed to closing GTK.
            daemon.send_signal(signal.SIGTERM)
            assert daemon.wait(timeout=TIMEOUT) == 0
        print(f"PASS {backend}: real GTK accessibility, cancellation/recovery, four identities, activation, FUSE bytes, shared TUI/IPC settings, reconnect, close preserves pending bytes")
    except BaseException:
        print("Failure snapshot:", json.dumps(request(root), ensure_ascii=False), file=sys.stderr)
        for name in ("Selected account", "Mount location", "Cache budget (GiB)", "Action error"):
            print("Failure widget:", name, repr(text(window.find(name))), file=sys.stderr)
        if log_path.exists():
            print(log_path.read_text(errors="replace"), file=sys.stderr)
        raise
    finally:
        for process in reversed(processes):
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGTERM)
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait(timeout=3)
        # A failed assertion must not leave the test's real mounts behind.
        for mount in (root / "名前-é-alice-drive", root / "alice-reapproved-drive", root / "bob-drive"):
            if os.path.ismount(mount):
                subprocess.run(["fusermount3", "-u", str(mount)], check=True, timeout=3)


assert os.environ.get("SYNCJETTY_TEST_DESKTOP") == "1", "Desktop acceptance requires explicit opt-in"
assert os.environ.get("DBUS_SESSION_BUS_ADDRESS"), "Desktop acceptance requires a user D-Bus session"
assert pathlib.Path("/dev/fuse").exists(), "Desktop acceptance requires /dev/fuse and mount permission"
Atspi.init()
Atspi.set_timeout(1000, 3000)
backends = []
if os.environ.get("WAYLAND_DISPLAY"):
    backends.append("wayland")
if os.environ.get("DISPLAY"):
    backends.append("x11")
assert backends, "Desktop acceptance requires WAYLAND_DISPLAY and/or DISPLAY; no display was skipped"
for backend in backends:
    exercise(backend)
