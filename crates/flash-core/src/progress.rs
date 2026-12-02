use std::path::Path;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Lifecycle of an operation, as shown by the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    /// Walking sources; totals are still growing.
    Planning = 0,
    Copying = 1,
    /// Applying directory metadata, draining write-back, removing moved sources.
    Finishing = 2,
    Done = 3,
}

impl Phase {
    const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Planning,
            1 => Self::Copying,
            2 => Self::Finishing,
            _ => Self::Done,
        }
    }
}

/// Lock-free progress counters written by workers and sampled by the UI.
///
/// Workers only do relaxed `fetch_add`s; the UI samples at a fixed rate
/// (e.g. 10 Hz), so no per-chunk events or channels are involved.
#[derive(Debug, Default)]
pub struct Progress {
    total_bytes: AtomicU64,
    total_files: AtomicU64,
    bytes_done: AtomicU64,
    files_done: AtomicU64,
    phase: AtomicU8,
    current: Mutex<Option<Arc<Path>>>,
}

/// A consistent-enough copy of [`Progress`] for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub total_bytes: u64,
    pub total_files: u64,
    pub bytes_done: u64,
    pub files_done: u64,
    pub phase: Phase,
    pub current: Option<Arc<Path>>,
}

impl Snapshot {
    /// Completion in `[0.0, 1.0]`; 0 while totals are unknown.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn fraction(&self) -> f64 {
        if self.total_bytes == 0 {
            return if self.phase == Phase::Done { 1.0 } else { 0.0 };
        }
        (self.bytes_done as f64 / self.total_bytes as f64).clamp(0.0, 1.0)
    }
}

impl Progress {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_totals(&self, bytes: u64, files: u64) {
        self.total_bytes.fetch_add(bytes, Ordering::Relaxed);
        self.total_files.fetch_add(files, Ordering::Relaxed);
    }

    /// Remove skipped work from the totals (the bar measures real work only).
    pub fn sub_totals(&self, bytes: u64, files: u64) {
        self.total_bytes.fetch_sub(bytes, Ordering::Relaxed);
        self.total_files.fetch_sub(files, Ordering::Relaxed);
    }

    pub fn add_bytes(&self, n: u64) {
        self.bytes_done.fetch_add(n, Ordering::Relaxed);
    }

    /// Undo bytes reported for an attempt that failed and will be retried
    /// or skipped-with-accounting, so the bar never double counts.
    pub fn sub_bytes(&self, n: u64) {
        self.bytes_done.fetch_sub(n, Ordering::Relaxed);
    }

    pub fn add_file(&self) {
        self.files_done.fetch_add(1, Ordering::Relaxed);
    }

    pub fn set_phase(&self, phase: Phase) {
        self.phase.store(phase as u8, Ordering::Release);
    }

    pub fn set_current(&self, path: Arc<Path>) {
        *self.current.lock().unwrap_or_else(PoisonError::into_inner) = Some(path);
    }

    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            total_bytes: self.total_bytes.load(Ordering::Relaxed),
            total_files: self.total_files.load(Ordering::Relaxed),
            bytes_done: self.bytes_done.load(Ordering::Relaxed),
            files_done: self.files_done.load(Ordering::Relaxed),
            phase: Phase::from_u8(self.phase.load(Ordering::Acquire)),
            current: self
                .current
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }
}
