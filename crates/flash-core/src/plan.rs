//! Source walk: turns the user's selection into flat, index-linked job lists.
//!
//! Directories are stored in pre-order with a `parent` index, so destination
//! paths are resolved lazily at execution time (a "keep both" rename of one
//! directory automatically re-targets its whole subtree).

use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use crate::control::Control;
use crate::error::CopyError;
use crate::progress::Progress;

/// Metadata preserved on the copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub mode: u32,
    pub atime: (i64, i64),
    pub mtime: (i64, i64),
    pub dev: u64,
    pub ino: u64,
}

impl Meta {
    #[must_use]
    pub fn from_std(m: &Metadata) -> Self {
        Self {
            mode: m.mode() & 0o7777,
            atime: (m.atime(), m.atime_nsec()),
            mtime: (m.mtime(), m.mtime_nsec()),
            dev: m.dev(),
            ino: m.ino(),
        }
    }
}

/// Where an entry lives in the destination: under a planned directory, or
/// directly in the destination directory (top-level items).
pub type Parent = Option<usize>;

#[derive(Debug, Clone)]
pub struct DirJob {
    pub src: PathBuf,
    pub name: OsString,
    pub parent: Parent,
    pub root: usize,
    pub meta: Meta,
}

#[derive(Debug, Clone)]
pub struct FileJob {
    pub src: PathBuf,
    pub name: OsString,
    pub parent: Parent,
    pub root: usize,
    pub len: u64,
    /// Allocated bytes; `< len` means the source is sparse.
    pub allocated: u64,
    pub meta: Meta,
}

#[derive(Debug, Clone)]
pub struct LinkJob {
    pub src: PathBuf,
    pub name: OsString,
    pub parent: Parent,
    pub root: usize,
    pub target: PathBuf,
    pub meta: Meta,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub dest_dir: PathBuf,
    /// Top-level sources, indexed by `root` (used for move clean-up).
    pub roots: Vec<PathBuf>,
    pub dirs: Vec<DirJob>,
    pub files: Vec<FileJob>,
    pub links: Vec<LinkJob>,
    pub total_bytes: u64,
    /// Non-fatal problems found while walking (unreadable dirs, special files).
    pub problems: Vec<(usize, CopyError)>,
}

enum Entry {
    Dir,
    File,
    Link,
    Unsupported,
}

fn classify(m: &Metadata) -> Entry {
    let ft = m.file_type();
    if ft.is_dir() {
        Entry::Dir
    } else if ft.is_file() {
        Entry::File
    } else if ft.is_symlink() {
        Entry::Link
    } else {
        // fifo, socket, block/char device: copying these is never what a
        // file-manager user means; report instead of guessing.
        debug_assert!(
            ft.is_fifo() || ft.is_socket() || ft.is_block_device() || ft.is_char_device()
        );
        Entry::Unsupported
    }
}

fn file_name(path: &Path) -> Result<OsString, CopyError> {
    path.file_name()
        .map(ToOwned::to_owned)
        .ok_or_else(|| CopyError::io("resolve name", path, std::io::ErrorKind::InvalidInput))
}

/// Rejects copying a directory into itself or one of its descendants.
pub(crate) fn check_not_into_itself(src: &Path, dest_dir_canon: &Path) -> Result<(), CopyError> {
    let src_canon = fs::canonicalize(src).map_err(|e| CopyError::io("canonicalize", src, e))?;
    if dest_dir_canon.starts_with(&src_canon) {
        return Err(CopyError::IntoItself {
            src: src.to_path_buf(),
            dst: dest_dir_canon.to_path_buf(),
        });
    }
    Ok(())
}

impl Plan {
    fn push(
        &mut self,
        path: PathBuf,
        m: &Metadata,
        parent: Parent,
        root: usize,
        progress: &Progress,
    ) -> Result<Option<usize>, CopyError> {
        let name = file_name(&path)?;
        let meta = Meta::from_std(m);
        match classify(m) {
            Entry::Dir => {
                self.dirs.push(DirJob {
                    src: path,
                    name,
                    parent,
                    root,
                    meta,
                });
                Ok(Some(self.dirs.len() - 1))
            }
            Entry::File => {
                let len = m.len();
                self.total_bytes += len;
                progress.add_totals(len, 1);
                self.files.push(FileJob {
                    src: path,
                    name,
                    parent,
                    root,
                    len,
                    allocated: m.blocks().saturating_mul(512),
                    meta,
                });
                Ok(None)
            }
            Entry::Link => {
                let target =
                    fs::read_link(&path).map_err(|e| CopyError::io("read link", &path, e))?;
                progress.add_totals(0, 1);
                self.links.push(LinkJob {
                    src: path,
                    name,
                    parent,
                    root,
                    target,
                    meta,
                });
                Ok(None)
            }
            Entry::Unsupported => Err(CopyError::UnsupportedType { path }),
        }
    }
}

/// Walks `sources` (never following symlinks) into a [`Plan`].
///
/// Fatal errors: destination not a directory, missing top-level source,
/// copying a directory into itself, cancellation. Everything else is
/// recorded in [`Plan::problems`] and the walk continues.
pub fn build(
    sources: &[PathBuf],
    dest_dir: &Path,
    progress: &Progress,
    control: &Control,
) -> Result<Plan, CopyError> {
    let dest_meta =
        fs::metadata(dest_dir).map_err(|e| CopyError::io("stat destination", dest_dir, e))?;
    if !dest_meta.is_dir() {
        return Err(CopyError::DestinationNotDirectory {
            path: dest_dir.to_path_buf(),
        });
    }
    let dest_canon =
        fs::canonicalize(dest_dir).map_err(|e| CopyError::io("canonicalize", dest_dir, e))?;

    let mut plan = Plan {
        dest_dir: dest_dir.to_path_buf(),
        ..Plan::default()
    };

    for (root, src) in sources.iter().enumerate() {
        control.checkpoint()?;
        let m = fs::symlink_metadata(src).map_err(|e| CopyError::io("stat source", src, e))?;
        if m.is_dir() {
            check_not_into_itself(src, &dest_canon)?;
        }
        plan.roots.push(src.clone());
        match plan.push(src.clone(), &m, None, root, progress) {
            Ok(Some(dir_idx)) => walk_dir(&mut plan, dir_idx, root, progress, control)?,
            Ok(None) => {}
            Err(e) => plan.problems.push((root, e)),
        }
    }

    tracing::info!(
        dirs = plan.dirs.len(),
        files = plan.files.len(),
        links = plan.links.len(),
        bytes = plan.total_bytes,
        problems = plan.problems.len(),
        "plan built"
    );
    Ok(plan)
}

/// Iterative pre-order DFS from an already-pushed directory.
fn walk_dir(
    plan: &mut Plan,
    start: usize,
    root: usize,
    progress: &Progress,
    control: &Control,
) -> Result<(), CopyError> {
    let mut stack = vec![start];
    while let Some(dir_idx) = stack.pop() {
        control.checkpoint()?;
        let dir_path = plan.dirs[dir_idx].src.clone();
        let entries = match fs::read_dir(&dir_path) {
            Ok(it) => it,
            Err(e) => {
                tracing::warn!(path = %dir_path.display(), error = %e, "cannot read directory");
                plan.problems
                    .push((root, CopyError::io("read directory", &dir_path, e)));
                continue;
            }
        };
        // Collect children first so sub-directories are pushed in a stable order.
        let mut child_dirs = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    plan.problems
                        .push((root, CopyError::io("read directory entry", &dir_path, e)));
                    continue;
                }
            };
            let path = entry.path();
            let m = match entry.metadata() {
                Ok(m) => m,
                Err(e) => {
                    plan.problems.push((root, CopyError::io("stat", &path, e)));
                    continue;
                }
            };
            match plan.push(path, &m, Some(dir_idx), root, progress) {
                Ok(Some(child)) => child_dirs.push(child),
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "skipping entry");
                    plan.problems.push((root, e));
                }
            }
        }
        // Reverse so the DFS visits children in read order; pre-order is kept
        // because every child index is greater than its parent's.
        stack.extend(child_dirs.into_iter().rev());
    }
    Ok(())
}
