"""Copy-vs-cut tracking for Nautilus' own clipboard (pure state transitions).

The local clipboard fast path (GdkFileList) carries no copy/cut flag, so the
mode is inferred: a Ctrl+C / Ctrl+X seen in a file view, followed by a
clipboard "changed" emission within `TTL_US`, binds that mode to the new
clipboard content. Any other change (context-menu Cut, another app, stale key
press) leaves the mode unknown, and the interceptor falls through.
"""

from __future__ import annotations

from dataclasses import dataclass, replace
from typing import Final, Literal

Mode = Literal["copy", "cut"]

TTL_US: Final = 1_000_000


@dataclass(frozen=True, slots=True)
class ClipState:
    mode: Mode | None = None
    pending: Mode | None = None
    pending_at_us: int = 0


def on_key(state: ClipState, mode: Mode, now_us: int) -> ClipState:
    return replace(state, pending=mode, pending_at_us=now_us)


def on_changed(state: ClipState, now_us: int) -> ClipState:
    fresh = state.pending is not None and now_us - state.pending_at_us < TTL_US
    return ClipState(mode=state.pending if fresh else None)


def on_consumed(_state: ClipState) -> ClipState:
    """After a cut has been pasted the clipboard is cleared; forget the mode."""
    return ClipState()
