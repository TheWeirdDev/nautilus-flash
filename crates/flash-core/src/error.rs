use std::io;
use std::path::{Path, PathBuf};

/// Every failure the engine can surface. Path-carrying variants always name
/// the file the user would recognise (source for reads, destination for writes).
#[derive(Debug, thiserror::Error)]
pub enum CopyError {
    #[error("{op} failed for {}: {source}", path.display())]
    Io {
        op: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("cannot copy {} into itself ({})", src.display(), dst.display())]
    IntoItself { src: PathBuf, dst: PathBuf },

    #[error("destination {} is not a directory", path.display())]
    DestinationNotDirectory { path: PathBuf },

    #[error("unsupported file type (device, fifo or socket): {}", path.display())]
    UnsupportedType { path: PathBuf },

    #[error("cannot replace directory {} with a non-directory", path.display())]
    ReplaceDirectory { path: PathBuf },

    #[error("source changed size during copy: {}", path.display())]
    SourceChanged { path: PathBuf },

    #[error("no free name for a copy of {}", path.display())]
    NoFreeName { path: PathBuf },

    #[error("not enough free space on {}: {needed} bytes needed, {available} available", path.display())]
    NoSpace {
        path: PathBuf,
        needed: u64,
        available: u64,
    },

    #[error("operation cancelled")]
    Cancelled,
}

impl CopyError {
    pub fn io(op: &'static str, path: impl Into<PathBuf>, source: impl Into<io::Error>) -> Self {
        Self::Io {
            op,
            path: path.into(),
            source: source.into(),
        }
    }

    /// The path most relevant to the error, if any (used by the UI).
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Io { path, .. }
            | Self::DestinationNotDirectory { path }
            | Self::UnsupportedType { path }
            | Self::ReplaceDirectory { path }
            | Self::SourceChanged { path }
            | Self::NoFreeName { path }
            | Self::NoSpace { path, .. } => Some(path),
            Self::IntoItself { src, .. } => Some(src),
            Self::Cancelled => None,
        }
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}
