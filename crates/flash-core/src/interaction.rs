use std::path::Path;

use crate::error::CopyError;

/// What sits at the destination when a conflict is detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
}

#[derive(Debug, Clone, Copy)]
pub struct Conflict<'a> {
    pub src: &'a Path,
    pub dst: &'a Path,
    pub src_kind: EntryKind,
    pub dst_kind: EntryKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictResolution {
    Replace,
    Skip,
    /// Copy under a free "name (copy N).ext" name.
    KeepBoth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorAction {
    Retry,
    Skip,
    Abort,
}

/// Decisions the engine delegates to its caller (dialog, CLI flags, tests).
///
/// Calls are serialized by the engine — an implementation never sees two
/// concurrent questions — and may block (e.g. waiting for a dialog).
pub trait Interaction: Sync {
    fn on_conflict(&self, conflict: &Conflict<'_>) -> ConflictResolution;
    fn on_error(&self, error: &CopyError) -> ErrorAction;
}

/// Non-interactive policy: the same answer every time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub conflict: ConflictResolution,
    pub error: ErrorAction,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            conflict: ConflictResolution::KeepBoth,
            error: ErrorAction::Skip,
        }
    }
}

impl Interaction for Policy {
    fn on_conflict(&self, _conflict: &Conflict<'_>) -> ConflictResolution {
        self.conflict
    }

    fn on_error(&self, _error: &CopyError) -> ErrorAction {
        // A fixed Retry policy could loop forever on a permanent error.
        if self.error == ErrorAction::Retry {
            ErrorAction::Skip
        } else {
            self.error
        }
    }
}
