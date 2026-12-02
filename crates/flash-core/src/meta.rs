//! Metadata preservation: mode, timestamps, extended attributes.
//!
//! Failures here never abort a copy (the data is intact); they are returned
//! as warnings for the report and logged.

use std::ffi::CStr;
use std::fs::File;
use std::path::Path;

use rustix::fs::{AtFlags, CWD, Mode, Timespec, Timestamps, XattrFlags};
use rustix::io::Errno;

use crate::error::CopyError;
use crate::plan::Meta;

fn timestamps(meta: &Meta) -> Timestamps {
    Timestamps {
        last_access: Timespec {
            tv_sec: meta.atime.0,
            tv_nsec: meta.atime.1,
        },
        last_modification: Timespec {
            tv_sec: meta.mtime.0,
            tv_nsec: meta.mtime.1,
        },
    }
}

/// Per-worker memo so an xattr-less destination (vfat, exfat, some FUSE)
/// produces one warning, not one per file.
#[derive(Debug, Default)]
pub struct XattrState {
    unsupported: bool,
}

/// Apply mode, xattrs and times to a freshly written file (times last, since
/// setting xattrs can bump ctime but must not disturb mtime).
pub fn apply_file(
    dst: &File,
    src: &File,
    meta: &Meta,
    preserve_xattrs: bool,
    xattrs: &mut XattrState,
    dst_path: &Path,
    warnings: &mut Vec<CopyError>,
) {
    if let Err(e) = rustix::fs::fchmod(dst, Mode::from_raw_mode(meta.mode)) {
        warnings.push(CopyError::io("set permissions", dst_path, e));
    }
    if preserve_xattrs && !xattrs.unsupported {
        if let Err(e) = copy_xattrs(src, dst) {
            if matches!(e, Errno::OPNOTSUPP | Errno::NOSYS) {
                xattrs.unsupported = true;
                tracing::info!(path = %dst_path.display(), "destination has no xattr support; not preserving xattrs");
            }
            warnings.push(CopyError::io("copy extended attributes", dst_path, e));
        }
    }
    if let Err(e) = rustix::fs::futimens(dst, &timestamps(meta)) {
        warnings.push(CopyError::io("set timestamps", dst_path, e));
    }
}

/// Mode + times for a directory (after its contents are written).
pub fn apply_dir(path: &Path, meta: &Meta, warnings: &mut Vec<CopyError>) {
    if let Err(e) = rustix::fs::chmodat(CWD, path, Mode::from_raw_mode(meta.mode), AtFlags::empty())
    {
        warnings.push(CopyError::io("set permissions", path, e));
    }
    if let Err(e) = rustix::fs::utimensat(CWD, path, &timestamps(meta), AtFlags::empty()) {
        warnings.push(CopyError::io("set timestamps", path, e));
    }
}

/// Times for a symlink itself (its mode is meaningless on Linux).
pub fn apply_link(path: &Path, meta: &Meta, warnings: &mut Vec<CopyError>) {
    if let Err(e) = rustix::fs::utimensat(CWD, path, &timestamps(meta), AtFlags::SYMLINK_NOFOLLOW) {
        warnings.push(CopyError::io("set timestamps", path, e));
    }
}

/// Size probe: an empty buffer makes the xattr syscalls return the needed length.
fn probe() -> &'static mut [u8] {
    &mut []
}

fn copy_xattrs(src: &File, dst: &File) -> Result<(), Errno> {
    let size = rustix::fs::flistxattr(src, probe())?;
    if size == 0 {
        return Ok(());
    }
    let mut names = vec![0u8; size];
    let n = rustix::fs::flistxattr(src, &mut names[..])?;
    let mut value = Vec::new();
    let mut first_err = None;
    for raw in names[..n].split_inclusive(|&b| b == 0) {
        let Ok(name) = CStr::from_bytes_with_nul(raw) else {
            continue;
        };
        let result = (|| {
            let len = rustix::fs::fgetxattr(src, name, probe())?;
            value.resize(len, 0);
            let got = rustix::fs::fgetxattr(src, name, &mut value[..])?;
            rustix::fs::fsetxattr(dst, name, &value[..got], XattrFlags::empty())
        })();
        if let Err(e) = result {
            tracing::debug!(name = ?name, errno = %e, "xattr not copied");
            first_err.get_or_insert(e);
        }
    }
    first_err.map_or(Ok(()), Err)
}
