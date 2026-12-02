#!/usr/bin/env bash
# Verify every version declaration agrees (and matches $1, e.g. a tag's
# version, when given). Prints the version on success.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

field() { # file sed-expression
	local v
	v=$(sed -nE "$2" "$ROOT/$1" | head -n1)
	[[ -n $v ]] || {
		printf 'check-version: no version found in %s\n' "$1" >&2
		exit 2
	}
	printf '%s\t%s\n' "$1" "$v"
}

versions=$(
	for c in flash-core flash-cli flash-ui; do
		field "crates/$c/Cargo.toml" 's/^version = "([^"]+)"/\1/p'
	done
	field packaging/arch/PKGBUILD 's/^pkgver=(.+)$/\1/p'
	field packaging/fedora/nautilus-flash.spec 's/^Version:[[:space:]]+(.+)$/\1/p'
	field packaging/debian/changelog '1s/^[^ ]+ \(([^-)]+)-[^)]+\).*/\1/p'
)

expected=${1:-$(head -n1 <<<"$versions" | cut -f2)}
mismatched=$(awk -F'\t' -v want="$expected" '$2 != want' <<<"$versions")
if [[ -n $mismatched ]]; then
	printf 'check-version: expected %s, but:\n%s\n' "$expected" "$mismatched" >&2
	exit 1
fi
printf '%s\n' "$expected"
