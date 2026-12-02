"""Whether to take over a paste key press (pure).

The decision uses only synchronous, in-memory facts; anything uncertain
passes the key through to stock Nautilus (see spike/FINDINGS.md).
"""

from __future__ import annotations

from dataclasses import dataclass
from enum import Enum

from .clipmode import Mode


class Operation(Enum):
    COPY = "copy"
    MOVE = "move"


@dataclass(frozen=True, slots=True)
class PasteContext:
    enabled: bool
    text_focus: bool
    has_slot: bool
    loading: bool
    dest_path: str | None  # local path of the active tab, None if not local
    clipboard_local: bool
    has_file_list: bool
    mode: Mode | None


@dataclass(frozen=True, slots=True)
class Intercept:
    operation: Operation
    dest_path: str


@dataclass(frozen=True, slots=True)
class Passthrough:
    reason: str


Decision = Intercept | Passthrough


def operation_for(mode: Mode) -> Operation:
    return Operation.MOVE if mode == "cut" else Operation.COPY


def decide(ctx: PasteContext) -> Decision:  # noqa: PLR0911 - flat guard list
    if not ctx.enabled:
        return Passthrough("disabled")
    if ctx.text_focus:
        return Passthrough("text focus")
    if not ctx.has_slot:
        return Passthrough("no active slot")
    if ctx.loading:
        return Passthrough("slot loading")
    if ctx.dest_path is None:
        return Passthrough("location not local")
    if not ctx.clipboard_local:
        return Passthrough("clipboard owned by another process")
    if not ctx.has_file_list:
        return Passthrough("clipboard has no files")
    if ctx.mode is None:
        return Passthrough("copy/cut mode unknown")
    return Intercept(operation_for(ctx.mode), ctx.dest_path)


def parse_copied_files(payload: str) -> tuple[Mode | None, list[str]]:
    """Parse `x-special/gnome-copied-files`: 'copy'|'cut' line, then URIs."""
    lines = [ln.strip() for ln in payload.splitlines() if ln.strip()]
    if not lines or lines[0] not in ("copy", "cut"):
        return (None, [])
    mode: Mode = "cut" if lines[0] == "cut" else "copy"
    return (mode, lines[1:])


def parse_uri_list(payload: str) -> list[str]:
    """Parse `text/uri-list` (RFC 2483): CRLF lines, '#' comments."""
    return [
        ln.strip()
        for ln in payload.splitlines()
        if ln.strip() and not ln.lstrip().startswith("#")
    ]
