#!/usr/bin/env bash
# Inside archlinux:latest as root: build the .pkg.tar.zst from TARBALL into OUTDIR.
set -euo pipefail
tarball=$(realpath "${1:?usage: build-arch.sh TARBALL OUTDIR}")
outdir=$(realpath -m "${2:?usage: build-arch.sh TARBALL OUTDIR}")
src=$(dirname "$(realpath "$0")")/..

pacman -Syu --noconfirm --needed base-devel
# shellcheck source=/dev/null disable=SC2154
(source "$src/arch/PKGBUILD" && pacman -S --noconfirm --needed "${depends[@]}" "${makedepends[@]}")

useradd -m builder 2>/dev/null || true
work=$(mktemp -d)
cp "$src/arch/PKGBUILD" "$tarball" "$work/"
chown -R builder: "$work"
su builder -c "cd '$work' && PKGDEST='$work/out' makepkg --nodeps --noconfirm"
mkdir -p "$outdir"
cp "$work"/out/*.pkg.tar.zst "$outdir/"
ls -l "$outdir"
