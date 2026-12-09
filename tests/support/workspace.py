"""Owned external adapters for the Material workspace acceptance.

Reuses the Settings controlled provider and native accessibility bus; never
injects renderer state, writes engine persistence, or force-stops a daemon.
"""
import json
import os
import pathlib
import subprocess
import select
import signal
import sys

import settings as fixture

ROOT = fixture.BASE
ROOT.mkdir(parents=True, exist_ok=True)
(ROOT / "runtime").mkdir(mode=0o700)
(ROOT / "captures").mkdir(mode=0o700)
(ROOT / "conflict-fixture").touch()
log = (ROOT / "fixture.log").open("wb")
daemon = None
windows = []
portal = None
session_bus = None
portal_owner = None
desktop_input = {"appearance": None, "accent": None}


def desktop_values():
    values = {}
    appearance = desktop_input["appearance"]
    accent = desktop_input["accent"]
    if appearance is not None:
        values["color-scheme"] = fixture.GLib.Variant("u", appearance) if isinstance(appearance, int) else fixture.GLib.Variant("s", str(appearance))
    if accent is not None:
        values["accent-color"] = fixture.GLib.Variant("(ddd)", tuple(accent)) if isinstance(accent, list) else fixture.GLib.Variant("s", str(accent))
    return values


def desktop_read(connection, sender, path, interface, method, parameters, invocation):
    assert method == "ReadAll", "Only the read-only Settings method is allowed"
    invocation.return_value(fixture.GLib.Variant("(a{sa{sv}})", ({"org.freedesktop.appearance": desktop_values()},)))


def own_portal(value):
    global portal_owner
    operation = "RequestName" if value else "ReleaseName"
    parameters = fixture.GLib.Variant("(su)", ("org.freedesktop.portal.Desktop", 4)) if value else fixture.GLib.Variant("(s)", ("org.freedesktop.portal.Desktop",))
    reply = session_bus.connection.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", operation,
                                           parameters, None, fixture.Gio.DBusCallFlags.NONE, 1000, None)
    assert reply.unpack()[0] in (1, 4), "Could not control owned fixture portal"
    portal_owner = value
env = dict(os.environ, XDG_RUNTIME_DIR=str(ROOT / "runtime"),
           XDG_STATE_HOME=str(ROOT / "state"), XDG_CONFIG_HOME=str(ROOT / "config"),
           SYNCJETTY_SETTINGS_ROOT=str(ROOT), SYNCJETTY_SETTINGS_CAPTURE_DIR=str(ROOT / "captures"))
if os.environ.get("WAYLAND_DISPLAY"):
    display = pathlib.Path(os.environ["WAYLAND_DISPLAY"])
    env["WAYLAND_DISPLAY"] = str(display if display.is_absolute() else pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / display)


def start():
    global daemon
    daemon = fixture.launch(env, "daemon", log)
    fixture.until("workspace fixture daemon", lambda: fixture.request(ROOT))


def remote_record(identity, name, contents=b"baseline", folder=False):
    return {"file": {"entry": {"id": identity, "name": name, "mime_type":
            "application/vnd.google-apps.folder" if folder else "application/octet-stream",
            "parents": [] if folder else ["root"], "size": None if folder else str(len(contents)),
            "modified_time": None, "version": "1", "content_revision": None if folder else "content-1",
            "shortcut": None, "access": {"shared_with_me": False, "owners": [], "can_edit": True, "can_add_children": folder}},
            "revision": "etag-1", "can_edit": True, "can_add_children": folder},
            "bytes": list(contents), "trashed": False, "can_rename": True, "can_download": True}


def command(value):
    global daemon
    action = value["action"]
    identity = value.get("id", "alice")
    if action == "start":
        start()
        return env
    if action == "desktop":
        desktop_input.update(appearance=value.get("appearance"), accent=value.get("accent"))
        for key, setting in desktop_values().items():
            session_bus.connection.emit_signal(None, "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings", "SettingChanged",
                fixture.GLib.Variant("(ssv)", ("org.freedesktop.appearance", key, setting)))
        return None
    if action == "desktop-owner":
        own_portal(value["value"])
        return None
    if action == "preference-disk":
        directory = ROOT / "config/syncjetty"
        # A real unwritable directory is an external disk fixture, never an
        # injected renderer save result. Preserve the existing saved file.
        directory.chmod(0o700 if value["writable"] else 0o500)
        return None
    if action == "suspend":
        daemon.send_signal(signal.SIGSTOP if value["value"] else signal.SIGCONT)
        return None
    if action == "connect":
        (ROOT / "next-identity").write_text(identity)
        (ROOT / f"display-name-{identity}").write_text("同じ名前 — Shared account name " + "long identity " * 8)
        records = {"root": remote_record("root", "My Drive", folder=True), "file": remote_record("file", "file.bin")}
        (ROOT / f"remote-{identity}.json").write_text(json.dumps(records))
        fixture.request(ROOT, {"Connect": {"reconnect": None}})
        return fixture.until("connected " + identity, lambda: next((a for a in fixture.request(ROOT)["accounts"]
                             if a["identity"]["id"] == identity), None))
    if action == "activate":
        fixture.request(ROOT, {"Activate": {"account_id": identity, "mount_path": str(ROOT / f"{identity}-drive"),
                        "cache_bytes": 1024 ** 3, "accept_deletion": True}})
        return fixture.wait_account(ROOT, identity, lambda a: a["mount"] == "Mounted" and not a["checking"] and a["last_successful_check"] is not None)
    if action == "activate-refused":
        fixture.request(ROOT, {"Activate": {"account_id": identity, "mount_path": str(ROOT / f"{identity}-drive"),
                        "cache_bytes": 1024 ** 3, "accept_deletion": True}})
        return fixture.wait_account(ROOT, identity, lambda a: isinstance(a["mount"], dict) and "Failed" in a["mount"] and not a["checking"] and a["last_successful_check"] is not None)
    if action == "unmount":
        fixture.request(ROOT, {"Unmount": {"account_id": identity}})
        return fixture.wait_account(ROOT, identity, lambda a: a["mount"] == "Unmounted")
    if action in ("offline", "paused"):
        field, operation = ("offline", "SetOffline") if action == "offline" else ("paused", "SetPaused")
        snapshot = fixture.request(ROOT, {operation: {"account_id": identity, field: value["value"]}})
        if action == "offline" and value["value"]:
            fixture.wait_account(ROOT, identity, lambda a: a["work_offline"] and not a["checking"])
        return snapshot
    if action == "sync":
        return fixture.request(ROOT, {"SyncNow": {"account_id": identity}})
    if action == "hold":
        marker = ROOT / f"hold-list-{identity}"
        if value["value"]: marker.touch()
        else: marker.unlink(missing_ok=True)
        return None
    if action == "revoke":
        (ROOT / f"revoked-{identity}").touch()
        try:
            fixture.request(ROOT, {"SyncNow": {"account_id": identity}})
        except AssertionError as error:
            assert "Reconnect this account" in str(error), error
        return fixture.wait_account(ROOT, identity, lambda a: a["needs_reconnect"])
    if action == "hydrate":
        assert (ROOT / f"{identity}-drive/file.bin").read_bytes() == b"baseline"
        return None
    if action == "save":
        destination = ROOT / f"{identity}-drive/file.bin"
        with destination.open("wb") as saved:
            saved.write(b"durable workspace local save\x00\xff")
            saved.flush()
            os.fsync(saved.fileno())
        fixture.wait_account(ROOT, identity, lambda a: bool(a["uploads"]))
        assert destination.read_bytes() == b"durable workspace local save\x00\xff"
        return None
    if action == "conflict":
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        record = records["file"]
        record["bytes"] = list(b"concurrent cloud edit")
        record["file"]["entry"].update(version="2", content_revision="content-2", size="21")
        record["file"]["revision"] = "etag-2"
        partial = path.with_suffix(".partial")
        partial.write_text(json.dumps(records)); partial.replace(path)
        fixture.request(ROOT, {"SetOffline": {"account_id": identity, "offline": False}})
        fixture.request(ROOT, {"SyncNow": {"account_id": identity}})
        return fixture.wait_account(ROOT, identity, lambda a: bool(a["conflicts"]) and not a["checking"])
    if action == "remove":
        snapshot = fixture.request(ROOT, {"ReviewDisconnect": {"account_id": identity}})
        review = next(r for r in snapshot["disconnect_reviews"] if r["identity"]["id"] == identity)
        return fixture.request(ROOT, {"Disconnect": {"account_id": identity, "review": review["revision"]}})
    if action == "snapshot":
        return fixture.request(ROOT)
    if action == "stop":
        fixture.request(ROOT, "Quit")
        assert daemon.wait(timeout=8) == 0
        return None
    if action == "a11y":
        def selected_names():
            names = [node.get_name() for node in fixture.walk(fixture.Atspi.get_desktop(0)) if node.get_name()]
            return names if any(identity + "@example.test" in name for name in names) else None
        return fixture.until("native selected account accessibility", selected_names)
    if action == "native-back":
        node = fixture.until("native All accounts action", lambda: next((n for n in fixture.walk(fixture.Atspi.get_desktop(0))
                    if n.get_name() == "All accounts" and n.get_action_iface()), None))
        assert node.get_action_iface().do_action(0)
        return None
    if action == "legacy":
        # Host launch must expose an actual GTK window targeting the selected ID.
        def locate():
            for app in fixture.walk(fixture.Atspi.get_desktop(0)):
                if app.get_name() == "Syncjetty Settings" and app.get_role() != fixture.Atspi.Role.APPLICATION:
                    return app
        root = fixture.until("legacy settings real accessible window", locate)
        fixture.until("legacy selected identity", lambda: any(identity + "@example.test" in fixture.text(node)
                      for node in fixture.walk(root) if node.get_name() == "Selected account" or node.get_description() == "Selected account"))
        close = next(n for n in fixture.walk(root) if n.get_name() == "Close settings")
        assert close.get_action_iface().do_action(0)
        return None
    raise AssertionError(f"Unknown fixture action: {action}")


try:
    with fixture.PrivateBus(ROOT / "session") as bus, fixture.desktop_accessibility(ROOT / "accessibility") as accessibility:
        session_bus = bus
        portal = fixture.Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.freedesktop.portal.Settings"><method name="ReadAll"><arg type="as" direction="in"/><arg type="a{sa{sv}}" direction="out"/></method><signal name="SettingChanged"><arg type="s"/><arg type="s"/><arg type="v"/></signal></interface></node>')
        bus.connection.register_object('/org/freedesktop/portal/desktop', portal.interfaces[0], desktop_read, None, None)
        own_portal(True)
        info = fixture.Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.a11y.Bus"><method name="GetAddress"><arg type="s" direction="out"/></method></interface></node>')
        def address(connection, sender, path, interface, method, parameters, invocation):
            invocation.return_value(fixture.GLib.Variant('(s)', (accessibility.address,)))
        bus.connection.register_object('/org/a11y/bus', info.interfaces[0], address, None, None)
        fixture.Gio.bus_own_name_on_connection(bus.connection, 'org.a11y.Bus', fixture.Gio.BusNameOwnerFlags.NONE, None, None)
        status_info = fixture.Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.a11y.Status"><property name="IsEnabled" type="b" access="read"/><property name="ScreenReaderEnabled" type="b" access="read"/></interface></node>')
        bus.connection.register_object('/org/a11y/bus', status_info.interfaces[0], None, lambda *args: fixture.GLib.Variant('b', True), None)
        env.update(DBUS_SESSION_BUS_ADDRESS=bus.address, AT_SPI_BUS_ADDRESS=accessibility.address,
                   ACCESSIBILITY_ENABLED="1", GTK_A11Y="atspi", NO_AT_BRIDGE="0")
        while True:
            while fixture.GLib.MainContext.default().pending(): fixture.GLib.MainContext.default().iteration(False)
            if not select.select([sys.stdin], [], [], 0.02)[0]: continue
            line = sys.stdin.readline()
            if not line: break
            try:
                result = command(json.loads(line))
                print(json.dumps({"ok": result}), flush=True)
            except BaseException as error:
                try:
                    snapshot = fixture.request(ROOT)
                    (ROOT / "failure-snapshot.json").write_text(json.dumps(snapshot, indent=2))
                    print(json.dumps({"action": json.loads(line)["action"], "state": snapshot}), file=sys.stderr, flush=True)
                except (OSError, AssertionError):
                    pass
                print(json.dumps({"error": repr(error)}), flush=True)
finally:
    preference_directory = ROOT / "config/syncjetty"
    if preference_directory.is_dir(): preference_directory.chmod(0o700)
    for marker in ROOT.glob("hold-list-*"): marker.unlink()
    if daemon and daemon.poll() is None:
        daemon.send_signal(signal.SIGCONT)
        fixture.request(ROOT, "Quit")
        assert daemon.wait(timeout=8) == 0, "Safe fixture cleanup refused; data retained"
    fixture.stop_fixture_trays(env)
    log.close()
