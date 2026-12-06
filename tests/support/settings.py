"""Opt-in real GTK/AT-SPI + IPC + FUSE acceptance, on each available GDK backend.

Only Google and credential storage are controlled in the Rust child. All widget
operations use the desktop accessibility interfaces; no GTK objects are injected.
Missing accessibility/display/FUSE prerequisites fail an explicitly opted-in run.
"""
import contextlib
import errno
import fcntl
import json
import os
import pathlib
import pty
import select
import shutil
import signal
import socket
import struct
import subprocess
import sys
import termios
import time

import datetime
import re
import gi

gi.require_version("Atspi", "2.0")
gi.require_version("Gio", "2.0")
from gi.repository import Atspi, Gio, GLib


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


class PrivateBus:
    """An owned bus without the desktop's activatable portal/a11y services."""
    def __init__(self, directory):
        self.directory = pathlib.Path(directory).resolve()
        self.process = None
        self.connection = None
        self.log = None
        self.keep_running = False

    def __enter__(self):
        self.directory.mkdir(mode=0o700)
        config = self.directory / "bus.conf"
        address = "unix:path=" + GLib.uri_escape_string(str(self.directory / "bus"), "/", False)
        config.write_text(f"""<busconfig>
<type>session</type><listen>{GLib.markup_escape_text(address)}</listen><auth>EXTERNAL</auth>
<policy context="default"><allow user="{os.getuid()}"/></policy>
<policy user="{os.getuid()}"><allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/></policy>
</busconfig>""")
        self.log = (self.directory / "bus.log").open("wb")
        try:
            self.process = subprocess.Popen(["dbus-daemon", "--nofork", "--print-address=1", "--config-file=" + str(config)],
                                            stdout=subprocess.PIPE, stderr=self.log, text=True, start_new_session=True)
            assert select.select([self.process.stdout], [], [], TIMEOUT)[0], "Owned D-Bus did not publish its address"
            self.address = self.process.stdout.readline().strip()
            self.process.stdout.close()
            assert self.address and self.process.poll() is None, "Owned D-Bus failed; inspect " + str(self.directory / "bus.log")
            self.connection = Gio.DBusConnection.new_for_address_sync(self.address,
                Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
            self.connection.set_exit_on_close(False)
            return self
        except BaseException:
            self.__exit__(*sys.exc_info())
            raise

    def __exit__(self, *_):
        try:
            if self.connection and not self.connection.is_closed():
                self.connection.close_sync(None)
        finally:
            if self.process and self.process.poll() is None and not self.keep_running:
                self.process.terminate()
                try: self.process.wait(timeout=3)
                except subprocess.TimeoutExpired: self.process.kill(); self.process.wait(timeout=3)
            if self.log:
                self.log.close()


@contextlib.contextmanager
def desktop_accessibility(directory):
    """Share one real, private AT-SPI registry between the observer and GTK."""
    registry = shutil.which("at-spi2-registryd") or next((str(path) for path in (
        pathlib.Path("/usr/lib/at-spi2-registryd"), pathlib.Path("/usr/libexec/at-spi2-registryd"),
        pathlib.Path("/usr/lib/at-spi2-core/at-spi2-registryd")) if os.access(path, os.X_OK)), None)
    assert registry, "Desktop acceptance requires at-spi2-registryd"
    with PrivateBus(directory) as bus, (bus.directory / "registry.log").open("wb") as log:
        variables = dict(AT_SPI_BUS_ADDRESS=bus.address, GTK_A11Y="atspi", NO_AT_BRIDGE="0")
        previous = {name: os.environ.get(name) for name in variables}
        process = subprocess.Popen([registry], env=dict(os.environ, **variables,
            DBUS_SESSION_BUS_ADDRESS=bus.address, XDG_RUNTIME_DIR=str(bus.directory)),
            stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
        initialized = False
        try:
            os.environ.update(variables)
            def ready():
                assert process.poll() is None, "Owned AT-SPI registry exited; inspect " + str(bus.directory / "registry.log")
                return bus.connection.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner",
                    GLib.Variant("(s)", ("org.a11y.atspi.Registry",)), None, Gio.DBusCallFlags.NO_AUTO_START, 1000, None).unpack()[0]
            until("owned AT-SPI registry", ready)
            assert Atspi.init() == 0, "Observer must initialize AT-SPI on the owned bus"
            initialized = True
            Atspi.set_timeout(1000, 3000)
            until("owned AT-SPI desktop", lambda: Atspi.get_desktop(0))
            yield bus
        finally:
            if initialized:
                Atspi.exit()
            if process.poll() is None:
                process.terminate()
                try: process.wait(timeout=3)
                except subprocess.TimeoutExpired: process.kill(); process.wait(timeout=3)
            for name, value in previous.items():
                if value is None: os.environ.pop(name, None)
                else: os.environ[name] = value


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
    def __init__(self, process, capture_dir):
        self.process = process
        self.capture_dir = capture_dir
        self.root = until("Syncjetty Settings accessible window", self.locate)

    def locate(self):
        status = self.process.poll()
        assert status is None, f"GTK process exited before exposing its window (status {status})"
        desktop = Atspi.get_desktop(0)
        for app in (desktop.get_child_at_index(i) for i in range(desktop.get_child_count())):
            if app.get_process_id() == self.process.pid:
                app.set_cache_mask(Atspi.Cache.NONE)
                for node in walk(app):
                    if (node.get_name() == "Syncjetty Settings" and node.get_role() != Atspi.Role.APPLICATION
                            and node.get_state_set().contains(Atspi.StateType.SHOWING)):
                        return node
        return None

    def find(self, name):
        return until(f"accessible control {name!r}", lambda: next(
            (node for node in walk(self.root) if (node.get_name() == name or node.get_description() == name)
             and node.get_role() != Atspi.Role.TABLE_CELL
             and (name not in ("Mount location", "Cache budget (GiB)", "Disconnect export directory") or node.get_editable_text_iface())), None))

    def click(self, name, already_completed=None):
        # AT-SPI do_action only queues GTK activation. Serialize actual daemon
        # controls on their numbered response acknowledgement, not persistence
        # observed through a separate IPC client or a transient toggle state.
        engine_control = name in {
            "Connect Google", "Cancel sign-in", "Retry engine connection", "Activate account", "Reconnect Google",
            "Open streamed storage", "Mount drive", "Safely unmount", "Sync now", "Clean evictable cache", "Save cache budget",
            "Pause background work", "Resume background work", "Work offline", "My Drive", "Shared with you", "Shared Drives",
            "Parent folder", "Refresh folder", "Load more remote entries", "Browse selected folder",
            "Make available offline", "Retry offline download", "Remove offline pin", "Remove retained offline pin",
            "Review disconnect", "Export reviewed pending work", "Disconnect reviewed account",
        } or name.startswith("Review permissions — ") or name.startswith("Refresh folder — ")
        previous = text(self.find("Control result")) if engine_control else None
        previous_error = text(self.find("Action error")) if engine_control else None
        completed_without_action = False
        def activate():
            nonlocal completed_without_action
            if already_completed is not None and already_completed():
                completed_without_action = True
                return True
            node = self.find(name)
            ancestor = node
            while ancestor is not None:
                states = ancestor.get_state_set()
                # GTK4 exposes ENABLED=false even for operable widgets. Its
                # SENSITIVE state reflects each widget's own sensitivity, so
                # include widget ancestors but stop before application/root.
                if not states.contains(Atspi.StateType.SENSITIVE):
                    return False
                if ancestor == self.root:
                    break
                ancestor = ancestor.get_parent()
            action = node.get_action_iface()
            assert action and action.get_n_actions(), f"{name!r} has no accessible action"
            assert action.do_action(0), f"Accessible action failed: {name!r}"
            return True
        until(f"enabled action {name!r}", activate)
        if engine_control and not completed_without_action:
            def completed():
                if already_completed is not None and already_completed():
                    return True
                # Cache-budget validation can reject before any daemon request.
                # A newly displayed local error is an actual completed action,
                # not a successful command; the scenario still asserts its
                # exact error and unchanged durable state.
                error = text(self.find("Action error"))
                if name in {"Save cache budget", "Activate account"} and error != previous_error and error.startswith("Cache budget must be positive"):
                    return True
                current = text(self.find("Control result"))
                return current != previous and current.startswith("Control ") and not current.startswith("Applying control")
            until(f"GTK control completion or local rejection for {name!r}", completed)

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

    def select_item(self, name, inventory="Offline inventory", status="Offline item status"):
        def select_row():
            inventory_node = self.find(inventory)
            for node in walk(inventory_node):
                if node.get_name().split("\n", 1)[0] != name:
                    continue
                row = node
                while row and row != inventory_node:
                    parent = row.get_parent()
                    if row.get_role() == Atspi.Role.LIST_ITEM:
                        return parent.get_selection_iface().select_child(row.get_index_in_parent())
                    row = parent
            return False
        until(f"select offline item {name!r}", select_row)
        self.label_contains(status, name)

    def paused(self, paused):
        self.click("Pause background work" if paused else "Resume background work")
        until("background mode label", lambda: self.find(
            "Resume background work" if paused else "Pause background work").get_state_set().contains(
                Atspi.StateType.PRESSED) == paused)

    def capture(self, backend, name):
        output = os.environ.get("SYNCJETTY_SETTINGS_SCREENSHOTS")
        if not output:
            return
        path = pathlib.Path(output).resolve()
        path.mkdir(parents=True, exist_ok=True)
        # GTK's AT-SPI backend does not implement Component.scroll_to. Use the
        # application's real section navigation and wait for its callback.
        self.click("Show offline availability")
        self.label_contains("Control result", "Offline availability shown")
        # Render the fixture's own GTK tree, never pixels from the user's desktop.
        name = f"ticket-23-{backend}-{name}.png"
        destination = self.capture_dir / name
        error = self.capture_dir / "error"
        error.unlink(missing_ok=True)
        temporary = self.capture_dir / ".request-pending"
        temporary.write_text(name)
        temporary.replace(self.capture_dir / "request")

        def captured():
            assert self.process.poll() is None, "GTK exited during surface capture"
            assert not error.exists(), error.read_text() if error.exists() else ""
            return destination.exists() and destination.stat().st_size > 0

        until("fixture GTK surface rendered", captured)
        destination = pathlib.Path(shutil.copyfile(destination, path / name))
        print(f"SCREENSHOT {destination}", flush=True)


    def label_contains(self, label, fragment):
        return until(f"{label!r} contains {fragment!r}", lambda:
                     fragment.lower() in text(self.find(label)).lower())

    def idle(self):
        # A provider result can be observable before the GTK action response arrives.
        until("GTK acknowledges completed engine action", lambda:
              self.find("Retry engine connection").get_state_set().contains(Atspi.StateType.SENSITIVE))

    def close(self):
        self.click("Close settings")
        assert self.process.wait(timeout=TIMEOUT) == 0, "Closing settings failed"


def launch(env, role, log, terminal=False):
    command = [EXE, "--exact", "graphical_settings_on_real_desktop", "--nocapture"]
    child_env = dict(env, SYNCJETTY_SETTINGS_CHILD=role, RUST_BACKTRACE="1")
    log.write(f"\n--- launching {role} child ---\n".encode())
    log.flush()
    if terminal:
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 180, 0, 0))
        process = subprocess.Popen(command, env=child_env, stdin=slave, stdout=slave,
                                   stderr=slave, start_new_session=True)
        os.close(slave)
        return process, master
    return subprocess.Popen(command, env=child_env, stdin=subprocess.DEVNULL,
                            stdout=log, stderr=log, start_new_session=True)


def stop_fixture_trays(env):
    # Production tray startup deliberately detaches from the daemon's process
    # group and survives daemon loss. Match this fixture's private environment,
    # command and executable; never signal an arbitrary session-bus owner.
    for process in pathlib.Path("/proc").iterdir():
        if not process.name.isdecimal():
            continue
        descriptor = None
        try:
            if process.stat().st_uid != os.getuid():
                continue
            descriptor = os.pidfd_open(int(process.name))
            command = (process / "cmdline").read_bytes().split(b"\0")
            if len(command) != 3 or command[1:] != [b"tray", b""]:
                continue
            executable = process / "exe"
            if (executable.readlink().name != "syncjetty"
                    or not os.path.samefile(os.fsdecode(command[0]), executable)):
                continue
            values = dict(item.split(b"=", 1) for item in (process / "environ").read_bytes().split(b"\0") if b"=" in item)
            if any(values.get(key.encode()) != env[key].encode() for key in
                   ("SYNCJETTY_SETTINGS_ROOT", "XDG_RUNTIME_DIR", "XDG_STATE_HOME")):
                continue
            signal.pidfd_send_signal(descriptor, signal.SIGTERM)
            if not select.select([descriptor], [], [], 3)[0]:
                signal.pidfd_send_signal(descriptor, signal.SIGKILL)
                assert select.select([descriptor], [], [], 3)[0], f"Fixture tray {process.name} did not exit"
        except (FileNotFoundError, ProcessLookupError):
            # A process can exit between enumeration and inspection/signalling.
            pass
        finally:
            if descriptor is not None:
                os.close(descriptor)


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


def terminal_conflict(env, log):
    process, master = launch(env, "tui", log, terminal=True)
    buffer = bytearray()

    def expect(needle):
        target = needle.encode()
        def received():
            if select.select([master], [], [], 0.02)[0]:
                try: buffer.extend(os.read(master, 65536))
                except OSError as error:
                    if error.errno != errno.EIO: raise
            assert process.poll() is None, f"TUI exited: {buffer!r}"
            if target in buffer:
                del buffer[:buffer.index(target) + len(target)]
                return True
            return False
        until(f"TUI conflict shows {needle!r}", received)
    try:
        expect("alice@example.test")
        os.write(master, b"C")
        expect("SHA-256")
        os.write(master, b"d")
        expect("KEEP DRIVE:")
        expect("y explicitly confirms THESE states")
        os.write(master, b"y")
        expect("No pending conflicts")
        os.write(master, b"q")
        assert process.wait(timeout=TIMEOUT) == 0
    finally:
        if process.poll() is None:
            os.killpg(process.pid, signal.SIGTERM); process.wait(timeout=TIMEOUT)
        os.close(master)


def terminal_pin(env, log):
    process, master = launch(env, "tui", log, terminal=True)
    buffer = bytearray()

    def expect(needle):
        def received():
            if select.select([master], [], [], 0.02)[0]:
                try:
                    buffer.extend(os.read(master, 65536))
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
            assert process.poll() is None, repr(buffer)
            if needle.encode() in buffer:
                target = needle.encode()
                del buffer[:buffer.index(target) + len(target)]
                return True
            return False
        until(f"TUI pin state {needle!r}", received)

    try:
        expect("alice@example.test")
        expect("available offline")
        os.write(master, b"u")
        until("TUI unpins GTK file", lambda: not any(p["entry_id"] == "file" for p in account(pathlib.Path(env["SYNCJETTY_SETTINGS_ROOT"]), "alice")["pins"]))
        # Engine persistence precedes the TUI response/render. Its p key toggles
        # based on the displayed snapshot; wait until that surface has consumed
        # the unpin before asking it to pin again.
        expect("file.bin | cached:")
        os.write(master, b"p")
        expect("available offline")
        until("TUI repins completed ordinary file", lambda: available(pathlib.Path(env["SYNCJETTY_SETTINGS_ROOT"]), "file"))
        os.write(master, b"b")
        root = pathlib.Path(env["SYNCJETTY_SETTINGS_ROOT"])
        expect("Paused - b Resume")
        wait_account(root, "alice", lambda a: a["paused"])
        # Pause can interrupt background discovery. Complete a fresh explicit
        # check before asserting cached folder availability with networking off.
        request(root, {"SyncNow": {"account_id": "alice"}})
        wait_account(root, "alice", lambda a: not a["checking"] and
                     all(listing["state"] == "Complete" for listing in a["listings"]))
        os.write(master, b"o")
        expect("Work offline - o reconnects network")
        wait_account(root, "alice", lambda a: a["work_offline"])
        os.write(master, b"q")
        # A PTY is bounded: the TUI redraws periodically and synchronously
        # flushes stdout before polling keys. Keep consuming real output while
        # awaiting shutdown, as a terminal emulator would, rather than blocking
        # on wait() with an unread output queue.
        def exited():
            if select.select([master], [], [], 0.02)[0]:
                try:
                    log.write(os.read(master, 65536))
                    log.flush()
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
            return process.poll() is not None
        until("TUI exits after q", exited)
        assert process.returncode == 0
    finally:
        if process.poll() is None:
            os.killpg(process.pid, signal.SIGTERM)
            process.wait(timeout=TIMEOUT)
        os.close(master)


def pin(root, identity, entry):
    return next((value for value in account(root, identity)["pins"] if value["entry_id"] == entry), None)


def available(root, entry):
    value = pin(root, "alice", entry)
    return value and isinstance(value["state"], dict) and "Available" in value["state"]


def network(root, identity="alice"):
    path = root / "network"
    return [line for line in path.read_text().splitlines() if line.startswith(identity + " ")] if path.exists() else []


def exercise_offline(window, root, env, log, backend, mount):
    # Real mounted reads must be possible while background downloads are held.
    window.paused(True)
    wait_account(root, "alice", lambda a: a["paused"] and not a["checking"])
    window.select_item("on-demand.bin")
    window.click("Make available offline")
    until("paused pin stays queued", lambda: pin(root, "alice", "demand"))
    checks = len([line for line in network(root) if " changes " in line])
    window.click("Sync now")
    wait_account(root, "alice", lambda a: not a["checking"] and a["last_successful_check"] is not None)
    until("explicit paused check reaches provider", lambda: len([line for line in network(root) if " changes " in line]) > checks)
    assert not any("download demand" in line for line in network(root)), "Paused background pin downloaded contents"
    window.label_contains("Account status", "Last successful check")
    before = len([line for line in network(root) if " download demand" in line])
    assert (mount / "on-demand.bin").read_bytes() == b"alice/demand: offline bytes\0\xc3\xbf\n"
    assert len([line for line in network(root) if " download demand" in line]) == before + 1
    window.label_contains("Offline item status", "available offline")
    assert account(root, "alice")["paused"], "On-demand open resumed background work"
    window.click("Remove offline pin")
    until("on-demand file unpinned", lambda: pin(root, "alice", "demand") is None)

    window.select_item("Archive")
    window.click("Make available offline")
    window.label_contains("Offline item status", "future ordinary-file descendants")
    assert not available(root, "archive"), "Queued folder intent claimed offline completion"
    window.paused(False)
    until("folder pinned with exact completed contents", lambda: available(root, "archive"))
    assert (mount / "Archive/leaf.bin").read_bytes() == b"alice/leaf: offline bytes\0\xc3\xbf\n"
    window.label_contains("Offline item status", "1/1 ordinary files available")
    (root / "future").touch()
    window.click("Sync now")
    until("future descendant automatically protected and downloaded", lambda:
          any(e["entry_id"] == "future" and "Available" in e["state"] for e in pin(root, "alice", "archive")["progress"]["entries"]))
    assert (mount / "Archive/future.bin").read_bytes() == b"alice/future: offline bytes\0\xc3\xbf\n"
    window.label_contains("Offline item status", "2/2 ordinary files available")

    window.select_item("Target shortcut")
    window.click("Make available offline")
    until("shortcut target pinned", lambda: available(root, "link"))
    assert (mount / "Target shortcut").read_bytes() == b"alice/target: offline bytes\0\xc3\xbf\n"
    assert any("alice shortcut link" == line for line in network(root))
    window.label_contains("Offline item status", "originating account")

    window.select_item("Mixed exceptions")
    window.click("Make available offline")
    until("recursive pin records native, permission and cycle exceptions", lambda:
          (value := pin(root, "alice", "mixed")) and value["progress"] and
          {"doc", "denied", "cycle"}.issubset({e["entry_id"] for e in value["progress"]["exceptions"]}))
    window.label_contains("Offline item status", "browser only")
    window.label_contains("Offline item status", "permission")
    window.label_contains("Offline item status", "cycle")
    assert not available(root, "mixed")
    assert not any("download doc" in line for line in network(root)), "Native document exported as offline file"
    window.click("Browse selected folder")
    window.select_item("Browser document")
    window.label_contains("Offline item status", "browser only")
    assert not window.find("Make available offline").get_state_set().contains(Atspi.StateType.SENSITIVE)
    window.click("Parent folder")

    (root / "low-space").touch()
    window.select_item("low-space.bin")
    window.click("Make available offline")
    until("low space retained as pin failure", lambda:
          (value := pin(root, "alice", "space")) and "Error" in value["state"])
    window.label_contains("Offline item status", "space")
    window.label_contains("Account status", "space")
    assert not any("download space" in line for line in network(root)), "Low-space download was admitted"
    window.paused(True)
    (root / "low-space").unlink()
    window.click("Retry offline download")
    # A paused retry acknowledges intent but retains the previous download error
    # until actual work resumes. Wait for this GTK control's daemon response,
    # not a transient Queued state or AT-SPI's asynchronous action submission.
    window.label_contains("Control result", "Offline retry accepted for space")
    window.paused(False)
    until("space-recovered pin completed", lambda: available(root, "space"))

    (root / "hold-download").touch()
    window.select_item("slow.bin")
    window.click("Make available offline")
    window.label_contains("Offline item status", "downloading")
    window.label_contains("Offline item status", "5/")
    assert not available(root, "slow")
    # GTK remains usable, and an external budget update cannot replace an edit.
    window.fill("Cache budget (GiB)", "7")
    request(root, {"SetCacheBudget": {"account_id": "alice", "cache_bytes": 5 * GIB}})
    window.label_contains("Cache budget edit status", "unsaved")
    assert text(window.find("Cache budget (GiB)")) == "7", "Refresh erased the user's active edit"
    (root / "hold-download").unlink()
    until("slow transfer completed", lambda: available(root, "slow"))
    window.label_contains("Offline item status", "available offline")
    window.click("Save cache budget")
    wait_account(root, "alice", lambda a: a["cache_bytes"] == 7 * GIB)

    window.select_item("file.bin")
    window.click("Make available offline")
    until("ordinary pin complete", lambda: available(root, "file"))
    terminal_pin(env, log)
    # External TUI mode changes must reach the GTK snapshot before reading or
    # conditionally toggling its native controls.
    window.label_contains("Account status", "Work offline")
    until("GTK reflects external pause", lambda:
          window.find("Resume background work").get_state_set().contains(Atspi.StateType.PRESSED))
    window.label_contains("Offline item status", "available offline")
    assert window.find("Resume background work").get_state_set().contains(Atspi.StateType.PRESSED)
    window.check("Work offline", True)
    wait_account(root, "alice", lambda a: a["work_offline"] and not a["checking"])
    assert not window.find("Sync now").get_state_set().contains(Atspi.StateType.SENSITIVE)
    window.label_contains("Sync availability", "Work offline")
    # Allow already-started requests to settle; then prove exact local reads and
    # no provider calls, including from the shortcut's mount path.
    observed = [None, time.monotonic()]
    def settled():
        current = network(root)
        if current != observed[0]:
            observed[:] = [current, time.monotonic()]
        return time.monotonic() - observed[1] > 0.6
    until("already-started provider calls settled", settled)
    before = network(root)
    window.click("Clean evictable cache")
    assert (mount / "file.bin").read_bytes() == b"alice: streamed bytes\0\xc3\xbf\n"
    assert (mount / "Archive/future.bin").read_bytes() == b"alice/future: offline bytes\0\xc3\xbf\n"
    assert (mount / "Target shortcut").read_bytes() == b"alice/target: offline bytes\0\xc3\xbf\n"
    # Unpinning both kinds is retention-only. Repinning completed cached targets
    # while offline must preserve exact bytes without any provider operation.
    window.select_item("Target shortcut")
    window.click("Remove offline pin")
    until("shortcut unpinned", lambda: pin(root, "alice", "link") is None)
    assert (mount / "Target shortcut").read_bytes() == b"alice/target: offline bytes\0\xc3\xbf\n"
    window.click("Make available offline")
    until("cached shortcut repinned offline", lambda: available(root, "link"))
    window.select_item("Archive")
    window.click("Remove offline pin")
    until("folder unpinned", lambda: pin(root, "alice", "archive") is None)
    window.click("Make available offline")
    until("cached folder repinned offline", lambda: available(root, "archive"))
    try:
        (mount / "on-demand.bin").read_bytes()
        raise AssertionError("Evicted uncached offline open returned contents")
    except OSError:
        pass
    assert network(root) == before, "Work offline allowed new provider access"
    assert not any("MUTATION" in line for line in network(root)), "Cache eviction mutated remote contents"
    state = account(root, "alice")
    assert state["cache_usage"]["protected_bytes"] > 0
    window.label_contains("Account status", "protected")
    window.select_item("Mixed exceptions")
    window.capture(backend, "offline-pins")
    window.check("Work offline", False)
    wait_account(root, "alice", lambda a: not a["work_offline"])
    window.paused(False)
    window.fill("Cache budget (GiB)", "4")
    window.click("Save cache budget")
    wait_account(root, "alice", lambda a: a["cache_bytes"] == 4 * GIB)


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
    capture_dir = root / "captures"
    capture_dir.mkdir(mode=0o700)
    env["SYNCJETTY_SETTINGS_CAPTURE_DIR"] = str(capture_dir)
    if backend == "wayland":
        display = pathlib.Path(os.environ["WAYLAND_DISPLAY"])
        env["WAYLAND_DISPLAY"] = str(display if display.is_absolute() else pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / display)
    processes = []
    log_path = root / "desktop.log"
    window = None
    failed = False
    try:
        with log_path.open("wb") as log:
            daemon = launch(env, "daemon", log)
            processes.append(daemon)
            until("isolated IPC daemon", lambda: request(root))
            window_process = launch(env, "window", log)
            processes.append(window_process)
            window = Window(window_process, capture_dir)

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
            (root / "large-inventory").touch()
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
            until("large controlled inventory discovered", lambda: any(len(listing["entries"]) >= 2000 for listing in account(root, "alice")["listings"]))
            window.click("Show offline availability")
            assert window.find("Offline inventory").get_child_count() <= 100, "GTK materialized the entire inventory"
            window.click("Next inventory page")
            window.label_contains("Offline folder status", "101–200")
            window.fill("Cache budget (GiB)", "6")
            window.click("Previous inventory page")
            assert text(window.find("Cache budget (GiB)")) == "6", "Inventory refresh reset an active edit"
            window.fill("Cache budget (GiB)", "2")
            window.click("Save cache budget")
            wait_account(root, "alice", lambda a: a["cache_bytes"] == 2 * GIB)
            (root / "large-inventory").unlink()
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
            exercise_offline(window, root, env, log, backend, alice_mount)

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
            assert text(window.find("Cache budget (GiB)")) == "10", "New account lost the 10 GiB default"
            window.fill("Mount location", bob_mount)
            window.fill("Cache budget (GiB)", "1")
            window.check("I understand permanent automatic deletion", True)
            window.click("Activate account")
            wait_account(root, "bob", lambda a: a["mount"] == "Mounted")
            assert until("actual bob streamed bytes", lambda: (bob_mount / "file.bin").read_bytes()) == b"bob: streamed bytes\0\xc3\xbf\n"
            window.paused(True)
            wait_account(root, "bob", lambda a: a["paused"])
            assert not account(root, "alice")["paused"]
            assert account(root, "alice")["cache_bytes"] == 4 * GIB
            assert account(root, "bob")["cache_bytes"] == GIB
            assert not account(root, "carol")["activated"]
            assert not account(root, "bob")["pins"], "Alice's pin intent leaked to another native identity"
            assert not account(root, "bob")["pinned_shortcuts"]

            window.select_account("alice")
            (root / "revoked-alice").touch()
            # Automatic synchronization can discover revoked authorization
            # before GTK dispatches Sync now. In that case the real operation
            # is already blocked and Reconnect is the correct next control;
            # do not wait forever for a button correctly made insensitive.
            window.click("Sync now", already_completed=lambda: account(root, "alice")["needs_reconnect"])
            wait_account(root, "alice", lambda a: a["needs_reconnect"])
            window.label_contains("Account status", "reconnect")
            assert not account(root, "alice")["work_offline"]
            assert not account(root, "bob")["needs_reconnect"], "Alice authorization failure leaked to Bob"
            assert not window.find("Sync now").get_state_set().contains(Atspi.StateType.SENSITIVE)
            window.label_contains("Sync availability", "reconnect")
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

            window.paused(True)
            wait_account(root, "alice", lambda a: a["paused"] and not a["checking"])
            window.click("Sync now")
            wait_account(root, "alice", lambda a: not a["checking"] and
                         all(listing["state"] == "Complete" for listing in a["listings"]))
            window.check("Work offline", True)
            wait_account(root, "alice", lambda a: a["work_offline"])
            assert not account(root, "bob")["work_offline"]
            assert (alice_mount / "Archive/leaf.bin").read_bytes() == b"alice/leaf: offline bytes\0\xc3\xbf\n"
            (root / "low-space").touch()
            try:
                with mounted_file.open("r+b", buffering=0) as blocked:
                    blocked.write(b"must not be acknowledged")
                    os.fsync(blocked.fileno())
                raise AssertionError("Low-space write was acknowledged")
            except OSError as error:
                assert error.errno == errno.ENOSPC, error
            finally:
                (root / "low-space").unlink()
            assert mounted_file.read_bytes() == b"alice: streamed bytes\0\xc3\xbf\n", "Rejected write replaced protected bytes"
            pending = b"durable settings-close pending bytes\0\xff"
            with mounted_file.open("wb") as saved:
                saved.write(pending)
                saved.flush()
                os.fsync(saved.fileno())
            wait_account(root, "alice", lambda a: any(u["state"] != "Uploaded" for u in a["uploads"]))
            window.check("Work offline", False)
            window.click("Sync now")
            window.paused(False)
            wait_account(root, "alice", lambda a: any(isinstance(u["state"], dict) and "Failed" in u["state"] for u in a["uploads"]))
            window.label_contains("Account status", "unavailable")
            assert any(" upload file" in line for line in network(root)), "Pending upload never reached controlled Drive"
            window.paused(True)
            wait_account(root, "alice", lambda a: a["paused"] and not a["checking"])
            window.click("Sync now")
            wait_account(root, "alice", lambda a: not a["checking"] and
                         all(listing["state"] == "Complete" for listing in a["listings"]))
            window.check("Work offline", True)
            wait_account(root, "alice", lambda a: a["work_offline"])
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
            window = Window(window_process, capture_dir)
            window.select_account("alice")
            window.label_contains("Account status", "Pending uploads: 1")
            assert window.find("Work offline").get_state_set().contains(Atspi.StateType.PRESSED)
            assert mounted_file.read_bytes() == pending
            window.select_item("Archive")
            window.label_contains("Offline item status", "2/2 ordinary files available")
            assert (alice_mount / "Archive/future.bin").read_bytes() == b"alice/future: offline bytes\0\xc3\xbf\n"
            window.close()
            # Shutdown is test cleanup, never an action attributed to closing GTK.
            daemon.send_signal(signal.SIGTERM)
            assert daemon.wait(timeout=TIMEOUT) == 0
            # The daemon, not just the adapter window, restarts from durable state.
            daemon = launch(env, "daemon", log)
            processes.append(daemon)
            until("daemon restarted", lambda: request(root))
            window_process = launch(env, "window", log)
            processes.append(window_process)
            window = Window(window_process, capture_dir)
            window.select_account("alice")
            wait_account(root, "alice", lambda a: a["mount"] == "Mounted" and a["work_offline"])
            window.select_item("Archive")
            window.label_contains("Offline item status", "2/2 ordinary files available")
            assert mounted_file.read_bytes() == pending
            assert (alice_mount / "Archive/future.bin").read_bytes() == b"alice/future: offline bytes\0\xc3\xbf\n"
            assert account(root, "alice")["cache_bytes"] == 4 * GIB
            window.select_item("Mixed exceptions")
            window.label_contains("Offline item status", "browser only")
            window.label_contains("Offline item status", "permission")
            window.label_contains("Offline item status", "cycle")
            assert account(root, "bob")["paused"]
            assert (alice_mount / "Target shortcut").read_bytes() == b"alice/target: offline bytes\0\xc3\xbf\n"
            assert available(root, "file") and available(root, "link")
            # Returning to the same folder must clear GTK's row selection as
            # well as the model, so selecting the same row emits a real change.
            window.select_item("file.bin")
            window.click("My Drive")
            window.label_contains("Offline item status", "Select an item")
            window.select_item("file.bin")
            window.click("Remove offline pin")
            until("same-row reselect unpins file", lambda: pin(root, "alice", "file") is None)
            window.click("Make available offline")
            until("same-row reselect repins cached file", lambda: available(root, "file"))
            window.select_item("on-demand.bin")
            window.click("Make available offline")
            until("ordinary retained-pin fixture saved", lambda: pin(root, "alice", "demand") is not None)

            # Real FUSE deletes become hidden durable work, including errors
            # past the first bounded page; no engine state is injected.
            (root / "pending-deletes").touch()
            window.check("Work offline", False)
            wait_account(root, "alice", lambda a: not a["work_offline"])
            window.click("Sync now")
            until("permission-delete fixtures discovered", lambda:
                  all((alice_mount / f"held-delete-{index:02}").exists() for index in range(25)))
            window.check("Work offline", True)
            wait_account(root, "alice", lambda a: a["work_offline"] and not a["checking"])
            for index in range(25):
                (alice_mount / f"held-delete-{index:02}").unlink()
            window.check("Work offline", False)
            wait_account(root, "alice", lambda a: not a["work_offline"])
            window.click("Sync now")
            window.paused(False)
            wait_account(root, "alice", lambda a: sum(
                change["entry_id"].startswith("held-delete-") and change["desired"] is None and
                "permission" in (change["error"] or "").lower() for change in a["namespace_changes"]) == 25)
            window.label_contains("Pending operation details", "held-delete-00")
            window.click("Next pending operations")
            window.label_contains("Pending operation details", "held-delete-20")
            window.label_contains("Pending operation details", "permission")
            assert all(not (alice_mount / f"held-delete-{index:02}").exists() for index in range(25))

            # Positive removal metadata must not strand retained intent: all
            # three kinds remain discoverable and unpinnable without a listing.
            window.paused(True)
            wait_account(root, "alice", lambda a: a["paused"] and not a["checking"])
            (root / "remove-pinned-scope").touch()
            window.click("Sync now")
            wait_account(root, "alice", lambda a: not any(
                entry["id"] in {"demand", "archive", "link"} for listing in a["listings"] for entry in listing["entries"]))
            assert all(pin(root, "alice", identity) is not None for identity in ("demand", "archive", "link"))
            window.check("Work offline", True)
            wait_account(root, "alice", lambda a: a["work_offline"] and not a["checking"])
            for identity in ("demand", "archive", "link"):
                window.select_item(identity, "Retained offline pins", "Retained pin status")
                window.click("Remove retained offline pin")
                until(f"removed-scope {identity} intent cleared", lambda: pin(root, "alice", identity) is None)
            assert "link" not in account(root, "alice")["pinned_shortcuts"]
            window.close()
            daemon.send_signal(signal.SIGTERM)
            assert daemon.wait(timeout=TIMEOUT) == 0
        print(f"PASS {backend}: real GTK/AT-SPI, FUSE exact offline bytes, paused demand, folder future descendants, shortcut isolation, native/permission/cycle exceptions, low space/retry, durable pins/uploads/settings, TUI roundtrip, restart, and onboarding preserved")
    except BaseException:
        failed = True
        # Diagnostics must not replace the triggering exception. In particular,
        # account detail widgets are deliberately absent before first sign-in.
        try:
            print("Failure snapshot:", json.dumps(request(root), ensure_ascii=False), file=sys.stderr)
        except Exception as error:
            print("Failure snapshot unavailable:", repr(error), file=sys.stderr)
        for process in processes:
            print("Failure child:", process.pid, "exit status:", process.poll(), file=sys.stderr)
        if window is not None:
            try:
                nodes = list(walk(window.root))
                for name in ("Notice", "Selected account", "Mount location", "Cache budget (GiB)", "Action error"):
                    node = next((node for node in nodes if node.get_name() == name or node.get_description() == name), None)
                    print("Failure widget:", name, repr(text(node)) if node else "<absent>", file=sys.stderr)
            except Exception as error:
                print("Failure widgets unavailable:", repr(error), file=sys.stderr)
        raise
    finally:
        cleanup_errors = []
        for process in reversed(processes):
            try:
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGTERM)
                    try:
                        process.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait(timeout=3)
            except Exception as error:
                cleanup_errors.append(f"child {process.pid}: {error!r}")
        try:
            stop_fixture_trays(env)
        except Exception as error:
            cleanup_errors.append(f"fixture tray: {error!r}")
        # A failed assertion must not leave the test's real mounts behind.
        for mount in (root / "名前-é-alice-drive", root / "alice-reapproved-drive", root / "bob-drive"):
            try:
                if os.path.ismount(mount):
                    subprocess.run(["fusermount3", "-u", str(mount)], check=True, timeout=3)
            except Exception as error:
                cleanup_errors.append(f"unmount {mount}: {error!r}")
        for error in cleanup_errors:
            print("Cleanup failed:", error, file=sys.stderr)
        if failed or cleanup_errors:
            # Read after child shutdown so panic backtraces and final daemon
            # output are included. Rust retains this private directory on failure.
            try:
                print(f"Child log: {log_path}\n{log_path.read_text(errors='replace')}", file=sys.stderr)
            except Exception as error:
                print("Child log unavailable:", repr(error), file=sys.stderr)
        if cleanup_errors and not failed:
            raise AssertionError("Desktop cleanup failed: " + "; ".join(cleanup_errors))


def conflict_exercise(backend):
    root = BASE / (backend + "-conflicts")
    root.mkdir()
    (root / "runtime").mkdir(mode=0o700)
    (root / "conflict-fixture").touch()
    capture_directory = root / "captures"
    capture_directory.mkdir(mode=0o700)
    mount = root / "drive"
    env = dict(os.environ, GDK_BACKEND=backend, GTK_A11Y="atspi", NO_AT_BRIDGE="0",
               XDG_RUNTIME_DIR=str(root / "runtime"), XDG_STATE_HOME=str(root / "state"),
               SYNCJETTY_SETTINGS_ROOT=str(root), SYNCJETTY_SETTINGS_CAPTURE_DIR=str(capture_directory))
    if backend == "wayland":
        display = pathlib.Path(os.environ["WAYLAND_DISPLAY"])
        env["WAYLAND_DISPLAY"] = str(display if display.is_absolute() else pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / display)

    def record(identity, name, contents=b"baseline", folder=False, rename=True):
        return {"file": {"entry": {"id": identity, "name": name, "mime_type":
                "application/vnd.google-apps.folder" if folder else "application/octet-stream",
                "parents": [] if folder else ["root"], "size": None if folder else str(len(contents)),
                "modified_time": None, "version": "1", "content_revision": None if folder else "content-1",
                "shortcut": None, "access": {"shared_with_me": False, "owners": [], "can_edit": True, "can_add_children": folder}},
                "revision": "etag-1", "can_edit": True, "can_add_children": folder},
                "bytes": list(contents), "trashed": False, "can_rename": rename, "can_download": True}

    remote_path = root / "remote-alice.json"
    day = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d")
    records = {"root": record("root", "My Drive", folder=True)}
    for identity in ("local", "drive", "both", "stale", "stale-local", "delete", "restore", "remote-delete", "permission", "unrelated", "restart", "cross"):
        records[identity] = record(identity, identity + ".txt")
    records["collision"] = record("collision", f"both.txt (Drive conflict {day})", b"existing sibling")
    records["duplicate-a"] = record("duplicate-a", "duplicate.txt", b"first duplicate")
    records["duplicate-b"] = record("duplicate-b", "duplicate.txt", b"second duplicate", rename=False)
    records["invalid"] = record("invalid", "invalid/name", b"invalid inspection", rename=False)

    def save_records(values):
        partial = remote_path.with_suffix(".fixture-partial")
        partial.write_text(json.dumps(values))
        partial.replace(remote_path)

    def remote():
        return json.loads(remote_path.read_text())

    def edit_remote(identity, contents, **changes):
        values = remote()
        item = values[identity]
        version = int(item["file"]["entry"]["version"]) + 1
        item["bytes"] = list(contents)
        item["file"]["entry"].update(size=str(len(contents)), version=str(version), content_revision=f"content-{version}")
        item["file"]["revision"] = f"etag-{version}"
        item.update(changes)
        save_records(values)

    def local_save(identity, contents):
        with (mount / (identity + ".txt")).open("wb") as saved:
            saved.write(contents)
            saved.flush()
            os.fsync(saved.fileno())

    def pending(identity):
        return next((value for value in account(root, "alice")["conflicts"] if value["entry_id"] == identity), None)
    def review_versions(identity, deletion=False):
        expected_revision = remote()[identity]["file"]["revision"]
        expected_generation = next((upload["generation"] for upload in account(root, "alice")["uploads"] if upload["entry_id"] == identity), None)
        previous_error = text(window.find("Action error"))
        window.click("Review versions — " + identity)
        if previous_error:
            until("Review request clears the preceding action error", lambda: not text(window.find("Action error")))
        def current_review():
            conflict = pending(identity)
            review = conflict.get("deletion_review" if deletion else "review") if conflict else None
            if not review:
                return None
            reviewed_remote = review["remote"]["file"] if deletion else review["remote"]
            if reviewed_remote["revision"] != expected_revision:
                return None
            if not deletion and review["local_generation"] != expected_generation:
                return None
            return review
        reviewed = until(f"current reviewed states {identity}", current_review)
        window.label_contains("Reviewed versions — " + identity, "validator: " + expected_revision)
        window.label_contains("Reviewed versions — " + identity, "generation: " + str(reviewed["local_generation"]))
        if reviewed.get("local_digest"):
            window.label_contains("Reviewed versions — " + identity, reviewed["local_digest"])
        conflict = pending(identity)
        window.label_contains("Conflict — " + identity, conflict["reason"])
        until("GTK acknowledges completed Review request", lambda: window.find("Retry engine connection").get_state_set().contains(Atspi.StateType.SENSITIVE))

    def reconnect_conflict(identity):
        window.check("Work offline", False)
        wait_account(root, "alice", lambda a: not a["work_offline"] and not a["checking"] and any(conflict["entry_id"] == identity for conflict in a["conflicts"]))
        until("GTK acknowledges completed online check", lambda: window.find("Sync now").get_state_set().contains(Atspi.StateType.SENSITIVE))


    def make_conflict(identity, remote_name=None):
        assert (mount / (identity + ".txt")).read_bytes() == b"baseline"
        window.check("Work offline", True)
        wait_account(root, "alice", lambda a: a["work_offline"])
        local_save(identity, b"LOCAL " + identity.encode())
        edit_remote(identity, b"DRIVE " + identity.encode())
        if remote_name is not None:
            values = remote(); values[identity]["file"]["entry"]["name"] = remote_name; save_records(values)
        reconnect_conflict(identity)
        review_versions(identity)
        window.label_contains("Reviewed versions — " + identity, "SHA-256")

    def choose(identity, choice):
        window.click(choice + " — " + identity)
        window.label_contains("Resolution confirmation", identity)
        window.click("Apply reviewed choice")

    def resolved(identity):
        until(f"resolved {identity}", lambda: not pending(identity))

    save_records(records)
    bob_records = {"root": record("root", "My Drive", folder=True), "local": record("local", "local.txt", b"BOB isolated bytes")}
    (root / "remote-bob.json").write_text(json.dumps(bob_records))
    processes = []
    log_path = root / "desktop.log"
    try:
        with log_path.open("wb") as log:
            daemon = launch(env, "daemon", log); processes.append(daemon)
            until("conflict daemon", lambda: request(root))
            process = launch(env, "window", log); processes.append(process)
            window = Window(process, capture_directory)
            (root / "next-identity").write_text("alice")
            window.click("Connect Google")
            until("conflict account", lambda: request(root)["accounts"])
            window.select_account("alice")
            window.fill("Mount location", mount)
            window.check("I understand permanent automatic deletion", True)
            window.click("Activate account")
            wait_account(root, "alice", lambda a: a["mount"] == "Mounted")
            until("baseline mount", lambda: (mount / "local.txt").read_bytes() == b"baseline")
            (root / "next-identity").write_text("bob")
            window.click("Connect Google")
            until("second conflict account", lambda: len(request(root)["accounts"]) == 2)
            window.select_account("bob")
            window.fill("Mount location", root / "bob-drive")
            window.check("I understand permanent automatic deletion", True)
            window.click("Activate account")
            wait_account(root, "bob", lambda a: a["mount"] == "Mounted")
            assert (root / "bob-drive/local.txt").read_bytes() == b"BOB isolated bytes"
            window.select_account("alice")
            for identity, choice, expected in (("local", "Keep local", b"LOCAL local"), ("drive", "Keep Drive", b"DRIVE drive")):
                make_conflict(identity)
                choose(identity, choice)
                resolved(identity)
                assert (mount / (identity + ".txt")).read_bytes() == expected
                assert bytes(remote()[identity]["bytes"]) == expected
                assert (root / "bob-drive/local.txt").read_bytes() == b"BOB isolated bytes"
                assert json.loads((root / "remote-bob.json").read_text()) == bob_records

            make_conflict("both", remote_name="Drive renamed both.txt")
            (root / "fail-original-upload").touch()
            choose("both", "Keep both")
            window.label_contains("Action error", "unavailable")
            assert pending("both")["journal"]["choice"] == "KeepBoth"
            window.label_contains("Pending resolution — both", "saved")
            # The journal and its already-created Drive copy must survive daemon restart.
            window.close()
            assert daemon.poll() is None
            daemon.send_signal(signal.SIGTERM); assert daemon.wait(timeout=TIMEOUT) == 0
            daemon = launch(env, "daemon", log); processes.append(daemon)
            until("restarted conflict daemon", lambda: request(root))
            process = launch(env, "window", log); processes.append(process)
            window = Window(process, capture_directory); window.select_account("alice")
            window.label_contains("Pending resolution — both", "KeepBoth")
            if account(root, "alice")["mount"] != "Mounted":
                window.click("Mount drive")
                wait_account(root, "alice", lambda a: a["mount"] == "Mounted")
            (root / "fail-original-upload").unlink()
            review_versions("both")
            choose("both", "Keep both"); resolved("both")
            assert (mount / "both.txt").read_bytes() == b"LOCAL both"
            assert remote()["both"]["file"]["entry"]["name"] == "both.txt"
            copies = [value for value in remote().values() if bytes(value["bytes"]) == b"DRIVE both"]
            assert len(copies) == 1, "Restart duplicated the preserved Drive version"
            copy_name = copies[0]["file"]["entry"]["name"]
            assert re.fullmatch(r"both\.txt \(Drive conflict \d{4}-\d{2}-\d{2} 2\)", copy_name), copy_name
            assert (mount / copy_name).read_bytes() == b"DRIVE both"
            assert (mount / records["collision"]["file"]["entry"]["name"]).read_bytes() == b"existing sibling"

            make_conflict("stale")
            window.click("Keep local — stale")
            edit_remote("stale", b"NEW DRIVE")
            window.click("Apply reviewed choice")
            window.label_contains("Action error", "changed")
            assert pending("stale") and bytes(remote()["stale"]["bytes"]) == b"NEW DRIVE"
            assert (mount / "stale.txt").read_bytes() == b"LOCAL stale"
            review_versions("stale")
            choose("stale", "Keep Drive"); resolved("stale")
            assert (mount / "stale.txt").read_bytes() == b"NEW DRIVE"
            make_conflict("stale-local")
            held_review = pending("stale-local")["review"]
            window.click("Keep Drive — stale-local")
            window.label_contains("Resolution confirmation", "stale-local")
            try:
                local_save("stale-local", b"NEW LOCAL")
            except OSError as error:
                assert error.errno == errno.EBUSY, error
            else:
                raise AssertionError("A pending conflict must reject an unacknowledged local replacement")
            assert pending("stale-local")["review"] == held_review
            assert (mount / "stale-local.txt").read_bytes() == b"LOCAL stale-local"
            assert bytes(remote()["stale-local"]["bytes"]) == b"DRIVE stale-local"
            window.label_contains("Reviewed versions — stale-local", held_review["local_digest"])
            window.click("Cancel reviewed choice")
            choose("stale-local", "Keep local"); resolved("stale-local")
            assert bytes(remote()["stale-local"]["bytes"]) == b"LOCAL stale-local"
            assert (mount / "stale-local.txt").read_bytes() == b"LOCAL stale-local"

            for identity, choice in (("delete", "Delete both"), ("restore", "Keep edited on both")):
                assert (mount / (identity + ".txt")).read_bytes() == b"baseline"
                window.check("Work offline", True)
                wait_account(root, "alice", lambda a: a["work_offline"])
                (mount / (identity + ".txt")).unlink()
                edit_remote(identity, b"edited survivor")
                reconnect_conflict(identity)
                review_versions(identity, deletion=True)
                window.label_contains("Reviewed versions — " + identity, "deletion")
                if identity == "delete":
                    (root / "deny-delete").touch()
                    choose(identity, choice)
                    window.label_contains("Action error", "permission")
                    assert identity in remote() and pending(identity)
                    window.label_contains("Pending resolution — " + identity, "DeleteBoth")
                    (root / "deny-delete").unlink()
                    review_versions(identity, deletion=True)
                choose(identity, choice); resolved(identity)
                if choice == "Delete both":
                    assert identity not in remote() and not (mount / (identity + ".txt")).exists()
                else:
                    assert (mount / "restore.txt").read_bytes() == b"edited survivor"
                    assert bytes(remote()[identity]["bytes"]) == b"edited survivor"

            # Drive deletion versus local edit restores a fresh remote identity.
            identity = "remote-delete"
            assert (mount / (identity + ".txt")).read_bytes() == b"baseline"
            window.check("Work offline", True); wait_account(root, "alice", lambda a: a["work_offline"])
            local_save(identity, b"local survivor")
            edit_remote(identity, b"baseline", trashed=True)
            reconnect_conflict(identity)
            review_versions(identity, deletion=True)
            choose(identity, "Keep edited on both"); resolved(identity)
            assert (mount / (identity + ".txt")).read_bytes() == b"local survivor"
            assert any(not item["trashed"] and bytes(item["bytes"]) == b"local survivor" for item in remote().values())

            (root / "deny-upload").touch()
            local_save("permission", b"permission pending")
            wait_account(root, "alice", lambda a: any(u["entry_id"] == "permission" and isinstance(u["state"], dict) for u in a["uploads"]))
            window.label_contains("Blocked pending work", "permission")
            window.label_contains("Blocked pending work", "owner")
            # Permission failure never implies an authorization reconnect repaired it.
            assert bytes(remote()["permission"]["bytes"]) == b"baseline"
            (root / "deny-upload").unlink()
            window.click("Sync now")
            until("permission restored externally", lambda: bytes(remote()["permission"]["bytes"]) == b"permission pending")

            window.label_contains("Naming block — duplicate-a", "duplicate")
            window.label_contains("Naming block — invalid", "Linux")
            window.click("Review permissions — invalid")
            window.label_contains("Notice", "denied")
            window.fill("Inspection destination — invalid", root / "inspection.bin")
            window.idle()
            window.click("Save inspection copy — invalid")
            window.label_contains("Resolution confirmation", "Save inspection copy of")
            window.label_contains("Resolution confirmation", str(root / "inspection.bin"))
            window.click("Apply reviewed choice")
            until("inspection bytes", lambda: (root / "inspection.bin").read_bytes() == b"invalid inspection")
            window.label_contains("Notice", "Inspection copy saved durably")
            window.idle()
            assert remote()["invalid"]["file"]["entry"]["name"] == "invalid/name"
            window.fill("Remote name — invalid", "valid.txt")
            window.click("Rename on Drive — invalid")
            window.label_contains("Resolution confirmation", 'Rename on Drive: "invalid/name" → "valid.txt"')
            window.click("Apply reviewed choice")
            window.label_contains("Action error", "owner")
            window.idle()
            assert "invalid/name" == remote()["invalid"]["file"]["entry"]["name"]
            window.fill("Remote name — duplicate-a", "both.txt")
            window.click("Rename on Drive — duplicate-a")
            window.label_contains("Resolution confirmation", 'Rename on Drive: "duplicate.txt" → "both.txt"')
            window.click("Apply reviewed choice")
            window.label_contains("Action error", "exists")
            window.idle()
            assert bytes(remote()["both"]["bytes"]) == b"LOCAL both"
            # A confirmation is tied to displayed metadata, not a later discovery.
            window.fill("Remote name — duplicate-a", "renamed.txt")
            window.click("Rename on Drive — duplicate-a")
            window.label_contains("Resolution confirmation", 'Rename on Drive: "duplicate.txt" → "renamed.txt"')
            edit_remote("duplicate-a", b"new duplicate contents")
            window.click("Refresh folder — duplicate-a")
            window.label_contains("Naming block — duplicate-a", "version: 2")
            window.idle()
            assert text(window.find("Remote name — duplicate-a")) == "renamed.txt"
            window.click("Apply reviewed choice")
            window.label_contains("Action error", "changed")
            window.idle()
            assert remote()["duplicate-a"]["file"]["entry"]["name"] == "duplicate.txt"
            window.fill("Inspection destination — invalid", root / "stale-inspection.bin")
            window.click("Save inspection copy — invalid")
            window.label_contains("Resolution confirmation", "Save inspection copy of")
            window.label_contains("Resolution confirmation", str(root / "stale-inspection.bin"))
            edit_remote("invalid", b"changed inspection")
            window.click("Refresh folder — invalid")
            window.label_contains("Naming block — invalid", "version: 2")
            window.idle()
            assert text(window.find("Inspection destination — invalid")) == str(root / "stale-inspection.bin")
            window.click("Apply reviewed choice")
            window.label_contains("Action error", "changed")
            window.idle()
            assert not (root / "stale-inspection.bin").exists()
            window.fill("Remote name — duplicate-a", "renamed.txt")
            window.click("Rename on Drive — duplicate-a")
            window.label_contains("Resolution confirmation", 'Rename on Drive: "duplicate.txt" → "renamed.txt"')
            window.click("Apply reviewed choice")
            until("renamed remote", lambda: remote()["duplicate-a"]["file"]["entry"]["name"] == "renamed.txt")
            window.label_contains("Notice", "Remote rename completed")
            window.idle()
            assert until("renamed mounted bytes", lambda: (mount / "renamed.txt").read_bytes()) == b"new duplicate contents"
            assert (mount / "duplicate.txt").read_bytes() == b"second duplicate"
            make_conflict("cross")
            terminal_conflict(env, log)
            resolved("cross")
            window.label_contains("Conflict status", "No pending conflicts")
            assert (mount / "cross.txt").read_bytes() == b"DRIVE cross"
            assert bytes(remote()["cross"]["bytes"]) == b"DRIVE cross"

            make_conflict("restart")
            local_save("unrelated", b"unrelated continues")
            until("unrelated upload with conflict", lambda: bytes(remote()["unrelated"]["bytes"]) == b"unrelated continues")
            # Another engine client reviews the same persistent conflict; GTK observes it.
            request(root, {"ReviewConflict": {"account_id": "alice", "entry_id": "restart"}})
            window.label_contains("Reviewed versions — restart", "DRIVE")
            window.click("Keep Drive — restart")
            window.label_contains("Resolution confirmation", "restart")
            window.click("Show conflicts and naming")
            window.label_contains("Conflict navigation", "Reviewed choice shown")
            screenshot_directory = os.environ.get("SYNCJETTY_TEST_SCREENSHOTS")
            if screenshot_directory:
                destination = pathlib.Path(screenshot_directory); destination.mkdir(parents=True, exist_ok=True)
                filename = backend + "-conflict-panel.png"
                screenshot = capture_directory / filename
                capture_request = capture_directory / ".request-pending"
                capture_request.write_text(filename)
                capture_request.replace(capture_directory / "request")
                def captured():
                    error = capture_directory / "error"
                    assert not error.exists(), error.read_text() if error.exists() else ""
                    return screenshot.exists()
                until("actual GTK settings surface PNG", captured)
                assert screenshot.read_bytes().startswith(b"\x89PNG\r\n\x1a\n"), "GTK surface capture must be a PNG"
                shutil.copyfile(screenshot, destination / filename)
            # Closing the adapter during a provider phase does not cancel engine intent.
            (root / "hold-resolution").touch()
            window.click("Apply reviewed choice")
            until("engine reached held resolution", lambda: (root / "resolution-entered").exists())
            window.close()
            (root / "hold-resolution").unlink()
            resolved("restart")
            assert (mount / "restart.txt").read_bytes() == b"DRIVE restart"
            # Leave a new unresolved conflict for persistence after a complete restart.
            process = launch(env, "window", log); processes.append(process)
            window = Window(process, capture_directory); window.select_account("alice")
            window.check("Work offline", True); wait_account(root, "alice", lambda a: a["work_offline"])
            local_save("restart", b"SECOND LOCAL restart")
            edit_remote("restart", b"SECOND DRIVE restart")
            reconnect_conflict("restart")
            window.close()
            assert daemon.poll() is None and pending("restart")
            assert (mount / "restart.txt").read_bytes() == b"SECOND LOCAL restart"
            daemon.send_signal(signal.SIGTERM); assert daemon.wait(timeout=TIMEOUT) == 0
            daemon = launch(env, "daemon", log); processes.append(daemon)
            until("durable unresolved conflict", lambda: pending("restart"))
            process = launch(env, "window", log); processes.append(process)
            window = Window(process, capture_directory); window.select_account("alice")
            window.label_contains("Conflict — restart", "restart")
            window.close()
            daemon.send_signal(signal.SIGTERM); assert daemon.wait(timeout=TIMEOUT) == 0
        print(f"PASS {backend}: actual GTK conflict/deletion choices, stale rejection, journal/restart, naming/inspection, permission holds, mounted and remote bytes")
    except BaseException:
        if log_path.exists(): print(log_path.read_text(errors="replace"), file=sys.stderr)
        raise
    finally:
        for process in reversed(processes):
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGTERM)
                try: process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL); process.wait(timeout=3)
        stop_fixture_trays(env)
        if os.path.ismount(mount): subprocess.run(["fusermount3", "-u", str(mount)], check=True, timeout=3)
        if os.path.ismount(root / "bob-drive"): subprocess.run(["fusermount3", "-u", str(root / "bob-drive")], check=True, timeout=3)




def disconnect_exercise(backend):
    """Controlled provider; actual daemon, mounted saves, GTK accessibility and TUI."""
    root = BASE / (backend + "-disconnect")
    root.mkdir(); (root / "runtime").mkdir(mode=0o700)
    captures = root / "captures"; captures.mkdir(mode=0o700)
    (root / "conflict-fixture").touch()
    env = dict(os.environ, GDK_BACKEND=backend, GTK_A11Y="atspi", NO_AT_BRIDGE="0",
               XDG_RUNTIME_DIR=str(root / "runtime"), XDG_STATE_HOME=str(root / "state"),
               SYNCJETTY_SETTINGS_ROOT=str(root), SYNCJETTY_SETTINGS_CAPTURE_DIR=str(captures))
    if backend == "wayland":
        display = pathlib.Path(os.environ["WAYLAND_DISPLAY"])
        env["WAYLAND_DISPLAY"] = str(display if display.is_absolute() else pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / display)

    def record(identity, folder=False):
        contents = b"original bytes\x00\xff"
        return {"file": {"entry": {"id": identity, "name": "My Drive" if folder else identity + ".bin",
                "mime_type": "application/vnd.google-apps.folder" if folder else "application/octet-stream",
                "parents": [] if folder else ["root"], "size": None if folder else str(len(contents)),
                "modified_time": None, "version": "1", "content_revision": None if folder else "content-1",
                "shortcut": None, "access": {"shared_with_me": False, "owners": [], "can_edit": True, "can_add_children": folder}},
                "revision": "etag-1", "can_edit": True, "can_add_children": folder},
                "bytes": [] if folder else list(contents), "trashed": False, "can_rename": True, "can_download": True}

    for identity in ("alice", "bob", "carol", "dave"):
        (root / ("remote-" + identity + ".json")).write_text(json.dumps({"root": record("root", True), "file": record("file"), "pin": record("pin")}))
    original_remote = {identity: (root / ("remote-" + identity + ".json")).read_bytes() for identity in ("alice", "bob", "carol", "dave")}
    original = b"original bytes\x00\xff"
    saved = b"only durable local edit\x00\xfe"
    processes = []; daemons = []; terminals = []; log_path = root / "children.log"
    confirmation = "I reviewed this identity and resolved or exported its pending work"

    def save(identity, value):
        with (root / (identity + "-drive/file.bin")).open("wb") as file:
            file.write(value); file.flush(); os.fsync(file.fileno())

    def review_state(identity):
        return next((review for review in request(root)["disconnect_reviews"] if review["identity"]["id"] == identity), None)

    def confirm():
        window.check(confirmation, True); window.click("Disconnect reviewed account")

    def assert_export(destination, contents):
        manifest = json.loads((destination / "manifest.json").read_text())
        assert manifest["identity"]["id"] == "alice"
        versions = [copy for copy in manifest["contents"] if copy["entry"]["id"] == "file"]
        assert any((destination / copy["file"]).read_bytes() == contents for copy in versions), manifest
        return manifest

    def wait_terminal_exit(process, master):
        # A real terminal keeps consuming redraws after q. An unread PTY can
        # fill before the TUI handles the key or finishes restoring the screen.
        output = bytearray()
        evidence = root / f"tui-{process.pid}-exit.log"
        deadline = time.monotonic() + TIMEOUT
        with evidence.open("ab") as transcript:
            while time.monotonic() < deadline:
                if select.select([master], [], [], 0.05)[0]:
                    try:
                        chunk = os.read(master, 65536)
                        transcript.write(chunk)
                        output.extend(chunk)
                        if len(output) > 16000: del output[:-16000]
                    except OSError as error:
                        if error.errno != errno.EIO: raise
                if process.poll() is not None:
                    assert process.returncode == 0, f"TUI exited {process.returncode}; evidence {evidence}: {bytes(output)!r}"
                    return
        raise AssertionError(f"TUI did not exit within {TIMEOUT}s; evidence {evidence}: {bytes(output)!r}")

    def cancel_export_editor(process, master):
        # Consume queued editor redraws before Escape, then observe a complete
        # fresh frame without the editor before sending any subsequent key.
        deadline = time.monotonic() + TIMEOUT
        while select.select([master], [], [], 0)[0]:
            assert time.monotonic() < deadline, "TUI did not drain before cancelling export editor"
            os.read(master, 65536)
        os.write(master, b"\x1b")
        frames = bytearray()
        def cancelled():
            assert process.poll() is None, "TUI exited while cancelling export editor"
            if select.select([master], [], [], 0.02)[0]:
                frames.extend(os.read(master, 65536))
            # Clear(All) starts each redraw. A subsequent clear closes the
            # previous frame, avoiding both stale text and partial-frame matches.
            while frames.count(b"\x1b[2J") >= 2:
                start = frames.index(b"\x1b[2J") + len(b"\x1b[2J")
                end = frames.index(b"\x1b[2J", start)
                frame = bytes(frames[start:end])
                del frames[:end]
                if b"DISCONNECT REVIEW" in frame and b"Export destination:" not in frame:
                    return True
            return False
        until("fresh TUI review after export-editor Escape", cancelled)

    def terminal(identity):
        process, master = launch(env, "tui", log, terminal=True)
        processes.append(process); terminals.append(master)
        buffer = bytearray()
        def expect(needle):
            target = needle.encode()
            def received():
                if select.select([master], [], [], 0.02)[0]:
                    try: buffer.extend(os.read(master, 65536))
                    except OSError as error:
                        if error.errno != errno.EIO: raise
                assert process.poll() is None, f"TUI exited: {buffer!r}"
                if target in buffer:
                    del buffer[:buffer.index(target) + len(target)]
                    return True
                return False
            until(f"actual TUI disconnect shows {needle!r}", received)
        expect("@example.test")
        identities = [value["identity"]["id"] for value in request(root)["accounts"]]
        for _ in range(identities.index(identity)):
            os.write(master, b"\t"); time.sleep(0.08)
        os.write(master, b"X"); expect("Selected identity: " + identity + "@example.test")
        return process, master, expect

    try:
        with log_path.open("wb") as log:
            daemon = launch(env, "daemon", log); daemons.append(daemon)
            until("isolated disconnect daemon", lambda: request(root))
            process = launch(env, "window", log); processes.append(process)
            window = Window(process, captures)
            for identity in ("alice", "bob", "carol", "dave"):
                (root / "next-identity").write_text(identity)
                window.click("Connect Google")
                until("authorized " + identity, lambda: any(a["identity"]["id"] == identity for a in request(root)["accounts"]))
                if identity == "carol":
                    # Browser-connected but not activated: automatic activation
                    # review must not consume X or require creating a mount.
                    assert not account(root, identity)["activated"]
                    terminal_process, master, expect = terminal(identity)
                    os.write(master, b"d"); expect("CONFIRM:")
                    os.write(master, b"y")
                    until("unactivated TUI removal", lambda: not any(a["identity"]["id"] == identity for a in request(root)["accounts"]))
                    assert not (root / "credential-carol").exists()
                    assert (root / "remote-carol.json").read_bytes() == original_remote["carol"]
                    os.write(master, b"q"); wait_terminal_exit(terminal_process, master)
                    (root / "next-identity").write_text(identity)
                    window.click("Connect Google")
                    until("reauthorized carol", lambda: any(a["identity"]["id"] == identity for a in request(root)["accounts"]))
                window.select_account(identity)
                window.fill("Mount location", root / (identity + "-drive"))
                window.check("I understand permanent automatic deletion", True)
                window.click("Activate account"); wait_account(root, identity, lambda a: a["mount"] == "Mounted")
                # Mounted does not mean first discovery has settled. Pausing
                # mid-check cancels its next provider phase, leaving an initial
                # undiscovered root unavailable rather than a readable cache.
                wait_account(root, identity, lambda a: not a["checking"] and any(
                    listing["folder_id"] == a["identity"]["root_id"] and listing["state"] == "Complete"
                    and listing["namespace_verified"] for listing in a["listings"]))
                window.paused(True)
                assert (root / (identity + "-drive/file.bin")).read_bytes() == original

            # A second control interface removes Alice after the terminal's d.
            # Bob already has a review and takes Alice's unchanged index zero:
            # y must never turn Alice's confirmation into Bob's removal.
            request(root, {"ReviewDisconnect": {"account_id": "bob"}})
            bob_before = account(root, "bob")["identity"]
            bob_credentials = (root / "credential-bob").read_bytes()
            terminal_process, master, expect = terminal("alice")
            fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 59, 0, 0))
            expect("Enlarge terminal")
            os.write(master, b"dy")
            # A queued refresh is a public-engine barrier after those keys.
            os.write(master, b"f"); expect("Enlarge terminal")
            assert (root / "credential-alice").exists()
            fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 180, 0, 0))
            expect("Selected identity: alice@example.test")
            os.write(master, b"d"); expect("CONFIRM:")
            alice_review = review_state("alice")
            request(root, {"Disconnect": {"account_id": "alice", "review": alice_review["revision"]}})
            expect("Disconnect confirmation cancelled")
            expect("Selected identity: bob@example.test")
            os.write(master, b"y")
            # Opening the local export editor proves y was processed without
            # starting a fresh ReviewDisconnect that briefly fences Bob's FUSE
            # lookups. A redraw of the old identity was not a reply barrier.
            os.write(master, b"e"); expect("Export destination:")
            cancel_export_editor(terminal_process, master)
            assert account(root, "bob")["identity"] == bob_before
            assert (root / "credential-bob").read_bytes() == bob_credentials
            assert account(root, "bob")["mount"] == "Mounted"
            assert (root / "bob-drive/file.bin").read_bytes() == original
            assert (root / "remote-bob.json").read_bytes() == original_remote["bob"]
            os.write(master, b"q"); wait_terminal_exit(terminal_process, master)
            # Restore Alice for the independent dirty/export scenarios below.
            (root / "next-identity").write_text("alice")
            window.click("Connect Google")
            until("reauthorized alice", lambda: any(a["identity"]["id"] == "alice" for a in request(root)["accounts"]))
            window.select_account("alice")
            window.fill("Mount location", root / "alice-drive")
            window.check("I understand permanent automatic deletion", True)
            window.click("Activate account"); wait_account(root, "alice", lambda a: a["mount"] == "Mounted")
            wait_account(root, "alice", lambda a: not a["checking"] and any(
                listing["folder_id"] == a["identity"]["root_id"] and listing["state"] == "Complete"
                and listing["namespace_verified"] for listing in a["listings"]))
            window.paused(True)
            # Disconnect deliberately removed Alice's old clean cache. Fetch
            # and verify this new connection's bytes before editing offline.
            assert (root / "alice-drive/file.bin").read_bytes() == original

            # Clean GTK path still refuses a real application handle.
            window.select_account("carol"); window.click("Review disconnect")
            window.label_contains("Disconnect review", "carol@example.test")
            window.label_contains("Disconnect review", "Pending uploads: 0")
            with (root / "carol-drive/file.bin").open("rb"):
                confirm(); window.label_contains("Action error", "busy")
                assert (root / "credential-carol").exists()
                assert (root / "carol-drive/file.bin").read_bytes() == original
            window.click("Review disconnect"); confirm()
            until("clean GTK removal", lambda: not any(a["identity"]["id"] == "carol" for a in request(root)["accounts"]))
            assert not (root / "credential-carol").exists()
            assert (root / "remote-carol.json").read_bytes() == original_remote["carol"]

            # Dirty offline GTK: explicit export, stale-work rejection, disk/path failures.
            window.select_account("alice"); window.check("Work offline", True)
            wait_account(root, "alice", lambda a: a["work_offline"]); save("alice", saved)
            window.click("Review disconnect"); window.label_contains("Disconnect review", "Pending uploads: 1")
            confirm(); window.label_contains("Action error", "must be resolved")
            destination = root / "collision"; destination.mkdir()
            link = root / "symlink"; link.symlink_to(destination, target_is_directory=True)
            for destination in (destination, link, link / "nested", root / "missing/export"):
                window.fill("Disconnect export directory", destination); window.click("Export reviewed pending work")
                until("export failure is visible", lambda: bool(text(window.find("Action error"))))
                assert not review_state("alice")["export"]
                assert (root / "alice-drive/file.bin").read_bytes() == saved
                assert (root / "credential-alice").exists()
            (root / "low-space").touch(); destination = root / "disk-full"
            window.fill("Disconnect export directory", destination); window.click("Export reviewed pending work")
            window.label_contains("Action error", "space")
            assert not destination.exists(); (root / "low-space").unlink()
            destination = root / "old-export"
            window.fill("Disconnect export directory", destination); window.click("Export reviewed pending work")
            assert_export(destination, saved); window.label_contains("Disconnect review", str(destination))
            new_saved = b"new work after export\x00\xfd"; save("alice", new_saved)
            confirm(); window.label_contains("Action error", "New work")
            assert (root / "alice-drive/file.bin").read_bytes() == new_saved
            path = root / "remote-alice.json"; values = json.loads(path.read_text())
            values["file"]["bytes"] = list(b"GTK concurrent provider bytes")
            values["file"]["file"]["entry"].update(version="2", content_revision="content-2", size=str(len(b"GTK concurrent provider bytes")))
            values["file"]["file"]["revision"] = "etag-2"
            partial = path.with_suffix(".fixture-partial"); partial.write_text(json.dumps(values)); partial.replace(path)
            remote_alice = path.read_bytes()
            window.check("Work offline", False); window.click("Sync now")
            wait_account(root, "alice", lambda a: bool(a["conflicts"]) and not a["checking"])
            window.check("Work offline", True)
            window.click("Review disconnect")
            destination = root / "current-export"
            window.fill("Disconnect export directory", destination); window.click("Export reviewed pending work")
            assert assert_export(destination, new_saved)["conflicts"], "GTK conflict export must retain its hold and real local version"

            # A blocked Secret Service call outlasts the ordinary IPC deadline;
            # close its real window and crash the daemon at a durable staged intent.
            (root / "hold-credential-removal").touch()
            window.check(confirmation, True)
            node = window.find("Disconnect reviewed account")
            assert node.get_action_iface().do_action(0)
            until("credential deletion stage entered", lambda: (root / "credential-removal-entered").exists())
            time.sleep(5.2)
            assert (root / "credential-alice").exists()
            held = request(root); assert any(r["identity"]["id"] == "alice" for r in held["disconnect_removals"])
            assert (root / "bob-drive/file.bin").read_bytes() == original
            window.close(); assert daemon.poll() is None
            daemon.kill(); daemon.wait(timeout=TIMEOUT)
            (root / "hold-credential-removal").unlink()
            daemon = launch(env, "daemon", log); daemons.append(daemon)
            until("restart preserves staged identity", lambda: any(r["identity"]["id"] == "alice" for r in request(root)["disconnect_removals"]))
            wait_account(root, "bob", lambda a: a["mount"] == "Mounted")
            assert account(root, "alice")["mount"] == "Unmounted"
            assert (root / "credential-alice").exists(); assert_export(destination, new_saved)
            process = launch(env, "window", log); processes.append(process)
            window = Window(process, captures); window.select_account("alice")
            window.click("Review disconnect"); window.label_contains("Disconnect review", "Interrupted removal")
            confirm()
            until("staged GTK removal settles", lambda: not any(a["identity"]["id"] == "alice" for a in request(root)["accounts"]))
            assert not (root / "credential-alice").exists()
            assert (root / "credential-bob").exists()
            assert (root / "bob-drive/file.bin").read_bytes() == original
            assert (root / "remote-alice.json").read_bytes() == remote_alice
            assert (root / "remote-bob.json").read_bytes() == original_remote["bob"]
            window.close()

            # Full TUI: create a conflict through actual mounted save and metadata
            # check, review the correct identity, export its bytes and confirm.
            request(root, {"SetOffline": {"account_id": "bob", "offline": True}})
            save("bob", b"TUI conflict survivor\x00\xfc")
            path = root / "remote-bob.json"; values = json.loads(path.read_text())
            values["file"]["bytes"] = list(b"concurrent provider bytes")
            values["file"]["file"]["entry"].update(version="2", content_revision="content-2", size=str(len(b"concurrent provider bytes")))
            values["file"]["file"]["revision"] = "etag-2"
            partial = path.with_suffix(".fixture-partial"); partial.write_text(json.dumps(values)); partial.replace(path)
            request(root, {"SetOffline": {"account_id": "bob", "offline": False}})
            request(root, {"SyncNow": {"account_id": "bob"}})
            wait_account(root, "bob", lambda a: bool(a["conflicts"]) and not a["checking"])
            request(root, {"SetOffline": {"account_id": "bob", "offline": True}})
            remote_bob = path.read_bytes()
            terminal_process, master, expect = terminal("bob")
            expect("Conflicts: 1"); os.write(master, b"dy")
            expect("must be resolved")
            failed_export = root / "tui-collision"; failed_export.mkdir()
            os.write(master, b"e" + str(failed_export).encode() + b"\r")
            expect("collision")
            assert not review_state("bob")["export"]
            assert (root / "bob-drive/file.bin").read_bytes() == b"TUI conflict survivor\x00\xfc"
            (root / "low-space").touch()
            os.write(master, b"e" + str(root / "tui-full").encode() + b"\r")
            expect("space"); (root / "low-space").unlink()
            tui_export = root / "tui-conflict-export"
            os.write(master, b"e" + str(tui_export).encode() + b"\r")
            expect("Durable recovery export:")
            recovered = json.loads((tui_export / "manifest.json").read_text())
            assert recovered["identity"]["id"] == "bob" and recovered["conflicts"]
            assert any((tui_export / copy["file"]).read_bytes() == b"TUI conflict survivor\x00\xfc" for copy in recovered["contents"])
            with (root / "bob-drive/file.bin").open("rb"):
                os.write(master, b"dy"); expect("busy")
                assert (root / "credential-bob").exists()
            (root / "fail-credential-removal").touch()
            os.write(master, b"dy"); expect("locked keyring")
            os.write(master, b"q"); wait_terminal_exit(terminal_process, master)
            assert (root / "credential-bob").exists()
            daemon.send_signal(signal.SIGTERM); assert daemon.wait(timeout=TIMEOUT) == 0
            daemon = launch(env, "daemon", log); daemons.append(daemon)
            until("TUI staged removal restart", lambda: any(r["identity"]["id"] == "bob" for r in request(root)["disconnect_removals"]))
            wait_account(root, "dave", lambda a: a["mount"] == "Mounted")
            (root / "fail-credential-removal").unlink()
            terminal_process, master, expect = terminal("bob")
            expect("Interrupted staged removal")
            os.write(master, b"dy")
            until("TUI conflict disconnect", lambda: not any(a["identity"]["id"] == "bob" for a in request(root)["accounts"]))
            os.write(master, b"q"); wait_terminal_exit(terminal_process, master)
            assert not (root / "credential-bob").exists(); assert path.read_bytes() == remote_bob
            assert (root / "credential-dave").exists()
            assert (root / "dave-drive/file.bin").read_bytes() == original
            assert (root / "remote-dave.json").read_bytes() == original_remote["dave"]
            # Clean TUI removal is also an explicit visible d/y confirmation.
            terminal_process, master, expect = terminal("dave")
            expect("Pending uploads: 0"); os.write(master, b"dy")
            until("clean TUI removal", lambda: not request(root)["accounts"])
            os.write(master, b"q"); wait_terminal_exit(terminal_process, master)
            daemon.send_signal(signal.SIGTERM); assert daemon.wait(timeout=TIMEOUT) == 0
    except BaseException:
        if log_path.exists(): print(log_path.read_text(errors="replace"), file=sys.stderr)
        raise
    finally:
        (root / "hold-credential-removal").unlink(missing_ok=True)
        # Only UI children may be force-closed. Every daemon, including earlier
        # instances, is tracked separately and must complete its real safe Quit.
        for process in reversed(processes):
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGTERM)
                try: process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL); process.wait(timeout=3)
        for master in terminals: os.close(master)
        retained = []
        for daemon in reversed(daemons):
            if daemon.poll() is None:
                try:
                    request(root, "Quit")
                    daemon.wait(timeout=TIMEOUT)
                except (OSError, ConnectionError, AssertionError, subprocess.TimeoutExpired) as error:
                    retained.append(f"pid={daemon.pid}: {error}")
        if retained:
            # The Rust caller keeps this root on failure. Leave the live daemon,
            # mounts and acknowledged bytes intact for inspection and safe retry.
            raise AssertionError(f"Safe cleanup refused; daemon(s) and data retained at {root}: {'; '.join(retained)}. Close busy files/directories and retry Quit; no daemon was force-killed.")
        stop_fixture_trays(env)
        for identity in ("alice", "bob", "carol", "dave"):
            mount = root / (identity + "-drive")
            if os.path.ismount(mount): subprocess.run(["fusermount3", "-u", str(mount)], check=True, timeout=3)
    print(f"PASS {backend}: actual GTK/TUI disconnect review, clean/dirty/conflict/offline, busy files, export failures/low space/stale work, blocked keyring, crash/restart and account isolation")


if __name__ == "__main__":
    assert os.environ.get("SYNCJETTY_TEST_DESKTOP") == "1", "Desktop acceptance requires explicit opt-in"
    assert os.environ.get("DBUS_SESSION_BUS_ADDRESS"), "Desktop acceptance requires a user D-Bus session"
    assert pathlib.Path("/dev/fuse").exists(), "Desktop acceptance requires /dev/fuse and mount permission"
    backends = []
    if os.environ.get("WAYLAND_DISPLAY"): backends.append("wayland")
    if os.environ.get("DISPLAY"): backends.append("x11")
    assert backends, "Desktop acceptance requires WAYLAND_DISPLAY and/or DISPLAY; no display was skipped"
    requested = os.environ.get("SYNCJETTY_TEST_BACKEND")
    if requested:
        assert requested in backends, f"Required {requested} desktop infrastructure unavailable"
        backends = [requested]
    with desktop_accessibility(BASE / "accessibility"):
        for backend in backends:
            if os.environ.get("SYNCJETTY_TEST_DISCONNECT") == "1": disconnect_exercise(backend)
            else: exercise(backend); conflict_exercise(backend)
