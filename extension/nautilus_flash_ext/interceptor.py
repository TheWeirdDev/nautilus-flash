"""Capture-phase key handling on every Nautilus window.

Always: observe Ctrl+C / Ctrl+X to learn the clipboard's copy/cut mode.
Behind the `[paste] intercept` flag: take over Ctrl+V / Shift+Insert when
every fact needed is known synchronously (see decide.py); otherwise the key
passes through untouched. Once a key is taken, any later failure re-runs
Nautilus' own paste, so a paste is never silently lost.
"""

from __future__ import annotations

import logging

from gi.repository import Gdk, Gio, GLib, GObject, Gtk

from . import clipmode
from .clipboard import has_local_file_list
from .decide import Intercept, PasteContext, decide
from .dispatch import is_nautilus_window, paste, stock_paste
from .keys import Chord, classify
from .runtime import Runtime

LOG = logging.getLogger("nautilus-flash")

_ATTACHED = "_nautilus_flash_attached"


def _text_focus(window: Gtk.Window) -> bool:
    return isinstance(window.get_focus(), Gtk.Editable | Gtk.Text | Gtk.TextView)


def _active_location(window: Gtk.Window) -> tuple[bool, bool, str | None]:
    """(has_slot, loading, local path) of the active tab — in-memory reads."""
    slot = window.get_property("active-slot")
    if slot is None:
        return (False, False, None)
    location: Gio.File | None = slot.get_property("location")
    path = location.get_path() if location is not None else None
    return (True, bool(slot.get_property("loading")), path)


def paste_context(rt: Runtime, window: Gtk.Window) -> PasteContext:
    has_slot, loading, dest = _active_location(window)
    clipboard = window.get_clipboard()
    return PasteContext(
        enabled=rt.flags.get().intercept_paste,
        text_focus=_text_focus(window),
        has_slot=has_slot,
        loading=loading,
        dest_path=dest,
        clipboard_local=clipboard.is_local(),
        has_file_list=has_local_file_list(clipboard),
        mode=rt.clip.mode,
    )


def _on_key(
    rt: Runtime,
    controller: Gtk.EventControllerKey,
    keyval: int,
    state: Gdk.ModifierType,
) -> bool:
    mods = int(state & Gtk.accelerator_get_default_mod_mask())
    chord = classify(keyval, mods)
    if chord is None:
        return False
    window = controller.get_widget()
    if not isinstance(window, Gtk.Window):
        return False
    if chord is not Chord.PASTE:
        if not _text_focus(window):
            mode: clipmode.Mode = "cut" if chord is Chord.CUT else "copy"
            rt.clip = clipmode.on_key(rt.clip, mode, GLib.get_monotonic_time())
            LOG.debug("interceptor: %s observed", mode)
        return False

    decision = decide(paste_context(rt, window))
    if not isinstance(decision, Intercept):
        LOG.debug("interceptor: pass through (%s)", decision.reason)
        return False
    LOG.info(
        "interceptor: taking paste (%s -> %s)",
        decision.operation.value,
        decision.dest_path,
    )
    paste(
        rt,
        window,
        decision.dest_path,
        decision.operation,
        on_fail=lambda: stock_paste(window),
    )
    return True


def attach(rt: Runtime, window: GObject.Object | None) -> None:
    if not is_nautilus_window(window) or getattr(window, _ATTACHED, False):
        return

    def on_key(
        ctrl: Gtk.EventControllerKey,
        keyval: int,
        _keycode: int,
        state: Gdk.ModifierType,
    ) -> bool:
        try:
            return _on_key(rt, ctrl, keyval, state)
        except Exception:
            LOG.exception("interceptor: key handler failed; passing through")
            return False

    ctrl = Gtk.EventControllerKey()
    ctrl.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
    ctrl.connect("key-pressed", on_key)
    window.add_controller(ctrl)
    setattr(window, _ATTACHED, True)
    LOG.info(
        "interceptor: attached to window %s",
        window.get_id() if isinstance(window, Gtk.ApplicationWindow) else "?",
    )


def install(rt: Runtime) -> None:
    """Hook the clipboard and all current and future Nautilus windows."""
    display = Gdk.Display.get_default()
    if display is None:
        LOG.error("interceptor: no default display; not installed")
        return

    def on_changed(_cb: Gdk.Clipboard) -> None:
        rt.clip = clipmode.on_changed(rt.clip, GLib.get_monotonic_time())
        LOG.debug("interceptor: clipboard changed, mode=%s", rt.clip.mode)

    display.get_clipboard().connect("changed", on_changed)

    def on_toplevels(model: Gio.ListModel, pos: int, _removed: int, added: int) -> None:
        for i in range(pos, pos + added):
            try:
                attach(rt, model.get_item(i))
            except Exception:
                LOG.exception("interceptor: attach failed")

    toplevels = Gtk.Window.get_toplevels()
    toplevels.connect("items-changed", on_toplevels)
    on_toplevels(toplevels, 0, 0, toplevels.get_n_items())
