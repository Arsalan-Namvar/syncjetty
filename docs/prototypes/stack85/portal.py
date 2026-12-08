"""Disposable standard Settings portal observer / controlled external portal fixture."""
import json
import sys
import gi
gi.require_version('Gio', '2.0')
from gi.repository import Gio, GLib
NAME = 'org.freedesktop.portal.Desktop'
PATH = '/org/freedesktop/portal/desktop'
IFACE = 'org.freedesktop.portal.Settings'
NS = 'org.freedesktop.appearance'
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
loop = GLib.MainLoop()
if sys.argv[1] == 'observe':
    def publish(*_):
        try:
            reply = bus.call_sync(NAME, PATH, IFACE, 'ReadAll', GLib.Variant('(as)', ([NS],)), None, Gio.DBusCallFlags.NONE, 1000, None)
            print(json.dumps(reply.unpack()[0].get(NS, {})), flush=True)
        except GLib.Error:
            print('{}', flush=True)
    bus.signal_subscribe(None, IFACE, 'SettingChanged', PATH, None, Gio.DBusSignalFlags.NONE, publish)
    Gio.bus_watch_name_on_connection(bus, NAME, Gio.BusNameWatcherFlags.NONE, publish, publish)
    publish()
else:
    info = Gio.DBusNodeInfo.new_for_xml('''<node><interface name="org.freedesktop.portal.Settings">
    <method name="ReadAll"><arg type="as" direction="in"/><arg type="a{sa{sv}}" direction="out"/></method>
    <signal name="SettingChanged"><arg type="s"/><arg type="s"/><arg type="v"/></signal>
    </interface></node>''')
    state = {}
    def values():
        return {key: GLib.Variant('u' if key == 'color-scheme' else '(ddd)', value if key == 'color-scheme' else tuple(value)) for key, value in state.items()}
    def method(connection, sender, object_path, interface, name, parameters, invocation):
        invocation.return_value(GLib.Variant('(a{sa{sv}})', ({NS: values()},)))
    bus.register_object(PATH, info.interfaces[0], method, None, None)
    Gio.bus_own_name_on_connection(bus, NAME, Gio.BusNameOwnerFlags.NONE, None, None)
    def update(source, condition):
        global state
        line = sys.stdin.readline()
        if not line:
            loop.quit(); return False
        state = json.loads(line)
        for key in ('color-scheme', 'accent-color'):
            value = values().get(key, GLib.Variant('u', 0) if key == 'color-scheme' else GLib.Variant('(ddd)', (-1., -1., -1.)))
            bus.emit_signal(None, PATH, IFACE, 'SettingChanged', GLib.Variant('(ssv)', (NS, key, value)))
        return True
    GLib.io_add_watch(sys.stdin, GLib.IO_IN | GLib.IO_HUP, update)
loop.run()
