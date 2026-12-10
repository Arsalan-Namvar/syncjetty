"""Private native StatusNotifier/dbusmenu host for backend acceptance.

This is a real protocol consumer, not an injected Syncjetty widget tree. It
registers a uniquely named host with the existing watcher (never replaces it),
renders the exported menu using GTK4, and routes user activation over D-Bus.
Only org.syncjetty.Tray is displayed; unrelated user items are never touched.
This proves controlled native-host rendering, not discovery or rendering by the
user's installed desktop panel.
"""
import os
import socket
import sys
import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk

Gtk.init()
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
name = f"org.kde.StatusNotifierHost.syncjettyAcceptance{os.getpid()}"
bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
              GLib.Variant("(su)", (name, 4)), None, Gio.DBusCallFlags.NONE, 3000, None)
bus.call_sync("org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher", "org.kde.StatusNotifierWatcher", "RegisterStatusNotifierHost",
              GLib.Variant("(s)", (name,)), None, Gio.DBusCallFlags.NONE, 3000, None)
window = Gtk.Window(title="Syncjetty acceptance tray host")
window.set_default_size(520, 160)
button = Gtk.MenuButton(label="Syncjetty tray")
status = Gtk.Label()
contents = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
contents.append(button)
contents.append(status)
window.set_child(contents)
actions = Gio.SimpleActionGroup()
window.insert_action_group("tray", actions)
loop = GLib.MainLoop()
window.connect("close-request", lambda *_: loop.quit())
revision = None
control = socket.socket(fileno=int(sys.argv[1]))
event_time = 0
key_events = Gtk.EventControllerKey()
key_events.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)


def native_key(controller, keyval, keycode, modifiers):
    global event_time
    event_time = controller.get_current_event_time()
    return False


key_events.connect("key-pressed", native_key)
window.add_controller(key_events)


def control_host(source, condition):
    command = control.recv(32)
    if not command:
        return False
    response = b"error: native GTK host command failed; see desktop.log"
    try:
        if command == b"reset":
            # Close via the owner, not just its child popover: MenuButton must
            # clear its active toggle before the next AT-SPI activation.
            button.popdown()
            refresh(force=True)
            popover = button.get_popover()
            if popover is not None:
                popover.set_property("visible-submenu", "main")
        elif command == b"present":
            window.present()
        elif command == b"focus-settings":
            pending = [button.get_popover()]
            while pending:
                widget = pending.pop()
                # GTK's internal ModelButton is not a Gtk.Actionable; its
                # rendered text identifies the exported settings item instead.
                if (widget.__gtype__.name == "GtkModelButton" and widget.get_mapped()
                        and widget.get_property("text") == "Open Syncjetty workspace"):
                    assert widget.grab_focus(), "Native settings menu item refused GTK focus"
                    print("Native settings menu item focused for compositor-delivered input", flush=True)
                    break
                child = widget.get_first_child()
                while child is not None:
                    pending.append(child)
                    child = child.get_next_sibling()
            else:
                raise AssertionError("Rendered settings menu item not found in native host")
        else:
            raise AssertionError(f"Unknown native host command: {command!r}")
        response = b"ok"
    finally:
        # Preserve/log the original exception, but do not leave the driver
        # waiting for a success acknowledgment after a failed GTK operation.
        control.sendall(response)
    return True


GLib.io_add_watch(control.fileno(), GLib.IO_IN | GLib.IO_HUP, control_host)


def call(method, signature, args):
    return bus.call_sync("org.syncjetty.Tray", "/MenuBar", "com.canonical.dbusmenu", method,
                         GLib.Variant(signature, args), None, Gio.DBusCallFlags.NONE, 3000, None)


def activate(item_id):
    # Request a real compositor-issued launch token from the native host's
    # display context. No token means no authorization claim or fake fallback.
    context = Gdk.Display.get_default().get_app_launch_context()
    context.set_timestamp(event_time)
    application = Gio.AppInfo.create_from_commandline(GLib.shell_quote(sys.argv[2]), "Syncjetty", Gio.AppInfoCreateFlags.NONE)
    token = context.get_startup_notify_id(application, [])
    print(f"Native menu activation {item_id}: compositor launch token available={bool(token)}", flush=True)
    if token:
        bus.call_sync("org.syncjetty.Tray", "/StatusNotifierItem", "org.kde.StatusNotifierItem",
                      "ProvideXdgActivationToken", GLib.Variant("(s)", (token,)), None,
                      Gio.DBusCallFlags.NONE, 3000, None)
    call("Event", "(isvu)", (item_id, "clicked", GLib.Variant("i", 0), event_time))


def menu(node):
    identity, properties, children = node
    model = Gio.Menu()
    for child in children:
        item_id, values, grandchildren = child
        label = values.get("label", "")
        if grandchildren:
            model.append_submenu(label, menu(child))
        else:
            action_name = f"item{item_id}"
            action = Gio.SimpleAction.new(action_name, None)
            action.set_enabled(values.get("enabled", True))
            action.connect("activate", lambda _, __, item_id=item_id: activate(item_id))
            actions.add_action(action)
            model.append(label, f"tray.{action_name}")
    return model


def refresh(force=False):
    global revision
    try:
        current, layout = call("GetLayout", "(iias)", (0, -1, [])).unpack()
        value = bus.call_sync("org.syncjetty.Tray", "/StatusNotifierItem", "org.freedesktop.DBus.Properties", "Get",
                              GLib.Variant("(ss)", ("org.kde.StatusNotifierItem", "Status")), None,
                              Gio.DBusCallFlags.NONE, 3000, None).unpack()[0]
        status.set_label(f"Tray status: {value}")
        popover = button.get_popover()
        # A newly allocated model destroys GTK's open submenu/navigation state.
        # Keep the exported menu snapshot stable during native interaction;
        # apply the latest revision when closed/before opening.
        # Enabled changes still reach existing actions immediately.
        pending = [layout]
        while pending:
            _, _, children = pending.pop()
            for child in children:
                item_id, values, grandchildren = child
                if grandchildren:
                    pending.append(child)
                else:
                    action = actions.lookup_action(f"item{item_id}")
                    if action is not None:
                        action.set_enabled(values.get("enabled", True))
        if force or (revision != current and (popover is None or not popover.get_visible())):
            for name in actions.list_actions():
                actions.remove_action(name)
            if force:
                # Reset is an explicit close/reopen boundary. Discard the old
                # popover and its pending submenu/close transition even if the
                # exporter revision stayed unchanged since the last action.
                button.set_popover(None)
            button.set_menu_model(menu(layout))
            revision = current
    except GLib.Error as error:
        print(f"Host cannot read Syncjetty item: {error}", file=sys.stderr, flush=True)
    return True


refresh()
GLib.timeout_add(200, refresh)
window.present()
print(f"Rendered native tray host on {os.environ.get('GDK_BACKEND')}", flush=True)
loop.run()
