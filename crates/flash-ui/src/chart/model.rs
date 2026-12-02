//! Throughput history for the Windows-style chart.
//!
//! The x axis is *completion* (0–100 %), not time: the chart fills left to
//! right exactly as far as the progress bar. Samples land in a fixed number
//! of buckets, so memory and draw cost are O(BUCKETS) regardless of how
//! long the operation runs.

pub const BUCKETS: usize = 200;
/// Smoothing for the displayed "Speed: …" value and the ETA.
const EMA_ALPHA: f64 = 0.25;
/// Samples closer together than this are merged (avoids div-by-tiny-dt spikes).
const MIN_DT: f64 = 0.05;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bucket {
    /// Mean bytes/s observed while completion was inside this bucket.
    pub rate: f64,
    samples: u32,
}

#[derive(Debug, Clone)]
pub struct ThroughputModel {
    buckets: Vec<Option<Bucket>>,
    last: Option<(f64, u64)>,
    ema: Option<f64>,
    peak: f64,
    last_bucket: Option<usize>,
}

impl Default for ThroughputModel {
    fn default() -> Self {
        Self::new()
    }
}

impl ThroughputModel {
    #[must_use]
    pub fn new() -> Self {
        Self {
            buckets: vec![None; BUCKETS],
            last: None,
            ema: None,
            peak: 0.0,
            last_bucket: None,
        }
    }

    /// Feed a progress sample. `t` is seconds on a monotonic clock that
    /// excludes paused time (the caller stops the clock while paused).
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub fn push(&mut self, t: f64, bytes_done: u64, total_bytes: u64) {
        let Some((t0, b0)) = self.last else {
            self.last = Some((t, bytes_done));
            return;
        };
        let dt = t - t0;
        if dt < MIN_DT {
            return;
        }
        // Retried files roll bytes back; never show negative speed.
        let raw = bytes_done.saturating_sub(b0) as f64 / dt;
        self.last = Some((t, bytes_done));
        // Plot the smoothed rate, not the raw one: chunked I/O sampled at a
        // similar period aliases into a sawtooth (one chunk / zero chunks).
        let rate = self.ema.map_or(raw, |e| e + EMA_ALPHA * (raw - e));
        self.ema = Some(rate);
        self.peak = self.peak.max(rate);

        if total_bytes == 0 {
            return;
        }
        let fraction = (bytes_done as f64 / total_bytes as f64).clamp(0.0, 1.0);
        let idx = ((fraction * BUCKETS as f64) as usize).min(BUCKETS - 1);
        // A fast sample can jump several buckets: fill the gap so the area
        // under the curve has no holes.
        let from = self.last_bucket.map_or(0, |b| b + 1).min(idx);
        for slot in &mut self.buckets[from..idx] {
            if slot.is_none() {
                *slot = Some(Bucket { rate, samples: 1 });
            }
        }
        let slot = &mut self.buckets[idx];
        *slot = Some(match *slot {
            None => Bucket { rate, samples: 1 },
            Some(b) => {
                let n = f64::from(b.samples);
                Bucket {
                    rate: (b.rate * n + rate) / (n + 1.0),
                    samples: b.samples.saturating_add(1),
                }
            }
        });
        self.last_bucket = Some(idx);
    }

    /// Forget the rate baseline (after pause/resume), keep the history.
    pub fn rebase(&mut self) {
        self.last = None;
    }

    #[must_use]
    pub fn buckets(&self) -> &[Option<Bucket>] {
        &self.buckets
    }

    #[must_use]
    pub fn current_rate(&self) -> Option<f64> {
        self.ema
    }

    /// Y-axis maximum: peak plus headroom, rounded to a "nice" number.
    #[must_use]
    pub fn y_max(&self) -> f64 {
        nice_ceiling(self.peak * 1.15)
    }

    /// Seconds remaining at the smoothed rate, if meaningful.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn eta(&self, bytes_done: u64, total_bytes: u64) -> Option<f64> {
        let rate = self.ema.filter(|r| *r > 1.0)?;
        Some(total_bytes.saturating_sub(bytes_done) as f64 / rate)
    }
}

/// Smallest of {1, 2, 2.5, 5} × 10^k that is >= x (x <= 0 -> 1).
#[must_use]
pub fn nice_ceiling(x: f64) -> f64 {
    if !x.is_finite() || x <= 0.0 {
        return 1.0;
    }
    let exp = x.log10().floor();
    let base = 10f64.powf(exp);
    [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .map(|m| m * base)
        .find(|v| *v >= x)
        .unwrap_or(10.0 * base)
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss)]
mod tests {
    use super::*;

    const MB: u64 = 1_000_000;

    #[test]
    fn first_sample_only_sets_baseline() {
        let mut m = ThroughputModel::new();
        m.push(0.0, 0, 100 * MB);
        assert!(m.current_rate().is_none());
        assert!(m.buckets().iter().all(Option::is_none));
    }

    #[test]
    fn steady_rate_is_reported_and_bucketed() {
        let mut m = ThroughputModel::new();
        for i in 0..=10u32 {
            m.push(f64::from(i) * 0.1, u64::from(i) * 10 * MB, 100 * MB);
        }
        let rate = m.current_rate().unwrap();
        assert!((rate - 100.0 * MB as f64).abs() < 1.0, "{rate}");
        // 100 % reached: every bucket up to the end is filled, none missing.
        assert!(m.buckets().iter().all(Option::is_some));
    }

    #[test]
    fn jumps_fill_skipped_buckets_without_overwriting() {
        let mut m = ThroughputModel::new();
        m.push(0.0, 0, 100 * MB);
        m.push(1.0, 10 * MB, 100 * MB); // -> bucket 20, fills 0..20
        let first = m.buckets()[5].unwrap().rate;
        m.push(2.0, 50 * MB, 100 * MB); // -> bucket 100, fills 21..100
        assert_eq!(m.buckets()[5].unwrap().rate, first);
        assert!(m.buckets()[..=100].iter().all(Option::is_some));
        assert!(m.buckets()[101..].iter().all(Option::is_none));
    }

    #[test]
    fn aliased_chunk_samples_plot_smooth() {
        // Per 100 ms sample: nothing, then one 12 MB chunk, alternating.
        // Raw rate swings 0 <-> 120 MB/s around a true mean of 60 MB/s.
        let mut m = ThroughputModel::new();
        let (mut t, mut b) = (0.0, 0u64);
        m.push(t, b, 1200 * MB);
        for i in 0..80 {
            t += 0.1;
            if i % 2 == 1 {
                b += 12 * MB;
            }
            m.push(t, b, 1200 * MB);
        }
        let rates: Vec<f64> = m
            .buckets()
            .iter()
            .flatten()
            .skip(20)
            .map(|b| b.rate)
            .collect();
        let (lo, hi) = rates
            .iter()
            .fold((f64::MAX, f64::MIN), |(l, h), r| (l.min(*r), h.max(*r)));
        assert!(
            lo > 45.0 * MB as f64 && hi < 75.0 * MB as f64,
            "lo={lo} hi={hi}"
        );
        // Raw spikes would force a 200 MB/s axis; the smoothed peak (~69) gives 100.
        assert!(
            (m.y_max() - 100.0 * MB as f64).abs() < 1.0,
            "y_max={}",
            m.y_max()
        );
    }

    #[test]
    fn rollback_never_produces_negative_rate() {
        let mut m = ThroughputModel::new();
        m.push(0.0, 50 * MB, 100 * MB);
        m.push(1.0, 40 * MB, 100 * MB);
        assert_eq!(m.current_rate(), Some(0.0));
    }

    #[test]
    fn tiny_dt_is_ignored() {
        let mut m = ThroughputModel::new();
        m.push(0.0, 0, 100 * MB);
        m.push(0.001, 50 * MB, 100 * MB);
        assert!(m.current_rate().is_none());
    }

    #[test]
    fn rebase_drops_pause_gap() {
        let mut m = ThroughputModel::new();
        m.push(0.0, 0, 100 * MB);
        m.push(1.0, 10 * MB, 100 * MB);
        m.rebase();
        m.push(60.0, 10 * MB, 100 * MB); // first sample after resume: baseline only
        m.push(61.0, 20 * MB, 100 * MB);
        let rate = m.current_rate().unwrap();
        assert!(rate > 9.0 * MB as f64, "pause gap leaked into rate: {rate}");
    }

    #[test]
    fn eta_uses_smoothed_rate() {
        let mut m = ThroughputModel::new();
        m.push(0.0, 0, 100 * MB);
        m.push(1.0, 10 * MB, 100 * MB);
        let eta = m.eta(10 * MB, 100 * MB).unwrap();
        assert!((eta - 9.0).abs() < 1e-6, "{eta}");
        assert!(ThroughputModel::new().eta(0, 1).is_none());
    }

    #[test]
    fn zero_total_does_not_panic() {
        let mut m = ThroughputModel::new();
        m.push(0.0, 0, 0);
        m.push(1.0, 0, 0);
        assert!(m.buckets().iter().all(Option::is_none));
    }

    #[test]
    fn nice_ceiling_values() {
        assert!((nice_ceiling(0.0) - 1.0).abs() < f64::EPSILON);
        assert!((nice_ceiling(7.0) - 10.0).abs() < 1e-9);
        assert!((nice_ceiling(120.0) - 200.0).abs() < 1e-9);
        assert!((nice_ceiling(230.0) - 250.0).abs() < 1e-9);
        assert!((nice_ceiling(2.0e9) - 2.0e9).abs() < 1.0);
        assert!((nice_ceiling(f64::NAN) - 1.0).abs() < f64::EPSILON);
    }
}
