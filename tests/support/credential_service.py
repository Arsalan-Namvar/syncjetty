"""Owned Secret Service metadata/prompts; never connects to the desktop session."""
import os
import sys
from pathlib import Path
import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

root = Path(sys.argv[1])
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", GLib.Variant("(su)", ("org.freedesktop.secrets", 4)), None, Gio.DBusCallFlags.NONE, 2000, None)
info = Gio.DBusNodeInfo.new_for_xml('''<node><interface name="org.freedesktop.Secret.Service">
<method name="SearchItems"><arg type="a{ss}" direction="in"/><arg type="ao" direction="out"/><arg type="ao" direction="out"/></method>
<method name="ReadAlias"><arg type="s" direction="in"/><arg type="o" direction="out"/></method>
<method name="CreateCollection"><arg type="a{sv}" direction="in"/><arg type="s" direction="in"/><arg type="o" direction="out"/><arg type="o" direction="out"/></method>
</interface></node>''')
properties = Gio.DBusNodeInfo.new_for_xml('''<node><interface name="org.freedesktop.DBus.Properties">
<method name="Get"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
</interface></node>''')

prompt_info = Gio.DBusNodeInfo.new_for_xml('''<node><interface name="org.freedesktop.Secret.Prompt">
<method name="Prompt"><arg type="s" direction="in"/></method>
<signal name="Completed"><arg type="b"/><arg type="v"/></signal>
</interface></node>''')
prompts = {}
created_mode = None

def call(connection, sender, path, interface, method, parameters, invocation):
    global created_mode
    mode = (root / "mode").read_text()
    if method == "SearchItems":
        attrs = parameters.unpack()[0]
        if attrs != {"application": os.environ["SYNCJETTY_SECRET_APPLICATION"], "account": "fixture-account"}:
            invocation.return_dbus_error("org.freedesktop.DBus.Error.AccessDenied", "Wrong namespace: never inspect installed credentials")
            return
        errors = {"native-cancelled": "org.freedesktop.Secret.Error.Cancelled", "other": "org.example.Unknown", "native-locked": "org.freedesktop.Secret.Error.IsLocked"}
        if mode in errors:
            invocation.return_dbus_error(errors[mode], "untrusted secret-like diagnostic must not escape")
        else:
            item = "/org/freedesktop/secrets/item/fixture"
            missing = mode in ("locked", "missing", "collection-locked") or mode.startswith("prompt-")
            invocation.return_value(GLib.Variant("(aoao)", ([] if missing else [item], [item] if mode == "locked" else [])))
    elif method == "ReadAlias":
        absent = mode.startswith("prompt-") and created_mode != mode
        invocation.return_value(GLib.Variant("(o)", ("/" if absent else "/org/freedesktop/secrets/collection/fixture",)))
    elif method == "CreateCollection":
        props, alias = parameters.unpack()
        if alias != "default" or props != {"org.freedesktop.Secret.Collection.Label": "Default keyring"}:
            invocation.return_dbus_error("org.freedesktop.DBus.Error.AccessDenied", "Wrong collection")
            return
        prompt = "/org/freedesktop/secrets/prompt/fixture" + str(len(prompts))
        prompts[prompt] = sender
        bus.register_object(prompt, prompt_info.interfaces[0], call, None, None)
        invocation.return_value(GLib.Variant("(oo)", ("/", prompt)))
    elif method == "Prompt":
        if prompts.get(path) != sender:
            invocation.return_dbus_error("org.freedesktop.DBus.Error.AccessDenied", "Wrong prompt owner")
            return
        (root / "prompted").write_text(mode)
        # An unrelated dismissal must not contaminate this operation's outcome.
        bus.emit_signal(sender, "/org/freedesktop/secrets/prompt/unrelated", "org.freedesktop.Secret.Prompt", "Completed",
            GLib.Variant("(bv)", (True, GLib.Variant("o", "/"))))
        dismissed = mode == "prompt-dismissed"
        if not dismissed:
            created_mode = mode
        result = GLib.Variant("o", "/" if dismissed else "/org/freedesktop/secrets/collection/fixture")
        # Emit before replying: the client must already have subscribed.
        bus.emit_signal(sender, path, "org.freedesktop.Secret.Prompt", "Completed", GLib.Variant("(bv)", (dismissed, result)))
        invocation.return_value(None)
    elif method == "Get":
        invocation.return_value(GLib.Variant("(v)", (GLib.Variant("b", mode == "collection-locked"),)))

bus.register_object("/org/freedesktop/secrets", info.interfaces[0], call, None, None)
bus.register_object("/org/freedesktop/secrets/collection/fixture", properties.interfaces[0], call, None, None)
print("ready", flush=True)
GLib.MainLoop().run()
