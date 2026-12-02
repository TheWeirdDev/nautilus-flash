//! Worker-count heuristics from the block devices involved.
//!
//! Parallel I/O helps SSD/NVMe (deep queues) and hurts spinning disks (seek
//! thrash), so the pool size is the minimum over every device touched.

use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

const MAX_SSD_WORKERS: usize = 8;
/// Network, FUSE, overlay, tmpfs, btrfs anonymous devs: no sysfs queue info.
const UNKNOWN_DEVICE_WORKERS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotational {
    Yes,
    No,
    Unknown,
}

fn sysfs_dir(dev: u64) -> PathBuf {
    let (major, minor) = (rustix::fs::major(dev), rustix::fs::minor(dev));
    PathBuf::from(format!("/sys/dev/block/{major}:{minor}"))
}

/// Reads `queue/rotational`, walking from a partition up to its disk.
#[must_use]
pub fn rotational(path: &Path) -> Rotational {
    let dev = match rustix::fs::stat(path) {
        Ok(st) => st.st_dev,
        Err(e) => {
            tracing::debug!(path = %path.display(), errno = %e, "stat failed; device unknown");
            return Rotational::Unknown;
        }
    };
    let Ok(dir) = fs::canonicalize(sysfs_dir(dev)) else {
        return Rotational::Unknown;
    };
    // Partition: /sys/devices/.../nvme1n1/nvme1n1p2 -> queue lives in the parent.
    let candidates = [Some(dir.as_path()), dir.parent()];
    candidates
        .into_iter()
        .flatten()
        .find_map(|d| fs::read_to_string(d.join("queue/rotational")).ok())
        .map_or(Rotational::Unknown, |s| match s.trim() {
            "1" => Rotational::Yes,
            "0" => Rotational::No,
            _ => Rotational::Unknown,
        })
}

#[must_use]
pub fn workers_for(kind: Rotational) -> usize {
    match kind {
        Rotational::Yes => 1,
        Rotational::No => std::thread::available_parallelism()
            .map_or(MAX_SSD_WORKERS, NonZeroUsize::get)
            .min(MAX_SSD_WORKERS),
        Rotational::Unknown => UNKNOWN_DEVICE_WORKERS,
    }
}

/// Minimum suggested worker count across all given paths (sources + destination).
#[must_use]
pub fn suggested_workers<'a>(paths: impl IntoIterator<Item = &'a Path>) -> NonZeroUsize {
    let n = paths
        .into_iter()
        .map(|p| workers_for(rotational(p)))
        .min()
        .unwrap_or(UNKNOWN_DEVICE_WORKERS);
    NonZeroUsize::new(n).unwrap_or(NonZeroUsize::MIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdd_is_serial() {
        assert_eq!(workers_for(Rotational::Yes), 1);
    }

    #[test]
    fn ssd_is_bounded() {
        let n = workers_for(Rotational::No);
        assert!((1..=MAX_SSD_WORKERS).contains(&n));
    }

    #[test]
    fn min_over_paths_and_never_zero() {
        assert!(suggested_workers([Path::new("/")]).get() >= 1);
        assert_eq!(
            suggested_workers(std::iter::empty()).get(),
            UNKNOWN_DEVICE_WORKERS
        );
    }

    #[test]
    fn missing_path_is_unknown() {
        assert_eq!(
            rotational(Path::new("/definitely/not/here")),
            Rotational::Unknown
        );
    }
}
