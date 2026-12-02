//! Run-wide bandwidth limit (like rsync's `--bwlimit`).
//!
//! Reservation schedule shared by all workers: a chunk of `n` bytes reserves
//! the slot `[max(next, now), +n/rate)` and its worker sleeps until the slot
//! ends. Because the start is clamped to `now`, idle or paused time never
//! accumulates credit, so there is no burst after a resume.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::control::Control;
use crate::error::CopyError;

/// Longest single sleep, so cancellation stays responsive.
const SLICE: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub struct Pacer {
    bytes_per_sec: f64,
    next: Mutex<Option<Instant>>,
}

impl Pacer {
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn new(bytes_per_sec: u64) -> Self {
        Self {
            bytes_per_sec: bytes_per_sec.max(1) as f64,
            next: Mutex::new(None),
        }
    }

    /// Chunk size giving ~10 updates per second at the limit.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn chunk_hint(&self) -> usize {
        ((self.bytes_per_sec / 10.0) as usize).max(64 * 1024)
    }

    /// Reserve time for `n` bytes; returns when the reservation ends.
    fn reserve(&self, n: u64, now: Instant) -> Instant {
        #[allow(clippy::cast_precision_loss)]
        let cost = Duration::from_secs_f64(n as f64 / self.bytes_per_sec);
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        let start = next.map_or(now, |t| t.max(now));
        let end = start + cost;
        *next = Some(end);
        end
    }

    /// Account for `n` bytes just transferred, sleeping as needed.
    pub fn pace(&self, n: u64, control: &Control) -> Result<(), CopyError> {
        let until = self.reserve(n, Instant::now());
        loop {
            control.checkpoint()?;
            let now = Instant::now();
            if now >= until {
                return Ok(());
            }
            std::thread::sleep((until - now).min(SLICE));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_are_back_to_back_while_busy() {
        let p = Pacer::new(1_000_000);
        let t0 = Instant::now();
        assert_eq!(p.reserve(500_000, t0), t0 + Duration::from_millis(500));
        // Second chunk queues after the first, regardless of its own start.
        assert_eq!(p.reserve(500_000, t0), t0 + Duration::from_millis(1000));
    }

    #[test]
    fn idle_time_earns_no_burst_credit() {
        let p = Pacer::new(1_000_000);
        let t0 = Instant::now();
        p.reserve(100_000, t0);
        let later = t0 + Duration::from_secs(60); // e.g. paused for a minute
        assert_eq!(
            p.reserve(100_000, later),
            later + Duration::from_millis(100)
        );
    }

    #[test]
    fn pace_enforces_rate_and_honours_cancel() {
        let p = Pacer::new(4 * 1024 * 1024);
        let c = Control::new();
        let start = Instant::now();
        for _ in 0..4 {
            p.pace(256 * 1024, &c).unwrap(); // 1 MiB total at 4 MiB/s
        }
        assert!(
            start.elapsed() >= Duration::from_millis(240),
            "{:?}",
            start.elapsed()
        );

        c.cancel();
        assert!(p.pace(64 * 1024 * 1024, &c).unwrap_err().is_cancelled());
    }

    #[test]
    fn chunk_hint_has_floor() {
        assert_eq!(Pacer::new(1).chunk_hint(), 64 * 1024);
        assert_eq!(Pacer::new(100 * 1024 * 1024).chunk_hint(), 10 * 1024 * 1024);
    }
}
