#!/usr/bin/env bash
# Lay out an installed tree from already-built release binaries.
# Shared by scripts/install.sh and every distro package.
#
#   stage.sh [--destdir DIR] [--prefix P] [--bindir B] [--datadir D] [--build-dir T]
#
# Defaults: --prefix /usr, --bindir PREFIX/bin, --datadir PREFIX/share,
# --build-dir <repo>/target/release. --destdir is prepended to every installed
# path but not to paths written into the files (the D-Bus Exec= line).
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
APP_ID=io.github.nautilus_flash.Flash
PKG=nautilus_flash_ext
BINARIES=(nautilus-flash flash-copy)

die() {
	printf 'stage.sh: %s\n' "$*" >&2
	exit 2
}

destdir='' prefix=/usr bindir='' datadir='' build_dir=$ROOT/target/release
while (($#)); do
	(($# >= 2)) || die "missing value for $1"
	case $1 in
	--destdir) destdir=$2 ;;
	--prefix) prefix=$2 ;;
	--bindir) bindir=$2 ;;
	--datadir) datadir=$2 ;;
	--build-dir) build_dir=$2 ;;
	*) die "unknown option $1" ;;
	esac
	shift 2
done
bindir=${bindir:-$prefix/bin}
datadir=${datadir:-$prefix/share}
[[ $bindir == /* && $datadir == /* ]] || die "bindir/datadir must be absolute"

for b in "${BINARIES[@]}"; do
	[[ -x $build_dir/$b ]] || die "$build_dir/$b not built (cargo build --release)"
done

render() { # template dest
	local tmp
	tmp=$(mktemp)
	sed "s|@BINDIR@|$bindir|g" "$1" >"$tmp"
	install -Dm644 "$tmp" "$2"
	rm -f -- "$tmp"
}

for b in "${BINARIES[@]}"; do
	install -Dm755 "$build_dir/$b" "$destdir$bindir/$b"
done

render "$ROOT/data/$APP_ID.service.in" "$destdir$datadir/dbus-1/services/$APP_ID.service"
render "$ROOT/data/$APP_ID.desktop.in" "$destdir$datadir/applications/$APP_ID.desktop"

ext=$destdir$datadir/nautilus-python/extensions
rm -rf -- "${ext:?}/$PKG" # drop modules removed since the last install
install -Dm644 "$ROOT/extension/nautilus_flash.py" "$ext/nautilus_flash.py"
for f in "$ROOT/extension/$PKG"/*.py; do
	install -Dm644 "$f" "$ext/$PKG/$(basename "$f")"
done

printf 'stage.sh: staged into %s (bindir=%s datadir=%s)\n' \
	"${destdir:-/}" "$bindir" "$datadir" >&2
