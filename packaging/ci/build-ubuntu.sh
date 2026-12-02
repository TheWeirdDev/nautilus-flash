#!/usr/bin/env bash
# Inside ubuntu:26.04 as root: build the .deb from TARBALL into OUTDIR.
set -euo pipefail
tarball=$(realpath "${1:?usage: build-ubuntu.sh TARBALL OUTDIR}")
outdir=$(realpath -m "${2:?usage: build-ubuntu.sh TARBALL OUTDIR}")
export DEBIAN_FRONTEND=noninteractive

work=$(mktemp -d)
tar -xzf "$tarball" -C "$work"
srcdir=$(find "$work" -mindepth 1 -maxdepth 1 -type d)
cp -r "$srcdir/packaging/debian" "$srcdir/debian"

apt-get update -q
apt-get install -y -q --no-install-recommends ca-certificates dpkg-dev
apt-get build-dep -y -q "$srcdir"
(cd "$srcdir" && dpkg-buildpackage -b -us -uc)
mkdir -p "$outdir"
cp "$work"/*.deb "$outdir/"
ls -l "$outdir"
