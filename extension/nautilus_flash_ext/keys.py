"""Classify key presses into clipboard chords (pure)."""

from __future__ import annotations

from enum import Enum

from . import contract as k


class Chord(Enum):
    COPY = "copy"
    CUT = "cut"
    PASTE = "paste"


_CTRL_KEYS: dict[int, Chord] = {
    k.KEY_c: Chord.COPY,
    k.KEY_C: Chord.COPY,
    k.KEY_x: Chord.CUT,
    k.KEY_X: Chord.CUT,
    k.KEY_v: Chord.PASTE,
    k.KEY_V: Chord.PASTE,
}
# Nautilus binds view.paste_accel to <control>v|<shift>Insert|<shift>KP_Insert.
_SHIFT_KEYS: dict[int, Chord] = {
    k.KEY_Insert: Chord.PASTE,
    k.KEY_KP_Insert: Chord.PASTE,
}


def classify(keyval: int, mods: int) -> Chord | None:
    """`mods` must already be masked with the default modifier mask
    (so CapsLock/NumLock never prevent a match)."""
    if mods == k.CONTROL_MASK:
        return _CTRL_KEYS.get(keyval)
    if mods == k.SHIFT_MASK:
        return _SHIFT_KEYS.get(keyval)
    return None
