use std::num::NonZeroUsize;

/// Copy keeps sources; Move removes each top-level source once it fully succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Operation {
    #[default]
    Copy,
    Move,
}

/// How file data is transferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DataStrategy {
    /// reflink (if enabled) -> `copy_file_range` -> pread/pwrite fallback.
    #[default]
    Auto,
    /// Force user-space pread/pwrite (tests, benchmarking, odd filesystems).
    ReadWrite,
}

/// How written data is pushed to the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flush {
    /// Leave everything to the kernel. Fastest-looking; progress may hit 100%
    /// long before data reaches slow devices.
    None,
    /// Bound un-written-back data per worker to `window` bytes using
    /// `sync_file_range`, so progress tracks real device throughput and the
    /// operation does not stall after 100%.
    WriteBehind { window: u64 },
    /// `WriteBehind` plus `fdatasync` on every file before it is renamed into place.
    Durable { window: u64 },
}

impl Flush {
    pub const DEFAULT_WINDOW: u64 = 64 * 1024 * 1024;

    #[must_use]
    pub const fn window(self) -> Option<u64> {
        match self {
            Self::None => None,
            Self::WriteBehind { window } | Self::Durable { window } => Some(window),
        }
    }
}

impl Default for Flush {
    fn default() -> Self {
        Self::WriteBehind {
            window: Self::DEFAULT_WINDOW,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyOptions {
    pub operation: Operation,
    /// `None` = derive from the source/destination devices (HDD -> 1, SSD -> up to 8).
    pub workers: Option<NonZeroUsize>,
    pub strategy: DataStrategy,
    /// Try `FICLONE` first (btrfs, xfs, bcachefs): O(1) same-filesystem copies.
    pub reflink: bool,
    pub flush: Flush,
    pub preserve_xattrs: bool,
    /// `fallocate` large destinations up front. Off by default: it cost ~15%
    /// on ext4 in interleaved benchmarks (unwritten-extent conversion), and
    /// the run-level free-space check already fails fast on a full disk.
    pub preallocate: bool,
    /// Run-wide bandwidth limit in bytes/s (`None` = unlimited).
    pub bandwidth_limit: Option<std::num::NonZeroU64>,
    /// Granularity of progress updates, pause/cancel checks and write-back.
    pub chunk_size: usize,
}

impl CopyOptions {
    pub const DEFAULT_CHUNK: usize = 8 * 1024 * 1024;
}

impl Default for CopyOptions {
    fn default() -> Self {
        Self {
            operation: Operation::Copy,
            workers: None,
            strategy: DataStrategy::Auto,
            reflink: true,
            flush: Flush::default(),
            preserve_xattrs: true,
            preallocate: false,
            bandwidth_limit: None,
            chunk_size: Self::DEFAULT_CHUNK,
        }
    }
}
