"""Fantum's tray icon: a StatusNotifierItem over plain session D-Bus.

KDE Plasma hosts StatusNotifierItems natively, and the SNI protocol needs
no GTK — so this avoids the AppIndicator route, which would drag GTK 3
into the GTK 4 chat process (one PyGObject process loads one Gtk
version). Two objects are exported on this process's unique bus name and
registered with the StatusNotifierWatcher:

    /StatusNotifierItem   org.kde.StatusNotifierItem (properties via the
                          D-Bus Properties machinery, which updates
                          automatically when set_listening() emits)
    /MenuBar              com.canonical.dbusmenu

`Tray(title, icon_on, icon_off, *, on_toggle, on_open, on_quit)` shows a
tray icon with a checkable voice item; `set_listening(bool)` swaps the
icon and the check mark. All callbacks run in the GLib main loop.
"""

from __future__ import annotations

import os

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

SNI_INTERFACE = """
<node>
 <interface name="org.kde.StatusNotifierItem">
  <property name="Category" type="s" access="read"/>
  <property name="Id" type="s" access="read"/>
  <property name="Title" type="s" access="read"/>
  <property name="Status" type="s" access="read"/>
  <property name="IconName" type="s" access="read"/>
  <property name="IconPixmap" type="a(iiay)" access="read"/>
  <property name="OverlayIconName" type="s" access="read"/>
  <property name="OverlayIconPixmap" type="a(iiay)" access="read"/>
  <property name="AttentionIconName" type="s" access="read"/>
  <property name="AttentionIconPixmap" type="a(iiay)" access="read"/>
  <property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
  <property name="ItemIsMenu" type="b" access="read"/>
  <property name="Menu" type="o" access="read"/>
 </interface>
</node>
"""

MENU_INTERFACE = """
<node>
 <interface name="com.canonical.dbusmenu">
  <method name="GetLayout">
   <arg type="i" name="parentId" direction="in"/>
   <arg type="i" name="recursionDepth" direction="in"/>
   <arg type="as" name="propertyNames" direction="in"/>
   <arg type="u" name="revision" direction="out"/>
   <arg type="v" name="layout" direction="out"/>
  </method>
  <method name="GetGroupProperties">
   <arg type="ai" name="ids" direction="in"/>
   <arg type="as" name="propertyNames" direction="in"/>
   <arg type="(a(ia{sv}))" name="properties" direction="out"/>
  </method>
  <method name="GetProperty">
   <arg type="i" name="id" direction="in"/>
   <arg type="s" name="name" direction="in"/>
   <arg type="v" name="value" direction="out"/>
  </method>
  <method name="Event">
   <arg type="u" name="id" direction="in"/>
   <arg type="s" name="eventId" direction="in"/>
   <arg type="v" name="data" direction="in"/>
   <arg type="u" name="timestamp" direction="in"/>
  </method>
  <method name="EventGroup">
   <arg type="au" name="ids" direction="in"/>
   <arg type="as" name="eventIds" direction="in"/>
   <arg type="av" name="data" direction="in"/>
   <arg type="au" name="timestamps" direction="in"/>
  </method>
  <method name="AboutToShow">
   <arg type="i" name="id" direction="in"/>
   <arg type="b" name="needUpdate" direction="out"/>
  </method>
  <method name="AboutToShowGroup">
   <arg type="ai" name="ids" direction="in"/>
   <arg type="ai" name="needUpdate" direction="out"/>
  </method>
  <signal name="ItemsPropertiesUpdated">
   <arg type="(a(ia{sv})a(ias))" name="updatedProps"/>
   <arg type="(a(ias))" name="removedProps"/>
  </signal>
  <signal name="LayoutUpdated">
   <arg type="u" name="revision"/>
  </signal>
  <signal name="ItemActivationRequested">
   <arg type="u" name="id"/>
   <arg type="u" name="timestamp"/>
  </signal>
 </interface>
</node>
"""

SNI_NAME = "org.kde.StatusNotifierItem"
WATCHERS = ("org.kde.StatusNotifierWatcher", "org.freedesktop.StatusNotifierWatcher")

PROPERTY_TYPES = {
    "Category": "s", "Id": "s", "Title": "s", "Status": "s",
    "IconName": "s", "IconPixmap": "a(iiay)",
    "OverlayIconName": "s", "OverlayIconPixmap": "a(iiay)",
    "AttentionIconName": "s", "AttentionIconPixmap": "a(iiay)",
    "ToolTip": "(sa(iiay)ss)", "ItemIsMenu": "b", "Menu": "o",
}


_PROP_TYPES = {
    "label": "s", "enabled": "b", "visible": "b", "type": "s",
    "icon-name": "s", "toggle-type": "s", "toggle-state": "i",
    "children-display": "s",
}


def _props(props):
    return {k: GLib.Variant(_PROP_TYPES[k], v) for k, v in props.items()}


# The dbusmenu layout, exactly as live providers (Chromium, Surfshark) send
# it: (i id, a{sv} properties, a(v) children) with each child a variant of
# the same structure.
def _item(item_id, props):
    return GLib.Variant("(ia{sv}av)", (item_id, _props(props), []))


class Tray:
    def __init__(
        self,
        title: str,
        icon_on: str,
        icon_off: str,
        *,
        listening_label: str = "Voice listening",
        open_label: str = "Open Fantum",
        quit_label: str = "Quit Fantum",
        on_toggle=None,
        on_open=None,
        on_quit=None,
    ):
        self.title = title
        self.icon_on, self.icon_off = icon_on, icon_off
        self.listening_label = listening_label
        self.open_label, self.quit_label = open_label, quit_label
        self.callbacks = {"toggle": on_toggle, "open": on_open, "quit": on_quit}
        self.listening = True
        self.revision = 1

        bus = self.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        self.bus_name = bus.get_unique_name()

        sni_info = Gio.DBusNodeInfo.new_for_xml(SNI_INTERFACE).interfaces[0]
        menu_info = Gio.DBusNodeInfo.new_for_xml(MENU_INTERFACE).interfaces[0]
        bus.register_object("/StatusNotifierItem", sni_info, self._sni_call, self._get_property, None)
        bus.register_object("/MenuBar", menu_info, self._menu_call, None, None)

        # The watcher wants the item's bus name; unique names are accepted.
        for watcher in WATCHERS:
            try:
                bus.call_sync(
                    watcher,
                    "/StatusNotifierWatcher",
                    watcher,
                    "RegisterStatusNotifierItem",
                    GLib.Variant("(s)", (self.bus_name,)),
                    None,
                    Gio.DBusCallFlags.NONE,
                    2000,
                    None,
                )
            except GLib.Error:
                pass  # a watcher without this method is not the one we want

    # -- state ---------------------------------------------------------------

    def set_listening(self, on: bool):
        self.listening = bool(on)
        self.revision += 1
        self.bus.emit_signal(
            None,
            "/StatusNotifierItem",
            SNI_NAME,
            "PropertiesChanged",
            GLib.Variant(
                "(sa{sv}as)",
                (SNI_NAME, {"IconName": GLib.Variant("s", self._icon())}, []),
            ),
        )
        self.bus.emit_signal(
            None, "/MenuBar", "com.canonical.dbusmenu",
            "LayoutUpdated", GLib.Variant("(u)", (self.revision,)),
        )

    def _icon(self) -> str:
        return self.icon_on if self.listening else self.icon_off

    def _tooltip(self) -> str:
        return f"{self.title} — voice {'listening' if self.listening else 'paused'}"

    def _properties(self) -> dict:
        return {
            "Category": "ApplicationStatus",
            "Id": "fantum",
            "Title": self.title,
            "Status": "Active",
            "IconName": self._icon(),
            "IconPixmap": [],
            "OverlayIconName": "",
            "OverlayIconPixmap": [],
            "AttentionIconName": "",
            "AttentionIconPixmap": [],
            "ToolTip": ("", [], self.title, self._tooltip()),
            "ItemIsMenu": True,
            "Menu": "/MenuBar",
        }

    # -- D-Bus handlers ------------------------------------------------------

    def _sni_call(self, conn, sender, obj_path, iface, method, params, invocation):
        if method == "Get":  # never reached: properties go through _get_property
            invocation.return_value(GLib.Variant("(v)", (GLib.Variant("s", ""),)))

    def _get_property(self, conn, sender, obj_path, iface, prop_name):
        value = self._properties().get(prop_name, "")
        return GLib.Variant(PROPERTY_TYPES.get(prop_name, "s"), value)

    def _layout(self):
        # ids: 1 open, 2 separator, 3 toggle, 4 separator, 5 quit
        return GLib.Variant(
            "(ia{sv}av)",
            (
                0,
                _props({"label": self.title, "children-display": "submenu"}),
                [
                    _item(1, {"label": self.open_label, "enabled": True}),
                    _item(2, {"label": "", "type": "separator"}),
                    _item(
                        3,
                        {
                            "label": self.listening_label,
                            "enabled": True,
                            "toggle-type": "checkmark",
                            "toggle-state": 1 if self.listening else 0,
                        },
                    ),
                    _item(4, {"label": "", "type": "separator"}),
                    _item(5, {"label": self.quit_label, "enabled": True}),
                ],
            ),
        )

    def _menu_call(self, conn, sender, obj_path, iface, method, params, invocation):
        if method == "GetLayout":
            invocation.return_value(GLib.Variant("(uv)", (self.revision, self._layout())))
        elif method == "AboutToShow":
            invocation.return_value(GLib.Variant("(b)", (False,)))
        elif method == "GetGroupProperties":
            invocation.return_value(GLib.Variant("((a(ia{sv})))", (())))
        elif method == "GetProperty":
            invocation.return_value(GLib.Variant("(v)", (GLib.Variant("s", ""),)))
        elif method == "Event":
            item_id, event = params.get_child_value(0).unpack(), params.get_child_value(1).unpack()
            if event in ("clicked", "hover"):
                self._activate(item_id)
            invocation.return_value(None)
        elif method in ("EventGroup", "AboutToShowGroup"):
            invocation.return_value(None)

    def _activate(self, item_id: int):
        key = {3: "toggle", 1: "open", 5: "quit"}.get(item_id)
        if key is None:
            return
        if key == "toggle":
            self.set_listening(not self.listening)
        callback = self.callbacks[key]
        if callback:
            callback(self.listening if key == "toggle" else None)


if __name__ == "__main__":
    # Standalone check: a tray that logs its toggles for 60 s.
    import sys

    tray = Tray(
        "Fantum",
        "microphone-sensitivity-high-symbolic",
        "microphone-sensitivity-muted-symbolic",
        on_toggle=lambda on: print("TOGGLE ->", "on" if on else "off", flush=True),
        on_open=lambda _=None: print("OPEN", flush=True),
        on_quit=lambda _=None: print("QUIT", flush=True),
    )
    print("tray registered as", tray.bus_name, "args:", sys.argv[1:], flush=True)
    GLib.timeout_add_seconds(60, lambda: False)
    GLib.MainLoop().run()