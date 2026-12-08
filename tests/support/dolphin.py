"""Explicit-opt-in ordinary Dolphin folder acceptance; never native Devices proof.

Requires both live Wayland and X11 displays, Dolphin with its Qt AT-SPI bridge
and both Qt platform plugins, GTK4 accessibility, python-gobject, dbus-daemon,
at-spi2-registryd and usable fuse3. Missing prerequisites fail an opted-in run.
Only the provider/credential adapters in dolphin.rs are controlled. No bookmarks,
MIME defaults, desktop settings, mount relocation, or native Dolphin rows are used.
"""
import json
import os
import pathlib
import shutil
import socket
import struct
import subprocess
import sys

import settings as native
from gi.repository import Atspi, GLib

EXE, DIRECTORY = sys.argv[1:]
BASE = pathlib.Path(DIRECTORY).resolve()
TEST = "dolphin_folder_access_on_wayland_and_x11"
ORIGINAL = b"original bytes\0\xff"
SAVED = b"durable local edit\0\xfe"


def until(description, predicate):
    return native.until(description, predicate, timeout=15)


def action(backend, message):
    message = f"ACTION Dolphin {backend}: {message}"
    print(message, flush=True)
    with (BASE / "actions.log").open("a") as log:
        log.write(message + "\n")


def request(root, command="Snapshot", rejected=False):
    # The production framed public control protocol, including actual rejection.
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(20)
        stream.connect(str(root / "runtime/syncjetty/control.sock"))
        stream.sendall(json.dumps(command).encode() + b"\n")

        def exact(count):
            value = bytearray()
            while len(value) < count:
                part = stream.recv(count - len(value))
                assert part, "Daemon closed public control response"
                value.extend(part)
            return bytes(value)

        result = bytearray()
        while size := struct.unpack(">I", exact(4))[0]:
            result.extend(exact(size))
        reply = json.loads(result)
        if rejected:
            assert "Error" in reply, f"Expected rejected public control, got {reply}"
            return reply["Error"]
        assert "Ok" in reply, reply
        return reply["Ok"]


def account(root, identity="alice"):
    return next(a for a in request(root)["accounts"] if a["identity"]["id"] == identity)


def state(root, identity, expected):
    def ready():
        value = account(root, identity)
        assert not isinstance(value["mount"], dict) or "Failed" not in value["mount"], value["mount"]
        return value if value["mount"] == expected else None
    return until(f"{identity} actual mount state {expected}", ready)


def nodes(process):
    assert process.poll() is None, f"Owned Dolphin {process.pid} exited: {process.returncode}"
    desktop = Atspi.get_desktop(0)
    for index in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(index)
        if app.get_process_id() == process.pid:
            app.set_cache_mask(Atspi.Cache.NONE)
            yield from native.walk(app)


def visible(node):
    return node.get_state_set().contains(Atspi.StateType.SHOWING)


def file_view(process, mount):
    # Observe the actual process, actual approved-root window and actual content
    # item. An accepted command or an opener's zero exit is never the assertion.
    items = list(nodes(process))
    window = any(visible(n) and n.get_role() in (Atspi.Role.FRAME, Atspi.Role.WINDOW)
                 and mount.name in n.get_name() and "Dolphin" in n.get_name() for n in items)
    file = any(visible(n) and n.get_name().split("\n", 1)[0] == "file.bin"
               and n.get_role() in (Atspi.Role.ICON, Atspi.Role.LIST_ITEM, Atspi.Role.TABLE_CELL)
               for n in items)
    return window and file


def record_view(root, backend, process, mount, name):
    until("actual approved-root Dolphin window showing file.bin", lambda: file_view(process, mount))
    tree = [{"role": n.get_role_name(), "name": n.get_name(), "description": n.get_description()}
            for n in nodes(process) if visible(n)]
    (root / f"{name}-accessible-ui.json").write_text(json.dumps(tree, ensure_ascii=False, indent=2))
    assert os.path.ismount(mount), f"Not a real mounted root: {mount}"
    assert (mount / "file.bin").read_bytes() == SAVED, "Mounted fixture bytes differ"
    action(backend, f"observed owned Dolphin pid={process.pid} root={mount}, visible file.bin; exact mounted bytes={SAVED.hex()}")


def launch(env, role, log):
    return subprocess.Popen([EXE, "--exact", TEST, "--nocapture"],
        env=dict(env, SYNCJETTY_DOLPHIN_CHILD=role), stdin=subprocess.DEVNULL,
        stdout=log, stderr=log, start_new_session=True)


def stop_ui(process):
    if process and process.poll() is None:
        process.terminate()
        # Never kill a daemon or issue forced/lazy unmount to finish a test.
        process.wait(timeout=8)


def exercise(backend):
    root = BASE / backend
    root.mkdir(mode=0o700)
    for name in ("home", "config", "data", "state", "cache", "runtime", "bin"):
        (root / name).mkdir(mode=0o700)
    mount = root / "alice"
    daemon = settings_process = direct = opened = None
    settings = None
    gate = root / "opener-gate"
    with native.PrivateBus(root / "bus") as bus:
        env = dict(os.environ, HOME=str(root / "home"), XDG_CONFIG_HOME=str(root / "config"),
            XDG_DATA_HOME=str(root / "data"), XDG_STATE_HOME=str(root / "state"),
            XDG_CACHE_HOME=str(root / "cache"), XDG_RUNTIME_DIR=str(root / "runtime"),
            DBUS_SESSION_BUS_ADDRESS=bus.address, GDK_BACKEND=backend,
            QT_QPA_PLATFORM="wayland" if backend == "wayland" else "xcb",
            QT_LINUX_ACCESSIBILITY_ALWAYS_ON="1", QT_ACCESSIBILITY="1",
            GTK_A11Y="atspi", NO_AT_BRIDGE="0", LC_ALL="C.UTF-8", LANGUAGE="en",
            SYNCJETTY_DOLPHIN_ROOT=str(root), SYNCJETTY_SETTINGS_ROOT=str(root),
            SYNCJETTY_DOLPHIN_PROGRAM=shutil.which("dolphin"), RUST_BACKTRACE="1")
        if backend == "wayland":
            display = pathlib.Path(os.environ["WAYLAND_DISPLAY"])
            env["WAYLAND_DISPLAY"] = str(display if display.is_absolute()
                else pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / display)
        else:
            env.pop("WAYLAND_DISPLAY", None)
        # This private PATH opener launches the real installed Dolphin and logs
        # exactly what production OpenStorage supplied. It never changes defaults.
        opener = root / "bin/xdg-open"
        opener.write_text("#!" + sys.executable + "\n" + '''import json,os,pathlib,subprocess,sys,time
root=pathlib.Path(os.environ["SYNCJETTY_DOLPHIN_ROOT"])
with (root/"opened-paths.jsonl").open("a") as log:
    log.write(json.dumps(sys.argv[1:])+"\\n")
with (root/"opened-dolphin.log").open("ab") as log:
    child=subprocess.Popen([os.environ["SYNCJETTY_DOLPHIN_PROGRAM"],"--new-window",sys.argv[1]],
        stdin=subprocess.DEVNULL,stdout=log,stderr=log,start_new_session=True)
(root/"opened-pid").write_text(str(child.pid))
while (root/"opener-gate").exists():
    time.sleep(0.02)
''')
        opener.chmod(0o700)
        env["PATH"] = str(root / "bin") + os.pathsep + os.environ["PATH"]
        # Retain private public-control routing, never the caller's unrelated
        # environment (which can contain secrets).
        recovery_keys = ("HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME",
            "XDG_CACHE_HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS",
            "AT_SPI_BUS_ADDRESS", "WAYLAND_DISPLAY", "DISPLAY", "GDK_BACKEND",
            "QT_QPA_PLATFORM", "SYNCJETTY_DOLPHIN_ROOT", "SYNCJETTY_SETTINGS_ROOT", "PATH")
        (root / "owned-environment.json").write_text(json.dumps(
            {key: env[key] for key in recovery_keys if key in env}, indent=2))
        source = pathlib.Path(os.environ["SYNCJETTY_DOLPHIN_SOURCE_PROGRAM"]).resolve()
        with (root / "installation.log").open("wb") as install_log:
            subprocess.run(["sh", "packaging/install-user-service.sh", str(source)],
                env=env, stdout=install_log, stderr=install_log, check=True, timeout=15)
        installed = root / "home/.local/bin/syncjetty"
        env["SYNCJETTY_DOLPHIN_INSTALLED_PROGRAM"] = str(installed)
        assert installed.is_file() and os.access(installed, os.X_OK)
        unit = root / "config/systemd/user/syncjetty.service"
        assert unit.is_file()
        assert not list((root / "config/systemd/user").glob("*.wants/syncjetty.service")), "Install must not opt in to login startup"
        action(backend, f"installed application and rootless unit privately at {installed}; no startup enablement")
        failed = False
        try:
            with (root / "daemon.log").open("wb") as daemon_log, (root / "settings.log").open("wb") as settings_log, (root / "direct-dolphin.log").open("wb") as manager_log:
                daemon = launch(env, "daemon", daemon_log)
                (root / "daemon-pid").write_text(str(daemon.pid))

                def ready():
                    assert daemon.poll() is None, "Controlled daemon exited; inspect daemon.log (including real FUSE errors)"
                    try:
                        snapshot = request(root)
                    except (FileNotFoundError, ConnectionError):
                        return None
                    return snapshot if len(snapshot["accounts"]) == 2 and all(a["mount"] == "Mounted" for a in snapshot["accounts"]) else None

                before = until("two isolated actual FUSE mounts", ready)
                for identity in ("alice", "bob"):
                    assert account(root, identity)["mount_path"] == str(root / identity)
                    assert os.path.ismount(root / identity)
                assert (root / "bob/file.bin").read_bytes() == ORIGINAL
                pending = account(root)["uploads"]
                assert pending, "Fixture must have real retained pending bytes"
                action(backend, "two isolated approved FUSE roots; Alice paused/offline with pending save, Bob unaffected")
                direct = subprocess.Popen([env["SYNCJETTY_DOLPHIN_PROGRAM"], "--new-window", str(mount)],
                    env=env, stdin=subprocess.DEVNULL, stdout=manager_log, stderr=manager_log, start_new_session=True)
                record_view(root, backend, direct, mount, "direct")
                stop_ui(direct)

                settings_process = subprocess.Popen([str(installed), "settings", "--account", "alice"],
                    env=env, stdin=subprocess.DEVNULL, stdout=settings_log, stderr=settings_log, start_new_session=True)
                settings = native.Window(settings_process, root)
                settings.select_account("alice")
                action(backend, "using actual isolated installed application Settings controls via AT-SPI")
                for blocker in ("file", "cwd"):
                    held = (mount / "file.bin").open("rb") if blocker == "file" else subprocess.Popen(
                        ["sleep", "60"], cwd=mount, stdin=subprocess.DEVNULL)
                    try:
                        settings.click("Safely unmount")
                        refused = until("public actionable busy refusal", lambda:
                            (s if s.get("drive_unmount_errors", {}).get("alice") else None) if (s := request(root)) else None)
                        assert "retry" in refused["drive_unmount_errors"]["alice"].lower()
                        settings.label_contains("Notice", "Cannot unmount account alice")
                        assert account(root)["mount"] == "Mounted" and os.path.ismount(mount)
                        assert (mount / "file.bin").read_bytes() == SAVED
                        (root / f"{blocker}-refusal.json").write_text(json.dumps(refused, indent=2))
                        action(backend, f"actual Settings Safely unmount refused {blocker}; visible/public actionable error and exact retained bytes")
                    finally:
                        if blocker == "file":
                            held.close()
                        else:
                            held.terminate()
                            held.wait(timeout=3)
                    settings.click("Safely unmount")
                    state(root, "alice", "Unmounted")
                    assert not os.path.ismount(mount)
                    assert "alice" not in request(root).get("drive_unmount_errors", {})
                    assert account(root)["uploads"] == pending
                    assert account(root, "bob")["mount"] == "Mounted"
                    assert (root / "bob/file.bin").read_bytes() == ORIGINAL
                    settings.click("Mount drive")
                    state(root, "alice", "Mounted")
                    assert (mount / "file.bin").read_bytes() == SAVED
                    action(backend, f"released {blocker}; Settings safe retry succeeded, pending bytes retained and Bob unaffected; remounted approved root")

                gate.touch()
                settings.click("Open streamed storage")
                pid = until("production opener launched real Dolphin", lambda:
                    int((root / "opened-pid").read_text()) if (root / "opened-pid").exists() else None)
                opened = OwnedOpenerProcess(pid)
                assert json.loads((root / "opened-paths.jsonl").read_text().splitlines()[-1]) == [str(mount)]
                record_view(root, backend, opened, mount, "open-storage")
                settings.click("Safely unmount")
                refusal = until("engine opener-guard refusal", lambda:
                    request(root).get("drive_unmount_errors", {}).get("alice"))
                assert "opener" in refusal.lower() and "retry" in refusal.lower()
                settings.label_contains("Notice", "opener")
                assert account(root)["mount"] == "Mounted" and os.path.ismount(mount)
                assert (mount / "file.bin").read_bytes() == SAVED
                action(backend, "Settings Open streamed storage launched actual Dolphin through isolated xdg-open; actual file UI/bytes observed; Settings safe removal refused active opener")
                gate.unlink()
                until("actual opener completion acknowledged", lambda:
                    "Open storage requested" in (request(root).get("notice") or ""))
                stop_ui(opened)
                settings.click("Safely unmount")
                state(root, "alice", "Unmounted")
                assert not os.path.ismount(mount)
                until("Settings disables Open streamed storage after removal", lambda:
                    not settings.find("Open streamed storage").get_state_set().contains(Atspi.StateType.SENSITIVE))
                calls = (root / "opened-paths.jsonl").read_bytes()
                sentinel = mount / "backing-directory-sentinel.txt"
                sentinel.write_bytes(b"not streamed storage\0\xff")
                rejection = request(root, {"OpenStorage": {"account_id": "alice"}}, rejected=True)
                assert "mount" in rejection.lower(), rejection
                assert (root / "opened-paths.jsonl").read_bytes() == calls
                assert sentinel.read_bytes() == b"not streamed storage\0\xff"
                after = request(root)
                alice = account(root)
                assert alice["paused"] and alice["work_offline"] and alice["uploads"] == pending
                assert alice["mount_path"] == str(mount) and alice["activated"]
                assert account(root, "bob")["mount"] == "Mounted"
                assert (root / "bob/file.bin").read_bytes() == ORIGINAL
                (root / "before.json").write_text(json.dumps(before, indent=2))
                (root / "after.json").write_text(json.dumps(after, indent=2))
                action(backend, "released opener, closed owned Dolphin and retried Settings safe removal; OpenStorage publicly rejected after removal, no new opener invocation and exposed backing sentinel untouched")
                settings.close()
                settings = None
                request(root, "Quit")
                assert daemon.wait(timeout=15) == 0
                assert not any(os.path.ismount(root / identity) for identity in ("alice", "bob"))
                assert not list((root / "config/systemd/user").glob("*.wants/syncjetty.service")), "Desktop acceptance changed login startup opt-in"
        except BaseException:
            failed = True
            try:
                (root / "failure-snapshot.json").write_text(json.dumps(request(root), indent=2))
            except Exception as error:
                print("Failure snapshot unavailable:", repr(error), file=sys.stderr)
            raise
        finally:
            gate.unlink(missing_ok=True)
            cleanup_errors = []
            # Close only explicitly owned UI processes, then ask the real public
            # lifecycle to Quit. Refused daemon and its bus/state are preserved.
            if opened is None and (root / "opened-pid").exists():
                try:
                    opened = OwnedOpenerProcess(int((root / "opened-pid").read_text()))
                except ProcessLookupError:
                    pass  # The exact owned Dolphin already exited; still clean up the daemon.
            for process in (direct, opened, settings_process):
                try:
                    stop_ui(process)
                except Exception as error:
                    cleanup_errors.append(repr(error))
            if daemon and daemon.poll() is None:
                try:
                    request(root, "Quit")
                    assert daemon.wait(timeout=15) == 0
                except Exception as error:
                    bus.keep_running = True
                    cleanup_errors.append(f"Daemon {daemon.pid} retained with private bus {bus.address}: {error!r}; use owned-environment.json and public Quit after releasing blockers")
            remaining = [str(root / identity) for identity in ("alice", "bob") if os.path.ismount(root / identity)]
            if remaining:
                bus.keep_running = True
                cleanup_errors.append("Retained real mounts (no forced cleanup): " + ", ".join(remaining))
            for error in cleanup_errors:
                print("Cleanup:", error, file=sys.stderr, flush=True)
            if cleanup_errors and not failed:
                raise AssertionError("Safe cleanup incomplete; evidence retained: " + "; ".join(cleanup_errors))
    print(f"PASS ordinary Dolphin folder access {backend}: actual approved-root UI and exact bytes, Settings OpenStorage, safe busy-file/cwd/opener refusal/release/retry and backing-directory rejection. NOT native Devices acceptance; no native row or native Unmount claim.", flush=True)


class OwnedOpenerProcess:
    """A pidfd for the exact child recorded by our isolated real opener."""
    def __init__(self, pid):
        self.pid = pid
        self.fd = os.pidfd_open(pid)
        self.returncode = None

    def poll(self):
        import select
        if select.select([self.fd], [], [], 0)[0]:
            self.returncode = "exited (pidfd; status unavailable)"
        return self.returncode

    def terminate(self):
        import signal
        signal.pidfd_send_signal(self.fd, signal.SIGTERM)

    def wait(self, timeout):
        import select
        assert select.select([self.fd], [], [], timeout)[0], f"Owned Dolphin {self.pid} did not exit"
        self.returncode = "exited (pidfd; status unavailable)"
        return self.returncode

    def __del__(self):
        if hasattr(self, "fd"):
            os.close(self.fd)


if __name__ == "__main__":
    assert os.environ.get("SYNCJETTY_TEST_DOLPHIN") == "1", "Requires explicit SYNCJETTY_TEST_DOLPHIN=1 opt-in"
    assert os.environ.get("WAYLAND_DISPLAY") and os.environ.get("DISPLAY"), "Dolphin folder acceptance requires BOTH live Wayland and X11 displays; missing backend is not a pass"
    assert os.environ.get("XDG_RUNTIME_DIR"), "Original runtime directory is needed to address the real Wayland display"
    assert pathlib.Path("/dev/fuse").exists() and shutil.which("fusermount3"), "Real FUSE /dev/fuse and fuse3/fusermount3 are prerequisites (device presence alone is not mount proof)"
    for program in ("dolphin", "dbus-daemon", "sleep"):
        assert shutil.which(program), f"Required installed program unavailable: {program}"
    for command in (["dolphin", "--version"], ["fusermount3", "--version"], ["dbus-daemon", "--version"]):
        version = subprocess.run(command, capture_output=True, text=True, timeout=10)
        assert version.returncode == 0, version.stderr
        version_line = "VERSION " + " ".join(command) + " " + version.stdout.strip() + " " + version.stderr.strip()
        print(version_line, flush=True)
        with (BASE / "versions.log").open("a") as log:
            log.write(version_line + "\n")
    import gi
    gi.require_version("Gtk", "4.0")
    from gi.repository import Gtk
    print("VERSION GTK", Gtk.get_major_version(), Gtk.get_minor_version(), Gtk.get_micro_version(),
          "GLib", GLib.MAJOR_VERSION, GLib.MINOR_VERSION, GLib.MICRO_VERSION,
          "AT-SPI typelib", gi.Repository.get_default().get_typelib_path("Atspi"), flush=True)
    if shutil.which("pacman"):
        versions = subprocess.run(["pacman", "-Q", "dolphin", "qt6-base", "qt6-wayland", "at-spi2-core", "gtk4", "glib2"],
            capture_output=True, text=True, timeout=10)
        print("VERSION packages", versions.stdout.strip(), versions.stderr.strip(), flush=True)
    print("SCOPE ordinary Dolphin folder access only; no native Devices/Unmount integration or default-manager changes", flush=True)
    with native.desktop_accessibility(BASE / "accessibility"):
        for backend in ("wayland", "x11"):
            exercise(backend)
