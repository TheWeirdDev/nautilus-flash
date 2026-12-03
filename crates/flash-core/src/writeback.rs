//! Bounded write-back ("honest progress").
//!
//! The page cache lets `write` return long before data reaches the device, so
//! naive progress hits 100% and then the final `close`/unmount stalls for
//! minutes on USB sticks. Each worker owns a [`WriteBehind`] that:
//!  * large files: starts asynchronous write-back per completed chunk and
//!    waits for the oldest ranges once more than `window` bytes (or
//!    `MAX_IN_FLIGHT_FILES` files) are in flight;
//!  * small files (< `SMALL_FILE`): no per-file syscalls at all — bytes are
//!    counted and one `syncfs` flushes the destination once they exceed `window`.
//!
//! Dirty data per worker is therefore bounded by ~`window` per class, and
//! reported progress leads the device by at most that much.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};

/// `sync_file_range(2)`; not wrapped by rustix.
fn sync_file_range(
    fd: BorrowedFd<'_>,
    offset: u64,
    len: u64,
    flags: libc::c_uint,
) -> io::Result<()> {
    let offset = libc::off64_t::try_from(offset)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let len =
        libc::off64_t::try_from(len).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `fd` is a live borrowed descriptor for the duration of the call;
    // the syscall reads no user memory, and invalid ranges/flags are reported
    // via errno, never UB.
    let rc = unsafe { libc::sync_file_range(fd.as_raw_fd(), offset, len, flags) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

const START: libc::c_uint = libc::SYNC_FILE_RANGE_WRITE;
const WAIT: libc::c_uint = libc::SYNC_FILE_RANGE_WAIT_BEFORE
    | libc::SYNC_FILE_RANGE_WRITE
    | libc::SYNC_FILE_RANGE_WAIT_AFTER;

/// Below this, per-file write-back costs more than it buys.
pub const SMALL_FILE: u64 = 1024 * 1024;
/// Hard cap on duplicated descriptors held per worker.
const MAX_IN_FLIGHT_FILES: usize = 64;

type WaitFn = fn(BorrowedFd<'_>, u64, u64, libc::c_uint) -> io::Result<()>;
type SyncFsFn = fn(BorrowedFd<'_>) -> io::Result<()>;

fn syncfs(fd: BorrowedFd<'_>) -> io::Result<()> {
    rustix::fs::syncfs(fd).map_err(io::Error::from)
}

/// Data that did not reach the device, found while waiting on write-back.
#[derive(Debug)]
pub struct WriteBackFailure {
    /// The `token` passed to [`WriteBehind::wrote`] for the file whose range
    /// failed; `None` when the failure covers a whole filesystem flush
    /// (`syncfs` of batched small files) and cannot be pinned to one file.
    pub token: Option<u64>,
    pub error: io::Error,
}

struct InFlight {
    token: u64,
    file: File,
    /// Range `[from, to)` started but not yet waited for.
    from: u64,
    to: u64,
}

pub struct WriteBehind {
    window: u64,
    in_flight: VecDeque<InFlight>,
    pending_bytes: u64,
    /// Small-file bytes written since the last `syncfs`.
    small_unsynced: u64,
    /// One descriptor on the destination fs for the final small-file flush.
    small_fd: Option<File>,
    /// Set after the first ENOSYS/EINVAL etc.; the filesystem cannot do it.
    disabled: bool,
    /// Failures of files other than the one being written; see
    /// [`WriteBehind::take_failures`].
    failures: Vec<WriteBackFailure>,
    wait: WaitFn,
    syncfs: SyncFsFn,
}

impl WriteBehind {
    #[must_use]
    pub fn new(window: Option<u64>) -> Self {
        Self {
            window: window.unwrap_or(0),
            in_flight: VecDeque::new(),
            pending_bytes: 0,
            small_unsynced: 0,
            small_fd: None,
            disabled: window.is_none(),
            failures: Vec::new(),
            wait: sync_file_range,
            syncfs,
        }
    }

    /// Failures found since the last call that belong to files *other* than
    /// the one being written when they surfaced. The caller must attribute
    /// them (by token) to the right file; [`WriteBehind::wrote`] reports
    /// only the current file's own failures as `Err`.
    pub fn take_failures(&mut self) -> Vec<WriteBackFailure> {
        std::mem::take(&mut self.failures)
    }

    /// Token of the oldest file with ranges still in flight. Every token
    /// below it has either reached the device or is in
    /// [`WriteBehind::take_failures`].
    #[must_use]
    pub fn oldest_in_flight(&self) -> Option<u64> {
        self.in_flight.front().map(|f| f.token)
    }

    fn disable(&mut self, err: &io::Error) {
        tracing::warn!(error = %err, "sync_file_range unsupported here; write-behind disabled for this worker");
        self.disabled = true;
        self.in_flight.clear();
        self.pending_bytes = 0;
        self.small_unsynced = 0;
        self.small_fd = None;
    }

    /// Record that `[from, to)` of the destination `file` (total size
    /// `file_len`) was written. `token` is a per-file id unique within this
    /// worker (avoids an fstat per chunk).
    pub fn wrote(
        &mut self,
        file: &File,
        token: u64,
        file_len: u64,
        from: u64,
        to: u64,
    ) -> io::Result<()> {
        if self.disabled || to <= from {
            return Ok(());
        }
        if file_len < SMALL_FILE {
            return self.wrote_small(file, to - from);
        }
        if let Err(e) = (self.wait)(file.as_fd(), from, to - from, START) {
            self.disable(&e);
            return Ok(());
        }
        match self.in_flight.back_mut() {
            // Same file, contiguous range: extend instead of growing the ring.
            Some(last) if last.token == token && last.to == from => last.to = to,
            _ => self.in_flight.push_back(InFlight {
                token,
                file: file.try_clone()?,
                from,
                to,
            }),
        }
        self.pending_bytes += to - from;
        self.throttle(Some(token))
    }

    fn wrote_small(&mut self, file: &File, n: u64) -> io::Result<()> {
        self.small_unsynced += n;
        if self.small_fd.is_none() {
            self.small_fd = Some(file.try_clone()?);
        }
        if self.small_unsynced > self.window {
            if let Err(error) = self.flush_small(file.as_fd()) {
                // Covers every small file since the last flush, not just this one.
                tracing::error!(%error, "syncfs failed: batched small files may not be on the device");
                self.failures.push(WriteBackFailure { token: None, error });
            }
        }
        Ok(())
    }

    fn flush_small(&mut self, fd: BorrowedFd<'_>) -> io::Result<()> {
        self.small_unsynced = 0;
        (self.syncfs)(fd)
    }

    /// Wait for the oldest ranges until within the byte and file budgets.
    /// A failed range of `current` is returned as `Err`; failed ranges of
    /// other files are queued in `failures` and waiting continues.
    fn throttle(&mut self, current: Option<u64>) -> io::Result<()> {
        while self.pending_bytes > self.window || self.in_flight.len() > MAX_IN_FLIGHT_FILES {
            let Some(oldest) = self.in_flight.pop_front() else {
                self.pending_bytes = 0;
                break;
            };
            self.pending_bytes -= oldest.to - oldest.from;
            if let Err(e) = (self.wait)(
                oldest.file.as_fd(),
                oldest.from,
                oldest.to - oldest.from,
                WAIT,
            ) {
                if matches!(e.raw_os_error(), Some(libc::EIO | libc::ENOSPC)) {
                    // Real write-back failure: data did not reach the device.
                    if current == Some(oldest.token) {
                        return Err(e);
                    }
                    tracing::error!(error = %e, token = oldest.token, "write-back failed for an earlier file");
                    self.failures.push(WriteBackFailure {
                        token: Some(oldest.token),
                        error: e,
                    });
                    continue;
                }
                self.disable(&e);
                return Ok(());
            }
        }
        Ok(())
    }

    /// Wait for everything still in flight (end of a worker's run).
    /// Per-file failures land in [`WriteBehind::take_failures`]; `Err` is a
    /// failed final `syncfs`, which cannot be pinned to one file.
    pub fn drain(&mut self) -> io::Result<()> {
        if self.disabled {
            return Ok(());
        }
        let window = std::mem::replace(&mut self.window, 0);
        let result = self.throttle(None);
        self.window = window;
        result?;
        if self.small_unsynced > 0 {
            if let Some(fd) = self.small_fd.take() {
                self.flush_small(fd.as_fd())?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const BIG: u64 = SMALL_FILE * 2;

    #[test]
    fn large_files_bounded_by_bytes_and_drained() {
        let dir = tempfile::tempdir().unwrap();
        let mut wb = WriteBehind::new(Some(64 * 1024));
        for i in 0..8 {
            let mut f = File::create(dir.path().join(format!("f{i}"))).unwrap();
            f.write_all(&vec![7u8; 32 * 1024]).unwrap();
            wb.wrote(&f, i, BIG, 0, 32 * 1024).unwrap();
            assert!(wb.disabled || wb.pending_bytes <= 64 * 1024);
        }
        wb.drain().unwrap();
        assert_eq!(wb.pending_bytes, 0);
        assert!(wb.in_flight.is_empty());
    }

    #[test]
    fn large_files_bounded_by_descriptor_count() {
        let dir = tempfile::tempdir().unwrap();
        let mut wb = WriteBehind::new(Some(u64::MAX / 2));
        for i in 0..(MAX_IN_FLIGHT_FILES as u64 * 2) {
            let mut f = File::create(dir.path().join(format!("f{i}"))).unwrap();
            f.write_all(b"x").unwrap();
            wb.wrote(&f, i, BIG, 0, 1).unwrap();
            assert!(wb.in_flight.len() <= MAX_IN_FLIGHT_FILES);
        }
        wb.drain().unwrap();
    }

    #[test]
    fn small_files_hold_one_descriptor_and_batch_syncfs() {
        let dir = tempfile::tempdir().unwrap();
        let mut wb = WriteBehind::new(Some(10 * 4096));
        for i in 0..100 {
            let mut f = File::create(dir.path().join(format!("s{i}"))).unwrap();
            f.write_all(&[1u8; 4096]).unwrap();
            wb.wrote(&f, i, 4096, 0, 4096).unwrap();
            assert!(
                wb.in_flight.is_empty(),
                "small files must not enter the ring"
            );
            assert!(wb.small_unsynced <= 10 * 4096);
        }
        wb.drain().unwrap();
        assert_eq!(wb.small_unsynced, 0);
        assert!(wb.small_fd.is_none());
    }

    #[test]
    fn contiguous_ranges_coalesce() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = File::create(dir.path().join("f")).unwrap();
        f.write_all(&[1u8; 8192]).unwrap();
        let mut wb = WriteBehind::new(Some(1 << 30));
        wb.wrote(&f, 1, BIG, 0, 4096).unwrap();
        wb.wrote(&f, 1, BIG, 4096, 8192).unwrap();
        if !wb.disabled {
            assert_eq!(wb.in_flight.len(), 1);
            assert_eq!(wb.pending_bytes, 8192);
        }
    }

    fn eio_on_wait(_: BorrowedFd<'_>, _: u64, _: u64, flags: libc::c_uint) -> io::Result<()> {
        if flags == WAIT {
            Err(io::Error::from_raw_os_error(libc::EIO))
        } else {
            Ok(())
        }
    }

    fn eio_syncfs(_: BorrowedFd<'_>) -> io::Result<()> {
        Err(io::Error::from_raw_os_error(libc::EIO))
    }

    fn big_file(dir: &std::path::Path, name: &str) -> File {
        let mut f = File::create(dir.join(name)).unwrap();
        f.write_all(&[3u8; 4096]).unwrap();
        f
    }

    #[test]
    fn earlier_files_failure_is_queued_not_blamed_on_current() {
        let dir = tempfile::tempdir().unwrap();
        let mut wb = WriteBehind::new(Some(4096));
        wb.wait = eio_on_wait;
        let (a, b) = (big_file(dir.path(), "a"), big_file(dir.path(), "b"));
        wb.wrote(&a, 1, BIG, 0, 4096).unwrap(); // within window: no wait yet
        // B pushes the window over: waits on A, which fails.
        wb.wrote(&b, 2, BIG, 0, 4096)
            .expect("A's failure must not fail B");
        let failures = wb.take_failures();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].token, Some(1));
        assert_eq!(failures[0].error.raw_os_error(), Some(libc::EIO));
        assert_eq!(wb.oldest_in_flight(), Some(2));
        assert!(wb.take_failures().is_empty(), "failures are taken once");
    }

    #[test]
    fn current_files_own_failure_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut wb = WriteBehind::new(Some(1024));
        wb.wait = eio_on_wait;
        let a = big_file(dir.path(), "a");
        let err = wb.wrote(&a, 7, BIG, 0, 4096).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EIO));
        assert!(wb.take_failures().is_empty());
    }

    #[test]
    fn drain_queues_every_failed_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut wb = WriteBehind::new(Some(1 << 30));
        wb.wait = eio_on_wait;
        for t in 1..=3 {
            let f = big_file(dir.path(), &format!("f{t}"));
            wb.wrote(&f, t, BIG, 0, 4096).unwrap();
        }
        wb.drain().unwrap();
        let tokens: Vec<_> = wb.take_failures().iter().map(|f| f.token).collect();
        assert_eq!(tokens, [Some(1), Some(2), Some(3)]);
        assert_eq!(wb.oldest_in_flight(), None);
    }

    #[test]
    fn small_file_syncfs_failure_is_unattributed() {
        let dir = tempfile::tempdir().unwrap();
        let mut wb = WriteBehind::new(Some(1024));
        wb.syncfs = eio_syncfs;
        let f = big_file(dir.path(), "s");
        wb.wrote(&f, 1, 4096, 0, 4096).unwrap();
        let failures = wb.take_failures();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].token, None);
    }

    #[test]
    fn drain_reports_final_syncfs_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut wb = WriteBehind::new(Some(1 << 20));
        wb.syncfs = eio_syncfs;
        let f = big_file(dir.path(), "s");
        wb.wrote(&f, 1, 4096, 0, 4096).unwrap();
        assert!(wb.drain().is_err());
    }

    #[test]
    fn none_window_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let f = File::create(dir.path().join("f")).unwrap();
        let mut wb = WriteBehind::new(None);
        wb.wrote(&f, 1, BIG, 0, 4096).unwrap();
        assert!(wb.in_flight.is_empty());
    }
}
