"""Logging to stderr and `$XDG_STATE_HOME/nautilus-flash/extension.log`.

Level from `FLASH_LOG` (debug|info|warning|error), default info.
"""

from __future__ import annotations

import logging
import os
from logging.handlers import RotatingFileHandler
from pathlib import Path
from typing import Final

NAME: Final = "nautilus-flash"
MAX_BYTES: Final = 1_000_000


def make_logger(state_home: Path) -> logging.Logger:
    log = logging.getLogger(NAME)
    if log.handlers:  # module reloaded: keep the existing handlers
        return log
    level = os.environ.get("FLASH_LOG", "info").upper()
    log.setLevel(level if level in logging.getLevelNamesMapping() else logging.INFO)
    log.propagate = False
    fmt = logging.Formatter("%(asctime)s %(levelname)s %(message)s")
    stderr = logging.StreamHandler()
    stderr.setFormatter(fmt)
    log.addHandler(stderr)
    try:
        directory = state_home / NAME
        directory.mkdir(parents=True, exist_ok=True)
        fh = RotatingFileHandler(
            directory / "extension.log", maxBytes=MAX_BYTES, backupCount=1
        )
        fh.setFormatter(fmt)
        log.addHandler(fh)
    except OSError:
        log.exception("cannot open log file; logging to stderr only")
    return log
