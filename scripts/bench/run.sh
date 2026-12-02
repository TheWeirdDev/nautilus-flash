#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Benchmarks flash-copy against cp and a Nautilus-equivalent GIO loop.
#
# Fixtures are generated under $BENCH_DIR (default: ./bench-data, on the same
# filesystem as the project) and removed afterwards. Every timed command ends
# with `sync`, so all tools are measured to "data on the device" — otherwise
# page-cache-only copies look artificially fast.
#
# usage: scripts/bench/run.sh [BENCH_DIR]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BENCH_DIR="${1:-$ROOT/bench-data}"
FLASH="$ROOT/target/release/flash-copy"
GIO_TREE="$ROOT/scripts/bench/gio_copy_tree.py"
BIG_MIB="${BIG_MIB:-1024}"
SMALL_COUNT="${SMALL_COUNT:-10000}"
RUNS="${RUNS:-5}"

log() { printf '\n== %s\n' "$*" >&2; }

cleanup() {
    log "removing $BENCH_DIR"
    rm -rf -- "$BENCH_DIR"
}

[[ -x "$FLASH" ]] || { echo "build first: cargo build --release -p flash-cli" >&2; exit 1; }
command -v hyperfine >/dev/null || { echo "hyperfine not found" >&2; exit 1; }
[[ ! -e "$BENCH_DIR" ]] || { echo "$BENCH_DIR exists; refusing to overwrite" >&2; exit 1; }
trap cleanup EXIT

mkdir -p "$BENCH_DIR/src-big" "$BENCH_DIR/src-small" "$BENCH_DIR/out"
log "generating ${BIG_MIB} MiB file"
head -c "$((BIG_MIB * 1024 * 1024))" /dev/urandom > "$BENCH_DIR/src-big/big.bin"
log "generating $SMALL_COUNT x 4 KiB files in 100 dirs"
python3 -I - "$BENCH_DIR/src-small" "$SMALL_COUNT" <<'EOF'
import os, sys
root, count = sys.argv[1], int(sys.argv[2])
blob = os.urandom(4096)
for i in range(count):
    d = os.path.join(root, f"d{i % 100:03d}")
    os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, f"f{i:05d}.bin"), "wb") as f:
        f.write(blob)
EOF
sync

OUT="$BENCH_DIR/out"
# The settle period matters: right after deleting a previous 1 GiB output,
# the drive is still busy (discard / write-back) and whichever command runs
# next pays for it. Without it, results depend on command order.
PREP="rm -rf -- '$OUT' && mkdir -p '$OUT' && sync && sleep 1"

bench() { # name, source, extra hyperfine commands...
    local name="$1" src="$2"
    log "$name"
    hyperfine --shell=default --runs "$RUNS" --warmup 1 --prepare "$PREP" \
        --export-markdown "$BENCH_DIR/../bench-$name.md" \
        -n "cp -r" "cp -r '$src' '$OUT' && sync" \
        -n "gio (nautilus loop)" "python3 -I '$GIO_TREE' '$src' '$OUT' && sync" \
        -n "flash w=1" "'$FLASH' --workers 1 '$src' '$OUT' && sync" \
        -n "flash auto" "'$FLASH' '$src' '$OUT' && sync" \
        -n "flash auto, flush=none" "'$FLASH' --flush none '$src' '$OUT' && sync" \
        -n "flash auto, preallocate" "'$FLASH' --preallocate '$src' '$OUT' && sync"
}

bench big "$BENCH_DIR/src-big"
bench small "$BENCH_DIR/src-small"
