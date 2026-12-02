# nautilus-flash

A Windows-style copy dialog and a faster copy engine for GNOME Files (Nautilus).

![The copy dialog with the live throughput chart expanded](docs/screenshot.png)

Nautilus reports copies in a small popover bar and copies files one at a time.
nautilus-flash hands pastes to its own engine and shows them in a dialog
modelled on the Windows 10 one:

- percentage complete, **pause / resume** and **cancel** per operation
- an expandable **live throughput chart** with the current speed, file name,
  time remaining and items remaining
- several operations stacked in one window
- **conflict** prompts (Skip / Keep Both / Replace, optionally "for all
  conflicts") and **error** prompts (Skip / Retry / Cancel Operation)

## Why it is faster

- **Reflinks** (`FICLONE`) on btrfs, XFS and bcachefs: same-filesystem copies
  share extents and finish almost instantly.
- **`copy_file_range`** everywhere else, so data stays in the kernel (and is
  offloaded server-side on NFS/SMB where supported); `pread`/`pwrite` fallback.
- **Parallel workers** sized per device (1 for rotational disks, up to 8 for
  SSD/NVMe) — the big win for trees of many small files.
- **Same-filesystem moves** are a single `renameat2`, no data copied.
- **Sparse files** keep their holes (`SEEK_DATA` / `SEEK_HOLE`).
- **Honest progress**: write-behind flushing (`sync_file_range`) bounds dirty
  data per worker, so the chart shows real device speed and a USB copy does not
  sit at 100% while the kernel drains its cache.

A single large file between two different disks is limited by the slower
device either way; gains there are small.

## Install

### Arch Linux (AUR)

```sh
paru -S nautilus-flash      # or yay, or makepkg from the AUR
```

### Ubuntu 26.04, Fedora 45, Arch (prebuilt)

Download the package for your distribution from the
[latest release](https://github.com/TheWeirdDev/nautilus-flash/releases/latest):

```sh
sudo apt install ./nautilus-flash_*_amd64.deb      # Ubuntu 26.04
sudo dnf install ./nautilus-flash-*.fc45.x86_64.rpm # Fedora 45
sudo pacman -U nautilus-flash-*-x86_64.pkg.tar.zst  # Arch Linux
```

Then restart Nautilus:

```sh
nautilus -q
```

### From source (per user)

Needs Rust ≥ 1.92, GTK ≥ 4.14, libadwaita ≥ 1.6 and nautilus-python.

```sh
scripts/install.sh              # builds and installs into ~/.local
scripts/install.sh --uninstall
```

## Usage

Right-click inside a folder → **Paste with Flash**, or select files →
**Copy to… with Flash** / **Move to… with Flash**.

### Ctrl+V takeover (opt-in)

To route **Ctrl+V** and **Shift+Insert** in Nautilus to nautilus-flash, create
`~/.config/nautilus-flash/extension.ini`:

```ini
[paste]
intercept = true
```

The file is re-read on change; no restart needed. Pastes that nautilus-flash
does not take (a remote folder or files, a clipboard without files or copied
from another app, a focused text field, a folder still loading) go to Nautilus
unchanged, as does any internal failure.

### Command line

```sh
nautilus-flash copy|move DEST SOURCE...    # opens the dialog
flash-copy [options] SOURCE... DEST_DIR    # headless; see flash-copy --help
```

### Environment

| Variable | Effect |
|---|---|
| `FLASH_LOG` | Log filter, e.g. `debug` (default `info`). Extension log: `~/.local/state/nautilus-flash/extension.log` |
| `FLASH_LIMIT_MIBPS` | Bandwidth limit in MiB/s — for watching the dialog on fast disks |

## How it works

nautilus-python extensions run inside the Nautilus process, but Nautilus has no
API for its file operations. The extension adds menu items through the public
API and, for the takeover, attaches a capture-phase key controller to each
Nautilus window. On a paste it reads the clipboard without blocking Nautilus'
main thread and sends the request over D-Bus (`org.gtk.Actions`) to the
`nautilus-flash` app, which D-Bus activation starts on demand. Drag and drop is
not intercepted.

```
crates/flash-core   copy engine (no GTK)
crates/flash-ui     the dialog app: nautilus-flash
crates/flash-cli    headless front-end: flash-copy
extension/          nautilus-python extension
data/               D-Bus service and .desktop templates
packaging/          Arch, Debian/Ubuntu and Fedora packaging
```

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
cd extension && uv run pytest && uv run ruff check && uv run pyright
```

### Releasing

Bump the version in the three `crates/*/Cargo.toml`, `packaging/arch/PKGBUILD`,
`packaging/fedora/nautilus-flash.spec` and `packaging/debian/changelog`
(`packaging/check-version.sh` verifies they agree), then push a `vX.Y.Z` tag.
The [Release workflow](.github/workflows/release.yml) builds the Arch, Ubuntu
26.04 and Fedora 45 packages in their distro containers and publishes them with
the source tarball and `SHA256SUMS`.

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).
