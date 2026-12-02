#!/usr/bin/env bash
# Inside fedora:45 as root: build the .rpm from TARBALL into OUTDIR.
set -euo pipefail
tarball=$(realpath "${1:?usage: build-fedora.sh TARBALL OUTDIR}")
outdir=$(realpath -m "${2:?usage: build-fedora.sh TARBALL OUTDIR}")
spec=$(dirname "$(realpath "$0")")/../fedora/nautilus-flash.spec

dnf install -y rpm-build 'dnf-command(builddep)'
dnf builddep -y "$spec"
top=$(mktemp -d)
mkdir -p "$top/SOURCES"
cp "$tarball" "$top/SOURCES/"
rpmbuild -bb --define "_topdir $top" "$spec"
mkdir -p "$outdir"
find "$top/RPMS" -name '*.rpm' -exec cp {} "$outdir/" \;
ls -l "$outdir"
