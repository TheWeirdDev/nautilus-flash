"""Context-menu items: "Paste with Flash", "Copy to… / Move to… with Flash"."""

from __future__ import annotations

import logging
from collections.abc import Sequence

from gi.repository import Gio, GLib, Gtk, Nautilus  # pyright: ignore[reportAttributeAccessIssue]

from .clipboard import has_files
from .decide import Operation, operation_for
from .dispatch import active_window, paste, send, stock_paste
from .helper import Delivery
from .runtime import Runtime

LOG = logging.getLogger("nautilus-flash")

PREFIX = "NautilusFlash::"


def _local_path(info: Nautilus.FileInfo) -> str | None:
    location = info.get_location()
    return location.get_path() if location is not None else None


def background_items(rt: Runtime, folder: Nautilus.FileInfo) -> list[Nautilus.MenuItem]:
    dest = _local_path(folder)
    window = active_window()
    if dest is None or window is None or not has_files(window.get_clipboard()):
        return []
    item = Nautilus.MenuItem(name=PREFIX + "paste", label="Paste with Flash")

    def on_activate(_item: Nautilus.MenuItem) -> None:
        try:
            # Unknown mode (e.g. context-menu Cut) copies: never deletes sources.
            hint = operation_for(rt.clip.mode) if rt.clip.mode else Operation.COPY
            paste(rt, window, dest, hint, on_fail=lambda: stock_paste(window))
        except Exception:
            LOG.exception("menu: paste failed")

    item.connect("activate", on_activate)
    return [item]


def file_items(
    rt: Runtime, files: Sequence[Nautilus.FileInfo]
) -> list[Nautilus.MenuItem]:
    locations = [f.get_location() for f in files]
    if not locations or any(loc is None or loc.get_path() is None for loc in locations):
        return []
    uris = [loc.get_uri() for loc in locations]
    initial = locations[0].get_parent()
    items = []
    for operation, label in (
        (Operation.COPY, "Copy to… with Flash"),
        (Operation.MOVE, "Move to… with Flash"),
    ):
        item = Nautilus.MenuItem(name=PREFIX + operation.value + "-to", label=label)
        item.connect(
            "activate",
            lambda _i, op=operation, lb=label: _choose_and_send(
                rt, op, lb, uris, initial
            ),
        )
        items.append(item)
    return items


def _choose_and_send(
    rt: Runtime,
    operation: Operation,
    title: str,
    uris: list[str],
    initial: Gio.File | None,
) -> None:
    window = active_window()
    dialog = Gtk.FileDialog(title=title.replace(" with Flash", ""), modal=True)
    if initial is not None:
        dialog.set_initial_folder(initial)

    def on_chosen(d: Gtk.FileDialog, result: Gio.AsyncResult) -> None:
        try:
            folder = d.select_folder_finish(result)
        except GLib.Error as e:
            if e.matches(Gtk.dialog_error_quark(), Gtk.DialogError.DISMISSED):
                LOG.debug("menu: %s cancelled", operation.value)
            else:
                LOG.exception("menu: folder chooser failed")
            return
        if folder is None or folder.get_path() is None:
            LOG.warning("menu: chosen folder is not local; ignoring")
            return
        send(
            rt,
            window,
            operation,
            folder,
            uris,
            on_done=lambda outcome: (
                None
                if outcome is Delivery.ACCEPTED
                else LOG.error("menu: %s request %s", operation.value, outcome.value)
            ),
        )

    try:
        dialog.select_folder(window, None, on_chosen)
    except Exception:
        LOG.exception("menu: cannot open folder chooser")
