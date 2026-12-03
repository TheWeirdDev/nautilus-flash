"""Hand a paste / copy-to / move-to request to the nautilus-flash app."""

from __future__ import annotations

import logging
from collections.abc import Callable, Sequence
from typing import TypeGuard

from gi.repository import Gdk, Gio, GLib, GObject, Gtk

from . import clipmode, helper
from .clipboard import ClipFiles, read_files
from .decide import Operation, operation_for
from .helper import Delivery
from .runtime import Runtime

LOG = logging.getLogger("nautilus-flash")

NAUTILUS_WINDOW_TYPE = "NautilusWindow"

OnFail = Callable[[], None]


def is_nautilus_window(obj: GObject.Object | None) -> TypeGuard[Gtk.Window]:
    # NautilusWindow is not introspected; PyGObject wraps it as its nearest
    # public ancestor, so match on the runtime GType name.
    return (
        isinstance(obj, Gtk.Window)
        and GObject.type_name(type(obj)) == NAUTILUS_WINDOW_TYPE
    )


def nautilus_windows() -> list[Gtk.Window]:
    model = Gtk.Window.get_toplevels()
    items = (model.get_item(i) for i in range(model.get_n_items()))
    return [w for w in items if is_nautilus_window(w)]


def active_window() -> Gtk.Window | None:
    windows = nautilus_windows()
    return next((w for w in windows if w.is_active()), windows[0] if windows else None)


def activation_token(window: Gtk.Window | None) -> str | None:
    """xdg-activation token so the dialog may take focus. Asks the
    compositor, never Nautilus, so it cannot deadlock."""
    try:
        display = window.get_display() if window else Gdk.Display.get_default()
        if display is None:
            return None
        return display.get_app_launch_context().get_startup_notify_id(None, [])
    except (GLib.Error, TypeError):
        LOG.exception("dispatch: no activation token; dialog may not take focus")
        return None


def stock_paste(window: Gtk.Window) -> None:
    """Re-run Nautilus' own paste after we swallowed the key."""
    focus = window.get_focus()
    for widget in (focus, window):
        if widget is not None and widget.activate_action("view.paste_accel", None):
            LOG.info("dispatch: fell back to stock paste")
            return
    LOG.error("dispatch: stock paste action not found; paste dropped")


def send(  # noqa: PLR0913 - one request, spelled out
    rt: Runtime,
    window: Gtk.Window | None,
    operation: Operation,
    dest: Gio.File,
    uris: Sequence[str],
    *,
    on_done: Callable[[Delivery], None],
) -> None:
    """Send the request; `on_done` gets how far it provably got."""
    bus = rt.bus()
    if bus is None:
        LOG.error("dispatch: no session bus; request not sent")
        on_done(Delivery.NOT_DELIVERED)
        return
    helper.activate(
        bus,
        operation,
        dest.get_uri(),
        uris,
        activation_token=activation_token(window),
        on_done=lambda err: on_done(helper.delivery(err)),
    )


def paste(
    rt: Runtime,
    window: Gtk.Window | None,
    dest_path: str,
    hint: Operation,
    on_fail: OnFail,
) -> None:
    """Read the clipboard's files and paste them into `dest_path`.

    `hint` applies to a local clipboard; a remote gnome-copied-files payload
    carries its own copy/cut flag, which wins.
    """
    display = window.get_display() if window else Gdk.Display.get_default()
    if display is None:
        LOG.error("dispatch: no display; cannot read the clipboard")
        on_fail()
        return
    clipboard = display.get_clipboard()

    def on_files(files: ClipFiles | None) -> None:
        try:
            _paste_files(
                rt,
                window,
                clipboard,
                dest_path=dest_path,
                hint=hint,
                files=files,
                on_fail=on_fail,
            )
        except Exception:
            LOG.exception("dispatch: paste failed")
            on_fail()

    read_files(clipboard, on_files)


def _paste_files(  # noqa: PLR0913
    rt: Runtime,
    window: Gtk.Window | None,
    clipboard: Gdk.Clipboard,
    *,
    dest_path: str,
    hint: Operation,
    files: ClipFiles | None,
    on_fail: OnFail,
) -> None:
    if files is None or not files.uris:
        LOG.info("dispatch: clipboard has no files")
        on_fail()
        return
    if any(Gio.File.new_for_uri(u).get_path() is None for u in files.uris):
        LOG.info("dispatch: clipboard has non-local files")
        on_fail()
        return
    operation = operation_for(files.mode) if files.mode else hint
    was_local = clipboard.is_local()

    def on_done(outcome: Delivery) -> None:
        if outcome is Delivery.NOT_DELIVERED:
            on_fail()
            return
        if outcome is Delivery.UNKNOWN:
            # The app may already be copying: a stock paste could duplicate it.
            LOG.error(
                "dispatch: %s may not have started; not retrying", operation.value
            )
            return
        if operation is Operation.MOVE and was_local and clipboard.is_local():
            # Like stock Nautilus: a cut is consumed by its paste.
            clipboard.set_content(None)
            rt.clip = clipmode.on_consumed(rt.clip)

    LOG.info(
        "dispatch: %s %d item(s) -> %s", operation.value, len(files.uris), dest_path
    )
    send(
        rt,
        window,
        operation,
        Gio.File.new_for_path(dest_path),
        files.uris,
        on_done=on_done,
    )
