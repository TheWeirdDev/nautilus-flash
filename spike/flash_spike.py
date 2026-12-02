# SPDX-License-Identifier: GPL-3.0-or-later
"""nautilus-flash Phase 0 spike — OBSERVE ONLY.

Validates, inside a live Nautilus process, that we can:
  1. attach a capture-phase key controller to every NautilusWindow,
  2. see Ctrl+V before Nautilus does (and tell file-view focus from text entries),
  3. read the clipboard's file URIs,
  4. resolve the focused window's current folder via
     org.freedesktop.FileManager1.OpenWindowsWithLocations + window.get_id().

It never swallows events: Nautilus behaviour is unchanged. Log file:
  $XDG_STATE_HOME/nautilus-flash/spike.log  (usually ~/.local/state/...)
Restart Nautilus after installing: `nautilus -q`.
"""

from __future__ import annotations

import logging
import os
from pathlib import Path

import gi

for _typelib in ("4.1", "4.0"):
    try:
        gi.require_version("Nautilus", _typelib)
        break
    except ValueError:
        pass
gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")

from gi.repository import Gdk, Gio, GLib, GObject, Gtk, Nautilus

COPIED_FILES_MIME = "x-special/gnome-copied-files"
URI_LIST_MIME = "text/uri-list"
NAUTILUS_WINDOW_TYPE = "NautilusWindow"
WINDOW_PATH_PREFIX = "/org/gnome/Nautilus/window/"


def _make_logger() -> logging.Logger:
    log = logging.getLogger("nautilus-flash.spike")
    if log.handlers:
        return log
    log.setLevel(logging.DEBUG)
    fmt = logging.Formatter("%(asctime)s %(levelname)s %(message)s")
    stderr = logging.StreamHandler()
    stderr.setFormatter(fmt)
    log.addHandler(stderr)
    try:
        state_dir = Path(GLib.get_user_state_dir()) / "nautilus-flash"
        state_dir.mkdir(parents=True, exist_ok=True)
        fh = logging.FileHandler(state_dir / "spike.log")
        fh.setFormatter(fmt)
        log.addHandler(fh)
    except OSError:
        log.exception("spike: cannot open log file, logging to stderr only")
    return log


LOG = _make_logger()


# INVARIANT: this code runs on Nautilus' main thread, and Nautilus itself serves
# FileManager1 and owns the clipboard. Any *synchronous* call that Nautilus'
# main loop must answer deadlocks the process. Everything below is async.


def log_window_locations_async(path: str) -> None:
    """Log OpenWindowsWithLocations[path] without blocking the main loop."""

    def on_reply(bus: Gio.DBusConnection, result: Gio.AsyncResult) -> None:
        try:
            locations = dict(bus.call_finish(result).unpack()[0])
            LOG.info(
                "spike: locations[%s]=%s (all=%s)", path, locations.get(path), locations
            )
        except GLib.Error:
            LOG.exception("spike: OpenWindowsWithLocations query failed")

    try:
        bus = Gio.bus_get_sync(
            Gio.BusType.SESSION, None
        )  # cached singleton, no round-trip
        bus.call(
            "org.freedesktop.FileManager1",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.DBus.Properties",
            "Get",
            GLib.Variant(
                "(ss)", ("org.freedesktop.FileManager1", "OpenWindowsWithLocations")
            ),
            GLib.VariantType("(v)"),
            Gio.DBusCallFlags.NONE,
            2000,
            None,
            on_reply,
        )
    except GLib.Error:
        LOG.exception("spike: cannot issue OpenWindowsWithLocations query")


def parse_copied_files(payload: str) -> tuple[str, list[str]]:
    """Parse x-special/gnome-copied-files: first line 'copy'|'cut', then URIs."""
    lines = [ln.strip() for ln in payload.splitlines() if ln.strip()]
    if not lines or lines[0] not in ("copy", "cut"):
        return ("", [])
    return (lines[0], lines[1:])


# Copy/cut mode tracking. The local fast path (GdkFileList) carries no
# copy/cut flag, so we observe Ctrl+C / Ctrl+X ourselves and bind the mode to
# the clipboard "changed" emission that follows. Anything else (context-menu
# Cut, other apps, stale key presses) leaves the mode unknown -> fall through.
PENDING_MODE_TTL_US = 1_000_000
_clip_state: dict[str, object] = {"pending": None, "pending_at": 0, "mode": None}


def _note_pending_mode(mode: str) -> None:
    _clip_state["pending"] = mode
    _clip_state["pending_at"] = GLib.get_monotonic_time()


def _on_clipboard_changed(_clipboard: Gdk.Clipboard) -> None:
    try:
        pending = _clip_state["pending"]
        fresh = (
            GLib.get_monotonic_time() - int(_clip_state["pending_at"])
            < PENDING_MODE_TTL_US
        )
        _clip_state["mode"] = pending if pending and fresh else None
        _clip_state["pending"] = None
        LOG.info("spike: clipboard changed -> mode=%s", _clip_state["mode"])
    except Exception:
        LOG.exception("spike: clipboard changed handler failed")


def _log_local_files_async(clipboard: Gdk.Clipboard) -> None:
    """Read files from a clipboard owned by this process WITHOUT serialization.

    gdk_clipboard_read_async() on a local clipboard (gdkclipboard.c,
    gdk_clipboard_read_local_async) creates an in-process pipe and invokes
    Nautilus' content-provider writer *before* returning the stream; that
    writer uses a blocking g_output_stream_printf -> main-thread deadlock.
    read_value_async(GdkFileList) instead calls gdk_content_provider_get_value()
    directly for local clipboards (gdk_clipboard_read_value_internal) — no pipe.
    Guarded by contain_gtype so the serialization fallback is never reached.
    """
    if not clipboard.get_formats().contain_gtype(Gdk.FileList.__gtype__):
        LOG.info("spike: local clipboard has no GdkFileList; not reading")
        return

    def on_value(cb: Gdk.Clipboard, result: Gio.AsyncResult) -> None:
        try:
            file_list = cb.read_value_finish(result)
            uris = [f.get_uri() for f in file_list.get_files()] if file_list else []
            LOG.info("spike: local files=%s mode=%s", uris, _clip_state["mode"])
        except GLib.Error:
            LOG.exception("spike: read_value_async(GdkFileList) failed")

    clipboard.read_value_async(
        Gdk.FileList.__gtype__, GLib.PRIORITY_DEFAULT, None, on_value
    )


def _read_clipboard(clipboard: Gdk.Clipboard) -> None:
    formats = clipboard.get_formats()
    LOG.info(
        "spike: clipboard local=%s formats=%s",
        clipboard.is_local(),
        formats.to_string(),
    )
    if clipboard.is_local():
        _log_local_files_async(clipboard)
        return  # NEVER read_async a local clipboard: deadlocks Nautilus.
    # Remote owner: a different process writes the pipe, async read is safe.
    mimes = [
        m for m in (COPIED_FILES_MIME, URI_LIST_MIME) if formats.contain_mime_type(m)
    ]
    if not mimes:
        LOG.info("spike: clipboard has no file payload")
        return

    def on_read(cb: Gdk.Clipboard, result: Gio.AsyncResult) -> None:
        try:
            stream, mime = cb.read_finish(result)
        except GLib.Error:
            LOG.exception("spike: clipboard read failed")
            return
        sink = Gio.MemoryOutputStream.new_resizable()

        def on_spliced(out: Gio.MemoryOutputStream, res: Gio.AsyncResult) -> None:
            try:
                out.splice_finish(res)
                data = out.steal_as_bytes().get_data().decode("utf-8", "replace")
                if mime == COPIED_FILES_MIME:
                    LOG.info(
                        "spike: clipboard %s -> %s", mime, parse_copied_files(data)
                    )
                else:
                    LOG.info("spike: clipboard %s -> %r", mime, data[:500])
            except GLib.Error:
                LOG.exception("spike: clipboard splice failed")

        sink.splice_async(
            stream,
            Gio.OutputStreamSpliceFlags.CLOSE_SOURCE
            | Gio.OutputStreamSpliceFlags.CLOSE_TARGET,
            GLib.PRIORITY_DEFAULT,
            None,
            on_spliced,
        )

    clipboard.read_async(mimes, GLib.PRIORITY_DEFAULT, None, on_read)


def _log_active_slot(window: Gtk.Window) -> None:
    """Resolve the active tab via GObject properties (Nautilus 51.2 source:
    NautilusWindow:active-slot, NautilusWindowSlot:location/loading).
    Pure in-memory property reads — no I/O, no main-loop round-trip."""
    try:
        slot = window.get_property("active-slot")
        if slot is None:
            LOG.info("spike: active-slot=None")
            return
        location = slot.get_property("location")
        LOG.info(
            "spike: active-slot type=%s location=%s loading=%s",
            GObject.type_name(slot),
            location.get_uri() if location else None,
            slot.get_property("loading"),
        )
    except (TypeError, AttributeError):
        LOG.exception("spike: active-slot property lookup failed")


def _focus_is_text(window: Gtk.Window) -> bool:
    focus = window.get_focus()
    return isinstance(focus, (Gtk.Editable, Gtk.Text, Gtk.TextView))


def _on_key(
    controller: Gtk.EventControllerKey,
    keyval: int,
    _keycode: int,
    state: Gdk.ModifierType,
) -> bool:
    try:
        mods = state & Gtk.accelerator_get_default_mod_mask()
        if mods != Gdk.ModifierType.CONTROL_MASK:
            return False
        key = Gdk.keyval_to_lower(keyval)
        window = controller.get_widget()
        if key in (Gdk.KEY_c, Gdk.KEY_x):
            if not _focus_is_text(window):
                mode = "copy" if key == Gdk.KEY_c else "cut"
                _note_pending_mode(mode)
                LOG.info("spike: Ctrl+%s observed (pending mode=%s)", chr(key), mode)
            return False
        if key != Gdk.KEY_v:
            return False
        win_id = window.get_id() if isinstance(window, Gtk.ApplicationWindow) else 0
        focus = window.get_focus()
        path = f"{WINDOW_PATH_PREFIX}{win_id}"
        LOG.info(
            "spike: Ctrl+V captured window_id=%s title=%r focus=%s text_focus=%s",
            win_id,
            window.get_title(),
            GObject.type_name(focus) if focus else None,
            _focus_is_text(window),
        )
        _log_active_slot(window)
        log_window_locations_async(path)
        _read_clipboard(window.get_clipboard())
    except Exception:
        LOG.exception("spike: key handler failed")
    return False  # observe only — never swallow


def _attach(window: GObject.Object) -> None:
    if GObject.type_name(window) != NAUTILUS_WINDOW_TYPE or getattr(
        window, "_flash_spike", False
    ):
        return
    ctrl = Gtk.EventControllerKey()
    ctrl.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
    ctrl.connect("key-pressed", _on_key)
    window.add_controller(ctrl)
    window._flash_spike = True
    LOG.info("spike: attached to window id=%s", window.get_id())


def _on_toplevels_changed(
    model: Gio.ListModel, position: int, _removed: int, added: int
) -> None:
    for i in range(position, position + added):
        try:
            _attach(model.get_item(i))
        except Exception:
            LOG.exception("spike: attach failed")


def _install() -> bool:
    display = Gdk.Display.get_default()
    if display is not None:
        display.get_clipboard().connect("changed", _on_clipboard_changed)
    else:
        LOG.error("spike: no default display; copy/cut mode tracking disabled")
    toplevels = Gtk.Window.get_toplevels()
    toplevels.connect("items-changed", _on_toplevels_changed)
    _on_toplevels_changed(toplevels, 0, 0, toplevels.get_n_items())
    LOG.info("spike: installed (pid=%s)", os.getpid())
    return GLib.SOURCE_REMOVE


GLib.idle_add(_install)


class FlashSpikeMenuProvider(GObject.GObject, Nautilus.MenuProvider):
    """Logs current_folder whenever Nautilus builds the background menu."""

    def get_background_items(self, current_folder: Nautilus.FileInfo) -> None:
        try:
            LOG.info(
                "spike: background menu current_folder=%s", current_folder.get_uri()
            )
        except Exception:
            LOG.exception("spike: background item hook failed")
