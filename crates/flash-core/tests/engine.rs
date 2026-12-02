mod common;

use std::fs::{self, File};
use std::num::NonZeroUsize;
use std::os::unix::fs::{FileExt, MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use flash_core::{
    ConflictResolution, Control, CopyError, CopyOptions, DataStrategy, ErrorAction, Flush,
    Operation, Phase, Policy, Progress,
};

fn opts(workers: usize, strategy: DataStrategy, flush: Flush) -> CopyOptions {
    CopyOptions {
        workers: NonZeroUsize::new(workers),
        strategy,
        flush,
        chunk_size: 64 * 1024, // many chunks per file -> exercises chunk loop
        ..CopyOptions::default()
    }
}

fn keep_both() -> Policy {
    Policy::default()
}

// ---------------------------------------------------------------- fidelity

#[test]
fn tree_copy_is_identical_across_strategies_workers_and_flush() {
    let flushes = [
        Flush::None,
        Flush::WriteBehind { window: 128 * 1024 },
        Flush::Durable { window: 128 * 1024 },
    ];
    for strategy in [DataStrategy::Auto, DataStrategy::ReadWrite] {
        for workers in [1, 8] {
            for flush in flushes {
                let tmp = tempfile::tempdir().unwrap();
                let src = tmp.path().join("src");
                let dst = tmp.path().join("dst");
                sample_tree(&src);
                fs::create_dir(&dst).unwrap();

                let r = run_with(
                    std::slice::from_ref(&src),
                    &dst,
                    &opts(workers, strategy, flush),
                    &keep_both(),
                );
                let ctx = format!("{strategy:?} workers={workers} {flush:?}");
                assert!(r.report.is_clean(), "{ctx}: {:?}", r.report.errors);
                assert_eq!(snapshot(&src), snapshot(&dst.join("src")), "{ctx}");
                assert_progress_complete(&r.progress);
                assert_no_temp_files(&dst);
                assert_eq!(r.report.files_copied, 5, "{ctx}");
                assert_eq!(r.report.links_copied, 3, "{ctx}");
                if strategy == DataStrategy::ReadWrite {
                    assert_eq!(
                        r.report.methods.read_write, 4,
                        "{ctx}: {:?}",
                        r.report.methods
                    );
                }
            }
        }
    }
}

#[test]
fn multiple_top_level_files_and_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a.bin"), tmp.path().join("dir"));
    write(&a, &bytes(1234, 9));
    sample_tree(&b);
    let dst = tmp.path().join("out");
    fs::create_dir(&dst).unwrap();

    let r = run_with(
        &[a.clone(), b.clone()],
        &dst,
        &CopyOptions::default(),
        &keep_both(),
    );
    assert!(r.report.is_clean(), "{:?}", r.report.errors);
    assert_eq!(fs::read(dst.join("a.bin")).unwrap(), fs::read(&a).unwrap());
    assert_eq!(snapshot(&b), snapshot(&dst.join("dir")));
    assert_progress_complete(&r.progress);
}

#[test]
fn sparse_file_keeps_holes_and_content() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("sparse.img");
    {
        let f = File::create(&src).unwrap();
        f.set_len(32 * 1024 * 1024).unwrap();

        f.write_all_at(&bytes(4096, 3), 8 * 1024 * 1024).unwrap();
        f.write_all_at(&bytes(4096, 4), 20 * 1024 * 1024).unwrap();
    }
    if fs::metadata(&src).unwrap().blocks() * 512 >= 32 * 1024 * 1024 {
        eprintln!("filesystem does not support sparse files; skipping");
        return;
    }
    let dst = tmp.path().join("dst");
    fs::create_dir(&dst).unwrap();
    let r = run_with(
        std::slice::from_ref(&src),
        &dst,
        &opts(1, DataStrategy::ReadWrite, Flush::None),
        &keep_both(),
    );
    assert!(r.report.is_clean(), "{:?}", r.report.errors);
    let out = dst.join("sparse.img");
    assert_eq!(fs::read(&out).unwrap(), fs::read(&src).unwrap());
    let m = fs::metadata(&out).unwrap();
    assert_eq!(m.len(), 32 * 1024 * 1024);
    assert!(
        m.blocks() * 512 < 1024 * 1024,
        "holes not preserved: {} blocks",
        m.blocks()
    );
    assert_progress_complete(&r.progress);
}

#[test]
fn read_only_source_dir_is_recreated_with_its_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("ro");
    write(&src.join("inner/file"), b"x");
    set_mode(&src.join("inner"), 0o555);
    set_mode(&src, 0o555);
    let dst = tmp.path().join("dst");
    fs::create_dir(&dst).unwrap();

    let r = run_with(
        std::slice::from_ref(&src),
        &dst,
        &CopyOptions::default(),
        &keep_both(),
    );
    assert!(r.report.is_clean(), "{:?}", r.report.errors);
    assert_eq!(snapshot(&src), snapshot(&dst.join("ro")));
    // tempdir cleanup needs write permission back.
    for p in [
        src.join("inner"),
        src.clone(),
        dst.join("ro/inner"),
        dst.join("ro"),
    ] {
        set_mode(&p, 0o755);
    }
}

#[test]
fn unsupported_entries_are_reported_and_rest_is_copied() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    write(&src.join("ok.txt"), b"ok");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        src.join("fifo"),
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    let dst = tmp.path().join("dst");
    fs::create_dir(&dst).unwrap();

    let ui = Recorder::new(ConflictResolution::KeepBoth, ErrorAction::Skip);
    let r = run_with(
        std::slice::from_ref(&src),
        &dst,
        &CopyOptions::default(),
        &ui,
    );
    assert_eq!(r.report.errors.len(), 1);
    assert!(matches!(
        r.report.errors[0],
        CopyError::UnsupportedType { .. }
    ));
    assert_eq!(fs::read(dst.join("src/ok.txt")).unwrap(), b"ok");
    assert!(!dst.join("src/fifo").exists());
}

// ---------------------------------------------------------------- conflicts

fn conflict_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("f.txt");
    write(&src, b"new");
    let dst = tmp.path().join("dst");
    write(&dst.join("f.txt"), b"old");
    (tmp, src, dst)
}

#[test]
fn conflict_skip_leaves_destination_untouched() {
    let (_tmp, src, dst) = conflict_fixture();
    let ui = Recorder::new(ConflictResolution::Skip, ErrorAction::Abort);
    let r = run_with(&[src], &dst, &CopyOptions::default(), &ui);
    assert_eq!(ui.conflict_count(), 1);
    assert_eq!(r.report.entries_skipped, 1);
    assert_eq!(fs::read(dst.join("f.txt")).unwrap(), b"old");
    assert_progress_complete(&r.progress);
    assert_no_temp_files(&dst);
}

#[test]
fn conflict_replace_overwrites_atomically() {
    let (_tmp, src, dst) = conflict_fixture();
    let ui = Recorder::new(ConflictResolution::Replace, ErrorAction::Abort);
    let r = run_with(&[src], &dst, &CopyOptions::default(), &ui);
    assert!(r.report.is_clean());
    assert_eq!(fs::read(dst.join("f.txt")).unwrap(), b"new");
    assert_no_temp_files(&dst);
}

#[test]
fn conflict_keep_both_uses_copy_name() {
    let (_tmp, src, dst) = conflict_fixture();
    write(&dst.join("f (copy).txt"), b"older copy");
    let ui = Recorder::new(ConflictResolution::KeepBoth, ErrorAction::Abort);
    let r = run_with(&[src], &dst, &CopyOptions::default(), &ui);
    assert!(r.report.is_clean());
    assert_eq!(fs::read(dst.join("f.txt")).unwrap(), b"old");
    assert_eq!(fs::read(dst.join("f (copy).txt")).unwrap(), b"older copy");
    assert_eq!(fs::read(dst.join("f (copy 2).txt")).unwrap(), b"new");
}

#[test]
fn replacing_a_directory_with_a_file_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("x");
    write(&src, b"file");
    let dst = tmp.path().join("dst");
    write(&dst.join("x/keep"), b"precious");
    let ui = Recorder::new(ConflictResolution::Replace, ErrorAction::Skip);
    let r = run_with(&[src], &dst, &CopyOptions::default(), &ui);
    assert!(matches!(
        r.report.errors.as_slice(),
        [CopyError::ReplaceDirectory { .. }]
    ));
    assert_eq!(fs::read(dst.join("x/keep")).unwrap(), b"precious");
}

#[test]
fn folders_merge_without_asking() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("d");
    write(&src.join("new.txt"), b"n");
    let dst = tmp.path().join("dst");
    write(&dst.join("d/existing.txt"), b"e");
    let ui = Recorder::new(ConflictResolution::Skip, ErrorAction::Abort);
    let r = run_with(&[src], &dst, &CopyOptions::default(), &ui);
    assert!(r.report.is_clean());
    assert_eq!(ui.conflict_count(), 0);
    assert_eq!(fs::read(dst.join("d/new.txt")).unwrap(), b"n");
    assert_eq!(fs::read(dst.join("d/existing.txt")).unwrap(), b"e");
}

#[test]
fn paste_into_own_folder_duplicates_without_asking() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("doc.txt");
    let dir = tmp.path().join("folder");
    write(&file, b"doc");
    write(&dir.join("inner.txt"), b"inner");
    // Replace would destroy the source: the engine must never ask.
    let ui = Recorder::new(ConflictResolution::Replace, ErrorAction::Abort);
    let r = run_with(
        &[file.clone(), dir.clone()],
        tmp.path(),
        &CopyOptions::default(),
        &ui,
    );
    assert!(r.report.is_clean(), "{:?}", r.report.errors);
    assert_eq!(ui.conflict_count(), 0);
    assert_eq!(fs::read(&file).unwrap(), b"doc");
    assert_eq!(fs::read(tmp.path().join("doc (copy).txt")).unwrap(), b"doc");
    assert_eq!(
        fs::read(tmp.path().join("folder (copy)/inner.txt")).unwrap(),
        b"inner"
    );
}

#[test]
fn copying_a_folder_into_itself_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("d");
    fs::create_dir_all(src.join("sub")).unwrap();
    let progress = Progress::new();
    let err = flash_core::run(
        std::slice::from_ref(&src),
        &src.join("sub"),
        &CopyOptions::default(),
        &progress,
        &Control::new(),
        &keep_both(),
    )
    .unwrap_err();
    assert!(matches!(err, CopyError::IntoItself { .. }), "{err}");
}

#[test]
fn destination_must_be_a_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("f");
    write(&f, b"x");
    let err = flash_core::run(
        std::slice::from_ref(&f),
        &f,
        &CopyOptions::default(),
        &Progress::new(),
        &Control::new(),
        &keep_both(),
    )
    .unwrap_err();
    assert!(matches!(err, CopyError::DestinationNotDirectory { .. }));
}

// ---------------------------------------------------------------- errors

fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

#[test]
fn unreadable_file_skip_continues_with_the_rest() {
    if is_root() {
        eprintln!("running as root: permission test meaningless; skipping");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    write(&src.join("locked"), b"secret");
    write(&src.join("open"), b"fine");
    set_mode(&src.join("locked"), 0o000);
    let dst = tmp.path().join("dst");
    fs::create_dir(&dst).unwrap();

    let ui = Recorder::new(ConflictResolution::KeepBoth, ErrorAction::Skip);
    let r = run_with(
        std::slice::from_ref(&src),
        &dst,
        &CopyOptions::default(),
        &ui,
    );
    assert_eq!(r.report.errors.len(), 1, "{:?}", r.report.errors);
    assert_eq!(fs::read(dst.join("src/open")).unwrap(), b"fine");
    assert!(!dst.join("src/locked").exists());
    assert_progress_complete(&r.progress);
    assert_no_temp_files(&dst);
    set_mode(&src.join("locked"), 0o600);
}

#[test]
fn abort_stops_the_operation() {
    if is_root() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    write(&src.join("locked"), b"secret");
    set_mode(&src.join("locked"), 0o000);
    let dst = tmp.path().join("dst");
    fs::create_dir(&dst).unwrap();

    let ui = Recorder::new(ConflictResolution::KeepBoth, ErrorAction::Abort);
    let r = run_with(
        std::slice::from_ref(&src),
        &dst,
        &CopyOptions::default(),
        &ui,
    );
    assert!(r.report.aborted);
    assert!(!r.report.cancelled);
    assert_eq!(r.report.errors.len(), 1);
    set_mode(&src.join("locked"), 0o600);
}

// ---------------------------------------------------------------- control

#[test]
fn cancel_mid_file_leaves_no_partial_files() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("big.bin");
    write(&src, &bytes(16 * 1024 * 1024, 5));
    let dst = tmp.path().join("dst");
    fs::create_dir(&dst).unwrap();

    let progress = Arc::new(Progress::new());
    let control = Arc::new(Control::new());
    // Paused from the start: cancel deterministically once copying began.
    control.pause();
    let worker = {
        let (progress, control, src, dst) =
            (progress.clone(), control.clone(), src.clone(), dst.clone());
        std::thread::spawn(move || {
            let o = opts(1, DataStrategy::ReadWrite, Flush::None);
            flash_core::run(&[src], &dst, &o, &progress, &control, &keep_both())
        })
    };
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        progress.snapshot().bytes_done,
        0,
        "progress moved while paused"
    );
    control.cancel();
    let report = worker.join().unwrap().unwrap();
    assert!(report.cancelled);
    assert!(!dst.join("big.bin").exists());
    assert_no_temp_files(&dst);
}

#[test]
fn pause_then_resume_completes() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    sample_tree(&src);
    let dst = tmp.path().join("dst");
    fs::create_dir(&dst).unwrap();

    let progress = Arc::new(Progress::new());
    let control = Arc::new(Control::new());
    control.pause();
    let worker = {
        let (progress, control, src, dst) =
            (progress.clone(), control.clone(), src.clone(), dst.clone());
        std::thread::spawn(move || {
            flash_core::run(
                &[src],
                &dst,
                &CopyOptions::default(),
                &progress,
                &control,
                &keep_both(),
            )
        })
    };
    std::thread::sleep(Duration::from_millis(50));
    let paused = progress.snapshot();
    assert_eq!(paused.files_done, 0);
    assert_ne!(paused.phase, Phase::Done);
    control.resume();
    let report = worker.join().unwrap().unwrap();
    assert!(report.is_clean(), "{:?}", report.errors);
    assert_eq!(snapshot(&src), snapshot(&dst.join("src")));
}

// ---------------------------------------------------------------- move

#[test]
fn move_on_same_filesystem_is_a_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    sample_tree(&src);
    let before = snapshot(&src);
    let dst = tmp.path().join("dst");
    fs::create_dir(&dst).unwrap();

    let o = CopyOptions {
        operation: Operation::Move,
        ..CopyOptions::default()
    };
    let r = run_with(std::slice::from_ref(&src), &dst, &o, &keep_both());
    assert!(r.report.is_clean(), "{:?}", r.report.errors);
    assert_eq!(r.report.renamed, 1);
    assert_eq!(r.report.files_copied, 0);
    assert!(!src.exists());
    assert_eq!(before, snapshot(&dst.join("src")));
    assert_progress_complete(&r.progress);
}

#[test]
fn move_into_current_folder_is_a_noop() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("f");
    write(&f, b"x");
    let o = CopyOptions {
        operation: Operation::Move,
        ..CopyOptions::default()
    };
    let r = run_with(std::slice::from_ref(&f), tmp.path(), &o, &keep_both());
    assert!(r.report.is_clean());
    assert_eq!(fs::read(&f).unwrap(), b"x");
    assert!(!tmp.path().join("f (copy)").exists());
}

#[test]
fn move_conflict_skip_keeps_source() {
    let (_tmp, src, dst) = conflict_fixture();
    let o = CopyOptions {
        operation: Operation::Move,
        ..CopyOptions::default()
    };
    let ui = Recorder::new(ConflictResolution::Skip, ErrorAction::Abort);
    let r = run_with(std::slice::from_ref(&src), &dst, &o, &ui);
    assert_eq!(r.report.entries_skipped, 1);
    assert!(src.exists());
    assert_eq!(fs::read(dst.join("f.txt")).unwrap(), b"old");
}

#[test]
fn move_folder_onto_folder_merges_via_copy_then_removes_source() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("d");
    write(&src.join("new.txt"), b"n");
    let dst = tmp.path().join("dst");
    write(&dst.join("d/existing.txt"), b"e");
    let o = CopyOptions {
        operation: Operation::Move,
        ..CopyOptions::default()
    };
    let ui = Recorder::new(ConflictResolution::Replace, ErrorAction::Abort);
    let r = run_with(std::slice::from_ref(&src), &dst, &o, &ui);
    assert!(r.report.is_clean(), "{:?}", r.report.errors);
    assert!(!src.exists());
    assert_eq!(fs::read(dst.join("d/new.txt")).unwrap(), b"n");
    assert_eq!(fs::read(dst.join("d/existing.txt")).unwrap(), b"e");
}

#[test]
fn partial_move_never_deletes_the_source() {
    if is_root() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("d");
    write(&src.join("ok"), b"ok");
    write(&src.join("locked"), b"secret");
    set_mode(&src.join("locked"), 0o000);
    // Force the copy path (dir merge) so a per-file error can happen.
    let dst = tmp.path().join("dst");
    fs::create_dir_all(dst.join("d")).unwrap();
    let o = CopyOptions {
        operation: Operation::Move,
        ..CopyOptions::default()
    };
    let ui = Recorder::new(ConflictResolution::Replace, ErrorAction::Skip);
    let r = run_with(std::slice::from_ref(&src), &dst, &o, &ui);
    assert_eq!(r.report.errors.len(), 1);
    assert!(
        src.join("locked").exists(),
        "source deleted despite failed file"
    );
    set_mode(&src.join("locked"), 0o600);
}

/// Cross-filesystem move: copy + delete, and the `copy_file_range` fallback
/// across devices. Uses the cargo target tmpdir vs the system tmpdir, which
/// are different filesystems on many setups; skipped otherwise.
#[test]
fn cross_device_move_copies_then_deletes() {
    let a = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let b = tempfile::tempdir().unwrap();
    if fs::metadata(a.path()).unwrap().dev() == fs::metadata(b.path()).unwrap().dev() {
        eprintln!("target tmpdir and system tmpdir share a device; skipping");
        return;
    }
    let src = a.path().join("src");
    sample_tree(&src);
    let before = snapshot(&src);
    let o = CopyOptions {
        operation: Operation::Move,
        ..CopyOptions::default()
    };
    let r = run_with(std::slice::from_ref(&src), b.path(), &o, &keep_both());
    assert!(r.report.is_clean(), "{:?}", r.report.errors);
    assert_eq!(r.report.renamed, 0);
    assert!(!src.exists());
    // xattrs/modes may differ by fs; content, layout and links must not.
    let after = snapshot(&b.path().join("src"));
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );
    assert_progress_complete(&r.progress);
}

#[test]
fn dangling_symlink_is_copied_as_link_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let link = tmp.path().join("l");
    symlink("/nope", &link).unwrap();
    let dst = tmp.path().join("dst");
    fs::create_dir(&dst).unwrap();
    let r = run_with(&[link], &dst, &CopyOptions::default(), &keep_both());
    assert!(r.report.is_clean());
    assert_eq!(fs::read_link(dst.join("l")).unwrap(), Path::new("/nope"));
}

#[test]
fn bandwidth_limit_is_enforced_run_wide() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    for i in 0..4 {
        write(&src.join(format!("f{i}")), &bytes(512 * 1024, i)); // 2 MiB total
    }
    let dst = tmp.path().join("dst");
    fs::create_dir(&dst).unwrap();
    let o = CopyOptions {
        workers: NonZeroUsize::new(4),
        bandwidth_limit: std::num::NonZeroU64::new(8 * 1024 * 1024),
        flush: Flush::None,
        ..CopyOptions::default()
    };
    let start = std::time::Instant::now();
    let r = run_with(std::slice::from_ref(&src), &dst, &o, &keep_both());
    assert!(r.report.is_clean(), "{:?}", r.report.errors);
    // 2 MiB at 8 MiB/s across 4 workers: >= ~250 ms, not 4x faster.
    assert!(
        start.elapsed() >= Duration::from_millis(200),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(snapshot(&src), snapshot(&dst.join("src")));
}
