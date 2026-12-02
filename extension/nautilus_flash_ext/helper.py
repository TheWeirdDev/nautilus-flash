"""Async D-Bus client for the `nautilus-flash` app.

Calls `org.gtk.Actions.Activate("copy"|"move", [(dest_uri, uris)], platform)`
on the app's object path. The message bus starts the app on demand from its
service file. Strictly asynchronous: this runs on Nautilus' main thread.
"""

from __future__ import annotations

import logging
from collections.abc import Callable, Sequence

from gi.repository import Gio, GLib

from . import contract
from .decide import Operation

LOG = logging.getLogger("nautilus-flash")

OnDone = Callable[[GLib.Error | None], None]


def activate_params(
    operation: Operation,
    dest_uri: str,
    uris: Sequence[str],
    activation_token: str | None,
) -> GLib.Variant:
    platform: dict[str, GLib.Variant] = {}
    if activation_token:
        # GtkApplication hands this to the compositor so the dialog may take
        # focus (xdg-activation on Wayland, startup-id on X11).
        platform["activation-token"] = GLib.Variant("s", activation_token)
        platform["desktop-startup-id"] = GLib.Variant("s", activation_token)
    payload = GLib.Variant(contract.ACTION_PARAM_TYPE, (dest_uri, list(uris)))
    return GLib.Variant("(sava{sv})", (operation.value, [payload], platform))


def activate(  # noqa: PLR0913 - mirrors the D-Bus call
    conn: Gio.DBusConnection,
    operation: Operation,
    dest_uri: str,
    uris: Sequence[str],
    *,
    activation_token: str | None,
    on_done: OnDone,
) -> None:
    """Send the request; `on_done(None)` on success, `on_done(err)` otherwise.

    `on_done` is always called exactly once, on the main loop.
    """

    def on_reply(c: Gio.DBusConnection, result: Gio.AsyncResult) -> None:
        try:
            c.call_finish(result)
        except GLib.Error as e:
            LOG.error("helper: %s request failed: %s", operation.value, e.message)  # noqa: TRY400 - expected remote error, no traceback
            on_done(e)
            return
        LOG.info("helper: %s of %d item(s) accepted", operation.value, len(uris))
        on_done(None)

    params = activate_params(operation, dest_uri, uris, activation_token)
    LOG.debug("helper: Activate %s", params.print_(type_annotate=False))
    conn.call(
        contract.APP_ID,
        contract.OBJECT_PATH,
        contract.ACTIONS_IFACE,
        "Activate",
        params,
        None,
        Gio.DBusCallFlags.NONE,  # auto-start allowed
        contract.ACTIVATE_TIMEOUT_MS,
        None,
        on_reply,
    )
