# SPDX-License-Identifier: GPL-3.0-or-later
"""nautilus-flash: Windows-style copy dialog and faster copies for Nautilus.

Entry point loaded by nautilus-python. Adds "Paste with Flash" and
"Copy to… / Move to… with Flash" menu items, and (opt-in, see
nautilus_flash_ext/config.py) routes Ctrl+V / Shift+Insert to nautilus-flash.
Any failure leaves stock Nautilus behaviour in place.
"""

from __future__ import annotations

import gi

for _typelib in ("4.1", "4.0"):
    try:
        gi.require_version("Nautilus", _typelib)
        break
    except ValueError:
        pass
gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")

from pathlib import Path  # noqa: E402

from gi.repository import GLib, GObject, Nautilus  # pyright: ignore[reportAttributeAccessIssue] # noqa: E402

from nautilus_flash_ext import interceptor, menu  # noqa: E402
from nautilus_flash_ext.config import FlagCache, config_path  # noqa: E402
from nautilus_flash_ext.logsetup import make_logger  # noqa: E402
from nautilus_flash_ext.runtime import Runtime  # noqa: E402

LOG = make_logger(Path(GLib.get_user_state_dir()))
RT = Runtime(flags=FlagCache(config_path(Path(GLib.get_user_config_dir()))))


def _install() -> bool:
    try:
        interceptor.install(RT)
        LOG.info("extension loaded; flags=%s", RT.flags.get())
    except Exception:
        LOG.exception("extension: install failed; stock behaviour only")
    return GLib.SOURCE_REMOVE


GLib.idle_add(_install)


class FlashMenuProvider(GObject.GObject, Nautilus.MenuProvider):
    def get_background_items(
        self, current_folder: Nautilus.FileInfo
    ) -> list[Nautilus.MenuItem]:
        try:
            return menu.background_items(RT, current_folder)
        except Exception:
            LOG.exception("menu: background items failed")
            return []

    def get_file_items(self, files: list[Nautilus.FileInfo]) -> list[Nautilus.MenuItem]:
        try:
            return menu.file_items(RT, files)
        except Exception:
            LOG.exception("menu: file items failed")
            return []
