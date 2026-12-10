"""Opt-in actual file-manager Devices actions, isolated bus/accounts/FUSE.

Native rows and native Unmount are exercised through AT-SPI. Public Syncjetty
controls drive setup, restart, Quit and disconnect; no account state is injected.
"""
import json
import os
import pathlib
import shutil
import pty
import fcntl
import termios
import select
import signal
import stat
import socket
import struct
import subprocess
import sys
import time
import urllib.parse

# Reuse the existing private bus and native AT-SPI setup, not another registry.
import settings as native
from gi.repository import Atspi, Gio, GLib

EXE, DIRECTORY = sys.argv[1:]
BINARY = os.environ["SYNCJETTY_DEVICES_PROGRAM"]
BASE = pathlib.Path(DIRECTORY).resolve()
POINTER = BASE / "device-pointer"
subprocess.run(["cc", "-Wall", "-Wextra", "-Werror", str(pathlib.Path(__file__).with_name("device_pointer.c")),
                "-o", str(POINTER), "-lwayland-client"], check=True)
ORIGINAL = b"original bytes\0\xff"
SAVED = b"durable local edit\0\xfe"


def until(description, predicate):
    return native.until(description, predicate, timeout=15)


def request(root, command="Snapshot", error=False):
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(20)
        stream.connect(str(root / "runtime/syncjetty/control.sock"))
        import json
        stream.sendall(json.dumps(command).encode() + b"\n")
        def exact(count):
            value = b""
            while len(value) < count:
                part = stream.recv(count - len(value))
                assert part, "daemon closed control response"
                value += part
            return value
        result = bytearray()
        while size := struct.unpack(">I", exact(4))[0]:
            result.extend(exact(size))
        reply = json.loads(result)
        if error:
            assert "Error" in reply, reply
            return reply["Error"]
        assert "Ok" in reply, reply
        return reply["Ok"]


def nodes(pid):
    def walk(node, depth=0):
        if node is None or depth > 30:
            return
        yield node
        for index in range(node.get_child_count()):
            yield from walk(node.get_child_at_index(index), depth + 1)
    desktop = Atspi.get_desktop(0)
    for index in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(index)
        if app.get_process_id() == pid:
            app.set_cache_mask(Atspi.Cache.NONE)
            yield from walk(app)


def visible(node):
    return node.get_state_set().contains(Atspi.StateType.SHOWING)


def row(pid, label):
    if label.startswith("Google Drive — "):
        rows = actual_rows(pid, label)
        return rows[0] if rows else None
    fallback = None
    for node in nodes(pid):
        if not visible(node) or label not in node.get_name():
            continue
        # Files names the image/label, but focus and removal belong to its row.
        parent = node
        while parent and parent.get_role() != Atspi.Role.APPLICATION:
            if parent.get_role() == Atspi.Role.LIST_ITEM:
                return parent
            parent = parent.get_parent()
        if fallback is None:
            fallback = node
    return fallback


def activate(node, preferred=None):
    action = node.get_action_iface()
    if action:
        for index in range(action.get_n_actions()):
            description = " ".join((action.get_action_name(index) or "", action.get_action_description(index) or "")).lower()
            if any(word in description for word in (preferred or ("click", "activate", "open"))):
                assert action.do_action(index), "native accessible action refused"
                return True
    if preferred is None:
        return pointer_click(node)
    return False


def dispatch(code):
    result = subprocess.run(["hyprctl", "repl",
        "local function run(d) local r=hl.dispatch(d); if not r.ok then error(r.error or r.code) end end; "
        + code + "; return 'syncjetty-input-ok'"], capture_output=True, timeout=3)
    assert result.returncode == 0 and result.stdout.strip() == b"syncjetty-input-ok", result


def manager_window(pid, title):
    clients = json.loads(subprocess.check_output(["hyprctl", "-j", "clients"]))
    owned = [client for client in clients if client.get("pid") == pid and client.get("mapped") and client.get("title") == title]
    assert len(owned) == 1, "Expected one owned file-manager window"
    return owned[0]


def pointer_click(node, button=272):
    def target_geometry():
        current_node = node() if callable(node) else node
        if current_node is None:
            return None
        frame = current_node
        while frame.get_role() != Atspi.Role.FRAME:
            frame = frame.get_parent()
        window = manager_window(current_node.get_process_id(), frame.get_name())
        rect = current_node.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
        return window, rect
    window, _ = until("live native row geometry", target_geometry)
    target = json.dumps("address:" + window["address"])
    dispatch(f"run(hl.dsp.focus({{window={target}}}))")
    def positioned():
        geometry = target_geometry()
        if geometry is None:
            return False
        current, rect = geometry
        assert rect.width > 0 and rect.height > 0, "Native row must have a clickable rectangle"
        x = current["at"][0] + rect.x + rect.width // 2
        y = current["at"][1] + rect.y + rect.height // 2
        cursor = json.loads(subprocess.check_output(["hyprctl", "-j", "cursorpos"]))
        if cursor == {"x": x, "y": y}:
            return True
        dispatch(f"run(hl.dsp.cursor.move({{x={x},y={y}}}))")
        return False
    until("native row cursor placement after focus/layout", positioned)
    window, rect = until("live native click target", target_geometry)
    x = window["at"][0] + rect.x + rect.width // 2
    y = window["at"][1] + rect.y + rect.height // 2
    monitors = json.loads(subprocess.check_output(["hyprctl", "-j", "monitors"]))
    left = min(m["x"] for m in monitors)
    top = min(m["y"] for m in monitors)
    def extent(m, axis):
        dimension = ("height" if axis == "x" else "width") if m["transform"] % 2 else ("width" if axis == "x" else "height")
        return m[axis] + round(m[dimension] / m["scale"])
    width = max(extent(m, "x") for m in monitors) - left
    height = max(extent(m, "y") for m in monitors) - top
    subprocess.run([str(POINTER), str(button), str(x - left), str(y - top), str(width), str(height)], check=True, timeout=3)
    return True


def unmount(pid, label):
    drive = until("native mounted-drive row " + label, lambda: row(pid, label))
    if activate(drive, ("unmount", "eject")):
        return
    # GTK sidebars expose the eject button next to the named row. Restrict
    # selection to that row's own accessible subtree; never another account.
    parent = drive if drive.get_role() == Atspi.Role.LIST_ITEM else drive.get_parent()
    def children(node, depth=0):
        if depth > 6:
            return
        yield node
        for index in range(node.get_child_count()):
            yield from children(node.get_child_at_index(index), depth + 1)
    for node in children(parent):
        name = node.get_name().lower()
        if visible(node) and any(word in name for word in ("unmount", "eject", "disconnect")):
            if activate(node):
                return
    # Some file managers put removal in the row's normal context menu.
    assert activate(drive, ("menu", "popup")), "No native Unmount/eject affordance exposed via AT-SPI"
    button = until("native Unmount menu item", lambda: next((n for n in nodes(pid) if visible(n) and n.get_name().lower() in ("unmount", "eject")), None))
    assert activate(button)


def directory_unmount(pid):
    # This is the ordinary folder item in the parent's content view, not a
    # sidebar GMount. Files resolves its mount again for this context action.
    folder = until("native mounted root folder in parent directory", lambda: next((n for n in nodes(pid) if visible(n) and n.get_name() in ("alice", "alice. Folder") and n.get_role() in (Atspi.Role.ICON, Atspi.Role.LIST_ITEM, Atspi.Role.TABLE_CELL)), None))
    if not activate(folder, ("menu", "popup")):
        pointer_click(folder, 273)
    button = until("directory context Unmount", lambda: next((n for n in nodes(pid) if visible(n) and n.get_name().lower() in ("unmount", "eject")), None))
    assert activate(button), "Directory context Unmount failed"


class NotificationHost:
    """Owned freedesktop notification transport; no desktop owner replacement."""
    XML = """<node><interface name='org.freedesktop.Notifications'>
    <method name='GetCapabilities'><arg type='as' direction='out'/></method>
    <method name='Notify'><arg type='s' direction='in'/><arg type='u' direction='in'/><arg type='s' direction='in'/><arg type='s' direction='in'/><arg type='s' direction='in'/><arg type='as' direction='in'/><arg type='a{sv}' direction='in'/><arg type='i' direction='in'/><arg type='u' direction='out'/></method>
    <method name='CloseNotification'><arg type='u' direction='in'/></method>
    </interface></node>"""

    def __init__(self, bus):
        self.calls = []
        self.bus = bus
        self.registration = bus.register_object("/org/freedesktop/Notifications", Gio.DBusNodeInfo.new_for_xml(self.XML).interfaces[0], self.method, None, None)
        self.owner = Gio.bus_own_name_on_connection(bus, "org.freedesktop.Notifications", Gio.BusNameOwnerFlags.NONE, None, None)

    def method(self, bus, sender, path, interface, method, parameters, invocation):
        if method == "GetCapabilities":
            invocation.return_value(GLib.Variant("(as)", (["body", "actions"],)))
        elif method == "Notify":
            self.calls.append(parameters.unpack())
            invocation.return_value(GLib.Variant("(u)", (len(self.calls),)))
        else:
            invocation.return_value(None)

    def close(self):
        Gio.bus_unown_name(self.owner)
        self.bus.unregister_object(self.registration)




def account(root, identity):
    return next(a for a in request(root)["accounts"] if a["identity"]["id"] == identity)


def wait_account(root, identity, predicate):
    return until(identity + " public account state", lambda: (a if predicate(a) else None)
                 if (a := account(root, identity)) else None)


def actual_rows(pid, label):
    result = []
    for node in nodes(pid):
        if not visible(node) or label not in node.get_name():
            continue
        parent = node
        button = None
        in_toolbar = False
        while parent and parent.get_role() != Atspi.Role.APPLICATION:
            role = parent.get_role()
            if role == Atspi.Role.LIST_ITEM:
                if parent not in result:
                    result.append(parent)
                break
            if role == Atspi.Role.BUTTON and button is None:
                button = parent
            in_toolbar |= role == Atspi.Role.TOOL_BAR
            parent = parent.get_parent()
        else:
            if button is not None and not in_toolbar and button not in result:
                result.append(button)
    return result


def assert_rows(pid, labels, mounted):
    for identity, label in labels.items():
        until(f"exact native row count {identity}={int(identity in mounted)}",
              lambda label=label, identity=identity: len(actual_rows(pid, label)) == int(identity in mounted))


def retained(account):
    # Exclude transient checks/delivery and cache recency. These are the durable
    # consumer-visible contracts removal must not turn into cloud completion.
    return {key: account[key] for key in ("identity", "mount_path", "mount_identity", "activated",
            "cache_bytes", "paused", "work_offline", "needs_reconnect", "uploads", "conflicts",
            "pins", "cached_entries", "remote_files", "namespace_changes", "pending_deletions")}


def acknowledge_refusal(pid, manager):
    if manager == "nautilus":
        button = until("native refusal acknowledgement", lambda: next((n for n in nodes(pid)
                       if visible(n) and n.get_role() == Atspi.Role.BUTTON and n.get_name() == "OK"), None))
        assert activate(button)


def close_interfaces(root, env, log):
    program = native.stage_graphical(root, BINARY, env)
    env["SYNCJETTY_SETTINGS_ROOT"] = str(root)
    process = subprocess.Popen([str(program), "settings"], env=env, stdout=log, stderr=log)
    try:
        native.Window(process, root).close()
    finally:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=5)
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 180, 0, 0))
    process = subprocess.Popen([BINARY, "tui"], env=env, stdin=slave, stdout=slave, stderr=slave)
    os.close(slave)
    try:
        output = bytearray()
        def terminal_ready():
            assert process.poll() is None, "TUI exited before rendering"
            if select.select([master], [], [], 0.1)[0]:
                output.extend(os.read(master, 65536))
            return b"Syncjetty" in output and b"example.test" in output
        until("actual production TUI account view", terminal_ready)
        os.write(master, b"q")
        assert process.wait(timeout=5) == 0
        (root / "tui-close.log").write_bytes(output)
    finally:
        os.close(master)
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=5)


def exercise(manager, backend, accessibility):
    root = BASE / (manager + "-" + backend)
    root.mkdir()
    for directory in ("home", "config", "data", "state", "runtime"):
        (root / directory).mkdir(mode=0o700)
    sentinel = root / "unrelated-content"
    sentinel.write_bytes(b"unrelated directory contents\0\xff")
    mounts_before = pathlib.Path("/proc/self/mountinfo").read_text().splitlines()
    modules = pathlib.Path(os.environ.get("SYNCJETTY_TEST_GIO_MODULES", "target/gio")).resolve()
    assert modules.is_dir() and list(modules.glob("*.so")), "Install the GIO module in SYNCJETTY_TEST_GIO_MODULES (default target/gio)"
    owned_modules = root / "gio-modules"
    with native.PrivateBus(root / "bus") as bus:
        bus.address = bus.address.split(",guid=", 1)[0]
        env = dict(os.environ, HOME=str(root / "home"), XDG_CONFIG_HOME=str(root / "config"),
            XDG_DATA_HOME=str(root / "data"), XDG_STATE_HOME=str(root / "state"),
            XDG_RUNTIME_DIR=str(root / "runtime"), DBUS_SESSION_BUS_ADDRESS=bus.address,
            GDK_BACKEND=backend, SYNCJETTY_WORKSPACE_BACKEND=backend, GIO_EXTRA_MODULES=str(owned_modules), GTK_A11Y="atspi", NO_AT_BRIDGE="0",
            SYNCJETTY_DEVICES_ROOT=str(root), SYNCJETTY_DEVICES_CHILD="daemon", TERM="xterm-256color")
        if backend == "wayland":
            display = pathlib.Path(os.environ["WAYLAND_DISPLAY"])
            env["WAYLAND_DISPLAY"] = str(display if display.is_absolute() else pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / display)
        daemon = manager_process = notifications = None
        opener = root / "bin"
        opener.mkdir()
        opener_script = opener / "xdg-open"
        opener_script.write_text('#!/bin/sh\n: > "$SYNCJETTY_DEVICES_ROOT/opener-entered"\nwhile test -e "$SYNCJETTY_DEVICES_ROOT/opener-gate"; do sleep 0.02; done\n')
        opener_script.chmod(0o700)
        env["PATH"] = str(opener) + os.pathsep + os.environ["PATH"]
        labels = {identity: "Google Drive — " + identity + "@example.test" for identity in ("alice", "bob", "carol", "dave")}
        with (root / "daemon.log").open("ab") as daemon_log, (root / "manager.log").open("ab") as manager_log:
            def start_daemon():
                nonlocal daemon
                process = subprocess.Popen([EXE, "--exact", "native_devices_in_strata_and_gnome_files", "--nocapture"], env=env, stdout=daemon_log, stderr=daemon_log)
                daemon = process
                def ready():
                    assert process.poll() is None, "controlled daemon exited; inspect daemon.log"
                    try:
                        return request(root)
                    except OSError:
                        return None
                until("controlled daemon public socket", ready)
                return process
            def start_manager():
                return subprocess.Popen([manager, str(root)], env=env, stdout=manager_log, stderr=manager_log)
            def remount(identity):
                request(root, {"Mount": {"account_id": identity}})
                wait_account(root, identity, lambda a: a["mount"] == "Mounted")
                until("remounted native row " + identity, lambda: len(actual_rows(manager_process.pid, labels[identity])) == 1)
            def durable_bytes():
                assert (root / "alice/file.bin").read_bytes() == SAVED
                assert (root / "alice/pin.bin").read_bytes() == ORIGINAL
                assert (root / "alice/cold.bin").read_bytes() == b"separate pending bytes\0\xfc"
            try:
                daemon = start_daemon()
                assert request(root)["accounts"] == [], "fresh fixture must not seed accounts"
                assert not (root / "downloads").exists(), "fresh connection must not transfer contents"
                # Missing module is diagnosed while the first real mount stays usable.
                (root / "authorize-as").write_text("alice")
                request(root, {"Connect": {"reconnect": None}})
                until("first authorized account", lambda: len(request(root)["accounts"]) == 1 and not request(root)["authorizing"])
                request(root, {"Activate": {"account_id": "alice", "mount_path": str(root / "alice"), "cache_bytes": 10737418240, "accept_deletion": True}})
                wait_account(root, "alice", lambda a: a["mount"] == "Mounted")
                until("missing desktop integration diagnosed", lambda: request(root).get("drive_presentation_error"))
                assert os.path.ismount(root / "alice")
                (root / "hold-bob-cold").touch()
                subprocess.run(["sh", "packaging/gio/install.sh", "install", str(owned_modules), str(modules / "libsyncjetty-gio.so")], env=env, check=True, timeout=15)
                until("publication recovers without moving mount", lambda: not request(root).get("drive_presentation_error"))
                assert not (root / "downloads").exists(), "activation/publication must not transfer contents"
                manager_process = start_manager()
                mounted = set()
                for identity in labels:
                    before_downloads = (root / "downloads").read_bytes() if (root / "downloads").exists() else b""
                    if identity != "alice":
                        (root / "authorize-as").write_text(identity)
                        request(root, {"Connect": {"reconnect": None}})
                        until("authorized " + identity, lambda: any(a["identity"]["id"] == identity for a in request(root)["accounts"]) and not request(root)["authorizing"])
                        request(root, {"Activate": {"account_id": identity, "mount_path": str(root / identity), "cache_bytes": 10737418240, "accept_deletion": True}})
                        wait_account(root, identity, lambda a: a["mount"] == "Mounted")
                    request(root, {"SetPaused": {"account_id": identity, "paused": True}})
                    # The real file manager may already be discovering a newly
                    # mounted root. Reuse that result rather than refresh it
                    # concurrently with the account-wide discovery operation.
                    for folder in ("root", "syncjetty:shared-with-you", "syncjetty-shared-drives", "shared-folder", "team"):
                        current = wait_account(root, identity, lambda a: all(l["state"] != "Loading" for l in a["listings"]))
                        complete = any(l["folder_id"] == folder and l["state"] == "Complete" for l in current["listings"])
                        if folder == "syncjetty-shared-drives":
                            complete = any(d["id"] == "team" and d["available"] for d in current["shared_drives"])
                        if not complete:
                            request(root, {"Browse": {"account_id": identity, "folder_id": folder, "more": False}})
                        if folder == "syncjetty-shared-drives":
                            wait_account(root, identity, lambda a: any(d["id"] == "team" and d["available"] for d in a["shared_drives"]))
                        else:
                            wait_account(root, identity, lambda a, folder=folder: any(l["folder_id"] == folder and l["state"] == "Complete" for l in a["listings"]))
                    mounted.add(identity)
                    assert_rows(manager_process.pid, labels, mounted)
                    assert ((root / "downloads").read_bytes() if (root / "downloads").exists() else b"") == before_downloads, "publishing native rows must not fetch contents"
                    assert pointer_click(lambda identity=identity: row(manager_process.pid, labels[identity]))
                    until("native entry opens identity-specific root", lambda: row(manager_process.pid, identity + "-only.bin"))
                    assert (root / identity / (identity + "-only.bin")).read_bytes() == identity.encode()
                    assert (root / identity / "file.bin").read_bytes() == ORIGINAL
                    assert (root / identity / "readonly.bin").read_bytes() == ORIGINAL
                    for section in ("Shared Drives", "Shared with you"):
                        assert (root / identity / section).is_dir()
                        until("native root section " + section, lambda section=section: row(manager_process.pid, section))
                    link = json.loads((root / identity / "notes.gdoc").read_bytes())
                    assert (root / identity / "Shared with you/Reader folder/shared.bin").read_bytes() == ORIGINAL
                    assert (root / identity / "Shared Drives/Team [team]/shared.bin").read_bytes() == ORIGINAL
                    assert link["account_id"] == identity and link["entry_id"] == "document"
                    assert link["url"] == "https://docs.google.com/document/d/document/edit" and link["offline_editing"] is False
                    for name in ("readonly.bin", "notes.gdoc"):
                        try:
                            with (root / identity / name).open("wb") as stream:
                                stream.write(b"must be rejected")
                        except OSError:
                            pass
                        else:
                            raise AssertionError("read-only/native entry accepted writes: " + name)
                    print(f"ACTION {manager} {backend}: {len(mounted)} accounts, identical profile names, email row/root identity, My Drive contents and shared sections, read-only/native link policy", flush=True)
                assert {a["identity"]["name"] for a in request(root)["accounts"]} == {"Identical profile name"}
                # Interrupt the actual publication connection, not just its consumer.
                preserved = {identity: retained(account(root, identity)) for identity in labels}
                bus.process.terminate()
                bus.process.wait(timeout=3)
                until("disconnected publication diagnosed", lambda: request(root).get("drive_presentation_error"))
                for identity in labels:
                    assert os.path.ismount(root / identity)
                    assert retained(account(root, identity)) == preserved[identity]
                    assert (root / identity / "file.bin").read_bytes() == ORIGINAL
                if manager_process.poll() is None:
                    assert_rows(manager_process.pid, labels, set())
                    manager_process.terminate(); manager_process.wait(timeout=5)
                if not bus.connection.is_closed(): bus.connection.close_sync(None)
                bus.process = subprocess.Popen(["dbus-daemon", "--nofork", "--print-address=1", "--config-file=" + str(bus.directory / "bus.conf")],
                    stdout=subprocess.PIPE, stderr=bus.log, text=True, start_new_session=True)
                assert select.select([bus.process.stdout], [], [], 5)[0]
                assert bus.process.stdout.readline().strip().split(",guid=", 1)[0] == bus.address
                bus.process.stdout.close()
                bus.connection = Gio.DBusConnection.new_for_address_sync(bus.address,
                    Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
                bus.connection.set_exit_on_close(False)
                until("publication reconnects without daemon restart", lambda: not request(root).get("drive_presentation_error"))
                manager_process = start_manager()
                assert_rows(manager_process.pid, labels, set(labels))
                for identity in labels: assert retained(account(root, identity)) == preserved[identity]
                print(f"ACTION {manager} {backend}: actual session-bus loss diagnosed; mounts/bytes retained; publication reconnects without daemon restart and recovers exactly one row/account", flush=True)
                request(root, {"PinFile": {"account_id": "alice", "entry_id": "pin", "pinned": True}})
                # Explicit pin work is paused until resumed. No pending saves yet.
                frame = until("owned manager frame for visual icon evidence", lambda: next((n for n in nodes(manager_process.pid) if visible(n) and n.get_role() == Atspi.Role.FRAME), None))
                window = manager_window(manager_process.pid, frame.get_name())
                dispatch(f"run(hl.dsp.focus({{window={json.dumps('address:' + window['address'])}}}))")
                geometry = f"{window['at'][0]},{window['at'][1]} {window['size'][0]}x{window['size'][1]}"
                screenshot = root / "native-devices-icons.png"
                subprocess.run(["grim", "-g", geometry, str(screenshot)], check=True, timeout=5)
                print(f"SCREENSHOT {manager} {backend}: {screenshot}; actual icon appearance requires visual review", flush=True)
                request(root, {"SetPaused": {"account_id": "alice", "paused": False}})
                wait_account(root, "alice", lambda a: any(p["entry_id"] == "pin" and isinstance(p["state"], dict) and "Available" in p["state"] for p in a["pins"]))
                request(root, {"SetPaused": {"account_id": "alice", "paused": True}})
                for name, value in (("file.bin", SAVED), ("cold.bin", b"separate pending bytes\0\xfc")):
                    if name == "cold.bin": assert (root / "alice" / name).read_bytes() == ORIGINAL
                    with (root / "alice" / name).open("wb") as stream:
                        stream.write(value); stream.flush(); os.fsync(stream.fileno())
                (root / "remote-edit").touch()
                request(root, {"SyncNow": {"account_id": "alice"}})
                wait_account(root, "alice", lambda a: any(c["entry_id"] == "file" for c in a["conflicts"]))
                (root / "deny-bob").touch()
                request(root, {"SyncNow": {"account_id": "bob"}})
                wait_account(root, "bob", lambda a: a["needs_reconnect"])
                assert pointer_click(lambda: row(manager_process.pid, labels["bob"]))
                until("auth-needs-repair device still opens cached root", lambda: row(manager_process.pid, "bob-only.bin"))
                assert (root / "bob/file.bin").read_bytes() == ORIGINAL
                for identity in labels:
                    request(root, {"SetOffline": {"account_id": identity, "offline": True}})
                assert_rows(manager_process.pid, labels, set(labels))
                for identity in labels:
                    assert pointer_click(lambda identity=identity: row(manager_process.pid, labels[identity]))
                    until("mounted offline/auth-repair root " + identity, lambda identity=identity: row(manager_process.pid, identity + "-only.bin"))
                    assert (root / identity / (identity + "-only.bin")).read_bytes() == identity.encode()
                    assert (root / identity / "Shared with you/Reader folder/shared.bin").read_bytes() == ORIGINAL
                    assert (root / identity / "Shared Drives/Team [team]/shared.bin").read_bytes() == ORIGINAL
                (root / "hold-bob-cold").unlink()
                try:
                    (root / "bob/cold.bin").read_bytes()
                except OSError:
                    pass
                else:
                    raise AssertionError("uncached offline open falsely returned bytes")
                request(root, {"SetPaused": {"account_id": "alice", "paused": False}})
                assert request(root, {"OpenNativePath": {"path": str(root / "alice/notes.gdoc")}}, error=True)
                assert not (root / "opener-entered").exists(), "offline native document must not launch a browser"
                saved = {identity: retained(account(root, identity)) for identity in labels}
                credentials = {identity: (root / "credentials" / identity).read_bytes() for identity in labels}
                modes = {name: stat.S_IMODE((root / "alice" / name).stat().st_mode) for name in ("file.bin", "readonly.bin", "notes.gdoc")}
                downloads = (root / "downloads").read_bytes()
                close_interfaces(root, env, daemon_log)
                assert_rows(manager_process.pid, labels, set(labels))
                print(f"ACTION {manager} {backend}: actual Settings close and keyboard TUI close leave native rows mounted", flush=True)
                for blocker in ("file", "cwd"):
                    held = (root / "alice/file.bin").open("rb") if blocker == "file" else subprocess.Popen(["sleep", "60"], cwd=root / "alice")
                    try:
                        unmount(manager_process.pid, labels["alice"])
                        refused = until("busy refusal is actionable", lambda: (s if s.get("drive_unmount_errors", {}).get("alice") else None) if (s := request(root)) else None)
                        assert len([p for p in refused["notifications"]["problems"] if p["account_id"] == "alice" and p["kind"] == "unmount"]) == 1
                        if notifications is None:
                            until("notification absence cannot become success", lambda: "unavailable" in request(root)["notifications"]["status"].lower())
                            notifications = NotificationHost(bus.connection)
                        until("real notification transport accepts refusal", lambda: any("Safe unmount" in str(call) for call in notifications.calls))
                        until("delivery acknowledged", lambda: any(p["account_id"] == "alice" and p["kind"] == "unmount" and p["outcome"] == "Accepted" for p in request(root)["notifications"]["problems"]))
                        assert_rows(manager_process.pid, labels, set(labels))
                        durable_bytes()
                    finally:
                        if blocker == "file": held.close()
                        else: held.terminate(); held.wait(timeout=3)
                    acknowledge_refusal(manager_process.pid, manager)
                    unmount(manager_process.pid, labels["alice"])
                    assert_rows(manager_process.pid, labels, set(labels) - {"alice"})
                    assert retained(account(root, "alice")) == saved["alice"]
                    remount("alice")
                    durable_bytes()
                    assert os.path.ismount(root / "unrelated-fuse")
                    assert (root / "unrelated-fuse/file.bin").read_bytes() == ORIGINAL
                    assert "alice" not in request(root).get("drive_unmount_errors", {})
                    print(f"ACTION {manager} {backend}: native {blocker} refusal, notification failure/recovery, safe retry and distinct remount", flush=True)
                # Context Unmount must pass through the same opener guard.
                if manager == "nautilus":
                    manager_process.terminate(); manager_process.wait(timeout=5)
                    manager_process = start_manager()
                    until("Files parent directory", lambda: row(manager_process.pid, "alice"))
                gate = root / "opener-gate"
                gate.touch()
                request(root, {"OpenStorage": {"account_id": "alice"}})
                until("public opener admitted", lambda: (root / "opener-entered").exists())
                try:
                    if manager == "nautilus": directory_unmount(manager_process.pid)
                    else: unmount(manager_process.pid, labels["alice"])
                    until("opener refusal", lambda: "opener" in (request(root).get("notice") or "").lower())
                    assert_rows(manager_process.pid, labels, set(labels))
                    durable_bytes()
                finally:
                    gate.unlink()
                until("opener completed", lambda: "Open storage requested" in (request(root).get("notice") or ""))
                acknowledge_refusal(manager_process.pid, manager)
                unmount(manager_process.pid, labels["alice"])
                assert_rows(manager_process.pid, labels, set(labels) - {"alice"})
                remount("alice")
                # Independent real detachment and immediate repeated sessions.
                for _ in range(2):
                    subprocess.run(["fusermount3", "-u", "--", str(root / "alice")], check=True, timeout=5)
                    wait_account(root, "alice", lambda a: a["mount"] == "Unmounted")
                    assert_rows(manager_process.pid, labels, set(labels) - {"alice"})
                    remount("alice")
                    durable_bytes()
                unmount(manager_process.pid, labels["dave"])
                assert_rows(manager_process.pid, labels, set(labels) - {"dave"})
                obstruction = root / "dave/keep-existing-contents"
                obstruction.write_bytes(b"never delete to repair mount")
                request(root, {"Mount": {"account_id": "dave"}})
                wait_account(root, "dave", lambda a: isinstance(a["mount"], dict) and "Failed" in a["mount"])
                assert_rows(manager_process.pid, labels, set(labels) - {"dave"})
                assert obstruction.read_bytes() == b"never delete to repair mount"
                assert retained(account(root, "dave")) == saved["dave"]
                obstruction.unlink()
                remount("dave")
                manager_process.terminate(); manager_process.wait(timeout=5)
                manager_process = start_manager()
                assert_rows(manager_process.pid, labels, set(labels))
                assert os.path.ismount(root / "unrelated-fuse")
                assert (root / "unrelated-fuse/file.bin").read_bytes() == ORIGINAL
                print(f"ACTION {manager} {backend}: independent detach, repeated remount, existing-contents mount failure/recovery and actual monitor reconnect", flush=True)
                # Deliberately unmounted activated accounts must return next start.
                unmount(manager_process.pid, labels["alice"])
                assert_rows(manager_process.pid, labels, set(labels) - {"alice"})
                request(root, "Quit")
                assert daemon.wait(timeout=15) == 0
                assert_rows(manager_process.pid, labels, set())
                daemon = start_daemon()
                for identity in labels: wait_account(root, identity, lambda a: a["mount"] == "Mounted")
                assert_rows(manager_process.pid, labels, set(labels))
                for identity in labels:
                    assert retained(account(root, identity)) == saved[identity]
                    assert (root / "credentials" / identity).read_bytes() == credentials[identity]
                durable_bytes()
                assert {name: stat.S_IMODE((root / "alice" / name).stat().st_mode) for name in modes} == modes
                assert (root / "downloads").read_bytes() == downloads
                assert not (root / "config/autostart/syncjetty.desktop").exists(), "startup restoration must not opt in to login startup"
                print(f"ACTION {manager} {backend}: safe Quit retirement, next-start deliberate-unmount restoration, exact pending/conflict/pin/metadata/mode/credential retention; no cloud completion or login opt-in", flush=True)
                # Explicitly authorized isolated crash, never a cleanup shortcut.
                durable_bytes()
                daemon.send_signal(signal.SIGKILL)
                daemon.wait(timeout=5)
                for identity, label in labels.items():
                    until("crashed daemon native row retired " + identity, lambda label=label: not row(manager_process.pid, label))
                daemon = start_daemon()
                for identity in labels: wait_account(root, identity, lambda a: a["mount"] == "Mounted")
                assert_rows(manager_process.pid, labels, set(labels))
                durable_bytes()
                for identity in labels: assert retained(account(root, identity)) == saved[identity]
                assert {name: stat.S_IMODE((root / "alice" / name).stat().st_mode) for name in modes} == modes
                for identity in labels:
                    assert (root / "credentials" / identity).read_bytes() == credentials[identity]
                assert (root / "downloads").read_bytes() == downloads
                assert sentinel.read_bytes() == b"unrelated directory contents\0\xff"
                current = pathlib.Path("/proc/self/mountinfo").read_text().splitlines()
                assert os.path.ismount(root / "unrelated-fuse")
                assert (root / "unrelated-fuse/file.bin").read_bytes() == ORIGINAL
                assert all(line in current for line in mounts_before), "unrelated pre-existing mounts changed"
                print(f"ACTION {manager} {backend}: owned daemon crash/stale-mount recovery retains names, approvals, state and exact durable bytes; pre-existing mounts unchanged", flush=True)
                # Dirty disconnect must refuse without retiring its native entry.
                snapshot = request(root, {"ReviewDisconnect": {"account_id": "alice"}})
                review = next(r for r in snapshot["disconnect_reviews"] if r["identity"]["id"] == "alice")
                assert review["pending_uploads"] and review["conflicts"]
                assert request(root, {"Disconnect": {"account_id": "alice", "review": review["revision"]}}, error=True)
                assert_rows(manager_process.pid, labels, set(labels))
                durable_bytes()
                # Clean account removal must affect only its own entry/credentials.
                snapshot = request(root, {"ReviewDisconnect": {"account_id": "carol"}})
                review = next(r for r in snapshot["disconnect_reviews"] if r["identity"]["id"] == "carol")
                assert review["pending_uploads"] == 0 and review["conflicts"] == 0
                request(root, {"Disconnect": {"account_id": "carol", "review": review["revision"]}})
                until("clean disconnect committed", lambda: not any(a["identity"]["id"] == "carol" for a in request(root)["accounts"]))
                assert_rows(manager_process.pid, labels, set(labels) - {"carol"})
                assert not (root / "credentials/carol").exists()
                for identity in ("alice", "bob", "dave"): assert (root / "credentials" / identity).read_bytes() == credentials[identity]
                held = (root / "dave/file.bin").open("rb")
                try:
                    error = request(root, "Quit", error=True)
                    assert "dave" in error and "remains" in error
                    assert_rows(manager_process.pid, labels, {"dave"})
                    assert account(root, "dave")["mount"] == "Mounted"
                    for identity in ("alice", "bob"): assert account(root, identity)["mount"] == "Unmounted"
                    assert (root / "dave/file.bin").read_bytes() == ORIGINAL
                    assert retained(account(root, "alice")) == saved["alice"]
                    assert daemon.poll() is None
                finally:
                    held.close()
                request(root, "Quit")
                assert daemon.wait(timeout=15) == 0
                assert_rows(manager_process.pid, labels, set())
                print(f"PASS {manager} {backend}: native lifecycle/recovery matrix including disconnect safeguards and partial multi-account Quit refusal/retry. LIMITATION: saved native icon appearance requires visual review. Unrelated overmount/legacy filesystem naming are not exercised by this native scenario; existing lower-level coverage must be reported separately.", flush=True)
            finally:
                (root / "opener-gate").unlink(missing_ok=True)
                if manager_process and manager_process.poll() is None:
                    manager_process.terminate(); manager_process.wait(timeout=5)
                if daemon and daemon.poll() is None:
                    try:
                        snapshot = request(root)
                        (root / "cleanup-snapshot.json").write_text(json.dumps(snapshot, indent=2))
                        request(root, "Quit")
                        daemon.wait(timeout=15)
                    except (OSError, AssertionError, subprocess.TimeoutExpired) as error:
                        print(f"SAFE CLEANUP REFUSED: owned daemon pid={daemon.pid}; retained state/evidence {root}: {error}. No forced kill or lazy unmount.", file=sys.stderr, flush=True)
                        bus.keep_running = True
                        raise
                if notifications: notifications.close()
                remaining = [str(root / name) for name in (*labels, "unrelated-fuse") if os.path.ismount(root / name)]
                if remaining:
                    bus.keep_running = True
                    print(f"Retained owned mounts {remaining}; private bus {bus.address}, state {root}. Restart the controlled daemon with this fixture environment for recovery; no forced cleanup.", file=sys.stderr, flush=True)
                    raise AssertionError("Safe cleanup left owned mounts; recovery state retained")

assert os.environ.get("SYNCJETTY_TEST_DEVICES") == "1"
assert pathlib.Path("/dev/fuse").exists() and shutil.which("fusermount3"), "real FUSE prerequisites unavailable"
for manager in ("strata", "nautilus"):
    assert shutil.which(manager), f"Required native file manager unavailable: {manager}"
    result = subprocess.run([manager, "--version"], capture_output=True, text=True)
    print(manager, result.stdout.strip(), result.stderr.strip(), flush=True)
backends = [backend for backend, variable in (("wayland", "WAYLAND_DISPLAY"), ("x11", "DISPLAY")) if os.environ.get(variable)]
assert set(backends) == {"wayland", "x11"}, "Native Devices acceptance requires both Wayland and X11 displays"
with native.desktop_accessibility(BASE / "accessibility") as accessibility:
    for backend in backends:
        for manager in ("strata", "nautilus"):
            exercise(manager, backend, accessibility)
