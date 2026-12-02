"""Feature flags from `$XDG_CONFIG_HOME/nautilus-flash/extension.ini`.

    [paste]
    intercept = true    # Ctrl+V / Shift+Insert go to nautilus-flash

Missing file, missing key or a parse error -> defaults (everything off).
The file is re-checked by mtime on every use, so toggling needs no restart.
"""

from __future__ import annotations

import configparser
import logging
from dataclasses import dataclass
from pathlib import Path
from typing import Final

LOG = logging.getLogger("nautilus-flash")

FILE_NAME: Final = "extension.ini"


@dataclass(frozen=True, slots=True)
class Flags:
    intercept_paste: bool = False


DEFAULTS: Final = Flags()


def parse(text: str) -> Flags:
    """Parse key-file text. Raises `ValueError` on malformed input."""
    cp = configparser.ConfigParser(interpolation=None)
    try:
        cp.read_string(text)
        return Flags(
            intercept_paste=cp.getboolean("paste", "intercept", fallback=False),
        )
    except configparser.Error as e:
        raise ValueError(str(e)) from e


def config_path(config_home: Path) -> Path:
    return config_home / "nautilus-flash" / FILE_NAME


class FlagCache:
    """Reloads `path` only when its mtime changes (one stat per call)."""

    def __init__(self, path: Path) -> None:
        self._path = path
        self._stamp: int | None = None
        self._flags = DEFAULTS

    def get(self) -> Flags:
        try:
            stamp = self._path.stat().st_mtime_ns
        except FileNotFoundError:
            self._stamp, self._flags = None, DEFAULTS
            return self._flags
        except OSError:
            LOG.exception("flags: cannot stat %s; using defaults", self._path)
            return DEFAULTS
        if stamp == self._stamp:
            return self._flags
        self._stamp = stamp
        try:
            self._flags = parse(self._path.read_text(encoding="utf-8"))
            LOG.info("flags: loaded %s", self._flags)
        except (OSError, UnicodeDecodeError, ValueError):
            LOG.exception("flags: cannot read %s; using defaults", self._path)
            self._flags = DEFAULTS
        return self._flags
