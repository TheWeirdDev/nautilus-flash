//! Human-readable sizes, rates and durations (SI units, like GNOME).

const UNITS: [&str; 6] = ["bytes", "kB", "MB", "GB", "TB", "PB"];

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn size(bytes: u64) -> String {
    if bytes < 1000 {
        return if bytes == 1 {
            "1 byte".to_owned()
        } else {
            format!("{bytes} bytes")
        };
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 999.95 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn rate(bytes_per_sec: f64) -> String {
    let b = if bytes_per_sec.is_finite() && bytes_per_sec > 0.0 {
        bytes_per_sec.round() as u64
    } else {
        0
    };
    format!("{}/s", size(b))
}

/// Windows-style approximate remaining time.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn remaining(seconds: Option<f64>) -> String {
    let Some(s) = seconds.filter(|s| s.is_finite() && *s >= 0.0) else {
        return "Calculating…".to_owned();
    };
    let s = s.round() as u64;
    match s {
        0..=4 => "A few seconds".to_owned(),
        5..=59 => format!("About {s} seconds"),
        60..=119 => "About 1 minute".to_owned(),
        120..=3599 => format!("About {} minutes", s.div_ceil(60)),
        3600..=7199 => "About 1 hour".to_owned(),
        _ => format!("About {} hours", s.div_ceil(3600)),
    }
}

#[must_use]
pub fn items(n: u64) -> String {
    if n == 1 {
        "1 item".to_owned()
    } else {
        format!("{n} items")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(size(0), "0 bytes");
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(999), "999 bytes");
        assert_eq!(size(1000), "1.0 kB");
        assert_eq!(size(1_536_000), "1.5 MB");
        assert_eq!(size(999_960), "1.0 MB"); // no "1000.0 kB"
        assert_eq!(size(u64::MAX), "18446.7 PB");
    }

    #[test]
    fn rates() {
        assert_eq!(rate(120_400_000.0), "120.4 MB/s");
        assert_eq!(rate(-5.0), "0 bytes/s");
        assert_eq!(rate(f64::NAN), "0 bytes/s");
    }

    #[test]
    fn remaining_times() {
        assert_eq!(remaining(None), "Calculating…");
        assert_eq!(remaining(Some(f64::INFINITY)), "Calculating…");
        assert_eq!(remaining(Some(3.0)), "A few seconds");
        assert_eq!(remaining(Some(42.0)), "About 42 seconds");
        assert_eq!(remaining(Some(61.0)), "About 1 minute");
        assert_eq!(remaining(Some(121.0)), "About 3 minutes");
        assert_eq!(remaining(Some(3600.0)), "About 1 hour");
        assert_eq!(remaining(Some(3.0 * 3600.0 + 1.0)), "About 4 hours");
    }

    #[test]
    fn item_counts() {
        assert_eq!(items(1), "1 item");
        assert_eq!(items(0), "0 items");
        assert_eq!(items(12), "12 items");
    }
}
