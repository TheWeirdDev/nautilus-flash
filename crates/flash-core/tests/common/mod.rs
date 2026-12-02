//! Shared fixtures for flash-core integration tests. All fixtures are
//! generated inside per-test temporary directories.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use flash_core::{
    Conflict, ConflictResolution, Control, CopyError, CopyOptions, ErrorAction, Interaction,
    Progress, Report,
};

/// Deterministic pseudo-random bytes (xorshift) so content bugs show up.
pub fn bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()[0]
        })
        .collect()
}

pub fn write(path: &Path, data: &[u8]) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, data).unwrap();
}

pub fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// A representative tree: nesting, empty file/dir, odd sizes, unicode,
/// relative/absolute/dangling symlinks, non-default modes.
pub fn sample_tree(root: &Path) {
    write(&root.join("a.txt"), b"hello");
    write(&root.join("empty"), b"");
    write(&root.join("sub/b.bin"), &bytes(300_001, 1));
    write(&root.join("sub/deeper/c.bin"), &bytes(70_000, 2));
    write(&root.join("sub/deeper/ünïcødé ✓.txt"), b"unicode");
    fs::create_dir_all(root.join("empty-dir")).unwrap();
    symlink("a.txt", root.join("rel-link")).unwrap();
    symlink("/nonexistent/target", root.join("dangling")).unwrap();
    symlink("sub/deeper", root.join("dir-link")).unwrap();
    set_mode(&root.join("a.txt"), 0o640);
    set_mode(&root.join("sub/deeper"), 0o750);
}

#[derive(Debug, PartialEq, Eq)]
pub enum Node {
    File {
        data: Vec<u8>,
        mode: u32,
        mtime: (i64, i64),
    },
    Dir {
        mode: u32,
    },
    Link {
        target: PathBuf,
    },
}

/// Relative path -> node, never following symlinks.
pub fn snapshot(root: &Path) -> BTreeMap<PathBuf, Node> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            let m = fs::symlink_metadata(&path).unwrap();
            let node = if m.file_type().is_symlink() {
                Node::Link {
                    target: fs::read_link(&path).unwrap(),
                }
            } else if m.is_dir() {
                stack.push(path.clone());
                Node::Dir {
                    mode: m.mode() & 0o7777,
                }
            } else {
                Node::File {
                    data: fs::read(&path).unwrap(),
                    mode: m.mode() & 0o7777,
                    mtime: (m.mtime(), m.mtime_nsec()),
                }
            };
            out.insert(rel, node);
        }
    }
    out
}

/// No `.flash-*.part` temp files anywhere under `root`.
pub fn assert_no_temp_files(root: &Path) {
    let snap = snapshot(root);
    let temps: Vec<_> = snap
        .keys()
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(".flash-"))
        })
        .collect();
    assert!(temps.is_empty(), "leftover temp files: {temps:?}");
}

/// Interaction that records every question and gives fixed answers.
pub struct Recorder {
    pub conflict: ConflictResolution,
    pub error: ErrorAction,
    pub conflicts: Mutex<Vec<(PathBuf, PathBuf)>>,
    pub errors: Mutex<Vec<String>>,
}

impl Recorder {
    pub fn new(conflict: ConflictResolution, error: ErrorAction) -> Self {
        Self {
            conflict,
            error,
            conflicts: Mutex::new(Vec::new()),
            errors: Mutex::new(Vec::new()),
        }
    }

    pub fn conflict_count(&self) -> usize {
        self.conflicts.lock().unwrap().len()
    }
}

impl Interaction for Recorder {
    fn on_conflict(&self, c: &Conflict<'_>) -> ConflictResolution {
        self.conflicts
            .lock()
            .unwrap()
            .push((c.src.to_path_buf(), c.dst.to_path_buf()));
        self.conflict
    }

    fn on_error(&self, e: &CopyError) -> ErrorAction {
        self.errors.lock().unwrap().push(e.to_string());
        self.error
    }
}

pub struct Run {
    pub report: Report,
    pub progress: Progress,
}

pub fn run_with(sources: &[PathBuf], dest: &Path, opts: &CopyOptions, ui: &dyn Interaction) -> Run {
    let progress = Progress::new();
    let control = Control::new();
    let report =
        flash_core::run(sources, dest, opts, &progress, &control, ui).expect("pre-flight ok");
    Run { report, progress }
}

/// Totals and done-counters agree, phase is Done.
pub fn assert_progress_complete(p: &Progress) {
    let s = p.snapshot();
    assert_eq!(s.phase, flash_core::Phase::Done);
    assert_eq!(s.bytes_done, s.total_bytes, "bytes: {s:?}");
    assert_eq!(s.files_done, s.total_files, "files: {s:?}");
}
