//! Orchestration: rename fast path, directory tree, parallel file copy,
//! symlinks, directory metadata, move clean-up.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustix::fs::{CWD, RenameFlags};
use rustix::io::Errno;

use crate::control::Control;
use crate::device;
use crate::error::CopyError;
use crate::interaction::{Conflict, ConflictResolution, EntryKind, ErrorAction, Interaction};
use crate::meta::{self, XattrState};
use crate::naming;
use crate::options::{CopyOptions, Flush, Operation};
use crate::pacer::Pacer;
use crate::plan::{self, FileJob, LinkJob, Plan};
use crate::progress::{Phase, Progress};
use crate::strategy::{self, DataCtx, Method};
use crate::writeback::WriteBehind;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MethodCounts {
    pub empty: u64,
    pub reflink: u64,
    pub copy_file_range: u64,
    pub read_write: u64,
}

impl MethodCounts {
    fn add(&mut self, m: Method) {
        match m {
            Method::Empty => self.empty += 1,
            Method::Reflink => self.reflink += 1,
            Method::CopyFileRange => self.copy_file_range += 1,
            Method::ReadWrite => self.read_write += 1,
        }
    }

    fn merge(&mut self, o: Self) {
        self.empty += o.empty;
        self.reflink += o.reflink;
        self.copy_file_range += o.copy_file_range;
        self.read_write += o.read_write;
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub files_copied: u64,
    pub bytes_copied: u64,
    pub links_copied: u64,
    pub dirs_created: u64,
    pub entries_skipped: u64,
    /// Top-level sources moved by a same-filesystem rename (no data copied).
    pub renamed: u64,
    pub methods: MethodCounts,
    pub errors: Vec<CopyError>,
    pub warnings: Vec<CopyError>,
    pub cancelled: bool,
    pub aborted: bool,
    pub workers: usize,
    pub elapsed: Duration,
}

impl Report {
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.errors.is_empty() && !self.cancelled && !self.aborted
    }
}

/// State shared by all workers for one run.
struct Shared<'a> {
    opts: &'a CopyOptions,
    progress: &'a Progress,
    control: &'a Control,
    ui: &'a dyn Interaction,
    /// Serializes questions so the UI never sees two at once.
    ui_lock: Mutex<()>,
    errors: Mutex<Vec<CopyError>>,
    warnings: Mutex<Vec<CopyError>>,
    /// Per root: something failed or was skipped -> never delete on move.
    root_incomplete: Vec<AtomicBool>,
    aborted: AtomicBool,
    temp_seq: AtomicU64,
    pacer: Option<Pacer>,
    files_copied: AtomicU64,
    bytes_copied: AtomicU64,
    skipped: AtomicU64,
    methods: Mutex<MethodCounts>,
}

impl Shared<'_> {
    fn mark_incomplete(&self, root: usize) {
        if let Some(flag) = self.root_incomplete.get(root) {
            flag.store(true, Ordering::Relaxed);
        }
    }

    fn record_error(&self, e: CopyError) {
        self.errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(e);
    }

    fn add_warnings(&self, w: &mut Vec<CopyError>) {
        if !w.is_empty() {
            for e in w.iter() {
                tracing::warn!(error = %e, "metadata not fully preserved");
            }
            self.warnings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .append(w);
        }
    }

    /// Ask what to do about `e`; records it unless the answer is Retry.
    fn ask_error(&self, e: CopyError, root: usize) -> ErrorAction {
        if e.is_cancelled() || self.aborted.load(Ordering::Relaxed) {
            return ErrorAction::Abort;
        }
        tracing::error!(error = %e, "operation error");
        let action = {
            let _g = self.ui_lock.lock().unwrap_or_else(PoisonError::into_inner);
            self.ui.on_error(&e)
        };
        if action != ErrorAction::Retry {
            self.mark_incomplete(root);
            self.record_error(e);
        }
        if action == ErrorAction::Abort {
            self.aborted.store(true, Ordering::Relaxed);
            self.control.cancel();
        }
        action
    }

    fn ask_conflict(&self, c: &Conflict<'_>) -> ConflictResolution {
        let _g = self.ui_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let r = self.ui.on_conflict(c);
        tracing::info!(src = %c.src.display(), dst = %c.dst.display(), resolution = ?r, "conflict");
        r
    }

    fn next_temp(&self, dir: &Path) -> PathBuf {
        let n = self.temp_seq.fetch_add(1, Ordering::Relaxed);
        dir.join(format!(".flash-{}-{n}.part", std::process::id()))
    }
}

/// Removes a file this run created (temp or partially written final file)
/// unless disarmed on success.
struct TempGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.armed {
            if let Err(e) = fs::remove_file(&self.path) {
                if e.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(path = %self.path.display(), error = %e, "failed to remove temporary file");
                }
            }
        }
    }
}

fn kind_of(m: &fs::Metadata) -> EntryKind {
    let ft = m.file_type();
    if ft.is_dir() {
        EntryKind::Dir
    } else if ft.is_symlink() {
        EntryKind::Symlink
    } else {
        EntryKind::File
    }
}

fn lstat(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn is_free(path: &Path) -> bool {
    matches!(lstat(path), Ok(None))
}

fn rename(from: &Path, to: &Path, replace: bool) -> rustix::io::Result<()> {
    let flags = if replace {
        RenameFlags::empty()
    } else {
        RenameFlags::NOREPLACE
    };
    rustix::fs::renameat_with(CWD, from, CWD, to, flags)
}

/// Where a non-directory entry should land, or `None` to skip it.
struct Target {
    path: PathBuf,
    replace: bool,
}

fn resolve_target(
    sh: &Shared<'_>,
    parent: &Path,
    name: &std::ffi::OsStr,
    src: &Path,
    src_meta: &crate::plan::Meta,
    src_kind: EntryKind,
) -> Result<Option<Target>, CopyError> {
    let path = parent.join(name);
    let Some(existing) = lstat(&path).map_err(|e| CopyError::io("stat", &path, e))? else {
        return Ok(Some(Target {
            path,
            replace: false,
        }));
    };
    let dst_kind = kind_of(&existing);
    // Pasting into the source's own folder (or onto a hard link of it):
    // overwriting would destroy the source, so always keep both.
    let same_inode = existing.dev() == src_meta.dev && existing.ino() == src_meta.ino;
    let resolution = if same_inode {
        ConflictResolution::KeepBoth
    } else {
        sh.ask_conflict(&Conflict {
            src,
            dst: &path,
            src_kind,
            dst_kind,
        })
    };
    match resolution {
        ConflictResolution::Skip => Ok(None),
        ConflictResolution::Replace if dst_kind == EntryKind::Dir => {
            Err(CopyError::ReplaceDirectory { path })
        }
        ConflictResolution::Replace => Ok(Some(Target {
            path,
            replace: true,
        })),
        ConflictResolution::KeepBoth => {
            let path = naming::free_copy_path(parent, name, false, is_free)?;
            Ok(Some(Target {
                path,
                replace: false,
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Copies or moves `sources` into `dest_dir`.
///
/// `Err` only for fatal pre-flight failures (destination missing / not a
/// directory, copying a directory into itself). Everything else — per-file
/// errors, cancellation, abort — is reported in the returned [`Report`].
pub fn run(
    sources: &[PathBuf],
    dest_dir: &Path,
    opts: &CopyOptions,
    progress: &Progress,
    control: &Control,
    ui: &dyn Interaction,
) -> Result<Report, CopyError> {
    let started = Instant::now();
    progress.set_phase(Phase::Planning);
    tracing::info!(sources = sources.len(), dest = %dest_dir.display(), ?opts, "operation started");

    let mut report = Report::default();
    let to_copy = if opts.operation == Operation::Move {
        move_by_rename(sources, dest_dir, progress, control, ui, &mut report)?
    } else {
        sources.to_vec()
    };

    let mut plan = match plan::build(&to_copy, dest_dir, progress, control) {
        Ok(p) => p,
        Err(CopyError::Cancelled) => {
            report.cancelled = true;
            progress.set_phase(Phase::Done);
            report.elapsed = started.elapsed();
            return Ok(report);
        }
        Err(e) => return Err(e),
    };

    let workers = opts.workers.unwrap_or_else(|| {
        device::suggested_workers(plan.roots.iter().map(PathBuf::as_path).chain([dest_dir]))
    });
    report.workers = workers.get();
    tracing::info!(workers = report.workers, "copy phase");

    let shared = Shared {
        opts,
        progress,
        control,
        ui,
        ui_lock: Mutex::new(()),
        errors: Mutex::new(Vec::new()),
        warnings: Mutex::new(Vec::new()),
        root_incomplete: (0..plan.roots.len())
            .map(|_| AtomicBool::new(false))
            .collect(),
        aborted: AtomicBool::new(false),
        temp_seq: AtomicU64::new(0),
        pacer: opts.bandwidth_limit.map(|l| Pacer::new(l.get())),
        files_copied: AtomicU64::new(0),
        bytes_copied: AtomicU64::new(0),
        skipped: AtomicU64::new(0),
        methods: Mutex::new(MethodCounts::default()),
    };

    let problems = std::mem::take(&mut plan.problems);
    execute(&plan, problems, &shared, workers.get(), &mut report);

    report.files_copied += shared.files_copied.load(Ordering::Relaxed);
    report.bytes_copied += shared.bytes_copied.load(Ordering::Relaxed);
    report.entries_skipped += shared.skipped.load(Ordering::Relaxed);
    report.methods.merge(
        *shared
            .methods
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    report.errors.extend(
        shared
            .errors
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner),
    );
    report.warnings.extend(
        shared
            .warnings
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner),
    );
    report.aborted = shared.aborted.load(Ordering::Relaxed);
    report.cancelled = control.is_cancelled() && !report.aborted;
    report.elapsed = started.elapsed();
    progress.set_phase(Phase::Done);
    tracing::info!(
        files = report.files_copied,
        bytes = report.bytes_copied,
        errors = report.errors.len(),
        warnings = report.warnings.len(),
        cancelled = report.cancelled,
        aborted = report.aborted,
        elapsed_ms = report.elapsed.as_millis(),
        "operation finished"
    );
    Ok(report)
}

fn execute(
    plan: &Plan,
    problems: Vec<(usize, CopyError)>,
    sh: &Shared<'_>,
    workers: usize,
    report: &mut Report,
) {
    for (root, problem) in problems {
        // Unreadable entries found while walking: ask whether to go on.
        if sh.ask_error(problem, root) == ErrorAction::Abort {
            return;
        }
    }
    if !check_space(plan, sh) {
        return;
    }

    sh.progress.set_phase(Phase::Copying);
    let (dst_dirs, created) = create_dirs(plan, sh);
    report.dirs_created = created.iter().filter(|c| **c).count() as u64;

    copy_files(plan, sh, &dst_dirs, workers);
    report.links_copied = copy_links(plan, sh, &dst_dirs);

    sh.progress.set_phase(Phase::Finishing);
    let mut warnings = Vec::new();
    // Children before parents: setting a parent's mtime after its contents.
    for (i, dir) in plan.dirs.iter().enumerate().rev() {
        if let (Some(dst), true) = (&dst_dirs[i], created[i]) {
            meta::apply_dir(dst, &dir.meta, &mut warnings);
        }
    }
    sh.add_warnings(&mut warnings);

    if sh.opts.operation == Operation::Move && !sh.control.is_cancelled() {
        remove_moved_sources(plan, sh);
    }
}

/// `Some(shortfall error)` when `needed` exceeds `available`.
fn space_shortfall(path: &Path, needed: u64, available: u64) -> Option<CopyError> {
    (needed > available).then(|| CopyError::NoSpace {
        path: path.to_path_buf(),
        needed,
        available,
    })
}

/// Free-space pre-flight, Windows-style. Not fatal: reflink copies (btrfs,
/// xfs) and replaced files may need less than the estimate, so the user can
/// continue anyway (Skip) or re-check after freeing space (Retry).
/// Returns `false` if the operation must stop.
fn check_space(plan: &Plan, sh: &Shared<'_>) -> bool {
    loop {
        let available = match rustix::fs::statvfs(&plan.dest_dir) {
            Ok(st) => st.f_bavail.saturating_mul(st.f_frsize),
            Err(e) => {
                tracing::warn!(errno = %e, "statvfs failed; skipping free-space check");
                return true;
            }
        };
        let Some(err) = space_shortfall(&plan.dest_dir, plan.total_bytes, available) else {
            return true;
        };
        tracing::warn!(error = %err, "free-space pre-flight failed");
        // Asked directly (not via ask_error): continuing is a legitimate
        // choice, and a run that then succeeds must still report clean.
        let action = {
            let _g = sh.ui_lock.lock().unwrap_or_else(PoisonError::into_inner);
            sh.ui.on_error(&err)
        };
        match action {
            ErrorAction::Retry => {}
            ErrorAction::Skip => return true,
            ErrorAction::Abort => {
                sh.record_error(err);
                sh.aborted.store(true, Ordering::Relaxed);
                sh.control.cancel();
                return false;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Move fast path
// ---------------------------------------------------------------------------

/// Same-filesystem moves are a single `renameat2` per top-level item.
/// Returns the sources that still need copy + delete (cross-device, or
/// directory merges).
fn move_by_rename(
    sources: &[PathBuf],
    dest_dir: &Path,
    progress: &Progress,
    control: &Control,
    ui: &dyn Interaction,
    report: &mut Report,
) -> Result<Vec<PathBuf>, CopyError> {
    let dest_canon =
        fs::canonicalize(dest_dir).map_err(|e| CopyError::io("canonicalize", dest_dir, e))?;
    let mut remaining = Vec::new();
    for src in sources {
        control.checkpoint().map_err(|_| CopyError::Cancelled)?;
        let src_meta =
            fs::symlink_metadata(src).map_err(|e| CopyError::io("stat source", src, e))?;
        let src_kind = kind_of(&src_meta);
        if src_kind == EntryKind::Dir {
            let src_canon =
                fs::canonicalize(src).map_err(|e| CopyError::io("canonicalize", src, e))?;
            if dest_canon.starts_with(&src_canon) {
                return Err(CopyError::IntoItself {
                    src: src.clone(),
                    dst: dest_canon,
                });
            }
        }
        let name = src
            .file_name()
            .ok_or_else(|| CopyError::io("resolve name", src, io::ErrorKind::InvalidInput))?;
        let dst = dest_dir.join(name);
        progress.add_totals(0, 1);

        // Moving into the folder it already lives in: nothing to do.
        if let Some(existing) = lstat(&dst).map_err(|e| CopyError::io("stat", &dst, e))? {
            if existing.dev() == src_meta.dev() && existing.ino() == src_meta.ino() {
                progress.add_file();
                report.entries_skipped += 1;
                continue;
            }
        }

        match rename(src, &dst, false) {
            Ok(()) => {
                progress.add_file();
                report.renamed += 1;
            }
            Err(Errno::XDEV) => {
                // add_totals(0, 1) above counted this root; the plan recounts its files.
                progress.sub_totals(0, 1);
                remaining.push(src.clone());
            }
            Err(Errno::EXIST | Errno::NOTEMPTY) => {
                let existing =
                    fs::symlink_metadata(&dst).map_err(|e| CopyError::io("stat", &dst, e))?;
                let dst_kind = kind_of(&existing);
                let resolution = ui.on_conflict(&Conflict {
                    src,
                    dst: &dst,
                    src_kind,
                    dst_kind,
                });
                tracing::info!(src = %src.display(), dst = %dst.display(), ?resolution, "move conflict");
                match (resolution, src_kind, dst_kind) {
                    (ConflictResolution::Skip, ..) => {
                        progress.add_file();
                        report.entries_skipped += 1;
                    }
                    // Folder onto folder: merge through the copy path.
                    (ConflictResolution::Replace, EntryKind::Dir, EntryKind::Dir) => {
                        progress.sub_totals(0, 1);
                        remaining.push(src.clone());
                    }
                    (ConflictResolution::Replace, _, EntryKind::Dir) => {
                        report
                            .errors
                            .push(CopyError::ReplaceDirectory { path: dst });
                        progress.add_file();
                    }
                    (ConflictResolution::Replace, EntryKind::Dir, _) => {
                        fs::remove_file(&dst).map_err(|e| CopyError::io("remove", &dst, e))?;
                        rename(src, &dst, false).map_err(|e| CopyError::io("move", src, e))?;
                        progress.add_file();
                        report.renamed += 1;
                    }
                    (ConflictResolution::Replace, ..) => {
                        rename(src, &dst, true).map_err(|e| CopyError::io("move", src, e))?;
                        progress.add_file();
                        report.renamed += 1;
                    }
                    (ConflictResolution::KeepBoth, ..) => {
                        let free = naming::free_copy_path(
                            dest_dir,
                            name,
                            src_kind == EntryKind::Dir,
                            is_free,
                        )?;
                        rename(src, &free, false).map_err(|e| CopyError::io("move", src, e))?;
                        progress.add_file();
                        report.renamed += 1;
                    }
                }
            }
            Err(e) => {
                tracing::error!(src = %src.display(), errno = %e, "rename failed");
                report.errors.push(CopyError::io("move", src, e));
                progress.add_file();
            }
        }
    }
    Ok(remaining)
}

// ---------------------------------------------------------------------------
// Directories
// ---------------------------------------------------------------------------

/// Creates the destination tree in pre-order. Returns each planned dir's
/// destination (`None` = skipped subtree) and whether we created it.
fn create_dirs(plan: &Plan, sh: &Shared<'_>) -> (Vec<Option<PathBuf>>, Vec<bool>) {
    let mut dst: Vec<Option<PathBuf>> = Vec::with_capacity(plan.dirs.len());
    let mut created = Vec::with_capacity(plan.dirs.len());
    for dir in &plan.dirs {
        let parent = match dir.parent {
            None => Some(plan.dest_dir.clone()),
            Some(p) => dst[p].clone(),
        };
        let resolved = match (parent, sh.control.is_cancelled()) {
            (Some(parent), false) => create_one_dir(sh, &parent, dir),
            _ => None,
        };
        if resolved.is_none() {
            sh.mark_incomplete(dir.root);
        }
        let (path, was_created) = resolved.map_or((None, false), |(p, c)| (Some(p), c));
        dst.push(path);
        created.push(was_created);
    }
    (dst, created)
}

fn create_one_dir(
    sh: &Shared<'_>,
    parent: &Path,
    dir: &crate::plan::DirJob,
) -> Option<(PathBuf, bool)> {
    let mut target = parent.join(&dir.name);
    loop {
        // 0o700 so we can always write into it; the real mode is applied last.
        match DirBuilder::new().mode(0o700).create(&target) {
            Ok(()) => return Some((target, true)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => match sh.ask_error(CopyError::io("create folder", &target, e), dir.root) {
                ErrorAction::Retry => continue,
                ErrorAction::Skip | ErrorAction::Abort => return None,
            },
        }
        let existing = match fs::symlink_metadata(&target) {
            Ok(m) => m,
            Err(e) => match sh.ask_error(CopyError::io("stat", &target, e), dir.root) {
                ErrorAction::Retry => continue,
                ErrorAction::Skip | ErrorAction::Abort => return None,
            },
        };
        let same_inode = existing.dev() == dir.meta.dev && existing.ino() == dir.meta.ino;
        if existing.is_dir() && !same_inode {
            return Some((target, false)); // merge into the existing folder
        }
        let resolution = if same_inode {
            ConflictResolution::KeepBoth // duplicating a folder in place
        } else {
            sh.ask_conflict(&Conflict {
                src: &dir.src,
                dst: &target,
                src_kind: EntryKind::Dir,
                dst_kind: kind_of(&existing),
            })
        };
        match resolution {
            ConflictResolution::Skip => {
                sh.skipped.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            ConflictResolution::Replace => {
                if let Err(e) = fs::remove_file(&target) {
                    if sh.ask_error(CopyError::io("remove", &target, e), dir.root)
                        != ErrorAction::Retry
                    {
                        return None;
                    }
                }
            }
            ConflictResolution::KeepBoth => {
                match naming::free_copy_path(parent, &dir.name, true, is_free) {
                    Ok(p) => target = p,
                    Err(e) => {
                        sh.ask_error(e, dir.root);
                        return None;
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Files (parallel)
// ---------------------------------------------------------------------------

fn parent_dst<'p>(
    plan: &'p Plan,
    dst_dirs: &'p [Option<PathBuf>],
    parent: Option<usize>,
) -> Option<&'p Path> {
    match parent {
        None => Some(&plan.dest_dir),
        Some(p) => dst_dirs[p].as_deref(),
    }
}

fn copy_files(plan: &Plan, sh: &Shared<'_>, dst_dirs: &[Option<PathBuf>], workers: usize) {
    // Largest first: big files start early on all workers, small ones fill
    // the tail. Equal sizes are scattered (Fibonacci hashing of the plan
    // index, which groups siblings) so workers do not all contend for the
    // same parent directory's lock.
    let mut order: Vec<usize> = (0..plan.files.len()).collect();
    order.sort_unstable_by_key(|&i| {
        (
            std::cmp::Reverse(plan.files[i].len),
            (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15),
        )
    });
    let next = AtomicUsize::new(0);
    let workers = workers.min(order.len()).max(1);

    std::thread::scope(|scope| {
        for w in 0..workers {
            let (order, next) = (&order, &next);
            let builder = std::thread::Builder::new().name(format!("flash-worker-{w}"));
            let spawned =
                builder.spawn_scoped(scope, move || worker(plan, sh, dst_dirs, order, next));
            if let Err(e) = spawned {
                tracing::error!(error = %e, worker = w, "failed to spawn worker");
                if w == 0 {
                    // No worker at all: run inline so the operation still completes.
                    worker(plan, sh, dst_dirs, order, next);
                }
            }
        }
    });
}

fn worker(
    plan: &Plan,
    sh: &Shared<'_>,
    dst_dirs: &[Option<PathBuf>],
    order: &[usize],
    next: &AtomicUsize,
) {
    let mut wb = WriteBehind::new(sh.opts.flush.window());
    let mut buf = Vec::new();
    let mut xattrs = XattrState::default();
    let mut warnings = Vec::new();
    let mut methods = MethodCounts::default();
    let mut token = 0u64;
    let mut no_reflink = Vec::new();

    loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        let Some(&idx) = order.get(i) else { break };
        if sh.control.is_cancelled() {
            break;
        }
        let job = &plan.files[idx];
        let Some(parent) = parent_dst(plan, dst_dirs, job.parent) else {
            // Parent folder was skipped or failed.
            sh.progress.sub_totals(job.len, 1);
            sh.mark_incomplete(job.root);
            continue;
        };
        loop {
            token += 1;
            let mut reported = 0u64;
            let mut ctx = FileCtx {
                sh,
                wb: &mut wb,
                buf: &mut buf,
                xattrs: &mut xattrs,
                warnings: &mut warnings,
                token,
                reported: &mut reported,
                no_reflink: &mut no_reflink,
            };
            match copy_file(&mut ctx, job, parent) {
                Ok(Some(method)) => {
                    methods.add(method);
                    sh.files_copied.fetch_add(1, Ordering::Relaxed);
                    sh.bytes_copied.fetch_add(job.len, Ordering::Relaxed);
                    sh.progress.add_file();
                    break;
                }
                Ok(None) => {
                    sh.skipped.fetch_add(1, Ordering::Relaxed);
                    sh.progress.sub_totals(job.len, 1);
                    sh.mark_incomplete(job.root);
                    break;
                }
                Err(e) => {
                    sh.progress.sub_bytes(reported);
                    if e.is_cancelled() {
                        break;
                    }
                    match sh.ask_error(e, job.root) {
                        ErrorAction::Retry => {}
                        ErrorAction::Skip | ErrorAction::Abort => {
                            sh.progress.sub_totals(job.len, 1);
                            break;
                        }
                    }
                }
            }
        }
    }

    if let Err(e) = wb.drain() {
        // Data did not reach the device; cannot attribute to one file.
        sh.record_error(CopyError::io("flush to device", &plan.dest_dir, e));
    }
    sh.add_warnings(&mut warnings);
    sh.methods
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .merge(methods);
}

struct FileCtx<'a, 's> {
    sh: &'a Shared<'s>,
    wb: &'a mut WriteBehind,
    buf: &'a mut Vec<u8>,
    xattrs: &'a mut XattrState,
    warnings: &'a mut Vec<CopyError>,
    token: u64,
    reported: &'a mut u64,
    no_reflink: &'a mut Vec<u64>,
}

/// One attempt at one file. `Ok(None)` = skipped by conflict resolution.
fn copy_file(
    ctx: &mut FileCtx<'_, '_>,
    job: &FileJob,
    parent: &Path,
) -> Result<Option<Method>, CopyError> {
    let sh = ctx.sh;
    sh.control.checkpoint()?;
    sh.progress.set_current(Arc::from(job.src.as_path()));

    let src = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&job.src)
        .map_err(|e| CopyError::io("open", &job.src, e))?;

    let Some(mut target) =
        resolve_target(sh, parent, &job.name, &job.src, &job.meta, EntryKind::File)?
    else {
        return Ok(None);
    };

    // New files are created under their final name with O_EXCL: one
    // directory operation, and race-safe (an entry appearing meanwhile turns
    // into a fresh conflict question). The guard deletes the file if the
    // copy does not finish. Replace keeps temp + atomic rename so the old
    // file survives any failure.
    let (dst, mut guard) = loop {
        let path = if target.replace {
            sh.next_temp(parent)
        } else {
            target.path.clone()
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(f) => break (f, TempGuard { path, armed: true }),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && !target.replace => {
                match resolve_target(sh, parent, &job.name, &job.src, &job.meta, EntryKind::File)? {
                    Some(t) => target = t,
                    None => return Ok(None),
                }
            }
            Err(e) => return Err(CopyError::io("create", &target.path, e)),
        }
    };

    let method = {
        let mut data = DataCtx {
            opts: sh.opts,
            control: sh.control,
            progress: sh.progress,
            writeback: ctx.wb,
            buf: ctx.buf,
            token: ctx.token,
            reported: 0,
            no_reflink: ctx.no_reflink,
            pacer: sh.pacer.as_ref(),
        };
        let result = strategy::copy_data(&src, &dst, &job.src, &target.path, &mut data);
        *ctx.reported = data.reported;
        result?
    };

    meta::apply_file(
        &dst,
        &src,
        &job.meta,
        sh.opts.preserve_xattrs,
        ctx.xattrs,
        &target.path,
        ctx.warnings,
    );
    if matches!(sh.opts.flush, Flush::Durable { .. }) {
        dst.sync_data()
            .map_err(|e| CopyError::io("sync", &target.path, e))?;
    }
    if target.replace {
        rename(&guard.path, &target.path, true)
            .map_err(|e| CopyError::io("replace", &target.path, e))?;
    }
    guard.armed = false;
    Ok(Some(method))
}

// ---------------------------------------------------------------------------
// Symlinks
// ---------------------------------------------------------------------------

fn copy_links(plan: &Plan, sh: &Shared<'_>, dst_dirs: &[Option<PathBuf>]) -> u64 {
    let mut copied = 0;
    let mut warnings = Vec::new();
    for link in &plan.links {
        if sh.control.is_cancelled() {
            break;
        }
        let Some(parent) = parent_dst(plan, dst_dirs, link.parent) else {
            sh.progress.sub_totals(0, 1);
            sh.mark_incomplete(link.root);
            continue;
        };
        loop {
            match copy_link(sh, link, parent, &mut warnings) {
                Ok(true) => {
                    copied += 1;
                    sh.progress.add_file();
                    break;
                }
                Ok(false) => {
                    sh.skipped.fetch_add(1, Ordering::Relaxed);
                    sh.progress.sub_totals(0, 1);
                    sh.mark_incomplete(link.root);
                    break;
                }
                Err(e) => match sh.ask_error(e, link.root) {
                    ErrorAction::Retry => {}
                    ErrorAction::Skip | ErrorAction::Abort => {
                        sh.progress.sub_totals(0, 1);
                        break;
                    }
                },
            }
        }
    }
    sh.add_warnings(&mut warnings);
    copied
}

fn copy_link(
    sh: &Shared<'_>,
    link: &LinkJob,
    parent: &Path,
    warnings: &mut Vec<CopyError>,
) -> Result<bool, CopyError> {
    let Some(target) = resolve_target(
        sh,
        parent,
        &link.name,
        &link.src,
        &link.meta,
        EntryKind::Symlink,
    )?
    else {
        return Ok(false);
    };
    let temp = sh.next_temp(parent);
    std::os::unix::fs::symlink(&link.target, &temp)
        .map_err(|e| CopyError::io("create link", &target.path, e))?;
    let mut guard = TempGuard {
        path: temp,
        armed: true,
    };
    meta::apply_link(&guard.path, &link.meta, warnings);
    rename(&guard.path, &target.path, target.replace)
        .map_err(|e| CopyError::io("rename into place", &target.path, e))?;
    guard.armed = false;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Move clean-up
// ---------------------------------------------------------------------------

fn remove_moved_sources(plan: &Plan, sh: &Shared<'_>) {
    for (root, src) in plan.roots.iter().enumerate() {
        if sh.root_incomplete[root].load(Ordering::Relaxed) {
            tracing::info!(src = %src.display(), "keeping source: not fully copied");
            continue;
        }
        let result = match fs::symlink_metadata(src) {
            Ok(m) if m.is_dir() => fs::remove_dir_all(src),
            Ok(_) => fs::remove_file(src),
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            sh.record_error(CopyError::io("remove moved source", src, e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_shortfall_only_when_needed_exceeds_available() {
        let p = Path::new("/d");
        assert!(space_shortfall(p, 10, 10).is_none());
        assert!(space_shortfall(p, 0, 0).is_none());
        let e = space_shortfall(p, 11, 10).unwrap();
        assert!(matches!(
            e,
            CopyError::NoSpace {
                needed: 11,
                available: 10,
                ..
            }
        ));
        assert_eq!(e.path(), Some(p));
    }
}
