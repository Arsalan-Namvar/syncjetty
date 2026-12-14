"""Controlled native GTK tray-host/AT-SPI + public daemon + mounted-file acceptance.

No existing desktop settings are changed. Only isolated XDG state/mounts and
controlled provider effects are used. Missing backend/host/accessibility/FUSE
infrastructure is a failing opt-in run, never a successful skip.
"""
import configparser
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import shlex
import signal
import socket
import struct
import subprocess
import sys
import time
from xml.sax.saxutils import quoteattr
import gi

from gi.repository import Gio, GLib

EXE, BINARY, DIRECTORY = sys.argv[1:]
BASE = Path(DIRECTORY)
SAVED = b"durable local edit\0\xfe"
ORIGINAL = b"original bytes\0\xff"


@contextmanager
def accessibility():
    # Never ask the user's org.a11y.Bus launcher for its possibly stale socket.
    # An explicit address also keeps GTK children off the user's registry while
    # their session bus still reaches the real compositor and tray watcher.
    root = BASE / "a11y"
    root.mkdir(mode=0o700)
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    config = root / "config"
    config.mkdir()
    address = "unix:path=" + str(runtime / "bus")
    bus_config = config / "bus.conf"
    bus_config.write_text(
        '<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" '
        '"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">\n'
        '<busconfig><type>accessibility</type><auth>EXTERNAL</auth>'
        f'<listen>{address}</listen><policy context="default">'
        f'<allow user={quoteattr(str(os.getuid()))}/></policy>'
        f'<policy user={quoteattr(str(os.getuid()))}>'
        '<allow own="*"/><allow send_destination="*"/>'
        '<allow receive_sender="*"/></policy></busconfig>\n'
    )
    service = configparser.ConfigParser(interpolation=None)
    assert service.read("/usr/share/dbus-1/accessibility-services/org.a11y.atspi.Registry.service"), "AT-SPI registry service is required"
    registry_exe = shlex.split(service["D-BUS Service"]["Exec"])[0]
    env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_CONFIG_HOME=str(config),
               AT_SPI_BUS_ADDRESS=address, DBUS_SESSION_BUS_ADDRESS=address)
    processes = []
    connection = None
    previous = os.environ.get("AT_SPI_BUS_ADDRESS")
    with open(root / "desktop.log", "w") as log:
        try:
            processes.append(subprocess.Popen(["dbus-daemon", "--nofork", "--config-file=" + str(bus_config)],
                                              env=env, stdout=log, stderr=log))
            until("owned accessibility bus socket", lambda: (runtime / "bus").is_socket())
            connection = Gio.DBusConnection.new_for_address_sync(
                address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
                None, None)
            # Start only our registry, without GNOME session registration or
            # service autoactivation; both child PIDs remain ours to reap.
            processes.append(subprocess.Popen([registry_exe], env=env, stdout=log, stderr=log))
            until("owned AT-SPI registry", lambda: connection.call_sync(
                "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner",
                GLib.Variant("(s)", ("org.a11y.atspi.Registry",)), None, Gio.DBusCallFlags.NONE, 1000, None).unpack()[0])
            os.environ["AT_SPI_BUS_ADDRESS"] = address
            yield
        finally:
            if previous is None:
                os.environ.pop("AT_SPI_BUS_ADDRESS", None)
            else:
                os.environ["AT_SPI_BUS_ADDRESS"] = previous
            if connection is not None:
                connection.close_sync(None)
            for process in reversed(processes):
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=4)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=3)


def until(description, predicate, timeout=12):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        while GLib.MainContext.default().pending():
            GLib.MainContext.default().iteration(False)
        try:
            result = predicate()
            if result:
                return result
        except (GLib.Error, ConnectionError, FileNotFoundError) as error:
            last = error
        time.sleep(0.06)
    raise AssertionError(f"Timed out: {description}; last error: {last}")


def request(root, command="Snapshot"):
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(4)
        stream.connect(str(root / "runtime/syncjetty/control.sock"))
        stream.sendall(json.dumps(command).encode() + b"\n")
        def exact(count):
            result = bytearray()
            while len(result) < count:
                part = stream.recv(count - len(result))
                if not part:
                    raise ConnectionError("Daemon closed response")
                result.extend(part)
            return bytes(result)
        chunks = []
        while True:
            count = struct.unpack(">I", exact(4))[0]
            if not count:
                break
            chunks.append(exact(count))
        value = json.loads(b"".join(chunks))
        assert "Ok" in value, value
        return value["Ok"]


def account(root, identity):
    return next(a for a in request(root)["accounts"] if a["identity"]["id"] == identity)


def walk(node, depth=0):
    if node is None or depth > 25:
        return
    yield node
    for index in range(node.get_child_count()):
        yield from walk(node.get_child_at_index(index), depth + 1)


def accessible(pid):
    desktop = Atspi.get_desktop(0)
    for index in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(index)
        if app.get_process_id() == pid:
            app.set_cache_mask(Atspi.Cache.NONE)
            return list(walk(app))
    return []


def find(pid, label, showing=True, actionable=False):
    return next((n for n in accessible(pid) if label in n.get_name()
                 and (not showing or n.get_state_set().contains(Atspi.StateType.SHOWING))
                 and (not actionable or (n.get_action_iface() and n.get_action_iface().get_n_actions()))), None)


def click(pid, label):
    node = until(f"rendered actionable native menu/control {label!r}",
                 lambda: find(pid, label, actionable=True))
    action = node.get_action_iface()
    assert action and action.get_n_actions(), f"No accessible action for {label!r}"
    assert action.do_action(0), f"Native activation failed: {label!r}"


def observe(pid, label):
    return until(f"visible menu state {label!r}", lambda: find(pid, label))


def published_menu(label, enabled=None):
    # Engine snapshots and tray publication are asynchronous. Wait for the real
    # exporter before taking a stable native-menu interaction snapshot; this
    # observation never activates actions or substitutes for showing-state proof.
    def published():
        layout = bus.call_sync("org.syncjetty.Tray", "/MenuBar", "com.canonical.dbusmenu", "GetLayout",
                               GLib.Variant("(iias)", (0, -1, [])), None,
                               Gio.DBusCallFlags.NONE, 3000, None).unpack()[1]
        pending = [layout]
        while pending:
            _, properties, children = pending.pop()
            if label in properties.get("label", "") and (enabled is None or properties.get("enabled", True) == enabled):
                return True
            pending.extend(children)
        return False
    until(f"actual tray exporter published {label!r} with enabled={enabled}", published)


def host_command(host, command):
    host.control.sendall(command)
    response = host.control.recv(4096)
    assert response == b"ok", f"Native host command failed: {command!r}: {response!r}"


def compositor_environment(env):
    # hyprctl must use the real session runtime, not fixture IPC storage.
    return dict(env, XDG_RUNTIME_DIR=os.environ["XDG_RUNTIME_DIR"])


def compositor_dispatch(env, dispatcher):
    # hyprctl can exit zero even for Lua/dispatcher errors. Require the actual
    # dispatch result, then callers also observe the requested window state.
    code = (f"local result = hl.dispatch({dispatcher}); "
            "if not result.ok then error(result.error or result.code or 'dispatch failed') end; "
            "return 'syncjetty-dispatch-ok'")
    result = subprocess.run(["hyprctl", "repl", code], env=compositor_environment(env),
                            capture_output=True, timeout=3)
    assert result.returncode == 0 and result.stdout.strip() == b"syncjetty-dispatch-ok", (
        f"Native compositor dispatch failed ({result.returncode}): "
        f"stdout={result.stdout.decode(errors='replace')!r}; stderr={result.stderr.decode(errors='replace')!r}")


def compositor_window(pid, env):
    result = subprocess.run(["hyprctl", "-j", "clients"], env=compositor_environment(env),
                            capture_output=True, check=True, timeout=3)
    owned = [client for client in json.loads(result.stdout) if client.get("pid") == pid]
    clients = [client for client in owned if client.get("mapped")
               and client.get("title") == "Syncjetty acceptance tray host"]
    identities = [{field: client.get(field) for field in ("title", "class", "address", "mapped")}
                  for client in owned]
    assert len(clients) == 1, f"Owned host PID {pid} must match exactly one mapped main window: {identities!r}"
    return "address:" + clients[0]["address"]


def window_active(pid, backend, env):
    if env.get("HYPRLAND_INSTANCE_SIGNATURE"):
        # Hyprland owns focus for both Wayland and Xwayland clients. Its actual
        # active PID is authoritative even when AT-SPI ACTIVE is not published.
        result = subprocess.run(["hyprctl", "-j", "activewindow"], env=compositor_environment(env),
                                capture_output=True, check=True, timeout=3)
        return json.loads(result.stdout).get("pid") == pid
    return any(node.get_role() == Atspi.Role.FRAME
               and node.get_state_set().contains(Atspi.StateType.ACTIVE)
               for node in accessible(pid))


def focus_host(host, backend, env):
    host_command(host, b"present")
    if env.get("HYPRLAND_INSTANCE_SIGNATURE"):
        target = json.dumps(compositor_window(host.pid, env))
        compositor_dispatch(env, f'hl.dsp.focus({{ window = {target} }})')
    until(f"{backend} fixture host actually focused",
          lambda: window_active(host.pid, backend, env))


@contextmanager
def settings_activation_rule(pid, backend, env):
    if not env.get("HYPRLAND_INSTANCE_SIGNATURE"):
        yield
        return
    result = subprocess.run(["hyprctl", "-j", "clients"], env=compositor_environment(env),
                            capture_output=True, check=True, timeout=3)
    clients = [client for client in json.loads(result.stdout) if client.get("pid") == pid]
    assert len(clients) == 1, "Owned settings PID must match exactly one compositor client"
    application_class = clients[0]["class"]
    expected_class = (bool(re.fullmatch(r"org\.syncjetty\.Settings\.instance[0-9a-f]+", application_class))
                      if backend == "wayland" else application_class == "syncjetty-settings")
    assert expected_class, application_class
    target = json.dumps("address:" + clients[0]["address"])
    original = subprocess.run(["hyprctl", "-j", "getoption", "misc:focus_on_activate"],
                              env=compositor_environment(env), capture_output=True, check=True, timeout=3)
    original_option = json.loads(original.stdout)
    key = json.dumps(f"syncjetty_acceptance_rule_{os.getpid()}_{pid}")
    match = json.dumps("^" + re.escape(application_class) + "$")
    tag_name = f"syncjetty-acceptance-{os.getpid()}-{pid}"
    tag = json.dumps(tag_name)

    def rule_command(code):
        result = subprocess.run(["hyprctl", "repl", code + "; return 'syncjetty-rule-ok'"],
                                env=compositor_environment(env), capture_output=True, check=True, timeout=3)
        assert result.stdout.strip() == b"syncjetty-rule-ok", result.stdout.decode(errors="replace")

    try:
        # User-approved temporary exception for this isolated settings class.
        # Never change the compositor's global focus-on-activate policy.
        compositor_dispatch(env, f'hl.dsp.window.tag({{ tag = "+{tag_name}", window = {target} }})')
        rule_command(f"assert(_G[{key}] == nil); _G[{key}] = hl.window_rule({{ name = {key}, "
                     f"match = {{ class = {match}, tag = {tag} }}, focus_on_activate = true }}); "
                     f"assert(_G[{key}]:is_enabled())")
        yield
    finally:
        # Public API offers disabling, not registry deletion. Remove the effect
        # immediately; an inert disabled entry may remain until a normal reload.
        rule_command(f"if _G[{key}] then _G[{key}]:set_enabled(false); "
                     f"assert(not _G[{key}]:is_enabled()); _G[{key}] = nil end; collectgarbage()")
        compositor_dispatch(env, f'hl.dsp.window.tag({{ tag = "-{tag_name}", window = {target} }})')
        current = subprocess.run(["hyprctl", "-j", "getoption", "misc:focus_on_activate"],
                                 env=compositor_environment(env), capture_output=True, check=True, timeout=3)
        assert json.loads(current.stdout) == original_option, "Global focus-on-activate policy changed"


def rendered_menu(host):
    # Reset only the fixture's real GTK popover, including its submenu page.
    # Opening still requires a successful action on the showing MenuButton;
    # neither compositor focus nor synthetic keyboard input is required.
    host_command(host, b"reset")
    click(host.pid, "Syncjetty tray")
    observe(host.pid, "Open Syncjetty workspace")


def activate_settings(host, backend, env):
    if env.get("HYPRLAND_INSTANCE_SIGNATURE"):
        # AT-SPI activation has no compositor input serial. Deliver a real key
        # only to the owned host's focused, showing GTK settings menu item so
        # GDK can request authentic activation authorization for its launch.
        focus_host(host, backend, env)
        rendered_menu(host)
        host_command(host, b"focus-settings")
        observe(host.pid, "Open Syncjetty workspace")
        target = json.dumps(compositor_window(host.pid, env))
        compositor_dispatch(env, f'hl.dsp.send_shortcut({{ mods = {{}}, key = "Return", window = {target} }})')
    else:
        click(host.pid, "Open Syncjetty workspace")


def open_account(host, identity):
    rendered_menu(host)
    click(host.pid, identity + "@")


def exercise(backend):
    root = BASE / backend
    root.mkdir()
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    # Keep compositor socket access via an absolute Wayland socket path even
    # though IPC/runtime storage is private to the fixture.
    wayland = os.environ.get("WAYLAND_DISPLAY", "")
    if wayland and not wayland.startswith("/"):
        wayland = str(Path(os.environ["XDG_RUNTIME_DIR"]) / wayland)
    terminal_bin = root / "bin"
    terminal_bin.mkdir()
    terminal_socket = root / "terminal.sock"
    dispatcher = terminal_bin / "xdg-terminal-exec"
    dispatcher.write_text('#!/bin/sh\n[ "$1" != -- ] || shift\nexec kitty -o allow_remote_control=socket-only --listen-on "unix:$SYNCJETTY_TRAY_ROOT/terminal.sock" --title "Syncjetty acceptance keyboard interface" "$@"\n')
    dispatcher.chmod(0o700)
    # Never close a preexisting user file-manager window, even if its title
    # happens to contain the same fixture account name.
    original_frames = set()
    desktop = Atspi.get_desktop(0)
    for index in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(index)
        original_frames.update((app.get_process_id(), n.get_name()) for n in walk(app) if n.get_role() == Atspi.Role.FRAME)
    env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / "state"),
               XDG_CONFIG_HOME=str(root / "config"), XDG_DATA_HOME=str(root / "data"),
               GDK_BACKEND=backend, WAYLAND_DISPLAY=wayland, GTK_A11Y="atspi",
               SYNCJETTY_TRAY_ROOT=str(root), PATH=str(terminal_bin) + os.pathsep + os.environ["PATH"])
    if not env.get("HYPRLAND_INSTANCE_SIGNATURE"):
        result = subprocess.run(["hyprctl", "instances", "-j"],
                                capture_output=True, check=True, timeout=3)
        instances = [instance for instance in json.loads(result.stdout)
                     if instance.get("wl_socket") == Path(wayland).name]
        assert len(instances) == 1, "Actual Wayland socket must identify exactly one compositor instance"
        env["HYPRLAND_INSTANCE_SIGNATURE"] = instances[0]["instance"]
    log = open(root / "desktop.log", "w")
    processes = []
    daemons = []
    host_control = None
    busy = None
    try:
        daemon = subprocess.Popen([EXE, "--exact", "actual_tray_host_controls_background_engine", "--nocapture"],
                                  env=dict(env, SYNCJETTY_TRAY_CHILD="daemon"), stdout=log, stderr=log)
        processes.append(daemon)
        daemons.append(daemon)
        until("real controlled daemon mounts", lambda: len(request(root)["accounts"]) == 2 and all(a["mount"] == "Mounted" for a in request(root)["accounts"]))
        tray = subprocess.Popen([BINARY, "tray"], env=env, stdout=log, stderr=log)
        processes.append(tray)
        host_control, child_control = socket.socketpair(type=socket.SOCK_SEQPACKET)
        host_control.settimeout(3)
        try:
            host = subprocess.Popen(["python3", "tests/support/tray_host.py", str(child_control.fileno()), BINARY],
                                    env=env, stdout=log, stderr=log, pass_fds=(child_control.fileno(),))
        finally:
            child_control.close()
        host.control = host_control
        processes.append(host)
        until("native tray host rendered", lambda: find(host.pid, "Syncjetty tray"))
        checkpoint = os.environ.get("SYNCJETTY_TRAY_NATIVE_CHECKPOINT")
        if checkpoint:
            # Parent may inspect the installed desktop panel while this real
            # controlled exporter is live. This is separate from host evidence.
            release = Path(checkpoint)
            print(f"Native panel checkpoint: backend={backend} root={root} release={release}", flush=True)
            until("parent released installed-panel observation", release.exists, timeout=120)
            release.unlink()
        # Tray actions below activate rendered GTK controls. Public commands
        # additionally arrange explicit engine/provider scenarios; they never
        # substitute for observing or activating the corresponding native menu.
        open_account(host, "alice")
        observe(host.pid, "Resume background work")
        assert (root / "alice/file.bin").read_bytes() == ORIGINAL
        with open(root / "alice/file.bin", "wb") as handle:
            handle.write(SAVED)
            handle.flush()
            os.fsync(handle.fileno())
        until("acknowledged pending upload", lambda: any(u["state"] != "Uploaded" for u in account(root, "alice")["uploads"]))
        assert account(root, "bob")["paused"]
        assert (root / "bob/file.bin").read_bytes() == ORIGINAL
        (root / "expect-upload").touch()
        click(host.pid, "Resume background work")
        until("correct account resumed", lambda: not account(root, "alice")["paused"])
        until("controlled remote received exact saved bytes", lambda: (root / "uploaded").exists())
        assert (root / "uploaded").read_bytes() == SAVED
        assert account(root, "bob")["paused"], "Resume must not target another account"
        published_menu("Pause background work")
        open_account(host, "alice")
        click(host.pid, "Pause background work")
        until("pause persisted", lambda: account(root, "alice")["paused"])
        # Resume never turns Work offline off; on-demand cached reads remain real.
        request(root, {"SetOffline": {"account_id": "alice", "offline": True}})
        published_menu("Resume background work")
        published_menu("Work offline")
        open_account(host, "alice")
        click(host.pid, "Resume background work")
        until("offline independent of resume", lambda: not account(root, "alice")["paused"] and account(root, "alice")["work_offline"])
        assert (root / "alice/file.bin").read_bytes() == SAVED
        # This engine-only harness deliberately has no graphical bundle.
        # Missing launch infrastructure must be a visible refusal, not fallback
        # to GTK. Actual Material launch/close/targeting is exercised by the
        # strict graphical/acceptance.cjs --lifecycle native-host scenario.
        rendered_menu(host)
        click(host.pid, "Open Syncjetty workspace")
        published_menu("Workspace review could not open")
        assert tray.poll() is None and daemon.poll() is None
        assert (root / "alice/file.bin").read_bytes() == SAVED
        # OpenStorage must really launch the user's default file manager; do not
        # install a fake opener or change associations. Observe its window at the
        # isolated mount, then close it before the safe-stop retry below.
        open_account(host, "alice")
        click(host.pid, "Open streamed storage")
        def storage_window():
            desktop = Atspi.get_desktop(0)
            for index in range(desktop.get_child_count()):
                app = desktop.get_child_at_index(index)
                for node in walk(app):
                    if node.get_role() == Atspi.Role.FRAME and "alice" in node.get_name().lower() and (app.get_process_id(), node.get_name()) not in original_frames:
                        return node
        storage = until("actual default file manager showing isolated alice mount", storage_window)
        if env.get("HYPRLAND_INSTANCE_SIGNATURE"):
            result = subprocess.run(["hyprctl", "-j", "clients"], env=compositor_environment(env),
                                    capture_output=True, check=True, timeout=3)
            clients = [client for client in json.loads(result.stdout)
                       if client.get("pid") == storage.get_process_id()
                       and client.get("title") == storage.get_name()]
            assert len(clients) == 1, "Isolated file-manager window must match exactly one compositor client"
            compositor_dispatch(env, f'hl.dsp.window.close("address:{clients[0]["address"]}")')
        else:
            close = next((node for node in walk(storage)
                          if node.get_name() in ("Close", "Close window")
                          and node.get_state_set().contains(Atspi.StateType.SHOWING)
                          and node.get_action_iface() and node.get_action_iface().get_n_actions()), None)
            assert close is not None, "Isolated file-manager window needs an accessible Close window control"
            assert close.get_action_iface().do_action(0), "Native file-manager close activation failed"
        until("isolated file manager closed", lambda: not storage_window())
        # TUI action launches an actual terminal/TUI, observed through the desktop.
        rendered_menu(host)
        click(host.pid, "Open keyboard interface")
        def terminal_text():
            result = subprocess.run(["kitty", "@", "--to", "unix:" + str(terminal_socket), "get-text"], env=env, capture_output=True, timeout=3)
            return result.stdout.decode(errors="replace") if result.returncode == 0 else ""
        until("actual terminal rendered real TUI", lambda: "Syncjetty" in terminal_text() and "alice" in terminal_text())
        subprocess.run(["kitty", "@", "--to", "unix:" + str(terminal_socket), "send-text", "q"], env=env, capture_output=True, check=True, timeout=3)
        until("closing TUI leaves engine and tray", lambda: not terminal_socket.exists() and daemon.poll() is None and tray.poll() is None)
        with open(root / "bob/file.bin", "wb") as handle:
            handle.write(b"bob retained pending bytes\0\xfd")
            handle.flush()
            os.fsync(handle.fileno())
        until("Bob durable pending work", lambda: any(u["state"] != "Uploaded" for u in account(root, "bob")["uploads"]))
        busy = open(root / "alice/file.bin", "rb")
        rendered_menu(host)
        click(host.pid, "Quit Syncjetty safely")
        until("busy Quit refused by engine", lambda: tray.poll() is None and daemon.poll() is None and account(root, "alice")["mount"] == "Mounted")
        published_menu("Action failed")
        rendered_menu(host)
        observe(host.pid, "Action failed")
        assert busy.read() == SAVED
        busy.close()
        busy = None
        # Provider switches cause real engine discovery/download failures. The
        # host renders only exported state; markers never alter tray snapshots.
        # Pause background discovery before the explicit Browse so returning
        # online cannot race it with the engine's own scheduled listing.
        request(root, {"SetPaused": {"account_id": "alice", "paused": True}})
        until("background discovery settled before explicit Browse", lambda:
              not account(root, "alice")["checking"]
              and all(listing["state"] != "Loading" for listing in account(root, "alice")["listings"]))
        (root / "fail-discovery-alice").touch()
        until("discovery provider failure armed", lambda: (root / "discovery-failure-armed").exists())
        request(root, {"SetOffline": {"account_id": "alice", "offline": False}})
        request(root, {"Browse": {"account_id": "alice", "folder_id": "root", "more": False}})
        until("real discovery safety hold", lambda: account(root, "alice")["discovery_holds"].get("root")
              and all(listing["state"] != "Loading" for listing in account(root, "alice")["listings"]))
        published_menu("Discovery held for root: Discovery paused:")
        rendered_menu(host)
        observe(host.pid, "Discovery held for root: Discovery paused:")
        observe(host.pid, "last-known data retained")
        observe(host.pid, "Tray status: NeedsAttention")
        (root / "recover-provider-alice").touch()
        until("discovery provider recovered", lambda: (root / "provider-recovered").exists())
        (root / "provider-recovered").unlink()
        request(root, {"Browse": {"account_id": "alice", "folder_id": "root", "more": False}})
        until("discovery safety hold recovered", lambda: not account(root, "alice")["discovery_holds"]
              and any(listing["folder_id"] == "root" and listing["state"] == "Complete"
                      for listing in account(root, "alice")["listings"]))
        (root / "fail-download-alice").touch()
        until("download provider failure armed", lambda: (root / "download-failure-armed").exists())
        request(root, {"SetPaused": {"account_id": "alice", "paused": False}})
        request(root, {"PinFile": {"account_id": "alice", "entry_id": "pin", "pinned": True}})
        until("real offline pin and download failure", lambda:
              any(pin["entry_id"] == "pin" and "Error" in pin["state"] for pin in account(root, "alice")["pins"])
              and any(download["entry_id"] == "pin" and "Failed" in download["state"]
                      for download in account(root, "alice")["downloads"]))
        published_menu("Offline pin pin incomplete:")
        published_menu("Download pin failed:")
        rendered_menu(host)
        observe(host.pid, "Offline pin pin incomplete:")
        observe(host.pid, "Download pin failed:")
        observe(host.pid, "Tray status: NeedsAttention")
        (root / "recover-provider-alice").touch()
        until("download provider recovered", lambda: (root / "provider-recovered").exists())
        request(root, {"PinFile": {"account_id": "alice", "entry_id": "pin", "pinned": True}})
        until("failed pin recovered with real cached bytes", lambda:
              any(pin["entry_id"] == "pin" and "Available" in pin["state"] for pin in account(root, "alice")["pins"])
              and any(download["entry_id"] == "pin" and "Cached" in download["state"]
                      for download in account(root, "alice")["downloads"]))
        request(root, {"PinFile": {"account_id": "alice", "entry_id": "pin", "pinned": False}})
        # Controlled authorization failure appears in the actual account menu.
        request(root, {"SetOffline": {"account_id": "alice", "offline": False}})
        (root / "revoke-alice").touch()
        until("controlled authorization revoked", lambda: (root / "revoked").exists())
        # Authentication is reported asynchronously by the shared engine; an
        # explicit check is permitted while paused and does not resume uploads.
        try:
            request(root, {"SyncNow": {"account_id": "alice"}})
        except AssertionError as error:
            assert "auth" in str(error).lower() or "reconnect" in str(error).lower(), error
        until("authentication failure", lambda: account(root, "alice")["needs_reconnect"])
        # A refused all-account Quit may already have safely unmounted Bob;
        # authorization checks need only Alice's retained busy drive.
        published_menu("Authentication required")
        rendered_menu(host)
        observe(host.pid, "Authentication required")
        # Reconnect retains the requested account in the public menu and fails
        # actionably without an installed bundle; no authentication is started.
        open_account(host, "alice")
        click(host.pid, "Reconnect Google — review account")
        published_menu("Workspace review could not open")
        assert account(root, "alice")["needs_reconnect"]
        assert account(root, "bob")["paused"], "Navigation changed another account"
        # External safe stop proves disconnected state is retained rather than
        # auto-restarting or claiming a stale account is currently healthy.
        request(root, "Quit")
        daemon.wait(timeout=12)
        published_menu("Daemon unavailable")
        published_menu("Last known account state")
        published_menu("Quit Syncjetty safely", enabled=False)
        rendered_menu(host)
        observe(host.pid, "Daemon unavailable")
        observe(host.pid, "Last known account state")
        assert not observe(host.pid, "Quit Syncjetty safely").get_state_set().contains(Atspi.StateType.SENSITIVE)
        assert tray.poll() is None
        # Restart only this controlled provider daemon, observe the same tray
        # reconnect without replacing it, then retry explicit tray Quit.
        daemon = subprocess.Popen([EXE, "--exact", "actual_tray_host_controls_background_engine", "--nocapture"],
                                  env=dict(env, SYNCJETTY_TRAY_CHILD="daemon"), stdout=log, stderr=log)
        processes.append(daemon)
        daemons.append(daemon)
        until("controlled daemon restored mount", lambda: account(root, "alice")["mount"] == "Mounted")
        assert (root / "alice/file.bin").read_bytes() == SAVED
        assert (root / "bob/file.bin").read_bytes() == b"bob retained pending bytes\0\xfd"
        assert any(u["state"] != "Uploaded" for u in account(root, "bob")["uploads"])
        # A recovered connection does not erase the unrelated workspace launch
        # refusal. Prove recovery through the real action becoming enabled and
        # stale connection state disappearing, not a generic success summary.
        published_menu("Quit Syncjetty safely", enabled=True)
        rendered_menu(host)
        until("native tray Quit re-enabled after daemon recovery", lambda:
              (node := find(host.pid, "Quit Syncjetty safely")) is not None
              and node.get_state_set().contains(Atspi.StateType.SENSITIVE))
        assert find(host.pid, "Daemon unavailable") is None
        assert find(host.pid, "Last known account state") is None
        observe(host.pid, "Workspace review could not open")
        click(host.pid, "Quit Syncjetty safely")
        assert tray.wait(timeout=15) == 0
        assert daemon.wait(timeout=15) == 0
        assert not os.path.ismount(root / "alice") and not os.path.ismount(root / "bob")
        print(f"{backend}: observed native menu rendering/action routing, isolated bytes, remote upload, account isolation, pause/offline semantics, missing-workspace refusal, busy Quit refusal, authentication and disconnect state; Material targeting/close belongs to strict graphical lifecycle acceptance", flush=True)
    finally:
        if busy:
            busy.close()
        subprocess.run(["kitty", "@", "--to", "unix:" + str(terminal_socket), "send-text", "q"], env=env, capture_output=True, timeout=3)
        # Close only fixture-owned mounts/processes. Never force/lazy unmount.
        try:
            request(root, "Quit")
        except (OSError, AssertionError, ConnectionError):
            pass
        retained = []
        for process in reversed(processes):
            if process.poll() is None:
                # Every daemon, including restarted ones, must exit through
                # public safe Quit. A refusal retains the real mounted fixture.
                if process not in daemons:
                    process.terminate()
                try:
                    process.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    if process in daemons:
                        retained.append(process.pid)
                    else:
                        process.kill()
                        process.wait(timeout=3)
        if host_control is not None:
            host_control.close()
        log.close()
        if retained:
            raise AssertionError(f"Fixture daemons {retained} retained after safe Quit; close isolated file-manager/TUI windows at {root}, then retry Quit; no force applied")


assert os.environ.get("SYNCJETTY_TEST_TRAY") == "1"
assert os.environ.get("DBUS_SESSION_BUS_ADDRESS"), "Actual user session bus required"
assert os.environ.get("WAYLAND_DISPLAY") and os.environ.get("DISPLAY"), "Both actual Wayland and X11 displays are required; neither is skipped"
assert Path("/dev/fuse").exists(), "Actual FUSE is required"
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
reply = bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", GLib.Variant("(s)", ("org.syncjetty.Tray",)), None, Gio.DBusCallFlags.NONE, 3000, None)
assert not reply.unpack()[0], "An existing Syncjetty tray is running; close only the application's own tray before acceptance (do not replace it)"
with accessibility():
    # libatspi can abort rather than raise if its initial bus is unreachable.
    # Import and initialize it only after our bus and registry are ready.
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi
    Atspi.init()
    Atspi.set_timeout(1000, 3000)
    try:
        for backend in ("wayland", "x11"):
            exercise(backend)
    finally:
        Atspi.exit()
