#!/usr/bin/env bash
# Install (or with --uninstall, remove) nautilus-flash for the current user.
#
#   $BINDIR (~/.local/bin)            nautilus-flash, flash-copy
#   $DATA/dbus-1/services             D-Bus activation file
#   $DATA/applications                .desktop (NoDisplay, DBusActivatable)
#   $DATA/nautilus-python/extensions  nautilus_flash.py + nautilus_flash_ext/
#
# Restart Nautilus afterwards (`nautilus -q`). Touches nothing else.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
APP_ID=io.github.nautilus_flash.Flash
BINDIR=${BINDIR:-$HOME/.local/bin}
DATA=${XDG_DATA_HOME:-$HOME/.local/share}
SERVICES=$DATA/dbus-1/services
APPS=$DATA/applications
EXT=$DATA/nautilus-python/extensions
PKG=nautilus_flash_ext

log() { printf '%s\n' "$*" >&2; }

remove_spike() {
	local spike=$EXT/flash_spike.py
	if [[ -L $spike && $(readlink -f "$spike") == "$ROOT"/* ]]; then
		rm -- "$spike"
		log "removed Phase 0 spike link $spike"
	fi
}

uninstall() {
	rm -f -- "$BINDIR/nautilus-flash" "$BINDIR/flash-copy" \
		"$SERVICES/$APP_ID.service" "$APPS/$APP_ID.desktop" \
		"$EXT/nautilus_flash.py"
	rm -rf -- "${EXT:?}/$PKG"
	remove_spike
	log "uninstalled; restart Nautilus with: nautilus -q"
}

install_all() {
	log "building release binaries"
	cargo build --release --locked --manifest-path "$ROOT/Cargo.toml" \
		-p flash-ui -p flash-cli

	"$ROOT/packaging/stage.sh" --bindir "$BINDIR" --datadir "$DATA"
	remove_spike

	log "installed to $BINDIR and $DATA"
	log "Ctrl+V takeover is off; enable with [paste] intercept = true in"
	log "  ${XDG_CONFIG_HOME:-$HOME/.config}/nautilus-flash/extension.ini"
	log "restart Nautilus with: nautilus -q"
}

case ${1:-} in
--uninstall) uninstall ;;
"") install_all ;;
*)
	log "usage: $0 [--uninstall]"
	exit 2
	;;
esac
