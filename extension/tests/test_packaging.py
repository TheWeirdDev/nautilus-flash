"""packaging/stage.sh and packaging/check-version.sh (shared by all packages)."""

from __future__ import annotations

import configparser
import os
import re
import shutil
import subprocess
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
STAGE = REPO / "packaging" / "stage.sh"
CHECK_VERSION = REPO / "packaging" / "check-version.sh"
APP_ID = "io.github.nautilus_flash.Flash"
BINARIES = ("nautilus-flash", "flash-copy")

pytestmark = pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")


def _run(*args: str | Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(  # noqa: S603
        [str(a) for a in args], capture_output=True, text=True, check=False
    )


@pytest.fixture
def build_dir(tmp_path: Path) -> Path:
    out = tmp_path / "build"
    out.mkdir()
    for name in BINARIES:
        binary = out / name
        binary.write_text("#!/bin/sh\n")
        binary.chmod(0o755)
    return out


def _tree(root: Path) -> set[str]:
    return {
        str(p.relative_to(root))
        for p in root.rglob("*")
        if p.is_file() and "__pycache__" not in p.parts
    }


def test_stage_lays_out_system_tree(tmp_path: Path, build_dir: Path) -> None:
    dest = tmp_path / "pkg"
    proc = _run(STAGE, "--destdir", dest, "--prefix", "/usr", "--build-dir", build_dir)
    assert proc.returncode == 0, proc.stderr

    ext_modules = {
        f"usr/share/nautilus-python/extensions/nautilus_flash_ext/{p.name}"
        for p in (REPO / "extension" / "nautilus_flash_ext").glob("*.py")
    }
    assert _tree(dest) == {
        "usr/bin/nautilus-flash",
        "usr/bin/flash-copy",
        f"usr/share/dbus-1/services/{APP_ID}.service",
        f"usr/share/applications/{APP_ID}.desktop",
        "usr/share/nautilus-python/extensions/nautilus_flash.py",
        *ext_modules,
    }
    for name in BINARIES:
        assert os.access(dest / "usr/bin" / name, os.X_OK)


def test_stage_writes_real_paths_without_destdir(
    tmp_path: Path, build_dir: Path
) -> None:
    dest = tmp_path / "pkg"
    proc = _run(STAGE, "--destdir", dest, "--build-dir", build_dir)
    assert proc.returncode == 0, proc.stderr

    service = configparser.ConfigParser(interpolation=None)
    service.read(dest / f"usr/share/dbus-1/services/{APP_ID}.service")
    assert service["D-BUS Service"]["Name"] == APP_ID
    assert service["D-BUS Service"]["Exec"] == (
        "/usr/bin/nautilus-flash --gapplication-service"
    )

    desktop = configparser.ConfigParser(interpolation=None)
    desktop.optionxform = str  # type: ignore[assignment,method-assign]
    desktop.read(dest / f"usr/share/applications/{APP_ID}.desktop")
    entry = desktop["Desktop Entry"]
    assert entry["Exec"] == "/usr/bin/nautilus-flash"
    assert entry["DBusActivatable"] == "true"
    assert (
        str(tmp_path)
        not in (dest / f"usr/share/applications/{APP_ID}.desktop").read_text()
    )


def test_stage_split_bindir_and_datadir(tmp_path: Path, build_dir: Path) -> None:
    """The layout scripts/install.sh uses for ~/.local."""
    root = tmp_path / "home"
    bindir, datadir = root / "bin", root / "share"
    proc = _run(
        STAGE, "--bindir", bindir, "--datadir", datadir, "--build-dir", build_dir
    )
    assert proc.returncode == 0, proc.stderr
    assert (bindir / "nautilus-flash").is_file()
    service = (datadir / f"dbus-1/services/{APP_ID}.service").read_text()
    assert f"Exec={bindir}/nautilus-flash --gapplication-service" in service


def test_stage_drops_stale_extension_modules(tmp_path: Path, build_dir: Path) -> None:
    dest = tmp_path / "pkg"
    stale = dest / "usr/share/nautilus-python/extensions/nautilus_flash_ext/gone.py"
    stale.parent.mkdir(parents=True)
    stale.write_text("")
    proc = _run(STAGE, "--destdir", dest, "--build-dir", build_dir)
    assert proc.returncode == 0, proc.stderr
    assert not stale.exists()


@pytest.mark.parametrize(
    "args",
    [
        ("--bogus", "x"),
        ("--destdir",),
        ("--bindir", "relative/bin"),
    ],
)
def test_stage_rejects_bad_arguments(
    tmp_path: Path, build_dir: Path, args: tuple[str, ...]
) -> None:
    proc = _run(STAGE, "--build-dir", build_dir, "--destdir", tmp_path, *args)
    assert proc.returncode == 2
    assert "stage.sh:" in proc.stderr


def test_stage_requires_built_binaries(tmp_path: Path) -> None:
    proc = _run(STAGE, "--destdir", tmp_path / "pkg", "--build-dir", tmp_path)
    assert proc.returncode == 2
    assert "not built" in proc.stderr
    assert not (tmp_path / "pkg").exists()


def _cargo_version() -> str:
    text = (REPO / "crates/flash-ui/Cargo.toml").read_text()
    match = re.search(r'^version = "([^"]+)"', text, re.MULTILINE)
    assert match is not None
    return match.group(1)


def test_package_versions_agree_with_cargo() -> None:
    proc = _run(CHECK_VERSION)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout.strip() == _cargo_version()


def test_version_check_accepts_matching_tag() -> None:
    proc = _run(CHECK_VERSION, _cargo_version())
    assert proc.returncode == 0, proc.stderr


def test_version_check_rejects_other_tag() -> None:
    proc = _run(CHECK_VERSION, "999.0.0")
    assert proc.returncode == 1
    for declared in (
        "crates/flash-ui/Cargo.toml",
        "packaging/arch/PKGBUILD",
        "packaging/fedora/nautilus-flash.spec",
        "packaging/debian/changelog",
    ):
        assert declared in proc.stderr
