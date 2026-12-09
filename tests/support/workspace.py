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


def upload_attempts(identity, entry):
    path = ROOT / "network"
    operations = [line.split()[1] for line in path.read_text().splitlines()
                  if line.split() in ([identity, "upload", entry], [identity, "upload-failed", entry],
                                      [identity, "upload-complete", entry])] if path.exists() else []
    return {"attempted": operations.count("upload"), "failed": operations.count("upload-failed"),
            "completed": operations.count("upload-complete"), "last": operations[-1] if operations else None}


def command(value):
    global daemon
    action = value["action"]
    identity = value.get("id", "alice")
    if action == "start":
        start()
        return env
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
    if action == "upload-attempts":
        return upload_attempts(identity, value.get("entry", "file"))["attempted"]
    if action == "wait-pending":
        kind = value.get("kind")
        if kind in ("failed-upload", "uploaded"):
            before, entry = value["after_attempt"], value.get("entry", "file")
            def settled_upload():
                attempts = upload_attempts(identity, entry)
                if attempts["attempted"] <= before or attempts["failed"] + attempts["completed"] != attempts["attempted"]:
                    return None
                if attempts["last"] != ("upload-failed" if kind == "failed-upload" else "upload-complete"):
                    return None
                account = next(account for account in fixture.request(ROOT)["accounts"] if account["identity"]["id"] == identity)
                settled = not account["checking"] and any(upload["entry_id"] == entry and
                    ((isinstance(upload["state"], dict) and "Failed" in upload["state"]) if kind == "failed-upload"
                     else upload["state"] == "Uploaded") for upload in account["uploads"])
                return account if settled else None
            return fixture.until("new provider upload settles as " + kind, settled_upload)
        return fixture.wait_account(ROOT, identity, lambda account: not account["checking"])
    if action == "legacy-conflict":
        root = fixture.until("targeted GTK conflict window", lambda: next((n for n in fixture.walk(fixture.Atspi.get_desktop(0)) if n.get_name() == "Syncjetty Settings" and n.get_role() != fixture.Atspi.Role.APPLICATION), None))
        review = fixture.until("functional targeted conflict review", lambda: next((n for n in fixture.walk(root) if n.get_name() == "Review versions — file" and n.get_action_iface()), None))
        assert review.get_action_iface().do_action(0)
        fixture.until("engine-reviewed local and Drive metadata", lambda: next((n for n in fixture.walk(root) if n.get_description() == "Reviewed versions — file" and "LOCAL" in fixture.text(n) and "DRIVE" in fixture.text(n)), None))
        close = next(n for n in fixture.walk(root) if n.get_name() == "Close settings")
        assert close.get_action_iface().do_action(0)
        return None
    if action == "pending-records":
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        for key, name, contents, folder in [("bad", "invalid/name", b"inspection bytes\x00\xff", False),
                ("archive", "Archive", b"", True), ("pin", "retained.bin", b"retained pin bytes", False),
                ("delete", "delete.bin", b"protected namespace bytes", False)]:
            records[key] = remote_record(key, name, contents, folder)
            records[key]["file"]["entry"]["parents"] = ["root"]
        for index in range(45):
            key = f"bad-{index:02}"
            records[key] = remote_record(key, "invalid/" + key)
        path.write_text(json.dumps(records))
        return None
    if action == "marker":
        assert value["name"] in ("deny-upload", "fail-original-upload", "deny-delete", "fail-list-alice")
        marker = ROOT / value["name"]
        if value["value"]: marker.touch()
        else: marker.unlink(missing_ok=True)
        return None
    if action == "remote":
        return json.loads((ROOT / f"remote-{identity}.json").read_text())
    if action == "owner-permission":
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        records[value["entry"]]["can_rename"] = value["allowed"]
        path.write_text(json.dumps(records))
        return None
    if action == "pending-paths":
        return {"inspection": str(ROOT / "inspection.bin"), "existing": str(ROOT / "existing.bin"),
                "uploaded_inspection": str(ROOT / "uploaded-inspection.bin")}
    if action == "inspection-bytes":
        assert (ROOT / "inspection.bin").read_bytes() == b"inspection bytes\x00\xff"
        return None
    if action == "uploaded-inspection-bytes":
        assert (ROOT / "uploaded-inspection.bin").read_bytes() == b"durable workspace local save\x00\xff"
        return None
    if action == "remote-placement":
        fixture.wait_account(ROOT, identity, lambda account: any(upload["entry_id"] == "file" and
                             upload["state"] == "Uploaded" for upload in account["uploads"]))
        # Discover the destination through the mounted filesystem before the remote move.
        if value["parent"] == "archive":
            with os.scandir(ROOT / f"{identity}-drive/Archive") as entries:
                next(entries, None)
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        record = records["file"]
        version = int(record["file"]["entry"]["version"]) + 1
        record["file"]["entry"].update(name=value["name"], parents=[value["parent"]], version=str(version))
        record["file"]["revision"] = f"etag-{version}"
        partial = path.with_suffix(".partial")
        partial.write_text(json.dumps(records)); partial.replace(path)
        fixture.request(ROOT, {"SyncNow": {"account_id": identity}})
        return fixture.wait_account(ROOT, identity, lambda account: not account["checking"] and any(
            entry["id"] == "file" and entry["name"] == value["name"] and entry["parents"] == [value["parent"]]
            for listing in account["listings"] for entry in listing["entries"]))
    if action == "existing-copy":
        (ROOT / "existing.bin").write_bytes(b"do not overwrite")
        return None
    if action == "existing-bytes":
        assert (ROOT / "existing.bin").read_bytes() == b"do not overwrite"
        return None
    if action == "delete-local":
        target = ROOT / f"{identity}-drive" / value["name"]
        if target.is_dir(): target.rmdir()
        else: target.unlink()
        return fixture.wait_account(ROOT, identity, lambda a: any(c["entry_id"] == value["entry"] for c in a["namespace_changes"]))
    if action == "pin-retain":
        fixture.request(ROOT, {"PinFile": {"account_id": identity, "entry_id": "pin", "pinned": True}})
        fixture.wait_account(ROOT, identity, lambda a: any(p["entry_id"] == "pin" and isinstance(p["state"], dict) and "Available" in p["state"] for p in a["pins"]))
        assert (ROOT / f"{identity}-drive/retained.bin").read_bytes() == b"retained pin bytes"
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text()); records["pin"]["trashed"] = True
        path.write_text(json.dumps(records))
        fixture.request(ROOT, {"SyncNow": {"account_id": identity}})
        return fixture.wait_account(ROOT, identity, lambda a: not a["checking"] and any(p["entry_id"] == "pin" for p in a["pins"]) and not any(e["id"] == "pin" for l in a["listings"] for e in l["entries"]))
    if action == "local-bytes":
        assert (ROOT / f"{identity}-drive/file.bin").read_bytes() == b"durable workspace local save\x00\xff"
        return None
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
        version = int(record["file"]["entry"]["version"]) + 1
        record["file"]["entry"].update(version=str(version), content_revision=f"content-{version}", size=str(len(record["bytes"])))
        record["file"]["revision"] = f"etag-{version}"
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
            names = []
            nodes = [fixture.Atspi.get_desktop(0)]
            while nodes:
                node = nodes.pop()
                if node is None:
                    continue
                node.clear_cache()
                if node.get_name():
                    names.append(node.get_name())
                nodes.extend(node.get_child_at_index(index) for index in range(node.get_child_count()))
            return names if (any(identity + "@example.test" in name for name in names)
                             and all(name in names for name in value.get("required", []))) else None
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
    for marker in ROOT.glob("hold-list-*"): marker.unlink()
    if daemon and daemon.poll() is None:
        daemon.send_signal(signal.SIGCONT)
        fixture.request(ROOT, "Quit")
        assert daemon.wait(timeout=8) == 0, "Safe fixture cleanup refused; data retained"
    fixture.stop_fixture_trays(env)
    log.close()
