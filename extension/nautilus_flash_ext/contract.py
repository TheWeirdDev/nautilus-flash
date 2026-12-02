"""Constants shared with the outside world.

D-Bus contract with the `nautilus-flash` app (crates/flash-ui/src/app.rs) and
the X11/GDK keysyms we match. Pure: no GI imports, so tests run anywhere.
`tests/test_contract.py` checks these against app.rs and GDK.
"""

from __future__ import annotations

from typing import Final

APP_ID: Final = "io.github.nautilus_flash.Flash"
OBJECT_PATH: Final = "/" + APP_ID.replace(".", "/")
ACTIONS_IFACE: Final = "org.gtk.Actions"
ACTION_PARAM_TYPE: Final = "(sas)"
ACTIVATE_TIMEOUT_MS: Final = 15_000  # first call may D-Bus-activate the app

# Keysyms (stable X11 values, identical in GDK 4).
KEY_c: Final = 0x063
KEY_C: Final = 0x043
KEY_v: Final = 0x076
KEY_V: Final = 0x056
KEY_x: Final = 0x078
KEY_X: Final = 0x058
KEY_Insert: Final = 0xFF63
KEY_KP_Insert: Final = 0xFF9E

SHIFT_MASK: Final = 1 << 0
CONTROL_MASK: Final = 1 << 2

COPIED_FILES_MIME: Final = "x-special/gnome-copied-files"
URI_LIST_MIME: Final = "text/uri-list"
