"""Real Electron/IPC/FUSE plus notification D-Bus acceptance, no Google credentials.

Default: private notification bus, controlled native GTK notification daemon.
--native: existing desktop daemon, human observes/clicks the actual notification.
Never replaces the user's notification owner, changes config or closes other apps.
"""
import contextlib
import concurrent.futures
import fcntl
import os
import sys
import json
import pathlib
import subprocess
import time
import signal
import importlib.util
import gi

gi.require_version("Gio", "2.0")
gi.require_version("Gtk", "4.0")
from gi.repository import Gio, GLib

native = "--native" in sys.argv
if native:
    sys.argv.remove("--native")
spec = importlib.util.spec_from_file_location("settings_support", pathlib.Path(__file__).with_name("settings.py"))
s = importlib.util.module_from_spec(spec)
spec.loader.exec_module(s)
if action := os.environ.get("SYNCJETTY_NOTIFICATION_ACTION"):
    # Keep libatspi's synchronous tree reads and action call outside the GTK
    # server process. The parent pumps its real main loop while we observe it.
    target = json.loads(action)
    assert s.Atspi.init() == 0, "Action observer must initialize on the owned accessibility bus"
    try:
        s.Atspi.set_timeout(1000, 3000)
        desktop = s.Atspi.get_desktop(0)
        desktop.set_cache_mask(s.Atspi.Cache.NONE)
        def find_button():
            for index in range(desktop.get_child_count()):
                app = desktop.get_child_at_index(index)
                if app is None or app.get_process_id() != target["pid"]:
                    continue
                app.set_cache_mask(s.Atspi.Cache.NONE)
                # Only descend into this notification. Other GTK top-levels
                # may already be closed and must not stall targeted review.
                for index in range(app.get_child_count()):
                    node = app.get_child_at_index(index)
                    if node is not None and node.get_name() == target["title"]:
                        return next((child for child in s.walk(node)
                            if child.get_role() == s.Atspi.Role.PUSH_BUTTON
                            and (child.get_name() == target["label"] or
                                 (target["label"] == 'Open notification' and child.get_description() == target["label"]))
                            and child.get_action_iface() and child.get_action_iface().get_n_actions()), None)
        button = s.until("rendered notification action", find_button)
        assert button.get_action_iface().do_action(0), "Rendered notification rejected its accessible action"
    finally:
        s.Atspi.exit()
    raise SystemExit(0)

assert os.environ.get("DBUS_SESSION_BUS_ADDRESS"), "Actual desktop session bus required"
backends = os.environ.get("SYNCJETTY_NOTIFICATION_BACKENDS", "wayland,x11").split(",")
if len(backends) > 1:
    # GTK chooses one display backend per process. Observe each in its own
    # process rather than accidentally rendering every notification on Wayland.
    for backend in backends:
        subprocess.run([sys.executable, __file__, *sys.argv[1:], *(["--native"] if native else [])], env=dict(os.environ, GDK_BACKEND=backend, SYNCJETTY_NOTIFICATION_BACKENDS=backend), check=True)
    raise SystemExit(0)
os.environ["GDK_BACKEND"] = backends[0]
assert os.access("/dev/fuse", os.R_OK | os.W_OK), "Usable FUSE required"
backends = os.environ.get("SYNCJETTY_NOTIFICATION_BACKENDS", "wayland,x11").split(",")
for backend in backends:
    assert backend in ("wayland", "x11"), backend
    assert os.environ.get("WAYLAND_DISPLAY" if backend == "wayland" else "DISPLAY"), f"Required {backend} display unavailable"

real_bus = Gio.bus_get_sync(Gio.BusType.SESSION, None) if native else None

XML = """<node><interface name='org.freedesktop.Notifications'>
<method name='GetCapabilities'><arg type='as' direction='out'/></method>
<method name='Notify'><arg type='s' direction='in'/><arg type='u' direction='in'/><arg type='s' direction='in'/><arg type='s' direction='in'/><arg type='s' direction='in'/><arg type='as' direction='in'/><arg type='a{sv}' direction='in'/><arg type='i' direction='in'/><arg type='u' direction='out'/></method>
<method name='CloseNotification'><arg type='u' direction='in'/></method>
<signal name='ActionInvoked'><arg type='u'/><arg type='s'/></signal>
<signal name='NotificationClosed'><arg type='u'/><arg type='u'/></signal>
</interface></node>"""

class NotificationDaemon:
    """Controlled infrastructure, with a rendered native surface and real actions."""
    def __init__(self, address):
        self.bus = Gio.DBusConnection.new_for_address_sync(address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        self.calls = []
        self.windows = {}
        self.actions = True
        self.fail = False
        self.block = False
        self.blocked = []
        self.quit_completed = False
        self.late_deliveries = []
        self.owner = None
        self.registration = self.bus.register_object("/org/freedesktop/Notifications", Gio.DBusNodeInfo.new_for_xml(XML).interfaces[0], self.method, None, None)
        self.start()
    def start(self):
        self.owner = Gio.bus_own_name_on_connection(self.bus, "org.freedesktop.Notifications", Gio.BusNameOwnerFlags.NONE, None, None)
    def stop(self):
        if self.owner is not None:
            Gio.bus_unown_name(self.owner)
            self.owner = None
    def method(self, bus, sender, path, interface, method, parameters, invocation):
        if method == "GetCapabilities":
            invocation.return_value(GLib.Variant("(as)", (["body", "actions"] if self.actions else ["body"],)))
        elif method == "CloseNotification":
            identity = parameters.unpack()[0]
            if identity in self.windows:
                self.windows.pop(identity).close()
            invocation.return_value(None)
        elif method == "Notify":
            if self.quit_completed:
                self.late_deliveries.append(parameters.unpack())
                invocation.return_dbus_error("org.freedesktop.Notifications.Failed", "Delivery after successful Quit")
                return
            if self.block:
                self.blocked.append(invocation)
                return
            if self.fail:
                invocation.return_dbus_error("org.freedesktop.Notifications.Failed", "Controlled delivery failure")
                return
            values = parameters.unpack()
            self.calls.append(values)
            identity = len(self.calls)
            window = Gtk.Window(title=f"Controlled desktop notification {identity}")
            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
            if "default" in values[5][::2]:
                # Use GtkButton's native text label for the whole notification
                # body, so its real accessible name comes from rendered text.
                opening = Gtk.Button(label=values[3] + "\n" + values[4])
                opening.update_property([Gtk.AccessibleProperty.DESCRIPTION], ["Open notification"])
                opening.get_child().set_wrap(True)
                opening.connect("clicked", lambda _, i=identity: self.invoke(i, "default"))
                box.append(opening)
            else:
                box.append(Gtk.Label(label=values[3]))
                box.append(Gtk.Label(label=values[4], wrap=True))
            for action, label in zip(values[5][::2], values[5][1::2]):
                if action == "default":
                    continue
                button = Gtk.Button(label=label)
                button.connect("clicked", lambda _, i=identity, a=action: self.invoke(i, a))
                box.append(button)
            close = Gtk.Button(label="Dismiss notification")
            close.connect("clicked", lambda _, i=identity: self.dismiss(i))
            box.append(close)
            window.set_child(box)
            window.present()
            self.windows[identity] = window
            invocation.return_value(GLib.Variant("(u)", (identity,)))
    def release_blocked(self):
        for invocation in self.blocked:
            invocation.return_dbus_error("org.freedesktop.Notifications.Failed", "Held native notification released")
        self.blocked.clear()
    def invoke(self, identity, action):
        self.bus.emit_signal(None, "/org/freedesktop/Notifications", "org.freedesktop.Notifications", "ActionInvoked", GLib.Variant("(us)", (identity, action)))
    def dismiss(self, identity):
        if identity in self.windows:
            self.windows.pop(identity).close()
        self.bus.emit_signal(None, "/org/freedesktop/Notifications", "org.freedesktop.Notifications", "NotificationClosed", GLib.Variant("(uu)", (identity, 2)))


def record(identity, folder=False):
    contents = b"original bytes"
    return {"file": {"entry": {"id": identity, "name": "My Drive" if folder else identity + ".txt", "mime_type": "application/vnd.google-apps.folder" if folder else "application/octet-stream", "parents": [] if folder else ["root"], "size": None if folder else str(len(contents)), "modified_time": None, "version": "1", "content_revision": None if folder else "content-1", "shortcut": None, "access": {"shared_with_me": False, "owners": [], "can_edit": True, "can_add_children": folder}}, "revision": "etag-1", "can_edit": True, "can_add_children": folder}, "bytes": [] if folder else list(contents), "trashed": False, "can_rename": True, "can_download": True}


class RetainedDaemonError(AssertionError):
    pass


def exercise(backend):
    root = s.BASE / backend
    root.mkdir()
    (root / "runtime").mkdir(mode=0o700)
    (root / "conflict-fixture").touch()
    shutdown_files = {f"shutdown-{index:02}": f"durable shutdown save {index}".encode() for index in range(24)}
    for identity in ("alice", "bob"):
        records = {"root": record("root", True), "file": record("file"), "permission": record("permission")}
        if identity == "alice":
            records.update((entry, record(entry)) for entry in shutdown_files)
        (root / f"remote-{identity}.json").write_text(json.dumps(records))
    env = dict(os.environ, GDK_BACKEND=backend, SYNCJETTY_WORKSPACE_BACKEND=backend, XDG_RUNTIME_DIR=str(root / "runtime"), XDG_STATE_HOME=str(root / "state"), XDG_CONFIG_HOME=str(root / "config"), SYNCJETTY_SETTINGS_ROOT=str(root))
    if backend == "wayland":
        display = pathlib.Path(os.environ["WAYLAND_DISPLAY"])
        env["WAYLAND_DISPLAY"] = str(display if display.is_absolute() else pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / display)
    notification = None
    if not native:
        notification = NotificationDaemon(env["DBUS_SESSION_BUS_ADDRESS"])
    else:
        capabilities = real_bus.call_sync("org.freedesktop.Notifications", "/org/freedesktop/Notifications", "org.freedesktop.Notifications", "GetCapabilities", None, None, Gio.DBusCallFlags.NO_AUTO_START, 3000, None).unpack()[0]
        assert "actions" in capabilities, "Native action acceptance requires desktop action support"
    window = None
    processes = []
    daemons = []
    routed_pid = None
    log = (root / "desktop.log").open("wb")
    program = s.stage_graphical(root, os.environ["SYNCJETTY_ENGINE"], env)
    env["SYNCJETTY_GRAPHICAL_PROGRAM"] = str(program)
    (root / 'bin').mkdir()
    (root / 'bin/syncjetty').symlink_to(program)
    def launch_daemon():
        process = s.launch(env, "daemon", log)
        daemons.append(process)
        return process
    def control(name, **args):
        return s.request(root, {name: args} if args else name)
    def problem(kind, account="alice"):
        return next((p for p in s.request(root)["notifications"]["problems"] if p["kind"] == kind and p["account_id"] == account), None)
    def notify(kind, account="alice"):
        result = s.until(f"native delivery {kind}/{account}", lambda: (p if p and p["outcome"] == "Accepted" else None) if (p := problem(kind, account)) else None)
        if notification:
            s.until("actual rendered notification", lambda: result["native_id"] in notification.windows and notification.windows[result["native_id"]].get_mapped())
            values = notification.calls[result["native_id"] - 1]
            assert account + "@example.test" in values[3]
            assert "secret-" not in str(values) and "original bytes" not in str(values) and "LOCAL" not in str(values)
        else:
            answer = input(f"{backend}: observe actual {kind} notification for {account}@example.test with sanitized reason. Type observed: ")
            assert answer == "observed", "Native rendering was not observed"
        return result
    def native_action(p, label="Review pending work"):
        if notification:
            # A fresh, separate observer avoids both stale children after the
            # first notification closes and synchronous GTK self-deadlock.
            if label == "Open notification":
                values = notification.calls[p["native_id"] - 1]
                assert "default" in values[5][::2], f"Native notification did not advertise body activation: {values[5]!r}"
                assert "review" in values[5][::2], f"Native notification did not advertise explicit review: {values[5]!r}"
            action_env = dict(os.environ, SYNCJETTY_NOTIFICATION_ACTION=json.dumps({
                "pid": os.getpid(), "title": f"Controlled desktop notification {p['native_id']}", "label": label}))
            observer = subprocess.Popen([sys.executable, __file__, *sys.argv[1:]],
                env=action_env, stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
            try:
                s.until("rendered notification action observer", lambda: observer.poll() is not None, timeout=15)
                assert observer.returncode == 0, "Actual notification action failed; inspect " + str(root / "desktop.log")
            finally:
                if observer.poll() is None:
                    observer.terminate()
                    try: observer.wait(timeout=3)
                    except subprocess.TimeoutExpired: observer.kill(); observer.wait(timeout=3)
        else:
            assert input(f"Click actual {label} on the notification, then type clicked: ") == "clicked"
    try:
        daemon = launch_daemon()
        s.until("controlled engine daemon", lambda: s.request(root))
        process = s.launch(env, "window", log); processes.append(process)
        window = s.Window(process, root)
        for identity in ("alice", "bob"):
            (root / "next-identity").write_text(identity)
            window.click("All accounts")
            window.click("Connect Google")
            window.contains('Connecting does not activate or mount a streamed drive.')
            window.click("Connect Google")
            s.until("connected account", lambda: any(a["identity"]["id"] == identity for a in s.request(root)["accounts"]))
            window.click("Use this identity")
            window.fill("Mount location", root / (identity + "-drive"))
            window.click("Review activation")
            window.check("I understand permanent deletion and approve activation for this exact account and location", True)
            window.click("Activate streamed drive")
            s.wait_account(root, identity, lambda a: a["mount"] == "Mounted")
            s.wait_account(root, identity, lambda a: any(l["folder_id"] == "root" and l["state"] == "Complete" for l in a["listings"]))
        mount = root / "alice-drive"
        assert (mount / "file.txt").read_bytes() == b"original bytes"
        control("SetOffline", account_id="alice", offline=True)
        with (mount / "file.txt").open("wb") as saved:
            saved.write(b"LOCAL durable bytes"); saved.flush(); os.fsync(saved.fileno())
        remote = root / "remote-alice.json"
        records = json.loads(remote.read_text())
        records["file"]["bytes"] = list(b"DRIVE concurrent bytes")
        records["file"]["file"]["entry"].update(version="2", content_revision="content-2", size="22")
        records["file"]["file"]["revision"] = "etag-2"
        remote.write_text(json.dumps(records))
        window.close()
        control("SetOffline", account_id="alice", offline=False)
        conflict = notify("conflict")
        native_action(conflict, "Dismiss notification")
        assert problem("conflict") and (mount / "file.txt").read_bytes() == b"LOCAL durable bytes"
        assert bytes(json.loads(remote.read_text())["file"]["bytes"]) == b"DRIVE concurrent bytes"
        count = len(notification.calls) if notification else None
        time.sleep(1)
        # Restart the daemon with the actual unresolved conflict and delivery journal.
        control("Quit")
        assert daemon.wait(timeout=8) == 0
        daemon = launch_daemon()
        s.until("persisted accepted conflict without replay", lambda: problem("conflict") and problem("conflict")["outcome"] == "Accepted")
        if notification:
            s.until("mount after restart", lambda: s.account(root, "alice")["mount"] == "Mounted")
            assert len(notification.calls) == count
        # Actual notification launches the installed selected frontend; review
        # preserves bytes and requires explicit same-account recovery.
        (root / "revoked-bob").touch()
        control("SetPaused", account_id="bob", paused=False)
        auth = notify("authentication", "bob")
        native_action(auth, "Open notification")
        window = s.Window(process, root)
        window.contains("bob@example.test")
        assert s.account(root, "bob")["needs_reconnect"]
        (root / "next-identity").write_text("bob")
        window.reconnect()
        s.wait_account(root, "bob", lambda a: not a["needs_reconnect"])
        s.until("real auth recovery removes problem", lambda: not problem("authentication", "bob"))
        # Conflict resolution uses the actual account panel and reviewed state.
        window.select_account("alice")
        window.click("Pending work")
        window.click_containing("file.txt", "conflict")
        window.click("Refresh conflict versions")
        window.check("Keep Drive", True)
        window.click("Review conflict confirmation")
        window.click("Confirm Keep Drive")
        s.until("actual conflict resolved", lambda: not problem("conflict"))
        assert (mount / "file.txt").read_bytes() == b"DRIVE concurrent bytes"
        (root / "deny-upload").touch()
        with (mount / "permission.txt").open("wb") as saved:
            saved.write(b"permission-held save"); saved.flush(); os.fsync(saved.fileno())
        window.select_account("bob")
        blocked = notify("upload")
        native_action(blocked)
        window.contains("alice@example.test")
        window.contains("permission")
        window.select_account("alice")
        assert (mount / "permission.txt").read_bytes() == b"permission-held save"
        assert bytes(json.loads(remote.read_text())["permission"]["bytes"]) == b"original bytes"
        (root / "deny-upload").unlink()
        control("SyncNow", account_id="alice")
        s.until("successful upload removes problem", lambda: not problem("upload"), timeout=12)
        assert bytes(json.loads(remote.read_text())["permission"]["bytes"]) == b"permission-held save"
        if notification:
            notification.stop()
            (root / "revoked-bob").touch()
            control("SetPaused", account_id="bob", paused=False)
            s.until("unavailable desktop visible in snapshot", lambda: "unavailable" in s.request(root)["notifications"]["status"])
            window.click("All accounts")
            window.contains("unavailable")
            assert problem("authentication", "bob") and s.account(root, "bob")["needs_reconnect"]
            notification.actions = False
            notification.start()
            no_actions = notify("authentication", "bob")
            assert notification.calls[no_actions["native_id"] - 1][5] == []
            window.click("All accounts")
            window.contains("no actions")
            window.select_account("bob")
            (root / "next-identity").write_text("bob")
            window.reconnect()
            s.until("recovered no-actions problem", lambda: not problem("authentication", "bob"))
            notification.actions = True
            notification.fail = True
            (root / "revoked-bob").touch()
            control("SetPaused", account_id="bob", paused=False)
            s.until("explicit notification delivery failure", lambda: problem("authentication", "bob") and problem("authentication", "bob")["outcome"] == "Uncertain")
            window.click("All accounts")
            window.contains("uncertain")
            assert s.account(root, "bob")["needs_reconnect"]
        # Close only this fixture's settings; daemon/mount remain active.
        window.close()
        assert daemon.poll() is None
        assert (mount / "permission.txt").read_bytes() == b"permission-held save"
        if notification:
            # Many actual mounted conflicts must not multiply native-call
            # deadlines into an unbounded daemon Quit. Only the server stalls;
            # the engine, native transport and durable files remain real.
            for entry in shutdown_files:
                assert (mount / (entry + ".txt")).read_bytes() == b"original bytes"
            control("SetOffline", account_id="alice", offline=True)
            for entry, contents in shutdown_files.items():
                with (mount / (entry + ".txt")).open("wb") as saved:
                    saved.write(contents); saved.flush(); os.fsync(saved.fileno())
            records = json.loads(remote.read_text())
            for entry in shutdown_files:
                contents = ("DRIVE concurrent " + entry).encode()
                records[entry]["bytes"] = list(contents)
                records[entry]["file"]["entry"].update(version="2", content_revision="content-2", size=str(len(contents)))
                records[entry]["file"]["revision"] = "etag-2"
            remote.write_text(json.dumps(records))
            notification.fail = False
            notification.block = True
            control("SetOffline", account_id="alice", offline=False)
            control("SyncNow", account_id="alice")
            s.wait_account(root, "alice", lambda a: set(shutdown_files) <= {c["entry_id"] for c in a["conflicts"]})
            def retained_problems():
                return {p["key"] for p in s.request(root)["notifications"]["problems"]
                        if p["account_id"] == "alice" and p["kind"] == "conflict" and p["entry_id"] in shutdown_files}
            durable_problems = s.until("durable shutdown problems", lambda:
                keys if len(keys := retained_problems()) == len(shutdown_files) else None)
            s.until("blocked native notification delivery", lambda: notification.blocked)
            started = time.monotonic()
            with concurrent.futures.ThreadPoolExecutor(max_workers=1) as requests:
                quitting = requests.submit(s.request, root, "Quit")
                s.until("Quit response with blocked native delivery", quitting.done, timeout=5)
                quitting.result()
            notification.quit_completed = True
            notification.block = False
            notification.release_blocked()
            remaining = 5 - (time.monotonic() - started)
            assert remaining > 0, "Quit response exceeded five seconds"
            s.until("daemon exit and socket release after blocked delivery", lambda:
                daemon.poll() is not None and not (root / "runtime/syncjetty/control.sock").exists(), timeout=remaining)
            assert daemon.returncode == 0, "Quit failed with blocked native delivery"
            assert time.monotonic() - started < 5, "Blocked native delivery delayed daemon ownership release"
            for lock_path in (root / "runtime/syncjetty/daemon.lock", root / "state/syncjetty/engine.lock"):
                with lock_path.open("rb") as lock:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    fcntl.flock(lock, fcntl.LOCK_UN)
            assert not notification.late_deliveries, "Native Notify was sent after successful Quit"
            notification.stop()
            daemon = launch_daemon()
            s.until("shutdown retains durable problems on restart", lambda: durable_problems <= retained_problems())
            s.wait_account(root, "alice", lambda a: a["mount"] == "Mounted" and set(shutdown_files) <= {c["entry_id"] for c in a["conflicts"]})
            for entry, contents in shutdown_files.items():
                assert (mount / (entry + ".txt")).read_bytes() == contents
                assert bytes(json.loads(remote.read_text())[entry]["bytes"]) == ("DRIVE concurrent " + entry).encode()
        control("Quit"); assert daemon.wait(timeout=5) == 0
        (root / "observed.json").write_text(json.dumps({"backend": backend, "mode": "native-human" if native else "controlled-native-gtk", "notifications": notification.calls if notification else "human-observed", "result": "completed"}, indent=2))
        print(f"Observed {backend}: {'native human' if native else 'controlled native GTK'} notification surface/actions, mounted conflict bytes, dismissal/restart, auth recovery, blocked upload recovery and closed windows" + ("; unavailable/no-actions/failure delivery; bounded blocked-native Quit and durable conflict restart" if notification else "; unavailable/no-actions/failure and blocked-native shutdown belong to controlled run"))
    finally:
        if window:
            try:
                if window.root.get_state_set().contains(s.Atspi.StateType.SHOWING):
                    window.close()
            except (AssertionError, GLib.Error, subprocess.TimeoutExpired) as error:
                # Retain native evidence and still reach public safe Quit; a
                # modal dialog must not bypass daemon/mount cleanup.
                window.dump_tree()
                print('Owned window cleanup failed: ' + str(error), file=sys.stderr, flush=True)
        if routed_pid:
            try: os.kill(routed_pid, signal.SIGTERM)
            except ProcessLookupError: pass
        for process in reversed(processes):
            if process.poll() is None:
                process.send_signal(signal.SIGTERM)
                try: process.wait(timeout=3)
                except subprocess.TimeoutExpired: process.kill(); process.wait(timeout=3)
        if notification:
            notification.block = False
            notification.release_blocked()
        retained = []
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as requests:
            for daemon in reversed(daemons):
                if daemon.poll() is not None:
                    continue
                reason = "Safe Quit did not release daemon ownership"
                deadline = time.monotonic() + 5
                try:
                    quitting = requests.submit(s.request, root, "Quit")
                    s.until("cleanup safe Quit response", quitting.done, timeout=5)
                    quitting.result()
                    remaining = deadline - time.monotonic()
                    assert remaining > 0, "Safe Quit cleanup response exceeded five seconds"
                    s.until("cleanup safe daemon exit", lambda: daemon.poll() is not None, timeout=remaining)
                except (AssertionError, OSError) as error:
                    reason = str(error)
                if daemon.poll() is None:
                    retained.append({"pid": daemon.pid, "reason": reason})
        if notification:
            for window in list(notification.windows.values()): window.close()
            notification.stop()
            notification.bus.close_sync(None)
        log.close()
        if retained:
            evidence = root / "retained-daemons.json"
            evidence.write_text(json.dumps({"daemons": retained,
                "runtime": str(root / "runtime"), "state": str(root / "state"),
                "session_bus": env["DBUS_SESSION_BUS_ADDRESS"], "fixture": s.EXE}, indent=2))
            raise RetainedDaemonError(f"Safe Quit refused or timed out; retained live daemon(s) and mounted work: {evidence}")
        s.stop_fixture_trays(env)
        for identity in ("alice", "bob"):
            path = root / (identity + "-drive")
            if os.path.ismount(path): subprocess.run(["fusermount3", "-u", str(path)], check=True, timeout=3)

for backend in backends:
    # Initialize both toolkit and observer only after publishing the same owned
    # accessibility address. Neither bus can activate or stop user services.
    with contextlib.ExitStack() as stack:
        if not native:
            bus = stack.enter_context(s.PrivateBus(s.BASE / (backend + "-session")))
            os.environ["DBUS_SESSION_BUS_ADDRESS"] = bus.address
        if native:
            # Electron and the observer must discover the same real desktop
            # registry. Never replace the user's org.a11y.Bus owner.
            assert s.Atspi.init() == 0, 'Native notification acceptance requires desktop accessibility'
            stack.callback(s.Atspi.exit)
            s.Atspi.set_timeout(1000, 3000)
        else:
            accessibility = stack.enter_context(s.desktop_accessibility(s.BASE / (backend + "-accessibility")))
        if not native:
            # Chromium discovers accessibility through the session bus, not
            # AT_SPI_BUS_ADDRESS alone. Publish only this fixture's registry.
            info = Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.a11y.Bus"><method name="GetAddress"><arg type="s" direction="out"/></method></interface></node>')
            def address(connection, sender, path, interface, method, parameters, invocation):
                invocation.return_value(GLib.Variant('(s)', (accessibility.address,)))
            bus.connection.register_object('/org/a11y/bus', info.interfaces[0], address, None, None)
            Gio.bus_own_name_on_connection(bus.connection, 'org.a11y.Bus', Gio.BusNameOwnerFlags.NONE, None, None)
            status = Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.a11y.Status"><property name="IsEnabled" type="b" access="read"/><property name="ScreenReaderEnabled" type="b" access="read"/></interface></node>')
            bus.connection.register_object('/org/a11y/bus', status.interfaces[0], None, lambda *args: GLib.Variant('b', True), None)
            os.environ['ACCESSIBILITY_ENABLED'] = '1'
        # PyGObject may run Gtk.init_check() while importing Gtk. Import only
        # after both owned buses and the selected display backend are ready.
        from gi.repository import Gtk
        Gtk.init()
        try:
            exercise(backend)
        except RetainedDaemonError:
            if not native:
                # Disconnecting its session bus could itself terminate the
                # retained engine. Keep this owned bus available for recovery.
                bus.keep_running = True
                print(f"Retaining owned session bus pid={bus.process.pid}, address={bus.address}", file=sys.stderr)
            raise
