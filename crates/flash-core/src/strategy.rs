//! File data transfer: reflink -> `copy_file_range` -> pread/pwrite.

use std::fs::File;
use std::io::{self, SeekFrom as StdSeekFrom};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;

use rustix::fs::{Advice, FallocateFlags, SeekFrom};
use rustix::io::Errno;

use crate::control::Control;
use crate::error::CopyError;
use crate::options::{CopyOptions, DataStrategy};
use crate::pacer::Pacer;
use crate::progress::Progress;
use crate::writeback::{SMALL_FILE, WriteBehind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Empty,
    Reflink,
    CopyFileRange,
    ReadWrite,
}

/// Per-worker state threaded through one file's data copy.
pub struct DataCtx<'a> {
    pub opts: &'a CopyOptions,
    pub control: &'a Control,
    pub progress: &'a Progress,
    pub writeback: &'a mut WriteBehind,
    /// Lazily grown; only the pread/pwrite path uses it.
    pub buf: &'a mut Vec<u8>,
    /// Per-file id for write-back coalescing.
    pub token: u64,
    /// Bytes this attempt reported to `progress` (rolled back on failure).
    pub reported: u64,
    /// Source devices on which reflink already failed during this run
    /// (the destination filesystem is fixed per run). Avoids one failing
    /// ioctl per file on filesystems without reflink.
    pub no_reflink: &'a mut Vec<u64>,
    /// Run-wide bandwidth limiter, if a limit is set.
    pub pacer: Option<&'a Pacer>,
}

impl DataCtx<'_> {
    fn report(&mut self, n: u64) {
        self.progress.add_bytes(n);
        self.reported += n;
    }
}

/// errnos meaning "this mechanism is unavailable here", not "the copy failed".
fn is_unsupported(e: Errno) -> bool {
    matches!(
        e,
        Errno::OPNOTSUPP
            | Errno::XDEV
            | Errno::NOSYS
            | Errno::INVAL
            | Errno::NOTTY
            | Errno::BADF
            | Errno::PERM
    )
}

/// Copies all data of `src` into the empty `dst`. Returns the mechanism used.
pub fn copy_data(
    src: &File,
    dst: &File,
    src_path: &Path,
    dst_path: &Path,
    ctx: &mut DataCtx<'_>,
) -> Result<Method, CopyError> {
    let meta = src
        .metadata()
        .map_err(|e| CopyError::io("stat", src_path, e))?;
    let len = meta.len();
    if len == 0 {
        return Ok(Method::Empty);
    }

    let src_dev = meta.dev();
    if ctx.opts.reflink
        && ctx.opts.strategy == DataStrategy::Auto
        && !ctx.no_reflink.contains(&src_dev)
    {
        match rustix::fs::ioctl_ficlone(dst, src) {
            Ok(()) => {
                ctx.report(len);
                return Ok(Method::Reflink);
            }
            Err(e) if is_unsupported(e) => {
                tracing::debug!(errno = %e, src_dev, "reflink unavailable; not retrying for this device");
                ctx.no_reflink.push(src_dev);
            }
            Err(e) => {
                // Unexpected but harmless: the destination is still empty.
                tracing::debug!(errno = %e, path = %dst_path.display(), "reflink failed, falling back");
            }
        }
    }

    let small = len < SMALL_FILE;
    if !small {
        if let Err(e) = rustix::fs::fadvise(src, 0, None, Advice::Sequential) {
            tracing::trace!(errno = %e, "fadvise unsupported");
        }
    }

    let sparse = meta.blocks().saturating_mul(512) < len;
    let segments = if sparse {
        data_segments(src, len).map_err(|e| CopyError::io("seek data", src_path, e))?
    } else {
        if !small && ctx.opts.preallocate {
            preallocate(dst, len, dst_path)?;
        }
        vec![(0, len)]
    };

    let mut use_cfr = ctx.opts.strategy == DataStrategy::Auto;
    let mut used_rw = false;
    let mut prev_end = 0;
    for (start, end) in segments {
        // Holes are "done" without I/O; count them so progress reaches 100%.
        ctx.report(start - prev_end);
        let range = Range {
            start,
            end,
            file_len: len,
        };
        copy_range(
            src,
            dst,
            range,
            src_path,
            dst_path,
            &mut use_cfr,
            &mut used_rw,
            ctx,
        )?;
        prev_end = end;
    }
    ctx.report(len - prev_end);
    if sparse {
        // Trailing hole: extend to the logical size without writing zeros.
        dst.set_len(len)
            .map_err(|e| CopyError::io("truncate", dst_path, e))?;
    }
    Ok(if used_rw {
        Method::ReadWrite
    } else {
        Method::CopyFileRange
    })
}

/// Reserve space up front: fails fast on ENOSPC and reduces fragmentation.
fn preallocate(dst: &File, len: u64, dst_path: &Path) -> Result<(), CopyError> {
    match rustix::fs::fallocate(dst, FallocateFlags::empty(), 0, len) {
        Ok(()) => Ok(()),
        Err(Errno::NOSPC) => Err(CopyError::io("allocate space", dst_path, Errno::NOSPC)),
        Err(e) => {
            tracing::trace!(errno = %e, "fallocate unsupported");
            Ok(())
        }
    }
}

/// `[start, end)` ranges holding data, via `SEEK_DATA` / `SEEK_HOLE`.
fn data_segments(src: &File, len: u64) -> io::Result<Vec<(u64, u64)>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < len {
        let start = match rustix::fs::seek(src, SeekFrom::Data(pos)) {
            Ok(s) => s,
            Err(Errno::NXIO) => break, // only a hole remains
            Err(Errno::INVAL) if out.is_empty() => return Ok(vec![(0, len)]), // fs lacks SEEK_DATA
            Err(e) => return Err(e.into()),
        };
        let end = rustix::fs::seek(src, SeekFrom::Hole(start))?.min(len);
        if end > start {
            out.push((start, end));
        }
        pos = end;
    }
    // Restore the cursor; offsets are explicit everywhere else, but be tidy.
    let mut handle = src;
    io::Seek::seek(&mut handle, StdSeekFrom::Start(0))?;
    Ok(out)
}

/// A data segment `[start, end)` of a file of `file_len` bytes.
#[derive(Clone, Copy)]
struct Range {
    start: u64,
    end: u64,
    file_len: u64,
}

#[allow(clippy::too_many_arguments)]
fn copy_range(
    src: &File,
    dst: &File,
    Range {
        start,
        end,
        file_len,
    }: Range,
    src_path: &Path,
    dst_path: &Path,
    use_cfr: &mut bool,
    used_rw: &mut bool,
    ctx: &mut DataCtx<'_>,
) -> Result<(), CopyError> {
    let chunk = ctx
        .pacer
        .map_or(ctx.opts.chunk_size, |p| {
            ctx.opts.chunk_size.min(p.chunk_hint())
        })
        .max(64 * 1024);
    let mut off = start;
    while off < end {
        ctx.control.checkpoint()?;
        let want = usize::try_from(end - off).unwrap_or(usize::MAX).min(chunk);
        let n = if *use_cfr {
            // Explicit offsets: no shared file-position state, and segments
            // of sparse files need no seeks.
            let (mut off_in, mut off_out) = (off, off);
            match rustix::fs::copy_file_range(src, Some(&mut off_in), dst, Some(&mut off_out), want)
            {
                Ok(n) => n,
                Err(e) if is_unsupported(e) => {
                    tracing::debug!(errno = %e, "copy_file_range unavailable, using pread/pwrite");
                    *use_cfr = false;
                    continue;
                }
                Err(e) => return Err(CopyError::io("copy_file_range", src_path, e)),
            }
        } else {
            *used_rw = true;
            rw_chunk(src, dst, off, want, src_path, dst_path, ctx.buf)?
        };
        if n == 0 {
            // EOF before the size we stat'ed: the source shrank under us.
            return Err(CopyError::SourceChanged {
                path: src_path.to_path_buf(),
            });
        }
        let n = n as u64;
        ctx.report(n);
        if let Some(p) = ctx.pacer {
            p.pace(n, ctx.control)?;
        }
        ctx.writeback
            .wrote(dst, ctx.token, file_len, off, off + n)
            .map_err(|e| CopyError::io("write-back", dst_path, e))?;
        off += n;
    }
    Ok(())
}

fn rw_chunk(
    src: &File,
    dst: &File,
    off: u64,
    want: usize,
    src_path: &Path,
    dst_path: &Path,
    buf: &mut Vec<u8>,
) -> Result<usize, CopyError> {
    if buf.len() < want {
        buf.resize(want, 0);
    }
    let mut filled = 0;
    while filled < want {
        match src.read_at(&mut buf[filled..want], off + filled as u64) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(CopyError::io("read", src_path, e)),
        }
    }
    dst.write_all_at(&buf[..filled], off)
        .map_err(|e| CopyError::io("write", dst_path, e))?;
    Ok(filled)
}
