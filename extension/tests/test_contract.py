"""The extension's constants must match the app (app.rs) and GDK."""

from __future__ import annotations

import re
from pathlib import Path

import pytest

from nautilus_flash_ext import contract as k

APP_RS = Path(__file__).resolve().parents[2] / "crates/flash-ui/src/app.rs"


def _rust_const(name: str) -> str:
    m = re.search(rf'const {name}: &str = "([^"]+)";', APP_RS.read_text())
    assert m, f"{name} not found in app.rs"
    return m.group(1)


def test_app_id_matches_app():
    assert _rust_const("APP_ID") == k.APP_ID


def test_param_type_matches_app():
    assert _rust_const("PARAM_TYPE") == k.ACTION_PARAM_TYPE


def test_object_path_is_gapplication_path():
    gio = pytest.importorskip("gi.repository.Gio")
    assert gio.Application.id_is_valid(k.APP_ID)
    assert k.OBJECT_PATH == "/io/github/nautilus_flash/Flash"


def test_keysyms_match_gdk():
    gdk = pytest.importorskip("gi.repository.Gdk")
    for name in ("c", "C", "v", "V", "x", "X", "Insert", "KP_Insert"):
        assert getattr(k, f"KEY_{name}") == getattr(gdk, f"KEY_{name}"), name
    assert int(gdk.ModifierType.SHIFT_MASK) == k.SHIFT_MASK
    assert int(gdk.ModifierType.CONTROL_MASK) == k.CONTROL_MASK
