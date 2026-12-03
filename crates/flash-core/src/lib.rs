//! nautilus-flash copy engine: planning, parallel data transfer
//! (reflink / `copy_file_range` / pread-pwrite), bounded write-back,
//! conflict handling, pause / resume / cancel, lock-free progress.

pub mod control;
pub mod device;
pub mod engine;
pub mod error;
mod flush_track;
pub mod interaction;
pub mod meta;
pub mod naming;
pub mod options;
pub mod pacer;
pub mod plan;
pub mod progress;
pub mod strategy;
pub mod writeback;

pub use control::Control;
pub use engine::{MethodCounts, Report, run};
pub use error::CopyError;
pub use interaction::{Conflict, ConflictResolution, EntryKind, ErrorAction, Interaction, Policy};
pub use options::{CopyOptions, DataStrategy, Flush, Operation};
pub use progress::{Phase, Progress, Snapshot};
