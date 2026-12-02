"""Process-wide extension state, owned by the GTK main thread."""

from __future__ import annotations

import logging
from dataclasses import dataclass, field

from gi.repository import Gio, GLib

from .clipmode import ClipState
from .config import FlagCache

LOG = logging.getLogger("nautilus-flash")


@dataclass(slots=True)
class Runtime:
    flags: FlagCache
    clip: ClipState = field(default_factory=ClipState)
    _bus: Gio.DBusConnection | None = None

    def bus(self) -> Gio.DBusConnection | None:
        """The session bus. Nautilus already holds this connection, so the
        sync getter returns the cached singleton without any round-trip."""
        if self._bus is None or self._bus.is_closed():
            try:
                self._bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
            except GLib.Error:
                LOG.exception("runtime: no session bus")
                self._bus = None
        return self._bus
