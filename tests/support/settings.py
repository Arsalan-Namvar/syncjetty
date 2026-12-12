"""Shared external-provider, public IPC and native accessibility acceptance helpers.

The selected Electron application is driven through its actual AT-SPI controls.
Missing bundle, accessibility, display or FUSE prerequisites are hard failures.
"""
import contextlib
import ctypes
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
    """Share one real, private AT-SPI registry between the observer and desktop applications."""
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
    if node is None or depth > 64:
        return
    yield node
    for index in range(node.get_child_count()):
        yield from walk(node.get_child_at_index(index), depth + 1)


def text(node):
    interface = node.get_text_iface()
    return Atspi.Text.get_text(interface, 0, -1) if interface else node.get_name()


class Window:
    """Native accessibility driver for the selected, installed Electron frontend."""
    def __init__(self, process, evidence_dir):
        self.process = process
        self.evidence_dir = evidence_dir
        try:
            self.root = until("Syncjetty accessible window", self.locate, timeout=15)
        except AssertionError:
            self.dump_tree()
            raise

    def locate(self):
        status = self.process.poll()
        assert status in (None, 0), f"Graphical launcher failed (status {status})"
        root = pathlib.Path(self.evidence_dir).resolve()
        expected = {root / 'installation/usr/lib/syncjetty/syncjetty-workspace/syncjetty-workspace',
                    root / 'home/.local/lib/syncjetty/syncjetty-workspace/syncjetty-workspace'}
        for app in walk(Atspi.get_desktop(0)):
            if app.get_name() != "Syncjetty" or app.get_role() != Atspi.Role.FRAME:
                continue
            try:
                # Electron clears its original /proc environment. The executable
                # in this fixture's private installation identifies the actual
                # application without borrowing any host desktop window.
                executable = (pathlib.Path('/proc') / str(app.get_process_id()) / 'exe').resolve(strict=True)
            except (FileNotFoundError, ProcessLookupError):
                continue
            if executable not in expected:
                continue
            app.get_application().set_cache_mask(Atspi.Cache.NONE)
            if app.get_state_set().contains(Atspi.StateType.SHOWING):
                return app
        return None

    def dump_tree(self):
        """Retain native evidence without replacing the original driver failure."""
        def describe(node, depth=0):
            try:
                node.clear_cache()
                pid = node.get_process_id()
                record = {'name': node.get_name(), 'role': node.get_role_name(), 'pid': pid,
                          'showing': node.get_state_set().contains(Atspi.StateType.SHOWING)}
                record['focused'] = node.get_state_set().contains(Atspi.StateType.FOCUSED)
                if node.get_role() == Atspi.Role.ENTRY:
                    record['text'] = text(node)
                try:
                    record['executable'] = str((pathlib.Path('/proc') / str(pid) / 'exe').resolve(strict=True))
                except OSError as error:
                    record['executable_error'] = str(error)
                if depth < 64:
                    record['children'] = [describe(child, depth + 1) for index in range(node.get_child_count())
                                          if (child := node.get_child_at_index(index)) is not None]
                return record
            except GLib.Error as error:
                return {'accessibility_error': str(error)}
        try:
            desktop = Atspi.get_desktop(0)
            evidence = {'launcher_status': self.process.poll(), 'tree': describe(desktop) if desktop else None}
            (pathlib.Path(self.evidence_dir) / 'accessibility-failure.json').write_text(json.dumps(evidence, indent=2))
        except (OSError, GLib.Error) as error:
            print('Could not retain accessibility tree: ' + str(error), file=sys.stderr, flush=True)

    def showing(self, node):
        node.clear_cache()
        states = node.get_state_set()
        if states.contains(Atspi.StateType.SHOWING):
            return True
        component = node.get_component_iface()
        if states.contains(Atspi.StateType.VISIBLE) and component:
            component.scroll_to(Atspi.ScrollType.ANYWHERE)
            node.clear_cache()
            return node.get_state_set().contains(Atspi.StateType.SHOWING)
        return False

    def controls(self):
        dialogs = [node for node in walk(self.root) if node.get_role() == Atspi.Role.DIALOG
                   and node.get_state_set().contains(Atspi.StateType.SHOWING)]
        return walk(dialogs[-1] if dialogs else self.root)

    def find(self, name):
        def locate():
            for node in walk(self.root):
                if node.get_name() == name and self.showing(node):
                    return node
        return until(f"accessible control {name!r}", locate, timeout=15)

    def click(self, name):
        def activate():
            node = until('accessible action ' + name, lambda: next((node for node in self.controls()
                if node.get_name() == name and self.showing(node)
                and node.get_role() in (Atspi.Role.BUTTON, Atspi.Role.TOGGLE_BUTTON, Atspi.Role.LINK,
                                        Atspi.Role.CHECK_BOX, Atspi.Role.RADIO_BUTTON)
                and node.get_action_iface() and node.get_action_iface().get_n_actions()), None), timeout=15)
            if not node.get_state_set().contains(Atspi.StateType.ENABLED):
                return False
            attributes = dict(value.split(":", 1) for value in node.get_attributes() if ":" in value)
            if attributes.get("disabled") == "true":
                return False
            action = node.get_action_iface()
            assert action and action.get_n_actions(), f"{name!r} has no accessible action"
            assert action.do_action(0), f"Accessible action failed: {name!r}"
            return True
        until(f"enabled action {name!r}", activate, timeout=15)

    def click_containing(self, *fragments):
        node = until("accessible action containing " + repr(fragments), lambda: next((node for node in self.controls()
            if all(fragment.lower() in node.get_name().lower() for fragment in fragments)
            and node.get_role() in (Atspi.Role.BUTTON, Atspi.Role.TOGGLE_BUTTON, Atspi.Role.LINK,
                                    Atspi.Role.CHECK_BOX, Atspi.Role.RADIO_BUTTON)
            and self.showing(node)
            and node.get_action_iface() and node.get_action_iface().get_n_actions()), None), timeout=15)
        assert node.get_action_iface().do_action(0)

    def fill(self, name, value):
        node = until('editable control ' + name, lambda: next((node for node in walk(self.root)
            if node.get_name() == name and self.showing(node)
            and node.get_state_set().contains(Atspi.StateType.EDITABLE)), None), timeout=15)
        editable = node.get_editable_text_iface()
        if editable:
            assert Atspi.EditableText.set_text_contents(editable, str(value)), f"Failed to fill {name!r}"
        else:
            self.type_text(node, str(value))
        until(f"entry {name!r} reads back", lambda: text(node) == str(value))

    def type_text(self, node, value):
        # Chromium exposes Text, but not EditableText, for HTML inputs. Use real
        # compositor keyboard events, scoped to an observed, owned native frame.
        backend = os.environ.get('SYNCJETTY_WORKSPACE_BACKEND') or ('wayland' if os.environ.get('WAYLAND_DISPLAY') else 'x11')
        if backend == 'x11':
            return self.type_x11(node, value)
        runtime = pathlib.Path(os.environ['XDG_RUNTIME_DIR'])
        if not (runtime / 'hypr').is_dir():
            return self.type_wayland(node, value)
        display = pathlib.Path(os.environ['WAYLAND_DISPLAY']).name
        instances = [path for path in (pathlib.Path(os.environ['XDG_RUNTIME_DIR']) / 'hypr').iterdir()
                     if (path / 'hyprland.lock').is_file()
                     and (path / 'hyprland.lock').read_text().splitlines()[1:] == [display]]
        assert len(instances) == 1, 'Native text entry requires the exact Wayland compositor instance'
        env = dict(os.environ, HYPRLAND_INSTANCE_SIGNATURE=instances[0].name)
        result = subprocess.run(['hyprctl', '-j', 'clients'], env=env, capture_output=True, check=True, timeout=3)
        clients = [client for client in json.loads(result.stdout) if client.get('mapped')
                   and client.get('class', '').casefold() == self.root.get_application().get_name().casefold()
                   and client.get('title') == self.root.get_name()]
        assert len(clients) == 1, f'Native text entry requires exactly one matching application frame: {clients!r}'
        result = subprocess.run(['hyprctl', '-j', 'activewindow'], env=env, capture_output=True, check=True, timeout=3)
        previous_window = json.loads(result.stdout).get('address')
        target = json.dumps('address:' + clients[0]['address'])

        def dispatch(expression):
            code = (f'local result = hl.dispatch({expression}); '
                    'if not result.ok then error(result.error or result.code) end; return "syncjetty-dispatch-ok"')
            result = subprocess.run(['hyprctl', 'repl', code], env=env, capture_output=True, timeout=3)
            assert result.returncode == 0 and result.stdout.strip() == b'syncjetty-dispatch-ok', (
                f'Native keyboard dispatch failed: {result.stdout!r} {result.stderr!r}')
        def keystroke(key, modifiers='""'):
            # Keep each press/release pair on the same owned surface; dispatch
            # completion alone does not mean the client has consumed the edit.
            for state in ('down', 'up'):
                dispatch(f'hl.dsp.send_key_state({{ mods = {modifiers}, key = {key}, '
                         f'state = "{state}", window = {target} }})')


        dispatch(f'hl.dsp.focus({{ window = {target} }})')
        def focused():
            result = subprocess.run(['hyprctl', '-j', 'activewindow'], env=env, capture_output=True, check=True, timeout=3)
            return json.loads(result.stdout).get('address') == clients[0]['address']
        until('owned native frame focused', focused)
        def entry_focused():
            node.clear_cache()
            if focused() and node.get_state_set().contains(Atspi.StateType.FOCUSED):
                return True
            # Material's dialog transition can move focus to its heading after
            # the entry first appears. Request focus until the native tree
            # observes it, rather than treating an accepted request as settled.
            dispatch(f'hl.dsp.focus({{ window = {target} }})')
            action = node.get_action_iface()
            assert action and action.do_action(0), 'Native entry refused activation'
            assert node.get_component_iface().grab_focus(), 'Native entry refused focus'
            return False
        until('owned native entry focused', entry_focused)
        # Targeted compositor events route directly to this surface. Restore
        # the user's window before typing so physical input stays with them.
        if previous_window and previous_window != clients[0]['address']:
            previous = json.dumps('address:' + previous_window)
            dispatch(f'hl.dsp.focus({{ window = {previous} }})')
            def restored():
                result = subprocess.run(['hyprctl', '-j', 'activewindow'], env=env, capture_output=True, check=True, timeout=3)
                return json.loads(result.stdout).get('address') == previous_window
            until('previous native frame focus restored', restored)
        keystroke('"a"', '"CTRL"')
        xkb = ctypes.CDLL('libxkbcommon.so.0')
        buffer = ctypes.create_string_buffer(64)
        for index, character in enumerate(value, 1):
            keysym = xkb.xkb_utf32_to_keysym(ord(character))
            assert xkb.xkb_keysym_get_name(keysym, buffer, len(buffer)) > 0, 'Unknown native text keysym'
            key = json.dumps(buffer.value.decode())
            modifiers = '"SHIFT"' if character.isupper() or character in '~!@#$%^&*()_+{}|:"<>?' else '""'
            keystroke(key, modifiers)
            # Compositor dispatch acknowledges queued input, not Chromium's
            # edit. Observe each native change before sending the next key.
            def entered():
                node.clear_cache()
                return text(node) == value[:index]
            until(f'native entry character {index} reads back', entered)

    def type_wayland(self, node, value):
        program = shutil.which('wtype')
        assert program, 'Native Wayland text entry requires wtype and compositor virtual-keyboard support, or Hyprland'
        def focused():
            node.clear_cache()
            if node.get_state_set().contains(Atspi.StateType.FOCUSED): return True
            assert node.get_component_iface().grab_focus(), 'Native entry refused focus'
            return False
        until('owned Wayland entry focused', focused)
        subprocess.run([program, '-M', 'ctrl', '-k', 'a', '-m', 'ctrl'], check=True, timeout=3)
        for index, character in enumerate(value, 1):
            assert focused(), 'Native entry lost keyboard focus'
            subprocess.run([program, '--', character], check=True, timeout=3)
            until(f'Wayland entry character {index} reads back', lambda: text(node) == value[:index])

    def type_x11(self, node, value):
        x11, xtest = ctypes.CDLL('libX11.so.6'), ctypes.CDLL('libXtst.so.6')
        x11.XOpenDisplay.restype = ctypes.c_void_p
        x11.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        x11.XDefaultRootWindow.restype = ctypes.c_ulong
        x11.XQueryTree.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
            ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.POINTER(ctypes.c_ulong)), ctypes.POINTER(ctypes.c_uint)]
        x11.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
        x11.XInternAtom.restype = ctypes.c_ulong
        x11.XGetWindowProperty.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_long,
            ctypes.c_long, ctypes.c_int, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_void_p)]
        x11.XGetInputFocus.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_int)]
        x11.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
        x11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        x11.XFlush.argtypes = [ctypes.c_void_p]
        x11.XFree.argtypes = [ctypes.c_void_p]
        x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
        xtest.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
        display = x11.XOpenDisplay(None)
        assert display, 'Native X11 text entry requires an accessible DISPLAY and XTest'
        previous, revert = ctypes.c_ulong(), ctypes.c_int()
        x11.XGetInputFocus(display, ctypes.byref(previous), ctypes.byref(revert))
        try:
            matches = []
            def windows(window):
                actual, count, remaining = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_ulong()
                format = ctypes.c_int()
                name = ctypes.c_void_p()
                atom = x11.XInternAtom(display, b'_NET_WM_NAME', False)
                x11.XGetWindowProperty(display, window, atom, 0, 1024, False, 0, ctypes.byref(actual),
                    ctypes.byref(format), ctypes.byref(count), ctypes.byref(remaining), ctypes.byref(name))
                if name.value:
                    if ctypes.string_at(name, count.value).decode(errors='replace') == self.root.get_name(): matches.append(window)
                    x11.XFree(name)
                root, parent, count = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
                children = ctypes.POINTER(ctypes.c_ulong)()
                if x11.XQueryTree(display, window, ctypes.byref(root), ctypes.byref(parent),
                                  ctypes.byref(children), ctypes.byref(count)):
                    for index in range(count.value): windows(children[index])
                    if children: x11.XFree(children)
            windows(x11.XDefaultRootWindow(display))
            assert len(matches) == 1, 'Native X11 text entry requires exactly one matching application frame'
            target = matches[0]
            x11.XSetInputFocus(display, target, 2, 0)
            x11.XFlush(display)
            def focused():
                node.clear_cache()
                current, mode = ctypes.c_ulong(), ctypes.c_int()
                x11.XGetInputFocus(display, ctypes.byref(current), ctypes.byref(mode))
                if current.value == target and node.get_state_set().contains(Atspi.StateType.FOCUSED): return True
                assert node.get_component_iface().grab_focus(), 'Native X11 entry refused focus'
                return False
            until('owned X11 entry focused', focused)
            def key(keysym, modifier=None):
                code = x11.XKeysymToKeycode(display, keysym)
                mod = x11.XKeysymToKeycode(display, modifier) if modifier else 0
                assert code, 'Native X11 key is unavailable in the active layout'
                if mod: assert xtest.XTestFakeKeyEvent(display, mod, True, 0)
                assert xtest.XTestFakeKeyEvent(display, code, True, 0)
                assert xtest.XTestFakeKeyEvent(display, code, False, 0)
                if mod: assert xtest.XTestFakeKeyEvent(display, mod, False, 0)
                x11.XFlush(display)
            # XWayland may deliver the key without the synthetic Control
            # modifier. Clear with unmodified native keys and observe it before
            # inserting replacement text; never leave an accidental 'a' prefix.
            existing = text(node)
            if existing:
                key(0xff57)  # End
                for _ in existing:
                    key(0xff08)  # BackSpace
                until('owned X11 entry cleared', lambda: text(node) == '')
            xkb = ctypes.CDLL('libxkbcommon.so.0')
            for index, character in enumerate(value, 1):
                assert focused(), 'Native X11 entry lost keyboard focus'
                shifted = character.isupper() or character in '~!@#$%^&*()_+{}|:"<>?'
                key(xkb.xkb_utf32_to_keysym(ord(character)), 0xffe1 if shifted else None)
                until(f'X11 entry character {index} reads back', lambda: text(node) == value[:index])
        finally:
            x11.XSetInputFocus(display, previous.value, revert.value, 0)
            x11.XFlush(display)
            x11.XCloseDisplay(display)

    def check(self, name, checked):
        node = until('checkable control ' + name, lambda: next((node for node in walk(self.root)
            if node.get_name() == name and node.get_role() in (Atspi.Role.CHECK_BOX, Atspi.Role.RADIO_BUTTON)
            and self.showing(node)), None), timeout=15)
        if node.get_state_set().contains(Atspi.StateType.CHECKED) != checked:
            self.click(name)
        until(f"{name!r} checked={checked}", lambda: node.get_state_set().contains(Atspi.StateType.CHECKED) == checked)

    def select_account(self, identity):
        email = identity + "@example.test"
        self.click("Select account " + email)
        self.contains(email)

    def contains(self, fragment):
        return until(f"frontend contains {fragment!r}", lambda: any(fragment.lower() in (text(node) or '').lower()
            for node in walk(self.root) if node.get_state_set().contains(Atspi.StateType.SHOWING)), timeout=15)

    def reconnect(self):
        self.click("Reconnect")
        self.click("Continue reconnect")

    def close(self):
        self.click("Close window")
        until("owned graphical window closed", lambda: not self.root.get_state_set().contains(Atspi.StateType.SHOWING))
        assert self.process.wait(timeout=TIMEOUT) == 0, "Graphical launcher failed"


def stage_graphical(root, engine, env):
    """Install the real package layout privately; never replace host applications."""
    bundle = pathlib.Path(os.environ["SYNCJETTY_GRAPHICAL_BUNDLE"]).resolve(strict=True)
    assert bundle.is_dir(), "SYNCJETTY_GRAPHICAL_BUNDLE must name the built Forge bundle"
    destination = root / "installation"
    result = subprocess.run(["sh", "packaging/stage.sh", str(destination), str(pathlib.Path(engine).resolve(strict=True)), str(bundle)],
                            env=env, capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, 'Private graphical installation failed: ' + result.stdout + result.stderr
    program = destination / "usr/lib/syncjetty/syncjetty"
    assert program.is_file() and os.access(program, os.X_OK), "Private installed engine missing"
    return program

def launch(env, role, log, terminal=False):
    if role == "window":
        program = pathlib.Path(env.get("SYNCJETTY_GRAPHICAL_PROGRAM", str(pathlib.Path(env["SYNCJETTY_SETTINGS_ROOT"]) / "bin/syncjetty")))
        assert program.is_file(), "Stage the selected graphical application before launch"
        return subprocess.Popen([str(program), "settings"], env=env, stdin=subprocess.DEVNULL,
                                stdout=log, stderr=log, start_new_session=True)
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
        until("TUI unpins graphical file", lambda: not any(p["entry_id"] == "file" for p in account(pathlib.Path(env["SYNCJETTY_SETTINGS_ROOT"]), "alice")["pins"]))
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


