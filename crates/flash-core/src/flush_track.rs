//! Per-worker bookkeeping that turns write-back failures into errors on the
//! right file and root.
//!
//! Write-back is asynchronous: a range written for file A may fail while the
//! worker is already copying file B, or only at the final drain. A file that
//! was counted as copied must then be reported as failed, and its root must
//! never be deleted by a move.

use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};

use crate::error::CopyError;
use crate::writeback::WriteBackFailure;

/// A copied file whose data may still be in flight.
#[derive(Debug)]
struct Pending {
    token: u64,
    root: usize,
    len: u64,
    dst: PathBuf,
}

/// What a write-back failure means for the run.
#[derive(Debug)]
pub struct Fallout {
    pub error: CopyError,
    /// Roots that must not count as fully copied.
    pub roots: Vec<usize>,
    /// Bytes of a file already counted as copied that turned out not to be
    /// (`None` when the failure cannot be pinned to one file).
    pub uncounted: Option<u64>,
}

#[derive(Debug, Default)]
pub struct FlushTracker {
    /// Ascending by token (tokens grow monotonically per worker).
    pending: VecDeque<Pending>,
    /// Every root this worker wrote into.
    touched: BTreeSet<usize>,
}

impl FlushTracker {
    pub fn file_started(&mut self, root: usize) {
        self.touched.insert(root);
    }

    /// Record a file counted as copied whose ranges went through write-back.
    pub fn file_copied(&mut self, token: u64, root: usize, len: u64, dst: PathBuf) {
        debug_assert!(self.pending.back().is_none_or(|p| p.token < token));
        self.pending.push_back(Pending {
            token,
            root,
            len,
            dst,
        });
    }

    /// Forget files that can no longer fail: everything older than the
    /// oldest token still in flight (or everything, if nothing is).
    pub fn prune(&mut self, oldest_in_flight: Option<u64>) {
        while self
            .pending
            .front()
            .is_some_and(|p| oldest_in_flight.is_none_or(|o| p.token < o))
        {
            self.pending.pop_front();
        }
    }

    /// Map one failure to its file, or to every touched root when it cannot
    /// be pinned to a file (batched `syncfs`, unknown token).
    pub fn attribute(&mut self, failure: WriteBackFailure, dest_dir: &Path) -> Fallout {
        let found = failure
            .token
            .and_then(|t| self.pending.iter().position(|p| p.token == t))
            .and_then(|i| self.pending.remove(i));
        match found {
            Some(p) => Fallout {
                error: CopyError::io("write-back", p.dst, failure.error),
                roots: vec![p.root],
                uncounted: Some(p.len),
            },
            None => self.unattributed(failure.error, dest_dir),
        }
    }

    /// A failure that may have hit any file this worker wrote.
    pub fn unattributed(&self, error: io::Error, dest_dir: &Path) -> Fallout {
        Fallout {
            error: CopyError::io("flush to device", dest_dir, error),
            roots: self.touched.iter().copied().collect(),
            uncounted: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eio() -> io::Error {
        io::Error::from_raw_os_error(libc::EIO)
    }

    fn tracker() -> FlushTracker {
        let mut t = FlushTracker::default();
        for (token, root) in [(1, 0), (2, 1), (3, 2)] {
            t.file_started(root);
            t.file_copied(
                token,
                root,
                token * 10,
                PathBuf::from(format!("/d/f{token}")),
            );
        }
        t
    }

    #[test]
    fn failure_is_blamed_on_its_own_file() {
        let mut t = tracker();
        let f = t.attribute(
            WriteBackFailure {
                token: Some(2),
                error: eio(),
            },
            Path::new("/d"),
        );
        assert_eq!(f.roots, [1]);
        assert_eq!(f.uncounted, Some(20));
        assert_eq!(f.error.path(), Some(Path::new("/d/f2")));
    }

    #[test]
    fn unpinned_failure_covers_every_touched_root() {
        let mut t = tracker();
        t.file_started(7); // a small file: never pending, still touched
        let f = t.attribute(
            WriteBackFailure {
                token: None,
                error: eio(),
            },
            Path::new("/d"),
        );
        assert_eq!(f.roots, [0, 1, 2, 7]);
        assert_eq!(f.uncounted, None);
        assert_eq!(f.error.path(), Some(Path::new("/d")));
    }

    #[test]
    fn pruned_token_falls_back_to_every_root() {
        let mut t = tracker();
        t.prune(Some(3));
        let f = t.attribute(
            WriteBackFailure {
                token: Some(1),
                error: eio(),
            },
            Path::new("/d"),
        );
        assert_eq!(f.roots, [0, 1, 2], "conservative when the file is unknown");
    }

    #[test]
    fn prune_keeps_tokens_still_in_flight() {
        let mut t = tracker();
        t.prune(Some(2));
        assert_eq!(
            t.pending.iter().map(|p| p.token).collect::<Vec<_>>(),
            [2, 3]
        );
        t.prune(None);
        assert!(t.pending.is_empty());
    }
}
