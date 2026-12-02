"""Read file URIs from the clipboard without ever blocking Nautilus.

INVARIANT (spike/FINDINGS.md): a clipboard owned by this process must only be
read with `read_value_async(GdkFileList)` — `read_async` on a local clipboard
runs Nautilus' blocking writer before returning and deadlocks the main thread.
"""

from __future__ import annotations

import logging
from collections.abc import Callable
from dataclasses import dataclass

from gi.repository import Gdk, Gio, GLib, GObject

from . import contract
from .clipmode import Mode
from .decide import parse_copied_files, parse_uri_list

LOG = logging.getLogger("nautilus-flash")

FILE_LIST_GTYPE = GObject.type_from_name("GdkFileList")


@dataclass(frozen=True, slots=True)
class ClipFiles:
    mode: Mode | None  # known only for remote gnome-copied-files payloads
    uris: list[str]


OnFiles = Callable[[ClipFiles | None], None]


def has_files(clipboard: Gdk.Clipboard) -> bool:
    formats = clipboard.get_formats()
    return formats.contain_gtype(FILE_LIST_GTYPE) or any(
        formats.contain_mime_type(m)
        for m in (contract.COPIED_FILES_MIME, contract.URI_LIST_MIME)
    )


def has_local_file_list(clipboard: Gdk.Clipboard) -> bool:
    return clipboard.is_local() and clipboard.get_formats().contain_gtype(
        FILE_LIST_GTYPE
    )


def local_uris(files: list[Gio.File]) -> list[str] | None:
    """URIs of `files`, or None if any has no local path."""
    if any(f.get_path() is None for f in files):
        return None
    return [f.get_uri() for f in files]


def read_files(clipboard: Gdk.Clipboard, on_files: OnFiles) -> None:
    """Calls `on_files` exactly once (None when there is nothing usable)."""
    if clipboard.is_local():
        _read_local(clipboard, on_files)
    else:
        _read_remote(clipboard, on_files)


def _read_local(clipboard: Gdk.Clipboard, on_files: OnFiles) -> None:
    if not clipboard.get_formats().contain_gtype(FILE_LIST_GTYPE):
        LOG.info("clipboard: local content has no GdkFileList")
        on_files(None)
        return

    def on_value(cb: Gdk.Clipboard, result: Gio.AsyncResult) -> None:
        try:
            value = cb.read_value_finish(result)
        except GLib.Error:
            LOG.exception("clipboard: read_value_async(GdkFileList) failed")
            on_files(None)
            return
        files = value.get_files() if value is not None else []
        on_files(ClipFiles(mode=None, uris=[f.get_uri() for f in files]))

    clipboard.read_value_async(FILE_LIST_GTYPE, GLib.PRIORITY_DEFAULT, None, on_value)


def _read_remote(clipboard: Gdk.Clipboard, on_files: OnFiles) -> None:
    """Another process owns the clipboard, so it writes the pipe: safe."""
    formats = clipboard.get_formats()
    mimes = [
        m
        for m in (contract.COPIED_FILES_MIME, contract.URI_LIST_MIME)
        if formats.contain_mime_type(m)
    ]
    if not mimes:
        LOG.info("clipboard: remote content has no file list")
        on_files(None)
        return

    def on_read(cb: Gdk.Clipboard, result: Gio.AsyncResult) -> None:
        try:
            stream, mime = cb.read_finish(result)
        except GLib.Error:
            LOG.exception("clipboard: remote read failed")
            on_files(None)
            return
        if stream is None:
            LOG.error("clipboard: remote read returned no stream")
            on_files(None)
            return
        sink = Gio.MemoryOutputStream.new_resizable()

        def on_spliced(out: Gio.MemoryOutputStream, res: Gio.AsyncResult) -> None:
            try:
                out.splice_finish(res)
            except GLib.Error:
                LOG.exception("clipboard: remote splice failed")
                on_files(None)
                return
            data = (out.steal_as_bytes().get_data() or b"").decode("utf-8", "replace")
            if mime == contract.COPIED_FILES_MIME:
                mode, uris = parse_copied_files(data)
                on_files(ClipFiles(mode=mode, uris=uris))
            else:
                on_files(ClipFiles(mode=None, uris=parse_uri_list(data)))

        sink.splice_async(
            stream,
            Gio.OutputStreamSpliceFlags.CLOSE_SOURCE
            | Gio.OutputStreamSpliceFlags.CLOSE_TARGET,
            GLib.PRIORITY_DEFAULT,
            None,
            on_spliced,
        )

    clipboard.read_async(mimes, GLib.PRIORITY_DEFAULT, None, on_read)
