#!/usr/bin/env bash
# Create OUTDIR/nautilus-flash-VERSION.tar.gz from a git tree (default HEAD).
# `--worktree` archives the index + tracked changes instead (local testing).
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
outdir=${1:?usage: dist.sh OUTDIR [--worktree | REF]}
ref=${2:-HEAD}
if [[ $ref == --worktree ]]; then
	ref=$(git -C "$ROOT" stash create)
	ref=${ref:-HEAD}
fi

version=$("$ROOT/packaging/check-version.sh")
name=nautilus-flash-$version
mkdir -p "$outdir"
git -C "$ROOT" archive --format=tar.gz --prefix="$name/" -o "$outdir/$name.tar.gz" "$ref"
printf '%s\n' "$outdir/$name.tar.gz"
