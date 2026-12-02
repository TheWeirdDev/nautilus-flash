use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};

use crate::error::CopyError;

/// Pause / resume / cancel, shared between the UI and all workers.
///
/// Workers call [`Control::checkpoint`] between chunks; it is a single relaxed
/// atomic load on the hot path and only takes the lock while paused.
#[derive(Debug, Default)]
pub struct Control {
    cancelled: AtomicBool,
    paused_flag: AtomicBool,
    paused: Mutex<bool>,
    wake: Condvar,
}

impl Control {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        // Wake paused workers so they observe the cancellation.
        let _guard = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        self.wake.notify_all();
        tracing::info!("operation cancelled");
    }

    pub fn pause(&self) {
        let mut paused = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        *paused = true;
        self.paused_flag.store(true, Ordering::Release);
        tracing::info!("operation paused");
    }

    pub fn resume(&self) {
        let mut paused = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        *paused = false;
        self.paused_flag.store(false, Ordering::Release);
        self.wake.notify_all();
        tracing::info!("operation resumed");
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused_flag.load(Ordering::Acquire)
    }

    /// Blocks while paused; returns `Err(Cancelled)` once cancelled.
    pub fn checkpoint(&self) -> Result<(), CopyError> {
        if self.is_cancelled() {
            return Err(CopyError::Cancelled);
        }
        if !self.is_paused() {
            return Ok(());
        }
        let mut paused = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        while *paused && !self.is_cancelled() {
            paused = self
                .wake
                .wait(paused)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if self.is_cancelled() {
            Err(CopyError::Cancelled)
        } else {
            Ok(())
        }
    }
}
