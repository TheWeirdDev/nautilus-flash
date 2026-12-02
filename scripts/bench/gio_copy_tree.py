#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Baseline that mirrors Nautilus' copy loop: sequential g_file_copy per file
with a progress callback, directories created first, symlinks not followed.

usage: gio_copy_tree.py SOURCE DEST_DIR
"""

from __future__ import annotations

import logging
import sys
from pathlib import Path

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

LOG = logging.getLogger("gio-copy-tree")
FLAGS = Gio.FileCopyFlags.NOFOLLOW_SYMLINKS | Gio.FileCopyFlags.ALL_METADATA


def _progress(_current: int, _total: int, *_data: object) -> None:
    """Nautilus installs a progress callback; keep its per-chunk cost in the baseline."""


def copy_tree(src: Path, dest_dir: Path) -> int:
    root_dst = dest_dir / src.name
    copied = 0
    if not src.is_dir() or src.is_symlink():
        Gio.File.new_for_path(str(src)).copy(
            Gio.File.new_for_path(str(root_dst)), FLAGS, None, _progress
        )
        return 1
    root_dst.mkdir()
    for dirpath, dirnames, filenames in src.walk():
        rel = dirpath.relative_to(src)
        for d in dirnames:
            p = dirpath / d
            if p.is_symlink():
                filenames.append(d)
            else:
                (root_dst / rel / d).mkdir()
        dirnames[:] = [d for d in dirnames if not (dirpath / d).is_symlink()]
        for f in filenames:
            s = Gio.File.new_for_path(str(dirpath / f))
            s.copy(
                Gio.File.new_for_path(str(root_dst / rel / f)), FLAGS, None, _progress
            )
            copied += 1
    return copied


def main(argv: list[str]) -> int:
    logging.basicConfig(level=logging.INFO, format="%(name)s: %(message)s")
    if len(argv) != 3:
        LOG.error("usage: %s SOURCE DEST_DIR", argv[0])
        return 2
    try:
        n = copy_tree(Path(argv[1]), Path(argv[2]))
    except (GLib.Error, OSError):
        LOG.exception("copy failed")
        return 1
    LOG.info("copied %d files", n)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
