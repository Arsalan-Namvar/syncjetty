"""Opt-in actual file-manager Devices actions, isolated bus/accounts/FUSE.

No injected sidebar rows, settings changes, personal accounts or direct bridge
Unmount calls: removal is always activated through the native accessible UI.
"""
import json
import os
import pathlib
import shutil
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
BASE = pathlib.Path(DIRECTORY).resolve()
POINTER = BASE / "device-pointer"
subprocess.run(["cc", "-Wall", "-Wextra", "-Werror", str(pathlib.Path(__file__).with_name("device_pointer.c")),
                "-o", str(POINTER), "-lwayland-client"], check=True)
ORIGINAL = b"original bytes\0\xff"
SAVED = b"durable local edit\0\xfe"


def until(description, predicate):
    return native.until(description, predicate, timeout=15)


def request(root, command="Snapshot"):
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
    frame = node
    while frame.get_role() != Atspi.Role.FRAME:
        frame = frame.get_parent()
    window = manager_window(node.get_process_id(), frame.get_name())
    target = json.dumps("address:" + window["address"])
    dispatch(f"run(hl.dsp.focus({{window={target}}}))")
    rect = node.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
    assert rect.width > 0 and rect.height > 0, "Native row must have a clickable rectangle"
    x = window["at"][0] + rect.x + rect.width // 2
    y = window["at"][1] + rect.y + rect.height // 2
    dispatch(f"run(hl.dsp.cursor.move({{x={x},y={y}}}))")
    subprocess.run([str(POINTER), str(button)], check=True, timeout=3)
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




def exercise(manager, backend, accessibility):
    root = BASE / (manager + "-" + backend)
    root.mkdir()
    for directory in ("home", "config", "data", "state", "runtime"):
        (root / directory).mkdir(mode=0o700)
    modules = pathlib.Path(os.environ.get("SYNCJETTY_TEST_GIO_MODULES", "target/gio")).resolve()
    assert modules.is_dir() and list(modules.glob("*.so")), "Install the GIO module in SYNCJETTY_TEST_GIO_MODULES (default target/gio)"
    owned_modules = root / "gio-modules"
    with native.PrivateBus(root / "bus") as bus:
        env = dict(os.environ, HOME=str(root / "home"), XDG_CONFIG_HOME=str(root / "config"),
            XDG_DATA_HOME=str(root / "data"), XDG_STATE_HOME=str(root / "state"),
            XDG_RUNTIME_DIR=str(root / "runtime"), DBUS_SESSION_BUS_ADDRESS=bus.address,
            GDK_BACKEND=backend, GIO_EXTRA_MODULES=str(owned_modules), GTK_A11Y="atspi", NO_AT_BRIDGE="0",
            SYNCJETTY_DEVICES_ROOT=str(root), SYNCJETTY_DEVICES_CHILD="1")
        if backend == "wayland":
            display = pathlib.Path(os.environ["WAYLAND_DISPLAY"])
            env["WAYLAND_DISPLAY"] = str(display if display.is_absolute() else pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / display)
        daemon = manager_process = None
        notifications = None
        opener = root / "bin"
        opener.mkdir()
        opener_script = opener / "xdg-open"
        opener_script.write_text('#!/bin/sh\n: > "$SYNCJETTY_DEVICES_ROOT/opener-entered"\nwhile test -e "$SYNCJETTY_DEVICES_ROOT/opener-gate"; do sleep 0.02; done\n')
        opener_script.chmod(0o700)
        env["PATH"] = str(opener) + os.pathsep + os.environ["PATH"]
        try:
            with (root / "daemon.log").open("wb") as daemon_log, (root / "manager.log").open("wb") as manager_log:
                daemon = subprocess.Popen([EXE, "--exact", "native_devices_in_strata_and_gnome_files", "--nocapture"], env=env, stdout=daemon_log, stderr=daemon_log)
                def ready():
                    assert daemon.poll() is None, "controlled daemon exited"
                    try:
                        snapshot = request(root)
                        return snapshot if len(snapshot["accounts"]) == 4 and all(a["mount"] == "Mounted" for a in snapshot["accounts"]) else None
                    except (OSError, AssertionError):
                        return None
                snapshot = until("real daemon mounts", ready)
                until("missing desktop integration diagnosed", lambda: request(root).get("drive_presentation_error"))
                assert (root / "alice/file.bin").read_bytes() == SAVED
                assert all(a["mount"] == "Mounted" for a in request(root)["accounts"])
                owned_modules.symlink_to(modules, target_is_directory=True)
                until("publication recovers without moving mounts", lambda: not request(root).get("drive_presentation_error"))
                print(f"ACTION {manager} {backend}: missing installed module diagnosed, working mounts retained, module installation recovery", flush=True)
                labels = {a["identity"]["id"]: "Google Drive — " + a["identity"]["email"] for a in snapshot["accounts"]}
                manager_process = subprocess.Popen([manager, str(root)], env=env, stdout=manager_log, stderr=manager_log)
                pid = manager_process.pid
                for label in labels.values():
                    until("actual Devices row " + label, lambda label=label: row(pid, label))
                drive = row(pid, labels["alice"])
                assert activate(drive), "actual Devices row cannot be activated"
                until("opened streamed root displays file.bin", lambda: row(pid, "file.bin"))
                assert (root / "alice/file.bin").read_bytes() == SAVED
                assert (root / "bob/file.bin").read_bytes() == ORIGINAL
                for blocker in ("file", "cwd"):
                    held = (root / "alice/file.bin").open("rb") if blocker == "file" else subprocess.Popen(["sleep", "60"], cwd=root / "alice")
                    try:
                        unmount(pid, labels["alice"])
                        refused = until("account-specific busy refusal", lambda: (s if s.get("drive_unmount_errors", {}).get("alice") else None) if (s := request(root)) else None)
                        assert len([p for p in refused["notifications"]["problems"] if p["account_id"] == "alice" and p["kind"] == "unmount"]) == 1
                        if blocker == "file":
                            until("notification service unavailable retains refusal", lambda: "unavailable" in request(root)["notifications"]["status"].lower())
                            assert request(root)["drive_unmount_errors"].get("alice")
                            notifications = NotificationHost(bus.connection)
                        until("actual freedesktop unmount notification accepted", lambda: any("Safe unmount" in str(call) for call in notifications.calls))
                        until("public unmount notification delivery acknowledged", lambda: any(p["account_id"] == "alice" and p["kind"] == "unmount" and p["outcome"] == "Accepted" for p in request(root)["notifications"]["problems"]))
                        assert next(a for a in refused["accounts"] if a["identity"]["id"] == "alice")["mount"] == "Mounted"
                        assert row(pid, labels["alice"])
                        assert (root / "alice/file.bin").read_bytes() == SAVED
                    finally:
                        if blocker == "file": held.close()
                        else: held.terminate(); held.wait(timeout=3)
                    # Files displays a modal refusal. Acknowledge it before
                    # activating the same native row again; never bypass it.
                    if manager == "nautilus":
                        acknowledgement = until("native busy refusal acknowledgement", lambda: next((n for n in nodes(pid) if visible(n) and n.get_role() == Atspi.Role.BUTTON and n.get_name() == "OK"), None))
                        assert activate(acknowledgement)
                    unmount(pid, labels["alice"])
                    until("busy blocker released and row retired", lambda: not row(pid, labels["alice"]))
                    assert "alice" not in request(root).get("drive_unmount_errors", {})
                    request(root, {"Mount": {"account_id": "alice"}})
                    until("new mounted session before next blocker", lambda: row(pid, labels["alice"]))
                    print(f"ACTION {manager} {backend}: {blocker} refusal, exact retained bytes, release, safe retry, retirement and remount", flush=True)
                unmount(pid, labels["alice"])
                until("actual row removed after safe unmount", lambda: not row(pid, labels["alice"]))
                assert (root / "bob/file.bin").read_bytes() == ORIGINAL
                after = request(root)
                alice = next(a for a in after["accounts"] if a["identity"]["id"] == "alice")
                assert alice["paused"] and alice["work_offline"] and alice["uploads"]
                request(root, {"Mount": {"account_id": "alice"}})
                until("remounted actual Devices row", lambda: row(pid, labels["alice"]))
                if manager == "nautilus":
                    manager_process.terminate()
                    manager_process.wait(timeout=5)
                    manager_process = subprocess.Popen([manager, str(root)], env=env, stdout=manager_log, stderr=manager_log)
                    pid = manager_process.pid
                    until("Files parent directory content", lambda: row(pid, "alice"))
                gate = root / "opener-gate"
                gate.touch()
                request(root, {"OpenStorage": {"account_id": "alice"}})
                until("engine storage opener admitted", lambda: (root / "opener-entered").exists())
                try:
                    if manager == "nautilus":
                        directory_unmount(pid)
                    else:
                        unmount(pid, labels["alice"])
                    until("safe opener guard refusal", lambda: "opener" in (request(root).get("notice") or "").lower())
                    assert row(pid, labels["alice"])
                    assert (root / "alice/file.bin").read_bytes() == SAVED
                    print(f"ACTION {manager} {backend}: {'directory context' if manager == 'nautilus' else 'sidebar'} Unmount respects engine opener guard", flush=True)
                finally:
                    gate.unlink()
                until("opener completed", lambda: "Open storage requested" in (request(root).get("notice") or ""))
                assert (root / "alice/file.bin").read_bytes() == SAVED
                manager_process.terminate()
                manager_process.wait(timeout=5)
                manager_process = subprocess.Popen([manager, str(root)], env=env, stdout=manager_log, stderr=manager_log)
                pid = manager_process.pid
                for label in labels.values():
                    until("reconnected actual Devices row " + label, lambda label=label: row(pid, label))
                assert (root / "alice/file.bin").read_bytes() == SAVED
                print(f"ACTION {manager} {backend}: file-manager monitor reconnect preserves actual rows and bytes", flush=True)
                print(f"PASS {manager} {backend}: actual Devices labels/click/bytes, native busy-file/cwd/opener refusal and retry, account isolation, pending offline work and remount. LIMITATION: supplied versus native icon appearance requires visual observation; no icon claim is made.", flush=True)
        finally:
            if notifications:
                notifications.close()
            if manager_process and manager_process.poll() is None:
                manager_process.terminate()
                manager_process.wait(timeout=5)
            if daemon and daemon.poll() is None:
                request(root, "Quit")
                daemon.wait(timeout=15)


assert os.environ.get("SYNCJETTY_TEST_DEVICES") == "1"
assert pathlib.Path("/dev/fuse").exists() and shutil.which("fusermount3"), "real FUSE prerequisites unavailable"
for manager in ("strata", "nautilus"):
    assert shutil.which(manager), f"Required native file manager unavailable: {manager}"
    result = subprocess.run([manager, "--version"], capture_output=True, text=True)
    print(manager, result.stdout.strip(), result.stderr.strip())
backends = [backend for backend, variable in (("wayland", "WAYLAND_DISPLAY"), ("x11", "DISPLAY")) if os.environ.get(variable)]
assert set(backends) == {"wayland", "x11"}, "Native Devices acceptance requires both Wayland and X11 displays"
with native.desktop_accessibility(BASE / "accessibility") as accessibility:
    for backend in backends:
        for manager in ("strata", "nautilus"):
            exercise(manager, backend, accessibility)
