"""Pure logic: chords, copy/cut tracking, flags, the paste decision, parsers."""

from __future__ import annotations

import os
from dataclasses import replace
from pathlib import Path

import pytest

from nautilus_flash_ext import clipmode
from nautilus_flash_ext import contract as k
from nautilus_flash_ext.config import DEFAULTS, FlagCache, Flags, config_path, parse
from nautilus_flash_ext.decide import (
    Intercept,
    Operation,
    Passthrough,
    PasteContext,
    decide,
    parse_copied_files,
    parse_uri_list,
)
from nautilus_flash_ext.keys import Chord, classify

# --- keys -------------------------------------------------------------------


@pytest.mark.parametrize(
    ("keyval", "mods", "chord"),
    [
        (k.KEY_v, k.CONTROL_MASK, Chord.PASTE),
        (k.KEY_V, k.CONTROL_MASK, Chord.PASTE),  # CapsLock
        (k.KEY_Insert, k.SHIFT_MASK, Chord.PASTE),
        (k.KEY_KP_Insert, k.SHIFT_MASK, Chord.PASTE),
        (k.KEY_c, k.CONTROL_MASK, Chord.COPY),
        (k.KEY_x, k.CONTROL_MASK, Chord.CUT),
        (k.KEY_X, k.CONTROL_MASK, Chord.CUT),
    ],
)
def test_chords(keyval, mods, chord):
    assert classify(keyval, mods) is chord


@pytest.mark.parametrize(
    ("keyval", "mods"),
    [
        (k.KEY_v, 0),
        (k.KEY_v, k.CONTROL_MASK | k.SHIFT_MASK),  # Ctrl+Shift+V is not paste
        (k.KEY_Insert, k.CONTROL_MASK),  # Ctrl+Insert is copy in some apps; not ours
        (k.KEY_Insert, 0),
        (k.KEY_v, k.SHIFT_MASK),
    ],
)
def test_non_chords(keyval, mods):
    assert classify(keyval, mods) is None


# --- clipmode ---------------------------------------------------------------


def test_mode_binds_to_change_within_ttl():
    s = clipmode.on_key(clipmode.ClipState(), "cut", now_us=1_000)
    s = clipmode.on_changed(s, now_us=1_000 + clipmode.TTL_US - 1)
    assert s == clipmode.ClipState(mode="cut")


def test_stale_key_gives_unknown_mode():
    s = clipmode.on_key(clipmode.ClipState(), "copy", now_us=0)
    s = clipmode.on_changed(s, now_us=clipmode.TTL_US)
    assert s.mode is None


def test_foreign_change_clears_known_mode():
    s = clipmode.ClipState(mode="cut")
    assert clipmode.on_changed(s, now_us=5).mode is None


def test_pending_is_consumed_by_one_change():
    s = clipmode.on_key(clipmode.ClipState(), "copy", now_us=0)
    s = clipmode.on_changed(s, now_us=1)
    s = clipmode.on_changed(s, now_us=2)  # e.g. context-menu Cut right after
    assert s.mode is None


def test_key_without_change_keeps_current_mode():
    """Ctrl+C on an empty selection changes nothing: old mode stays valid."""
    s = clipmode.on_key(clipmode.ClipState(mode="cut"), "copy", now_us=0)
    assert s.mode == "cut"


def test_consumed_resets():
    assert clipmode.on_consumed(clipmode.ClipState(mode="cut")) == clipmode.ClipState()


# --- config -----------------------------------------------------------------


def test_parse_flags():
    assert parse("") == DEFAULTS
    assert parse("[paste]\nintercept = true\n") == Flags(intercept_paste=True)
    assert parse("[paste]\nintercept=false\n") == Flags(intercept_paste=False)
    assert parse("[other]\nx=1\n") == DEFAULTS


@pytest.mark.parametrize("text", ["not a section", "[paste]\nintercept = maybe\n"])
def test_parse_rejects_garbage(text):
    with pytest.raises(ValueError, match=r".+"):
        parse(text)


def test_flag_cache_tracks_file(tmp_path: Path):
    path = config_path(tmp_path)
    cache = FlagCache(path)
    assert cache.get() == DEFAULTS  # missing file

    path.parent.mkdir(parents=True)
    path.write_text("[paste]\nintercept = true\n")
    assert cache.get().intercept_paste

    path.write_text("[paste]\nintercept = false\n")
    st = path.stat()
    os.utime(path, ns=(st.st_atime_ns, st.st_mtime_ns + 1_000_000))
    assert not cache.get().intercept_paste

    path.write_text("garbage")
    os.utime(path, ns=(st.st_atime_ns, st.st_mtime_ns + 2_000_000))
    assert cache.get() == DEFAULTS  # parse error -> off, logged

    path.unlink()
    assert cache.get() == DEFAULTS


# --- decide -----------------------------------------------------------------

GO = PasteContext(
    enabled=True,
    text_focus=False,
    has_slot=True,
    loading=False,
    dest_path="/home/u/Documents",
    clipboard_local=True,
    has_file_list=True,
    mode="copy",
)


def test_intercepts_when_everything_is_known():
    assert decide(GO) == Intercept(Operation.COPY, "/home/u/Documents")
    assert decide(replace(GO, mode="cut")) == Intercept(
        Operation.MOVE, "/home/u/Documents"
    )


@pytest.mark.parametrize(
    "change",
    [
        {"enabled": False},
        {"text_focus": True},
        {"has_slot": False},
        {"loading": True},
        {"dest_path": None},
        {"clipboard_local": False},
        {"has_file_list": False},
        {"mode": None},
    ],
)
def test_any_unknown_passes_through(change):
    assert isinstance(decide(replace(GO, **change)), Passthrough)


# --- parsers ----------------------------------------------------------------


def test_parse_copied_files():
    assert parse_copied_files("cut\nfile:///a\nfile:///b c\n") == (
        "cut",
        ["file:///a", "file:///b c"],
    )
    assert parse_copied_files("copy\r\nfile:///a") == ("copy", ["file:///a"])
    assert parse_copied_files("") == (None, [])
    assert parse_copied_files("file:///a") == (None, [])


def test_parse_uri_list():
    text = "# comment\r\nfile:///a\r\n\r\nfile:///b%20c\r\n"
    assert parse_uri_list(text) == ["file:///a", "file:///b%20c"]
