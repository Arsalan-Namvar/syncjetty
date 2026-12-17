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
(ROOT / "conflict-fixture").touch()
log = (ROOT / "fixture.log").open("wb")
daemon = None
windows = []
busy_handles = {}
held_cache_file = None
portal = None
session_bus = None
portal_owner = None
desktop_input = {"appearance": None, "accent": None}
lifecycle_processes = []
target_launches = []
service_mode = "disabled"
notifications = []
next_notification = 1
tray_host_control = None
tray_host_process = None
notification_windows = {}
notification_types = None


def native_click(pid, name, contains=False, window_title=''):
    driver = '''import gi,sys,time
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi
pid=int(sys.argv[1]); label=sys.argv[2]; contains=sys.argv[3]=="True"
window_title=sys.argv[4]
deadline=time.monotonic()+6
observed=[]
roles={Atspi.Role.PUSH_BUTTON, Atspi.Role.TOGGLE_BUTTON, Atspi.Role.MENU_ITEM, Atspi.Role.CHECK_MENU_ITEM, Atspi.Role.RADIO_MENU_ITEM}
while time.monotonic()<deadline:
    desktop=Atspi.get_desktop(0)
    for index in range(desktop.get_child_count()):
        application=desktop.get_child_at_index(index)
        if application is not None and application.get_process_id()==pid:
            application.set_cache_mask(Atspi.Cache.NONE)
    pending=[desktop]
    matches=[]
    observed=[]
    tree=[]
    while pending:
        node=pending.pop()
        if node is None: continue
        node.clear_cache()
        actual_name=node.get_name()
        role=node.get_role()
        showing=node.get_state_set().contains(Atspi.StateType.SHOWING)
        if node.get_process_id()==pid:
            count=0
            names=[]
            if role in roles:
                action=node.get_action_iface()
                count=action.get_n_actions() if action else 0
                names=[action.get_action_name(index) for index in range(count)]
            tree.append((actual_name, node.get_role_name(), showing, names))
            if (label in actual_name if contains else label==actual_name) and showing:
                observed.append((actual_name, node.get_role_name(), names))
                if count:
                    ancestor=node
                    while window_title and ancestor is not None and ancestor.get_name()!=window_title:
                        ancestor=ancestor.get_parent()
                    if not window_title or ancestor is not None: matches.append((node, actual_name, names))
        pending.extend(node.get_child_at_index(i) for i in range(node.get_child_count()))
    if len(matches)>1:
        raise RuntimeError("Ambiguous native action "+label+": "+repr(observed))
    if matches:
        node,actual_name,names=matches[0]
        if node.get_name()!=actual_name or not node.get_state_set().contains(Atspi.StateType.SHOWING):
            continue
        print("Activating native control: "+repr((actual_name, node.get_role_name(), names)), flush=True)
        assert node.get_action_iface().do_action(0), "Native control refused activation: "+label
        sys.exit(0)
    time.sleep(.05)
raise RuntimeError("Native actionable control unavailable: "+label+"; matching visible nodes: "+repr(observed)+"; owned native tree: "+repr(tree))
'''
    process = subprocess.Popen([sys.executable, '-c', driver, str(pid), name, str(contains), window_title], env=env, stdout=log, stderr=log)
    fixture.until("native desktop control activated: " + name, lambda: process.poll() is not None)
    assert process.returncode == 0, "Native action failed; inspect fixture.log"


def lifecycle_services(value):
    global notification_types
    import shutil
    import gi
    gi.require_version('Gtk', '4.0')
    from gi.repository import Gtk
    backend = os.environ.get("SYNCJETTY_WORKSPACE_BACKEND", "wayland")
    assert backend in ("wayland", "x11"), "Unsupported native acceptance backend"
    env["GDK_BACKEND"] = backend
    # Native fixture windows must use the owned session/accessibility buses,
    # never the observer process's original desktop service environment.
    os.environ.update(env)
    Gtk.init()
    notification_types = Gtk
    unit = ROOT / "config/systemd/user/syncjetty.service"
    unit.parent.mkdir(parents=True, exist_ok=True)
    unit.write_text('[Unit]\nDescription=Private acceptance unit\n[Service]\nExecStart=/never-start-this-fixture\n[Install]\nWantedBy=default.target\n')
    unrelated = unit.parent / "unrelated.service"
    unrelated.write_text("private isolation sentinel\n")
    program = fixture.stage_graphical(ROOT, value["lifecycle_engine"], env)
    (binary / "syncjetty").symlink_to(program)
    (binary / "syncjetty-workspace").symlink_to(program.parent / "syncjetty-workspace", target_is_directory=True)
    env["SYNCJETTY_GRAPHICAL_PROGRAM"] = str(program)
    # systemctl normally talks directly to $XDG_RUNTIME_DIR/systemd/private;
    # use its supported bus route to reach this owned manager, not the desktop.
    env["SYSTEMCTL_FORCE_BUS"] = "1"
    manager = fixture.Gio.DBusNodeInfo.new_for_xml('''<node><interface name="org.freedesktop.systemd1.Manager">
      <method name="GetUnit"><arg type="s" direction="in"/><arg type="o" direction="out"/></method>
      <method name="LoadUnit"><arg type="s" direction="in"/><arg type="o" direction="out"/></method>
      <method name="GetUnitFileState"><arg type="s" direction="in"/><arg type="s" direction="out"/></method>
      <method name="EnableUnitFiles"><arg type="as" direction="in"/><arg type="b" direction="in"/><arg type="b" direction="in"/><arg type="b" direction="out"/><arg type="a(sss)" direction="out"/></method>
      <method name="DisableUnitFiles"><arg type="as" direction="in"/><arg type="b" direction="in"/><arg type="a(sss)" direction="out"/></method>
      <method name="EnableUnitFilesWithFlags"><arg type="as" direction="in"/><arg type="t" direction="in"/><arg type="b" direction="out"/><arg type="a(sss)" direction="out"/></method>
      <method name="DisableUnitFilesWithFlags"><arg type="as" direction="in"/><arg type="t" direction="in"/><arg type="a(sss)" direction="out"/></method>
      <method name="DisableUnitFilesWithFlagsAndInstallInfo"><arg type="as" direction="in"/><arg type="t" direction="in"/><arg type="b" direction="out"/><arg type="a(sss)" direction="out"/></method>
      <method name="Reload"/></interface></node>''')
    enable_methods = ("EnableUnitFiles", "EnableUnitFilesWithFlags")
    disable_methods = ("DisableUnitFiles", "DisableUnitFilesWithFlags", "DisableUnitFilesWithFlagsAndInstallInfo")
    def method(connection, sender, path, interface, name, parameters, invocation):
        global service_mode
        args = parameters.unpack()
        with (ROOT / "service-calls.jsonl").open("a") as output: output.write(json.dumps([name, args]) + '\n')
        if service_mode == "permission" and name in enable_methods + disable_methods:
            invocation.return_dbus_error("org.freedesktop.DBus.Error.AccessDenied", "controlled permission denied")
            return
        if name in ("GetUnit", "LoadUnit"):
            invocation.return_value(fixture.GLib.Variant("(o)", ("/org/freedesktop/systemd1/unit/syncjetty_2eservice",)))
        elif name == "GetUnitFileState": invocation.return_value(fixture.GLib.Variant("(s)", ("enabled" if (unit.parent / "default.target.wants/syncjetty.service").is_symlink() else "disabled",)))
        elif name in enable_methods + disable_methods:
            # Installed org.freedesktop.systemd1.Manager.xml defines legacy
            # runtime booleans and newer uint64 flags; this fixture permits
            # only persistent, non-forced changes to its single owned unit.
            assert args[0] == ["syncjetty.service"], "Startup must change only the private unit"
            if "WithFlags" in name:
                assert args[1] == 0, "Startup must use persistent non-forced user enablement only"
            else:
                assert args[1] is False, "Startup must use persistent user enablement only"
                if name in enable_methods:
                    assert args[2] is False, "Startup must not force enablement"
            wants = unit.parent / "default.target.wants"
            wants.mkdir(exist_ok=True)
            link = wants / "syncjetty.service"
            changes = []
            if name in enable_methods:
                if not link.is_symlink():
                    link.symlink_to(unit)
                    changes.append(("symlink", str(link), str(unit)))
            elif link.is_symlink():
                link.unlink()
                changes.append(("unlink", str(link), ""))
            carries_install_info = name in enable_methods or name == "DisableUnitFilesWithFlagsAndInstallInfo"
            invocation.return_value(fixture.GLib.Variant("(ba(sss))", (True, changes)) if carries_install_info else fixture.GLib.Variant("(a(sss))", (changes,)))
        else: invocation.return_value(None)
    session_bus.connection.register_object('/org/freedesktop/systemd1', manager.interfaces[0], method, None, None)
    properties = fixture.Gio.DBusNodeInfo.new_for_xml('''<node><interface name="org.freedesktop.systemd1.Unit"><property name="LoadState" type="s" access="read"/><property name="UnitFileState" type="s" access="read"/><property name="ActiveState" type="s" access="read"/><property name="FragmentPath" type="s" access="read"/></interface></node>''')
    def property_value(*args):
        name = args[-1]
        with (ROOT / "service-calls.jsonl").open("a") as output: output.write(json.dumps(["GetProperty", name]) + '\n')
        enabled = (unit.parent / "default.target.wants/syncjetty.service").is_symlink()
        return fixture.GLib.Variant("s", {"LoadState": "not-found" if service_mode == "missing" else "loaded", "UnitFileState": "enabled" if enabled else "disabled", "ActiveState": "inactive", "FragmentPath": "" if service_mode == "missing" else str(unit)}[name])
    session_bus.connection.register_object('/org/freedesktop/systemd1/unit/syncjetty_2eservice', properties.interfaces[0], None, property_value, None)
    # systemctl show requests GetAll("") to aggregate every unit interface.
    # Gio's automatic Properties implementation accepts named interfaces only;
    # implement systemd's aggregate protocol on the owned external adapter.
    property_info = fixture.Gio.DBusNodeInfo.new_for_xml('''<node><interface name="org.freedesktop.DBus.Properties"><method name="GetAll"><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/></method><method name="Get"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method></interface></node>''')
    def get_properties(connection, sender, path, interface, name, parameters, invocation):
        args = parameters.unpack()
        with (ROOT / "service-calls.jsonl").open("a") as output: output.write(json.dumps([name, args]) + '\n')
        if args[0] not in ('', 'org.freedesktop.systemd1.Unit'):
            invocation.return_dbus_error('org.freedesktop.DBus.Error.UnknownInterface', 'Unknown private unit interface: ' + args[0])
            return
        names = ('LoadState', 'UnitFileState', 'ActiveState', 'FragmentPath')
        if name == 'GetAll':
            invocation.return_value(fixture.GLib.Variant('(a{sv})', ({key: property_value(key) for key in names},)))
        elif args[1] in names:
            invocation.return_value(fixture.GLib.Variant('(v)', (property_value(args[1]),)))
        else:
            invocation.return_dbus_error('org.freedesktop.DBus.Error.UnknownProperty', 'Unknown private unit property: ' + args[1])
    session_bus.connection.register_object('/org/freedesktop/systemd1/unit/syncjetty_2eservice', property_info.interfaces[0], get_properties, None, None)
    session_bus.connection.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName', fixture.GLib.Variant('(su)', ('org.freedesktop.systemd1', 4)), None, fixture.Gio.DBusCallFlags.NONE, 1000, None)
    watcher = fixture.Gio.DBusNodeInfo.new_for_xml('''<node><interface name="org.kde.StatusNotifierWatcher"><method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method><method name="RegisterStatusNotifierHost"><arg type="s" direction="in"/></method><property name="IsStatusNotifierHostRegistered" type="b" access="read"/><property name="RegisteredStatusNotifierItems" type="as" access="read"/><property name="ProtocolVersion" type="i" access="read"/><signal name="StatusNotifierItemRegistered"><arg type="s"/></signal><signal name="StatusNotifierHostRegistered"/></interface></node>''')
    def watch(connection, sender, path, interface, name, parameters, invocation):
        invocation.return_value(None)
        if name == 'RegisterStatusNotifierItem': connection.emit_signal(None, path, interface, 'StatusNotifierItemRegistered', fixture.GLib.Variant('(s)', ('org.syncjetty.Tray/StatusNotifierItem',)))
        else: connection.emit_signal(None, path, interface, 'StatusNotifierHostRegistered', None)
    session_bus.connection.register_object('/StatusNotifierWatcher', watcher.interfaces[0], watch, lambda *args: fixture.GLib.Variant('b', True) if args[-1] == 'IsStatusNotifierHostRegistered' else fixture.GLib.Variant('as', ['org.syncjetty.Tray/StatusNotifierItem']) if args[-1] == 'RegisteredStatusNotifierItems' else fixture.GLib.Variant('i', 0), None)
    session_bus.connection.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName', fixture.GLib.Variant('(su)', ('org.kde.StatusNotifierWatcher', 4)), None, fixture.Gio.DBusCallFlags.NONE, 1000, None)
    notification_info = fixture.Gio.DBusNodeInfo.new_for_xml('''<node><interface name="org.freedesktop.Notifications"><method name="GetCapabilities"><arg type="as" direction="out"/></method><method name="GetServerInformation"><arg type="s" direction="out"/><arg type="s" direction="out"/><arg type="s" direction="out"/><arg type="s" direction="out"/></method><method name="Notify"><arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/><arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/></method><signal name="ActionInvoked"><arg type="u"/><arg type="s"/></signal><method name="CloseNotification"><arg type="u" direction="in"/></method></interface></node>''')
    def notify(connection, sender, path, interface, name, parameters, invocation):
        global next_notification
        if name == "GetCapabilities": invocation.return_value(fixture.GLib.Variant('(as)', (['actions', 'body'],)))
        elif name == "GetServerInformation": invocation.return_value(fixture.GLib.Variant('(ssss)', ('private', 'fixture', '1', '1.2')))
        elif name == "Notify":
            args = parameters.unpack(); identifier = next_notification; next_notification += 1
            notifications.append({"id": identifier, "summary": args[3], "body": args[4], "actions": args[5]})
            Gtk = notification_types
            window = Gtk.Window(title='Lifecycle desktop notification ' + str(identifier))
            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
            box.append(Gtk.Label(label=args[3])); box.append(Gtk.Label(label=args[4], wrap=True))
            for key, label in zip(args[5][::2], args[5][1::2]):
                # The shell's default toast activation is not a second copy of
                # the explicitly advertised action button.
                button = Gtk.Button(label='Open notification' if key == 'default' else label)
                button.connect('clicked', lambda _button, key=key, identifier=identifier: connection.emit_signal(None, '/org/freedesktop/Notifications', 'org.freedesktop.Notifications', 'ActionInvoked', fixture.GLib.Variant('(us)', (identifier, key))))
                box.append(button)
            # Delivery must not focus a window and dismiss an active tray menu.
            # The public notification-action explicitly presents the chosen toast.
            window.set_child(box); notification_windows[identifier] = window
            invocation.return_value(fixture.GLib.Variant('(u)', (identifier,)))
        else: invocation.return_value(None)
    session_bus.connection.register_object('/org/freedesktop/Notifications', notification_info.interfaces[0], notify, None, None)
    session_bus.connection.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName', fixture.GLib.Variant('(su)', ('org.freedesktop.Notifications', 4)), None, fixture.Gio.DBusCallFlags.NONE, 1000, None)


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
handles = {}
binary = ROOT / "bin"
binary.mkdir()
real_unmount = __import__("shutil").which("fusermount3")
assert real_unmount, "fuse3/fusermount3 is required; missing prerequisite is not a pass"
opener = binary / "xdg-open"
opener.write_text("#!" + sys.executable + "\nimport json,os,pathlib,sys,time\n"
                  "root=pathlib.Path(os.environ['SYNCJETTY_SETTINGS_ROOT'])\n"
                  "with (root/'opened-paths').open('a') as log: log.write(sys.argv[1]+'\\n')\n"
                  "while (root/'hold-opener').exists(): time.sleep(0.02)\n"
                  "if (root/'fail-opener').exists(): sys.exit(1)\n"
                  "path=sys.argv[1]\nrecord={'path':path}\n"
                  "if not path.startswith('https://'):\n"
                  "    target=pathlib.Path(path)\n"
                  "    if target.is_file(): record['bytes']=list(target.read_bytes())\n"
                  "    elif target.is_dir(): record['directory']=True\n"
                  "    else: sys.exit(2)\n"
                  "with (root/'opened.jsonl').open('a') as log: log.write(json.dumps(record)+'\\n')\n")
opener.chmod(0o700)
unmounter = binary / "fusermount3"
unmounter.write_text("#!" + sys.executable + "\nimport os,pathlib,sys\n"
                     "root=pathlib.Path(os.environ['SYNCJETTY_SETTINGS_ROOT'])\n"
                     "with (root/'unmount-arguments').open('a') as log: log.write(repr(sys.argv[1:])+'\\n')\n"
                     "if (root/'fail-unmount').exists(): sys.stderr.write('controlled disk unmount refusal'); sys.exit(1)\n"
                     "os.execv(" + repr(real_unmount) + ", ['fusermount3']+sys.argv[1:])\n")
unmounter.chmod(0o700)
env = dict(os.environ, XDG_RUNTIME_DIR=str(ROOT / "runtime"),
           XDG_STATE_HOME=str(ROOT / "state"), XDG_CONFIG_HOME=str(ROOT / "config"),
           SYNCJETTY_SETTINGS_ROOT=str(ROOT),
           PATH=str(binary) + os.pathsep + os.environ["PATH"])
if os.environ.get("WAYLAND_DISPLAY"):
    display = pathlib.Path(os.environ["WAYLAND_DISPLAY"])
    env["WAYLAND_DISPLAY"] = str(display if display.is_absolute() else pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / display)



def bridge_transport(engine):
    # A real pipe peer may disappear after forwarding an accepted request. This
    # proxy only delays/drops transport bytes; it never synthesizes engine state.
    proxy = ROOT / "workspace-transport"
    proxy.write_text('''#!/usr/bin/env python3
import json
import os
import pathlib
import subprocess
import sys
import time

root = pathlib.Path(os.environ["SYNCJETTY_SETTINGS_ROOT"])
child = subprocess.Popen([os.environ["SYNCJETTY_REAL_ENGINE"], *sys.argv[1:]],
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
try:
    for line in sys.stdin:
        child.stdin.write(line)
        child.stdin.flush()
        if json.loads(line).get("action") == "cancel_setup":
            (root / "cancel-request-forwarded").touch()
        response = child.stdout.readline()
        if json.loads(line).get("action") == "cancel_setup":
            (root / "cancel-response-observed").touch()
        if not response:
            raise RuntimeError("Real workspace bridge disconnected")
        if json.loads(line).get("action") == "connect" and (root / "hold-connect-response").exists():
            (root / "connect-response-held").touch()
            while (root / "hold-connect-response").exists():
                if (root / "drop-connect-response").exists():
                    sys.exit(0)
                time.sleep(0.02)
        sys.stdout.write(response)
        sys.stdout.flush()
finally:
    child.stdin.close()
    child.wait(timeout=3)
''')
    proxy.chmod(0o700)
    env.update(SYNCJETTY_REAL_ENGINE=engine, SYNCJETTY_WORKSPACE_ENGINE=str(proxy))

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
    global daemon, held_cache_file, service_mode, tray_host_control, tray_host_process
    action = value["action"]
    identity = value.get("id", "alice")
    if action == "install-graphical":
        program = fixture.stage_graphical(ROOT, value["engine"], env)
        (binary / 'syncjetty').symlink_to(program)
        env["SYNCJETTY_GRAPHICAL_PROGRAM"] = str(program)
        return {"program": str(program), "desktop": str(ROOT / 'installation/usr/share/applications/syncjetty-settings.desktop')}
    if action == "cutover-native":
        native = fixture.Window(target_launches[value['launch']][0], ROOT)
        windows.append(native)
        try:
            if value.get('desktop'): native.select_account(identity)
            native.contains(identity + '@example.test')
            for destination in ('Pending work', 'Account settings', 'Overview'):
                native.click(destination)
                native.contains(identity + '@example.test')
                if destination == 'Pending work':
                    native.click_containing('conflict', 'file')
                    native.click('Refresh conflict versions')
                    native.find('Keep Drive')
                if destination == 'Account settings':
                    native.contains('Offline storage')
                    native.click('Clean cache…')
                    native.find('Remove eligible local copies')
                    native.click('Cancel cleanup')
            native.click('Review disconnect')
            native.contains(identity + '@example.test')
            native.click('Cancel disconnect')
            native.click('All accounts')
            native.click('Review activation for carol@example.test')
            native.click('Use this identity')
            native.fill('Mount location', ROOT / 'carol-drive')
            native.click('Review activation')
            native.find('I understand permanent deletion and approve activation for this exact account and location')
            native.click('Cancel setup')
            assert not any('legacy' in (node.get_name() or '').lower() for node in fixture.walk(native.root)), 'Obsolete controls remain visible'
            native.close()
            return None
        except BaseException:
            native.dump_tree()
            raise
    if action == "removed-command":
        result = subprocess.run([str(binary / 'syncjetty'), 'workspace'], env=env, capture_output=True, text=True, timeout=5)
        assert result.returncode != 0 and 'unknown' in result.stderr.lower(), result
        return {"code": result.returncode, "error": result.stderr}
    if action == "invalid-backend":
        result = subprocess.run([str(binary / 'syncjetty'), 'settings'], env=dict(env, SYNCJETTY_WORKSPACE_BACKEND='invalid'), capture_output=True, text=True, timeout=20)
        assert result.returncode != 0 and 'Unsupported SYNCJETTY_WORKSPACE_BACKEND' in result.stderr, result
        return {"code": result.returncode, "error": result.stderr}
    if action == "desktop-launch":
        desktop = ROOT / 'installation/usr/share/applications/syncjetty-settings.desktop'
        keyfile = fixture.GLib.KeyFile()
        keyfile.load_from_file(str(desktop), fixture.GLib.KeyFileFlags.NONE)
        assert keyfile.get_string('Desktop Entry', 'Exec') == 'syncjetty settings'
        os.environ['PATH'] = env['PATH']
        info = fixture.Gio.DesktopAppInfo.new_from_filename(str(desktop))
        assert info, 'Installed desktop entry is not launchable'
        context = fixture.Gio.AppLaunchContext()
        for name, setting in env.items(): context.setenv(name, setting)
        assert info.launch([], context), 'Desktop launch refused'
        return None
    if action == "start":
        if "lifecycle_engine" in value: lifecycle_services(value)
        if "engine" in value:
            bridge_transport(value["engine"])
        if daemon and daemon.poll() is None: return env
        start()
        return env
    if action == "service-mode":
        service_mode = value["value"]
        return None
    if action == "service-evidence":
        unit = ROOT / "config/systemd/user"
        assert (unit / "unrelated.service").read_text() == "private isolation sentinel\n"
        return {"enabled": (unit / "default.target.wants/syncjetty.service").is_symlink(), "calls": (ROOT / "service-calls.jsonl").read_text() if (ROOT / "service-calls.jsonl").exists() else ""}
    if action == "lifecycle-tray":
        process = subprocess.Popen([str(binary / "syncjetty"), "tray"], env=env, stdout=log, stderr=log)
        lifecycle_processes.append(process)
        fixture.until("real tray public bus name", lambda: session_bus.connection.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'NameHasOwner', fixture.GLib.Variant('(s)', ('org.syncjetty.Tray',)), None, fixture.Gio.DBusCallFlags.NONE, 1000, None).unpack()[0])
        import socket
        tray_host_control, child = socket.socketpair(type=socket.SOCK_SEQPACKET)
        tray_host_control.settimeout(3)
        tray_host_process = subprocess.Popen([sys.executable, str(pathlib.Path(__file__).with_name('tray_host.py')), str(child.fileno()), str(binary / 'syncjetty')], env=env, stdout=log, stderr=log, pass_fds=(child.fileno(),))
        child.close(); lifecycle_processes.append(tray_host_process)
        return None
    if action == "tray-layout":
        result = session_bus.connection.call_sync('org.syncjetty.Tray', '/MenuBar', 'com.canonical.dbusmenu', 'GetLayout', fixture.GLib.Variant('(iias)', (0, -1, [])), None, fixture.Gio.DBusCallFlags.NONE, 2000, None).unpack()
        return result[1]
    if action == "tray-action":
        tray_host_control.sendall(b'reset')
        fixture.until('native host reset response', lambda: select.select([tray_host_control], [], [], 0)[0])
        assert tray_host_control.recv(256) == b'ok'
        native_click(tray_host_process.pid, 'Syncjetty tray')
        if value.get('id'): native_click(tray_host_process.pid, value['id'] + '@example.test', contains=True)
        native_click(tray_host_process.pid, value['label'])
        return None
    if action == "notification-action":
        assert value['notification'] in notification_windows
        for identifier, window in notification_windows.items(): window.set_visible(identifier == value['notification'])
        notification_windows[value['notification']].present()
        native_click(os.getpid(), 'Review pending work', window_title='Lifecycle desktop notification ' + str(value['notification']))
        return None
    if action == "notifications": return notifications
    if action == "launcher-available":
        launcher = binary / "syncjetty-workspace/syncjetty-workspace"
        other = launcher.with_suffix('.disabled')
        (other if value["value"] else launcher).rename(launcher if value["value"] else other)
        return None
    if action == "launch-target":
        evidence = ROOT / f'target-launch-{len(target_launches)}.log'
        with evidence.open('wb') as output:
            arguments = [str(binary / "syncjetty"), 'settings']
            if identity: arguments += ['--account', identity, '--problem', value.get('problem', 'account')]
            if value.get('entry'): arguments += ['--entry', value['entry']]
            process = subprocess.Popen(arguments, env=env, stdout=output, stderr=output)
        lifecycle_processes.append(process)
        target_launches.append((process, evidence))
        return len(target_launches) - 1
    if action == "launch-result":
        process, evidence = target_launches[value['launch']]
        return {"code": process.poll(), "output": evidence.read_text()}
    if action == "versions-seed":
        import datetime
        records = {"root": remote_record("root", "My Drive", folder=True)}
        for key in ("local", "drive", "both", "remote-local", "remote-drive", "remote-both", "blocked-local", "local-only", "replaced", "transition-deleted", "transition-outside"):
            records[key] = remote_record(key, key + ".bin")
        day = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d")
        records["collision"] = remote_record("collision", f"both.bin (Drive conflict {day})", b"existing sibling must survive")
        records["archive"] = remote_record("archive", "Archive", folder=True)
        records["archive"]["file"]["entry"]["parents"] = ["root"]
        (ROOT / f"remote-{identity}.json").write_text(json.dumps(records))
        return {"collision_name": records["collision"]["file"]["entry"]["name"]}
    if action == "versions-conflict":
        # Activation discovers metadata without downloading ordinary contents.
        # Hydrate every baseline through FUSE while networking is still allowed;
        # the later offline saves must edit cached files, not cloud-only entries.
        for key in value["entries"]:
            destination = ROOT / f"{identity}-drive" / (key + ".bin")
            assert destination.read_bytes() == b"baseline"
        fixture.request(ROOT, {"SetOffline": {"account_id": identity, "offline": True}})
        fixture.wait_account(ROOT, identity, lambda account: account["work_offline"] and not account["checking"])
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        for key in value["entries"]:
            destination = ROOT / f"{identity}-drive" / (key + ".bin")
            assert destination.read_bytes() == b"baseline"
            with destination.open("wb") as saved:
                saved.write(("LOCAL " + key).encode()); saved.flush(); os.fsync(saved.fileno())
            record = records[key]
            record["bytes"] = list(("DRIVE " + key).encode())
            record["file"]["entry"].update(version="2", content_revision="content-2", size=str(len(record["bytes"])))
            record["file"]["revision"] = "etag-2"
            if key == "both": record["file"]["entry"]["name"] = "Drive renamed both.bin"
        partial = path.with_suffix(".partial"); partial.write_text(json.dumps(records)); partial.replace(path)
        fixture.request(ROOT, {"SetOffline": {"account_id": identity, "offline": False}})
        fixture.request(ROOT, {"SyncNow": {"account_id": identity}})
        return fixture.wait_account(ROOT, identity, lambda account: not account["checking"] and all(
            any(conflict["entry_id"] == key for conflict in account["conflicts"]) for key in value["entries"]))
    if action == "versions-remote-edit":
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text()); record = records[value["entry"]]
        version = int(record["file"]["entry"]["version"]) + 1
        record["bytes"] = list(value["contents"].encode())
        record["file"]["entry"].update(version=str(version), content_revision=f"content-{version}", size=str(len(record["bytes"])))
        record["file"]["revision"] = f"etag-{version}"
        partial = path.with_suffix(".partial"); partial.write_text(json.dumps(records)); partial.replace(path)
        return record
    if action == "versions-bytes":
        return list((ROOT / f"{identity}-drive" / value["name"]).read_bytes())
    if action == "versions-blocked-save":
        import errno
        entry = value["entry"]
        before = fixture.account(ROOT, identity)
        review = next(conflict["review"] for conflict in before["conflicts"] if conflict["entry_id"] == entry)
        destination = ROOT / f"{identity}-drive" / (entry + ".bin")
        contents = destination.read_bytes()
        try:
            with destination.open("wb") as saved:
                saved.write(b"must not be acknowledged"); saved.flush(); os.fsync(saved.fileno())
        except OSError as error:
            assert error.errno == errno.EBUSY, error
        else:
            raise AssertionError("Conflict must reject unacknowledged replacement explicitly")
        assert destination.read_bytes() == contents
        current = fixture.account(ROOT, identity)
        assert next(conflict["review"] for conflict in current["conflicts"] if conflict["entry_id"] == entry) == review
        return {"errno": errno.EBUSY, "review": review, "bytes": list(contents)}
    if action in ("versions-local-only-save", "versions-replace-conflict"):
        # A second public client clears the content hold without changing Drive.
        # A subsequent mounted save can then acknowledge a new local generation.
        provider_before = (ROOT / f"remote-{identity}.json").read_bytes()
        entry = value["entry"]
        snapshot = fixture.request(ROOT, {"ReviewConflict": {"account_id": identity, "entry_id": entry}})
        account = next(account for account in snapshot["accounts"] if account["identity"]["id"] == identity)
        review = next(conflict["review"] for conflict in account["conflicts"] if conflict["entry_id"] == entry)
        fixture.request(ROOT, {"ResolveConflict": {"account_id": identity, "entry_id": entry, "review": review, "choice": "KeepDrive"}})
        fixture.request(ROOT, {"SetOffline": {"account_id": identity, "offline": True}})
        fixture.wait_account(ROOT, identity, lambda account: account["work_offline"] and not account["checking"])
        destination = ROOT / f"{identity}-drive" / (entry + ".bin")
        with destination.open("wb") as saved:
            saved.write(b"NEW acknowledged local version"); saved.flush(); os.fsync(saved.fileno())
        if action == "versions-local-only-save":
            assert destination.read_bytes() == b"NEW acknowledged local version"
            assert (ROOT / f"remote-{identity}.json").read_bytes() == provider_before
            return fixture.wait_account(ROOT, identity, lambda account: not any(
                conflict["entry_id"] == entry for conflict in account["conflicts"]) and any(
                upload["entry_id"] == entry and upload["generation"] > upload["committed_generation"]
                for upload in account["uploads"]))
        command({"action": "versions-remote-edit", "id": identity, "entry": entry, "contents": "NEW concurrent Drive version"})
        fixture.request(ROOT, {"SetOffline": {"account_id": identity, "offline": False}})
        fixture.request(ROOT, {"SyncNow": {"account_id": identity}})
        return fixture.wait_account(ROOT, identity, lambda account: not account["checking"] and any(conflict["entry_id"] == entry for conflict in account["conflicts"]))
    if action == "versions-unrelated":
        destination = ROOT / f"{identity}-drive/unrelated.bin"
        with destination.open("wb") as saved:
            saved.write(b"unrelated eligible work continues"); saved.flush(); os.fsync(saved.fileno())
        fixture.request(ROOT, {"SyncNow": {"account_id": identity}})
        fixture.wait_account(ROOT, identity, lambda account: not account["checking"] and any(
            upload["entry"]["name"] == "unrelated.bin" and upload["state"] == "Uploaded" for upload in account["uploads"]))
        records = json.loads((ROOT / f"remote-{identity}.json").read_text())
        assert any(bytes(record["bytes"]) == b"unrelated eligible work continues" for record in records.values())
        return list(destination.read_bytes())
    if action == "files-seed":
        (ROOT / "files-fixture").touch()
        records = {"root": remote_record("root", "My Drive", folder=True)}
        def add(key, name, parent="root", kind=None, readonly=False, target=None):
            record = remote_record(key, name, (identity + ":" + key + ":real FUSE bytes\x00").encode(), folder=kind == "folder")
            entry = record["file"]["entry"]
            entry["parents"] = [parent] if parent else []
            if kind and kind != "folder": entry["mime_type"] = "application/vnd.google-apps." + kind
            if target: entry["shortcut"] = {"targetId": target, "targetMimeType": "application/octet-stream", "targetResourceKey": None}
            entry["access"]["can_edit"] = not readonly
            record["file"]["can_edit"] = not readonly
            records[key] = record
            return entry
        add("a-file", "ordinary.bin")
        add("b-cold", "uncached.bin")
        add("c-readonly", "read-only.bin", readonly=True)
        for key, kind in [("d-doc", "document"), ("e-sheet", "spreadsheet"), ("f-slide", "presentation"), ("g-form", "form")]: add(key, key, kind=kind)
        add("h-link", "Target shortcut", kind="shortcut", target="target")
        add("i-broken", "Inaccessible shortcut", kind="shortcut", target="bob-only")
        add("j-empty", "Empty folder", kind="folder")
        add("k-page", "Page boundary", kind="folder")
        for index in range(51): add(f"page-{index:03}", f"boundary-{index:03}.bin", parent="k-page")
        add("target", "target.bin", readonly=True)
        if identity == "bob": add("bob-only", "Private Bob target", parent="")
        for index in range(65): add(f"z-{index:03}", f"paged-{index:03}.bin")
        add("team", "Workspace team", kind="folder")
        add("team-two", "Workspace team-two", kind="folder")
        add("team-child", "Team nested folder", parent="team", kind="folder", readonly=True)
        add("team-file", "team-file.bin", parent="team-child", readonly=True)
        shared = add("shared-folder", "Shared project", kind="folder", readonly=True)
        shared["access"]["shared_with_me"] = True
        add("shared-child", "Shared nested folder", parent="shared-folder", kind="folder", readonly=True)
        add("shared-file", "shared-file.bin", parent="shared-child", readonly=True)
        if value.get("long_path"):
            add("unicode-folder", "資料 — " + "長い場所 " * 8, kind="folder")
            add("unicode-file", "報告書 — " + "長い名前 " * 8 + ".bin", parent="unicode-folder")
        (ROOT / f"remote-{identity}.json").write_text(json.dumps(records))
        return None
    if action == "pins-seed":
        (ROOT / "files-fixture").touch()
        records = {"root": remote_record("root", "My Drive", folder=True)}
        def add(key, name, parent="root", kind=None, target=None):
            record = remote_record(key, name, (identity + ":" + key + ":durable pin bytes\x00").encode(), folder=kind == "folder")
            entry = record["file"]["entry"]
            entry["parents"] = [parent] if parent else []
            if kind and kind != "folder": entry["mime_type"] = "application/vnd.google-apps." + kind
            if target: entry["shortcut"] = {"targetId": target, "targetMimeType": "application/octet-stream", "targetResourceKey": None}
            records[key] = record
            return record
        add("a-file", "ordinary.bin")
        add("pin-cold", "cold.bin")
        readonly = add("pin-readonly", "read-only.bin")
        readonly["file"]["can_edit"] = False; readonly["file"]["entry"]["access"]["can_edit"] = False
        add("pin-folder", "Pinned folder", kind="folder")
        add("pin-child", "child.bin", parent="pin-folder")
        add("pin-slow", "slow.bin", parent="pin-folder")
        add("pin-link", "Target shortcut", kind="shortcut", target="pin-target")
        add("pin-target", "target.bin", parent="")
        add("pin-broken", "Inaccessible shortcut", kind="shortcut", target="bob-only")
        if identity == "bob": add("bob-only", "Private Bob target", parent="")
        add("pin-exceptions", "Exceptional folder", kind="folder")
        for index in range(45): add(f"native-{index:02}", f"Browser document {index:02}", parent="pin-exceptions", kind="document")
        cycle = add("pin-cycle", "Cycle shortcut", parent="pin-exceptions", kind="shortcut", target="pin-exceptions")
        cycle["file"]["entry"]["shortcut"]["targetMimeType"] = "application/vnd.google-apps.folder"
        add("pin-bad-name", "incompatible/name", parent="pin-exceptions")
        denied = add("pin-denied", "denied.bin", parent="pin-exceptions")
        denied["can_download"] = False
        add("pin-space", "space.bin")
        (ROOT / f"remote-{identity}.json").write_text(json.dumps(records))
        return None
    if action == "pins-future":
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        record = remote_record("pin-future", "future.bin", b"future descendant durable bytes\x00")
        record["file"]["entry"]["parents"] = ["pin-folder"]
        records["pin-future"] = record
        partial = path.with_suffix(".partial")
        partial.write_text(json.dumps(records)); partial.replace(path)
        return None
    if action == "pins-marker":
        assert value["name"] in {"pins-hold-download", "pins-interrupt-download", "partial-scope-pin-nested"}
        marker = ROOT / value["name"]
        if value["value"]: marker.touch()
        else: marker.unlink(missing_ok=True)
        if value["name"] == "partial-scope-pin-nested" and value["value"]:
            # Introduce the folder only after its provider listing becomes
            # incomplete; refreshing a complete inventory replays changes and
            # must not pretend files.list was requested again.
            path = ROOT / f"remote-{identity}.json"
            records = json.loads(path.read_text())
            if "pin-nested" not in records:
                record = remote_record("pin-nested", "Nested folder", folder=True)
                record["file"]["entry"]["parents"] = ["pin-folder"]
                records["pin-nested"] = record
                partial = path.with_suffix(".partial")
                partial.write_text(json.dumps(records)); partial.replace(path)
        return None
    if action == "pins-remote":
        return json.loads((ROOT / f"remote-{identity}.json").read_text())
    if action == "search-seed":
        command({"action": "files-seed", "id": identity})
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        folder = remote_record("aa-search-home", "Campaign" if identity == "alice" else "Household", folder=True)
        folder["file"]["entry"]["parents"] = ["root"]
        duplicate = remote_record("search-duplicate", "budget.xlsx", (identity + ":budget:real mounted contents\x00").encode())
        duplicate["file"]["entry"]["parents"] = ["aa-search-home"]
        unseen = remote_record("search-undiscovered", "undiscovered-budget.xlsx")
        unseen["file"]["entry"]["parents"] = ["j-empty"]
        empty = remote_record("ab-search-empty", "Discovered empty folder", folder=True)
        empty["file"]["entry"]["parents"] = ["root"]
        records.update({"aa-search-home": folder, "ab-search-empty": empty, "search-duplicate": duplicate, "search-undiscovered": unseen})
        partial = path.with_suffix(".partial")
        partial.write_text(json.dumps(records)); partial.replace(path)
        return None
    if action == "files-shrink":
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        records["page-050"]["trashed"] = True
        partial = path.with_suffix(".partial")
        partial.write_text(json.dumps(records)); partial.replace(path)
        return None
    if action == "marker":
        assert value["name"] in {"native-mismatch", "denied-scope-shared-folder", "fail-list-alice", "deny-upload", "fail-original-upload", "deny-delete"}
        marker = ROOT / value["name"]
        if value["value"]: marker.touch()
        else: marker.unlink(missing_ok=True)
        return None
    if action == "opened":
        path = ROOT / "opened.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []
    if action == "network":
        path = ROOT / "network"
        return path.read_text().splitlines() if path.exists() else []
    if action == "mount":
        fixture.request(ROOT, {"Mount": {"account_id": identity}})
        return fixture.wait_account(ROOT, identity, lambda a: a["mount"] == "Mounted")
    if action == "readonly-write":
        path = ROOT / f"{identity}-drive/read-only.bin"
        before = path.read_bytes()
        try:
            with path.open("wb") as destination: destination.write(b"must be refused")
        except OSError as error:
            assert path.read_bytes() == before
            return {"errno": error.errno}
        raise AssertionError("Read-only file accepted a write")
    if action == "read-file":
        path = ROOT / f"{identity}-drive" / value["path"]
        try: return {"bytes": list(path.read_bytes())}
        except OSError as error: return {"errno": error.errno}
    if action == "edit-pinned-offline":
        entry_id = "a-file"
        account = fixture.wait_account(ROOT, identity, lambda a: a["work_offline"] and not a["checking"])
        assert any(pin["entry_id"] == entry_id and isinstance(pin["state"], dict) and "Available" in pin["state"] for pin in account["pins"])
        destination = ROOT / f"{identity}-drive/ordinary.bin"
        contents = b"pinned offline edit awaiting upload\x00\xff"
        with destination.open("wb") as saved:
            saved.write(contents)
            saved.flush()
            os.fsync(saved.fileno())
        account = fixture.wait_account(ROOT, identity, lambda a: any(upload["entry_id"] == entry_id and upload["state"] != "Uploaded" for upload in a["uploads"]))
        assert any(pin["entry_id"] == entry_id and isinstance(pin["state"], dict) and "Available" in pin["state"] for pin in account["pins"])
        assert destination.read_bytes() == contents
        return account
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
    if action == "prepare-connection":
        (ROOT / "next-identity").write_text(identity)
        records = {"root": remote_record("root", "My Drive", folder=True), "file": remote_record("file", "file.bin")}
        (ROOT / f"remote-{identity}.json").write_text(json.dumps(records))
        return None
    if action == "credential-hold":
        marker = ROOT / "hold-credential-save"
        if value["value"]:
            (ROOT / "credential-save-entered").unlink(missing_ok=True)
            marker.touch()
        else: marker.unlink(missing_ok=True)
        return None
    if action == "credential-entered":
        return fixture.until("credential publication entered", lambda: (ROOT / "credential-save-entered").exists())
    if action == "helper-response-hold":
        marker = ROOT / "hold-connect-response"
        if value["value"]:
            (ROOT / "connect-response-held").unlink(missing_ok=True)
            (ROOT / "drop-connect-response").unlink(missing_ok=True)
            marker.touch()
            (ROOT / "cancel-request-forwarded").unlink(missing_ok=True)
            (ROOT / "cancel-response-observed").unlink(missing_ok=True)
        else:
            marker.unlink(missing_ok=True)
        return None
    if action == "helper-response-entered":
        return fixture.until("accepted Connect response held outside helper", lambda: (ROOT / "connect-response-held").exists())
    if action == "helper-drop":
        assert (ROOT / "connect-response-held").exists(), "Connect was not accepted before helper loss"
        (ROOT / "drop-connect-response").touch()
        return None
    if action == "cancel-request-entered":
        fixture.until("exact setup cancellation forwarded to real engine", lambda: (ROOT / "cancel-request-forwarded").exists())
        # Give an incorrectly immediate acknowledgement time to cross the real
        # helper pipe while the controlled keyring remains deterministically held.
        fixture.time.sleep(0.2)
        assert not (ROOT / "cancel-response-observed").exists(), "Engine acknowledged setup cancellation before credential publication settled"
        return None
    if action == "external-connect":
        reserved = fixture.request(ROOT, {"ReserveAuthorization": {"reconnect": None}})
        operation = reserved["authorization_reservation"]["id"]
        snapshot = fixture.request(ROOT, {"ConnectAuthorization": {"operation_id": operation, "reconnect": None}})
        assert snapshot["authorization_operation"], "Public IPC Connect did not start sign-in"
        return snapshot["authorization_operation"]
    if action == "external-cancel":
        operation = fixture.request(ROOT)["authorization_operation"]
        return fixture.request(ROOT, {"CancelAuthorizationAttempt": {"operation_id": operation["id"], "reconnect": None}})
    if action == "setup-paths":
        populated = ROOT / "populated"
        populated.mkdir(exist_ok=True)
        (populated / "keep.txt").write_bytes(b"never adopt or delete")
        (ROOT / "ordinary-file").write_bytes(b"not a directory")
        (ROOT / "link-mount").symlink_to(populated, target_is_directory=True)
        (ROOT / "alice-alias").symlink_to(ROOT / "alice-drive", target_is_directory=True)
        return {"populated": str(populated), "symlink": str(ROOT / "link-mount"),
                "traversal": str(ROOT / "child/../unsafe"), "file": str(ROOT / "ordinary-file"), "alias": str(ROOT / "alice-alias/nested"),
                "overlap": str(ROOT / "alice-drive/nested"), "valid": str(ROOT / "bob 流-é-drive")}
    if action == "setup-evidence":
        assert (ROOT / "populated/keep.txt").read_bytes() == b"never adopt or delete"
        assert (ROOT / "ordinary-file").read_bytes() == b"not a directory"
        assert not (ROOT / "alice-drive/nested").exists(), "refused overlap created a directory in Alice's streamed drive"
        return {"network": (ROOT / "network").read_text() if (ROOT / "network").exists() else "",
                "authorizations": (ROOT / "authorizations").read_text().splitlines() if (ROOT / "authorizations").exists() else [],
                "credentials": sorted(path.name for path in ROOT.glob("credential-*") if path.is_file())}
    if action == "setup-mounted":
        account = fixture.wait_account(ROOT, identity, lambda a: a["mount"] == "Mounted" and not a["checking"] and a["last_successful_check"] is not None)
        mount = pathlib.Path(account["mount_path"])
        assert (mount / "file.bin").exists(), "discovered file not exposed through real FUSE"
        return account
    if action == "setup-read":
        account = next(a for a in fixture.request(ROOT)["accounts"] if a["identity"]["id"] == identity)
        assert (pathlib.Path(account["mount_path"]) / "file.bin").read_bytes() == b"baseline"
        return None
    if action == "connect":
        (ROOT / "next-identity").write_text(identity)
        (ROOT / f"display-name-{identity}").write_text("同じ名前 — Shared account name " + "long identity " * 8)
        records = {"root": remote_record("root", "My Drive", folder=True), "file": remote_record("file", "file.bin"),
                   "demand": remote_record("demand", "demand.bin", contents=b"paused on-demand bytes\x00\xff")}
        if value.get("namespace"): records["intent"] = remote_record("intent", "intent.bin", b"namespace retained bytes")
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
    if action == "pending-pin-exceptions":
        fixture.request(ROOT, {"SetPaused": {"account_id": identity, "paused": True}})
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        for folder, title, prefix in [("pending-exceptions", "Pending exceptional folder", "pending-native"),
                ("pending-exceptions-b", "Second exceptional folder", "pending-native-b")]:
            records[folder] = remote_record(folder, title, folder=True)
            records[folder]["file"]["entry"]["parents"] = ["root"]
            for index in range(45):
                key = f"{prefix}-{index:02}"
                records[key] = remote_record(key, f"Pending browser document {index:02}")
                records[key]["file"]["entry"].update(parents=[folder], mime_type="application/vnd.google-apps.document")
        path.write_text(json.dumps(records))
        fixture.request(ROOT, {"Browse": {"account_id": identity, "folder_id": "root", "more": False}})
        fixture.wait_account(ROOT, identity, lambda account: any(
            listing["folder_id"] == "root" and listing["state"] == "Complete"
            and any(entry["id"] == "pending-exceptions-b" for entry in listing["entries"])
            for listing in account["listings"]))
        folders = ("pending-exceptions", "pending-exceptions-b")
        for folder in folders:
            fixture.request(ROOT, {"Browse": {"account_id": identity, "folder_id": folder, "more": False}})
            fixture.wait_account(ROOT, identity, lambda account: any(
                listing["folder_id"] == folder and listing["state"] == "Complete"
                for listing in account["listings"]))
            fixture.request(ROOT, {"PinFile": {"account_id": identity, "entry_id": folder, "pinned": True}})
        return fixture.wait_account(ROOT, identity, lambda account: all(any(
            pin["entry_id"] == folder and (pin.get("progress") or {}).get("discovery_complete")
            and len((pin.get("progress") or {}).get("exceptions", [])) == 45
            for pin in account["pins"]) for folder in folders))
    if action == "pending-name-repaired":
        # External provider metadata change, discovered through public IPC.
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        record = records[value["entry"]]
        version = int(record["file"]["entry"]["version"]) + 1
        record["file"]["entry"].update(name="repaired-" + value["entry"], version=str(version))
        record["file"]["revision"] = f"etag-{version}"
        path.write_text(json.dumps(records))
        fixture.request(ROOT, {"SetOffline": {"account_id": identity, "offline": False}})
        fixture.request(ROOT, {"Browse": {"account_id": identity, "folder_id": "root", "more": False}})
        return fixture.wait_account(ROOT, identity, lambda account: any(
            entry["id"] == value["entry"] and entry["name"] == "repaired-" + value["entry"]
            for listing in account["listings"] if listing["state"] == "Complete" for entry in listing["entries"]))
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
    if action == "activate-files":
        fixture.request(ROOT, {"SetPaused": {"account_id": identity, "paused": True}})
        fixture.request(ROOT, {"Activate": {"account_id": identity, "mount_path": str(ROOT / f"{identity}-drive"),
                        "cache_bytes": 1024 ** 3, "accept_deletion": True}})
        return fixture.wait_account(ROOT, identity, lambda a: a["mount"] == "Mounted" and not a["checking"])
    if action == "activate":
        fixture.request(ROOT, {"Activate": {"account_id": identity, "mount_path": str(ROOT / f"{identity}-drive"),
                        "cache_bytes": 1024 ** 3, "accept_deletion": True}})
        def mounted():
            account = fixture.account(ROOT, identity)
            if isinstance(account["mount"], dict) and "Failed" in account["mount"]:
                raise AssertionError("Required real FUSE mount failed; mounted acceptance is BLOCKED, not passed: " + account["mount"]["Failed"])
            return account if account["mount"] == "Mounted" and not account["checking"] and account["last_successful_check"] is not None else None
        return fixture.until("real mounted account " + identity, mounted)
    if action == "activate-refused":
        fixture.request(ROOT, {"Activate": {"account_id": identity, "mount_path": str(ROOT / f"{identity}-drive"),
                        "cache_bytes": 1024 ** 3, "accept_deletion": True}})
        return fixture.wait_account(ROOT, identity, lambda a: isinstance(a["mount"], dict) and "Failed" in a["mount"] and not a["checking"] and a["last_successful_check"] is not None)
    if action == "unmount":
        fixture.request(ROOT, {"Unmount": {"account_id": identity}})
        return fixture.wait_account(ROOT, identity, lambda a: a["mount"] == "Unmounted")
    if action == "cache-seed":
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        for entry, contents in {"eligible": b"eligible clean copy", "pinned": b"pinned offline contents", "inuse": b"open local copy", "pending": b"pending baseline", "space": b"uncached low-space contents"}.items():
            records[entry] = remote_record(entry, entry + ".bin", contents)
        path.write_text(json.dumps(records))
        return records
    if action == "cache-hydrate":
        for entry, expected in {"file": b"baseline", "eligible": b"eligible clean copy", "pinned": b"pinned offline contents", "inuse": b"open local copy", "pending": b"pending baseline"}.items():
            assert (ROOT / f"{identity}-drive" / (entry + ".bin")).read_bytes() == expected
        fixture.request(ROOT, {"PinFile": {"account_id": identity, "entry_id": "pinned", "pinned": True}})
        return fixture.wait_account(ROOT, identity, lambda a: a["cache_usage"]["reclaimable_bytes"] > 0 and a["cache_usage"]["protected_bytes"] >= len(b"pinned offline contents"))
    if action == "cache-in-use":
        if value["value"]:
            held_cache_file = (ROOT / f"{identity}-drive/inuse.bin").open("rb")
            assert held_cache_file.read() == b"open local copy"
        else:
            held_cache_file.close(); held_cache_file = None
        return fixture.wait_account(ROOT, identity, lambda a: a["cache_usage"]["evictable_bytes"] - a["cache_usage"]["reclaimable_bytes"] == (15 if value["value"] else 0))
    if action == "cache-save-pending":
        destination = ROOT / f"{identity}-drive/pending.bin"
        with destination.open("wb") as saved:
            saved.write(b"durable independent pending contents"); saved.flush(); os.fsync(saved.fileno())
        return fixture.wait_account(ROOT, identity, lambda a: any(u["entry_id"] == "pending" for u in a["uploads"]))
    if action == "cache-evidence":
        fixture.wait_account(ROOT, identity, lambda a: a["mount"] == "Mounted")
        mount = ROOT / f"{identity}-drive"
        assert (mount / "pinned.bin").read_bytes() == b"pinned offline contents"
        assert (mount / "pending.bin").read_bytes() == b"durable independent pending contents"
        assert (mount / "file.bin").read_bytes() == b"durable workspace local save\x00\xff"
        for entry in value.get("unavailable", []):
            try: (mount / (entry + ".bin")).read_bytes()
            except OSError: pass
            else: raise AssertionError("Evicted copy remained readable offline: " + entry)
        return json.loads((ROOT / f"remote-{identity}.json").read_text())
    if action == "low-space":
        marker = ROOT / "low-space"
        if value["value"]: marker.touch()
        else: marker.unlink(missing_ok=True)
        return None
    if action == "cache-space-read":
        try: result = (ROOT / f"{identity}-drive/space.bin").read_bytes()
        except OSError:
            assert value["fails"], "Download still failed after restoring disk space"
            return fixture.wait_account(ROOT, identity, lambda a: any("Failed" in d["state"] for d in a["downloads"]))
        assert not value["fails"], "Low-space download unexpectedly succeeded"
        assert result == b"uncached low-space contents"
        return None
    if action in ("offline", "paused"):
        field, operation = ("offline", "SetOffline") if action == "offline" else ("paused", "SetPaused")
        snapshot = fixture.request(ROOT, {operation: {"account_id": identity, field: value["value"]}})
        if action == "offline" and value["value"]:
            fixture.wait_account(ROOT, identity, lambda a: a["work_offline"] and not a["checking"])
        return snapshot
    if action == "sync":
        return fixture.request(ROOT, {"SyncNow": {"account_id": identity}})
    if action == "pin-retained":
        return fixture.request(ROOT, {"PinFile": {"account_id": identity, "entry_id": value["entry"], "pinned": True}})
    if action == "restart-retained":
        account = fixture.account(ROOT, identity)
        assert account["work_offline"] and not account["checking"], "Retained restart requires settled offline intent"
        # Quit drains admitted operations and persists retained state. Do not
        # terminate the process or edit the database to manufacture retention.
        fixture.request(ROOT, "Quit")
        assert daemon.wait(timeout=8) == 0
        start()
        return fixture.request(ROOT)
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
        if value.get("namespace"):
            assert (ROOT / f"{identity}-drive/intent.bin").read_bytes() == b"namespace retained bytes"
        return fixture.wait_account(ROOT, identity, lambda a: a["cache_usage"]["reclaimable_bytes"] > 0)
    if action == "save":
        destination = ROOT / f"{identity}-drive/file.bin"
        with destination.open("wb") as saved:
            saved.write(value.get("contents", "durable workspace local save\u0000\u00ff").encode("latin1"))
            saved.flush()
            os.fsync(saved.fileno())
        fixture.wait_account(ROOT, identity, lambda a: bool(a["uploads"]))
        assert destination.read_bytes() == value.get("contents", "durable workspace local save\u0000\u00ff").encode("latin1")
        return None
    if action == "new-work":
        with (ROOT / f"{identity}-drive/new-retained.bin").open("wb") as saved:
            saved.write(b"new retained edit after review\x00\xfe")
            saved.flush()
            os.fsync(saved.fileno())
        return fixture.wait_account(ROOT, identity, lambda a: len(a["uploads"]) > 1)
    if action == "namespace":
        (ROOT / f"{identity}-drive/intent.bin").rename(ROOT / f"{identity}-drive/renamed-intent.bin")
        return fixture.wait_account(ROOT, identity, lambda a: bool(a["namespace_changes"]))
    if action == "busy":
        if value["value"]: busy_handles[identity] = (ROOT / f"{identity}-drive/file.bin").open("rb")
        else: busy_handles.pop(identity).close()
        return None
    if action == "disk":
        for marker in ("low-space", "disk-space-unavailable"):
            (ROOT / marker).unlink(missing_ok=True)
        if value["value"]: (ROOT / value["value"]).touch()
        return None
    if action == "credentials":
        return {id: (ROOT / f"credential-{id}").read_text() if (ROOT / f"credential-{id}").exists() else None for id in value["ids"]}
    if action == "credential-health":
        marker = ROOT / f"credential-health-{identity}"
        if value["value"]: marker.write_text(value["value"])
        else: marker.unlink(missing_ok=True)
        return None
    if action == "credential-failure":
        marker = ROOT / "fail-credential-removal"
        if value["value"]: marker.touch()
        else: marker.unlink(missing_ok=True)
        return None
    if action == "typed-seed":
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text())
        for key in ("preserve", "erase", "remote-delete", "move-outside", "namespace", "stale-local", "shortcut", "shortcut-delete", "shortcut-restore", "folder", "target-a", "target-b"):
            record = remote_record(key, key + ("" if key == "folder" else ".bin"), (key + " retained contents").encode(), folder=key == "folder")
            if key.startswith("shortcut"):
                record["file"]["entry"].update(mime_type="application/vnd.google-apps.shortcut", shortcut={"targetId": "target-a", "targetMimeType": "application/octet-stream", "targetResourceKey": None})
            record["file"]["entry"]["modified_time"] = "2026-12-01T10:42:00Z"
            records[key] = record
            if key == "folder": record["file"]["entry"]["parents"] = ["root"]
        path.write_text(json.dumps(records))
        return None
    if action == "typed-folder-review-refused":
        account = fixture.account(ROOT, identity)
        change = next(c for c in account["namespace_changes"] if c["entry_id"] == "folder")
        try:
            fixture.request(ROOT, {"ResolveNamespace": {"account_id": identity, "entry_id": "folder", "local": change["original"], "remote": change["observed"] or change["baseline"], "keep_local": True}})
        except AssertionError as error: assert "Deletion-versus-edit" in str(error), error
        else: raise AssertionError("Folder deletion accepted a namespace conflict choice")
        assert "folder" in json.loads((ROOT / f"remote-{identity}.json").read_text())
        return None
    if action == "typed-stale-local-review":
        # Deliberately mismatched caller payload: this checks engine rejection,
        # not a concurrent local mutation (FUSE correctly rejects that with EBUSY).
        account = fixture.account(ROOT, identity)
        key = value["entry"]
        change = next(c for c in account["namespace_changes"] if c["entry_id"] == key)
        stale = dict(change["desired"]); stale["name"] = "previously-reviewed-local-name.bin"
        try:
            fixture.request(ROOT, {"ResolveNamespace": {"account_id": identity, "entry_id": key, "local": stale, "remote": change["observed"], "keep_local": True}})
        except AssertionError as error: assert "local namespace changed since review" in str(error), error
        else: raise AssertionError("Stale local namespace review was accepted")
        after = fixture.account(ROOT, identity)
        assert next(c for c in after["namespace_changes"] if c["entry_id"] == key) == change
        return None
    if action == "typed-real-local-change":
        key, review = value["entry"], value["review"]
        account = fixture.account(ROOT, identity)
        assert account["paused"] and not account["work_offline"], "Background must be paused, with explicit controls online"
        change = next(c for c in account["namespace_changes"] if c["entry_id"] == key)
        assert review == {"local": change["desired"], "remote": change["observed"]}, "Use the actual saved review, not a fabricated payload"
        provider = json.loads((ROOT / f"remote-{identity}.json").read_text())
        # A second public client explicitly accepts Drive placement. This clears
        # the conflict hold without changing the provider, so a real new local
        # edit can be acknowledged without bypassing the EBUSY guard.
        fixture.request(ROOT, {"ResolveNamespace": {"account_id": identity, "entry_id": key, **review, "keep_local": False}})
        assert json.loads((ROOT / f"remote-{identity}.json").read_text()) == provider
        fixture.request(ROOT, {"SetOffline": {"account_id": identity, "offline": True}})
        fixture.wait_account(ROOT, identity, lambda a: a["work_offline"] and not a["checking"])
        source = ROOT / f"{identity}-drive" / review["remote"]["entry"]["name"]
        contents = source.read_bytes()
        destination = source.with_name("acknowledged-new-local-流-é.bin")
        source.rename(destination)
        fixture.wait_account(ROOT, identity, lambda a: any(c["entry_id"] == key and c["desired"] and c["desired"]["name"] == destination.name for c in a["namespace_changes"]))
        assert not source.exists() and destination.read_bytes() == contents
        fixture.request(ROOT, {"SetOffline": {"account_id": identity, "offline": False}})
        before = fixture.account(ROOT, identity)
        try:
            fixture.request(ROOT, {"ResolveNamespace": {"account_id": identity, "entry_id": key, **review, "keep_local": True}})
        except AssertionError as error:
            assert "local namespace changed since review" in str(error), error
            rejection = str(error)
        else: raise AssertionError("Genuinely stale local namespace review was accepted")
        after = fixture.account(ROOT, identity)
        assert after["namespace_changes"] == before["namespace_changes"], "Stale review changed acknowledged local intent"
        assert after["conflicts"] == before["conflicts"] and after["uploads"] == before["uploads"], "Stale review changed retained work"
        assert json.loads((ROOT / f"remote-{identity}.json").read_text()) == provider, "Stale review changed provider state"
        assert not source.exists() and destination.read_bytes() == contents, "Stale review changed mounted placement or bytes"
        return {"namespace_changes": after["namespace_changes"], "name": destination.name, "bytes": list(contents), "provider": provider, "rejection": rejection}
    if action == "typed-public-review":
        key = value["entry"]
        return fixture.request(ROOT, {"ReviewDeletionConflict": {"account_id": identity, "entry_id": key}})
    if action == "typed-local-guard":
        account = fixture.account(ROOT, identity)
        key = value["entry"]
        change = next(c for c in account["namespace_changes"] if c["entry_id"] == key)
        source = ROOT / f"{identity}-drive" / change["desired"]["name"]
        try: source.rename(source.with_name("forbidden-after-review.bin"))
        except OSError as error: assert error.errno == 16, error
        else: raise AssertionError("Pending conflict allowed a post-review namespace edit")
        after = fixture.account(ROOT, identity)
        assert next(c for c in after["namespace_changes"] if c["entry_id"] == key) == change
        return None
    if action == "typed-local":
        fixture.request(ROOT, {"SetOffline": {"account_id": identity, "offline": True}})
        key = value["entry"]
        source = ROOT / f"{identity}-drive" / (key + ("" if key == "folder" else ".bin"))
        if value["operation"] == "delete":
            if key == "folder": source.rmdir()
            else: source.unlink()
        elif value["operation"] == "edit":
            with source.open("wb") as handle:
                handle.write(value["contents"].encode())
                handle.flush()
                os.fsync(handle.fileno())
            return fixture.wait_account(ROOT, identity, lambda a: any(u["entry_id"] == key and u["generation"] > u["committed_generation"] for u in a["uploads"]))
        else: source.rename(source.with_name("local-" + source.name))
        return fixture.wait_account(ROOT, identity, lambda a: any(c["entry_id"] == key for c in a["namespace_changes"]))
    if action == "typed-remote":
        key = value["entry"]
        path = ROOT / f"remote-{identity}.json"
        records = json.loads(path.read_text()); record = records[key]
        entry = record["file"]["entry"]
        version = int(entry["version"]) + 1
        entry.update(version=str(version)); record["file"]["revision"] = f"etag-{version}"
        if key.startswith("shortcut"):
            entry["shortcut"]["targetId"] = "target-b"
            record["file"]["revision"] = f'"etag-{version}"'
            entry["name"] = f"drive-{version}-{key}.bin"
        elif value.get("namespace"): entry["name"] = value.get("name", f"drive-{version}-{key}.bin")
        elif not value.get("deleted") and not value.get("outside") and key != "folder":
            record["bytes"] = list(("Drive edited " + key).encode())
            entry.update(content_revision=f"content-{version}", size=str(len(record["bytes"])))
        if value.get("deleted"): record["trashed"] = True
        if value.get("outside"): entry["parents"] = []
        partial = path.with_suffix(".partial"); partial.write_text(json.dumps(records)); partial.replace(path)
        if value.get("sync", True):
            fixture.request(ROOT, {"SetOffline": {"account_id": identity, "offline": False}})
            fixture.request(ROOT, {"SyncNow": {"account_id": identity}})
            return fixture.wait_account(ROOT, identity, lambda a: not a["checking"] and any(c["entry_id"] == key for c in a["conflicts"]))
        return None
    if action == "typed-bytes":
        path = ROOT / f"{identity}-drive" / value["name"]
        if value.get("missing"):
            assert not path.exists(), "Deleted identity remains mounted"
            return None
        return list(path.read_bytes())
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
        # Snapshot is the public observer; all fixture changes below are external
        # provider, filesystem, credential and opener inputs/observations only.
        return fixture.request(ROOT)
    if action == "stop":
        fixture.request(ROOT, "Quit")
        assert daemon.wait(timeout=8) == 0
        return None
    if action == "wait-stopped":
        assert daemon.wait(timeout=8) == 0
        return None
    if action == "a11y":
        def selected_names():
            names, details = [], []
            nodes = [fixture.Atspi.get_desktop(0)]
            while nodes:
                node = nodes.pop()
                if node is None:
                    continue
                node.clear_cache()
                name = node.get_name()
                if name:
                    names.append(name)
                details.append({"name": name, "role": node.get_role_name(), "radio": node.get_role() == fixture.Atspi.Role.RADIO_BUTTON, "checked": node.get_state_set().contains(fixture.Atspi.StateType.CHECKED)})
                nodes.extend(node.get_child_at_index(index) for index in range(node.get_child_count()))
            (ROOT / "native-accessibility.json").write_text(json.dumps(names, indent=2))
            if not any(identity + "@example.test" in name for name in names): return None
            if not all(name in names for name in value.get("required", [])): return None
            if not all(any(fragment in name for name in names) for fragment in value.get("contains", [])): return None
            for label, checked in value.get("radios", {}).items():
                if not any(node["name"] == label and node["radio"] and node["checked"] == checked for node in details): return None
            return {"names": names, "nodes": details} if value.get("details") else names
        return fixture.until("native selected account accessibility", selected_names)
    if action == "native-workspace-action":
        def locate():
            matches = [node for node in fixture.walk(fixture.Atspi.get_desktop(0))
                       if node.get_name() == value['label'] and node.get_role() == fixture.Atspi.Role.PUSH_BUTTON
                       and node.get_state_set().contains(fixture.Atspi.StateType.SHOWING)
                       and node.get_action_iface() and node.get_action_iface().get_n_actions()]
            assert len(matches) <= 1, 'Ambiguous frontend native action: ' + value['label']
            return matches[0] if matches else None
        node = fixture.until('native frontend action ' + value['label'], locate)
        assert node.get_action_iface().do_action(0), 'Native frontend action refused'
        return None
    if action == "native-back":
        node = fixture.until("native All accounts action", lambda: next((n for n in fixture.walk(fixture.Atspi.get_desktop(0))
                    if n.get_name() == "All accounts" and n.get_action_iface()), None))
        assert node.get_action_iface().do_action(0)
        return None
    if action == "authorization-input":
        (ROOT / "next-identity").write_text(value["identity"])
        return None
    if action == "authorization-start":
        (ROOT / "next-identity").write_text(value.get("identity", "cancel"))
        return fixture.request(ROOT, {"Connect": {"reconnect": identity}})
    if action == "authorization-replace":
        operation = value["operation"]
        fixture.request(ROOT, {"CancelAuthorization": {"operation_id": operation["id"], "reconnect": operation["reconnect"]}})
        fixture.until("previous authorization settled", lambda: not fixture.request(ROOT)["authorizing"])
        (ROOT / "next-identity").write_text("cancel")
        return fixture.request(ROOT, {"Connect": {"reconnect": identity}})
    if action == "activity-marker":
        name = value["name"]
        assert name in ("fail-opener", "hold-opener", "fail-unmount", "fail-list-alice")
        marker = ROOT / name
        if value["value"]: marker.touch()
        else: marker.unlink(missing_ok=True)
        return None
    if action == "mount-obstruction":
        path = ROOT / f"{identity}-drive" / "unrelated-local-file"
        assert fixture.account(ROOT, identity)["mount"] != "Mounted"
        if value["value"]: path.write_bytes(b"never adopt this local file")
        else:
            assert path.read_bytes() == b"never adopt this local file"
            path.unlink()
        return None
    if action == "busy-handle":
        if not value["value"]:
            os.close(handles.pop(identity))
        else:
            path = ROOT / f"{identity}-drive"
            handles[identity] = os.open(path if value["directory"] else path / "file.bin", os.O_RDONLY | (os.O_DIRECTORY if value["directory"] else 0))
        return None
    if action == "read-mounted":
        return list((ROOT / f"{identity}-drive" / "file.bin").read_bytes())
    if action == "read-uncached":
        try: return list((ROOT / f"{identity}-drive" / "demand.bin").read_bytes())
        except OSError as error: return {"errno": error.errno}
    if action == "activity-evidence":
        def lines(name):
            path = ROOT / name
            return path.read_text().splitlines() if path.exists() else []
        return {"network": lines("network"), "authorizations": lines("authorizations"),
                "credential_saves": lines("credential-saves"), "opened_paths": lines("opened-paths"),
                "unmount_arguments": lines("unmount-arguments"),
                "remote": json.loads((ROOT / f"remote-{identity}.json").read_text())}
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
    if daemon and daemon.poll() is None:
        daemon.send_signal(signal.SIGCONT)
    for handle in busy_handles.values(): handle.close()
    if held_cache_file: held_cache_file.close()
    preference_directory = ROOT / "config/syncjetty"
    if preference_directory.is_dir(): preference_directory.chmod(0o700)
    for handle in handles.values(): os.close(handle)
    for pattern in ("hold-list-*", "hold-opener", "fail-unmount", "pins-hold-download"):
        for marker in ROOT.glob(pattern): marker.unlink()
    (ROOT / "hold-credential-save").unlink(missing_ok=True)
    (ROOT / "hold-connect-response").unlink(missing_ok=True)
    for native in windows:
        if native.root.get_state_set().contains(fixture.Atspi.StateType.SHOWING):
            native.close()
    if daemon and daemon.poll() is None:
        fixture.request(ROOT, "Quit")
        assert daemon.wait(timeout=8) == 0, "Safe fixture cleanup refused; data retained"
    for process in lifecycle_processes:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=5)
    fixture.stop_fixture_trays(env)
    log.close()
