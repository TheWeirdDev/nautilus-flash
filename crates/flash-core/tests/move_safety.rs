//! Regression tests: a move never deletes data it did not copy, one failed
//! item never stops the rest, and a failed start still ends in `Done`.

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use common::*;
use flash_core::{
    Conflict, ConflictResolution, Control, CopyError, CopyOptions, ErrorAction, Interaction,
    Operation, Phase, Policy, Progress,
};

fn move_opts() -> CopyOptions {
    CopyOptions {
        operation: Operation::Move,
        ..CopyOptions::default()
    }
}

fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

/// Runs `hook` on the n-th conflict question (1-based), answering `answer`
/// every time. Lets a test change the source tree mid-operation.
struct HookOnConflict<F: Fn() + Sync> {
    nth: usize,
    hook: F,
    answer: ConflictResolution,
    seen: Mutex<usize>,
}

impl<F: Fn() + Sync> Interaction for HookOnConflict<F> {
    fn on_conflict(&self, _: &Conflict<'_>) -> ConflictResolution {
        let mut seen = self.seen.lock().unwrap();
        *seen += 1;
        if *seen == self.nth {
            (self.hook)();
        }
        self.answer
    }

    fn on_error(&self, _: &CopyError) -> ErrorAction {
        ErrorAction::Skip
    }
}

/// `src` folder `d` with `new.txt`, and `dst/d/new.txt` already present:
/// Replace merges the folders through the copy path on any filesystem.
fn merge_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("d");
    write(&src.join("new.txt"), b"n");
    let dst = tmp.path().join("dst");
    write(&dst.join("d/new.txt"), b"old");
    (tmp, src, dst)
}

// ------------------------------------------------------- run() always ends

#[test]
fn failed_start_still_reaches_done() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(src.join("sub")).unwrap();
    for op in [Operation::Copy, Operation::Move] {
        let progress = Progress::new();
        let o = CopyOptions {
            operation: op,
            ..CopyOptions::default()
        };
        let err = flash_core::run(
            std::slice::from_ref(&src),
            &src.join("sub"),
            &o,
            &progress,
            &Control::new(),
            &Policy::default(),
        )
        .unwrap_err();
        assert!(matches!(err, CopyError::IntoItself { .. }), "{op:?}: {err}");
        assert_eq!(progress.snapshot().phase, Phase::Done, "{op:?}");
    }
}

#[test]
fn missing_destination_still_reaches_done() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("f");
    write(&f, b"x");
    for op in [Operation::Copy, Operation::Move] {
        let progress = Progress::new();
        let o = CopyOptions {
            operation: op,
            ..CopyOptions::default()
        };
        flash_core::run(
            std::slice::from_ref(&f),
            &tmp.path().join("nope"),
            &o,
            &progress,
            &Control::new(),
            &Policy::default(),
        )
        .unwrap_err();
        assert_eq!(progress.snapshot().phase, Phase::Done, "{op:?}");
    }
    assert!(f.exists());
}

#[test]
fn move_into_itself_is_rejected_before_anything_moves() {
    let tmp = tempfile::tempdir().unwrap();
    let first = tmp.path().join("first.txt");
    write(&first, b"1");
    let outer = tmp.path().join("outer");
    fs::create_dir_all(outer.join("inner")).unwrap();
    let err = flash_core::run(
        &[first.clone(), outer.clone()],
        &outer.join("inner"),
        &move_opts(),
        &Progress::new(),
        &Control::new(),
        &Policy::default(),
    )
    .unwrap_err();
    assert!(matches!(err, CopyError::IntoItself { .. }), "{err}");
    assert!(
        first.exists(),
        "an earlier source moved before the rejection"
    );
}

// ----------------------------------------------- one failure, rest continues

#[test]
fn failed_keep_both_rename_does_not_stop_the_move() {
    if is_root() {
        eprintln!("running as root: permission test meaningless; skipping");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let locked_dir = tmp.path().join("locked");
    let stuck = locked_dir.join("f.txt");
    write(&stuck, b"stuck");
    let free = tmp.path().join("free.txt");
    write(&free, b"free");
    let dst = tmp.path().join("dst");
    write(&dst.join("f.txt"), b"old");
    // NOREPLACE reports EEXIST first; the Keep Both rename then hits EACCES.
    set_mode(&locked_dir, 0o555);

    let ui = Recorder::new(ConflictResolution::KeepBoth, ErrorAction::Skip);
    let r = run_with(&[stuck.clone(), free.clone()], &dst, &move_opts(), &ui);
    set_mode(&locked_dir, 0o755);

    assert_eq!(r.report.errors.len(), 1, "{:?}", r.report.errors);
    assert_eq!(r.report.renamed, 1);
    assert!(stuck.exists());
    assert!(!free.exists(), "later source was not processed");
    assert_eq!(fs::read(dst.join("free.txt")).unwrap(), b"free");
    assert_eq!(fs::read(dst.join("f.txt")).unwrap(), b"old");
    assert_progress_complete(&r.progress);
}

#[test]
fn replace_file_with_folder_moves_and_leaves_no_temp() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("x");
    write(&src.join("inside"), b"i");
    let dst = tmp.path().join("dst");
    write(&dst.join("x"), b"file");

    let ui = Recorder::new(ConflictResolution::Replace, ErrorAction::Skip);
    let r = run_with(std::slice::from_ref(&src), &dst, &move_opts(), &ui);
    assert!(r.report.is_clean(), "{:?}", r.report.errors);
    assert_eq!(r.report.renamed, 1);
    assert!(!src.exists());
    assert_eq!(fs::read(dst.join("x/inside")).unwrap(), b"i");
    assert_no_temp_files(&dst);
    assert_progress_complete(&r.progress);
}

#[test]
fn failed_replace_of_file_by_folder_restores_the_file() {
    if is_root() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().join("p");
    let src = parent.join("x");
    write(&src.join("inside"), b"i");
    let dst = tmp.path().join("dst");
    write(&dst.join("x"), b"file");
    set_mode(&parent, 0o555); // src cannot leave its folder

    let ui = Recorder::new(ConflictResolution::Replace, ErrorAction::Skip);
    let r = run_with(std::slice::from_ref(&src), &dst, &move_opts(), &ui);
    set_mode(&parent, 0o755);

    assert_eq!(r.report.errors.len(), 1, "{:?}", r.report.errors);
    assert_eq!(
        fs::read(dst.join("x")).unwrap(),
        b"file",
        "replaced file lost"
    );
    assert!(src.join("inside").exists());
    assert_no_temp_files(&dst);
    assert_progress_complete(&r.progress);
}

// ------------------------------------------------- clean-up scope of a move

#[test]
fn move_keeps_entries_created_after_planning() {
    let (_tmp, src, dst) = merge_fixture();
    let late = src.join("late.txt");
    // Conflict 1: the top-level folder (before planning). Conflict 2: the
    // file inside it, asked during the copy — after the walk.
    let ui = HookOnConflict {
        nth: 2,
        hook: || write(&late, b"arrived mid-move"),
        answer: ConflictResolution::Replace,
        seen: Mutex::new(0),
    };
    let r = run_with(std::slice::from_ref(&src), &dst, &move_opts(), &ui);

    assert_eq!(fs::read(&late).unwrap(), b"arrived mid-move", "data lost");
    assert!(!src.join("new.txt").exists(), "copied file was not removed");
    assert_eq!(fs::read(dst.join("d/new.txt")).unwrap(), b"n");
    assert!(!dst.join("d/late.txt").exists());
    assert_eq!(r.report.errors.len(), 1, "{:?}", r.report.errors);
    assert_eq!(r.report.errors[0].path(), Some(src.as_path()));
}

#[test]
fn move_keeps_a_source_replaced_after_planning() {
    let (_tmp, src, dst) = merge_fixture();
    let file = src.join("new.txt");
    let ui = HookOnConflict {
        nth: 2,
        hook: || {
            // Different inode under the same name, copied data is the old one.
            fs::remove_file(&file).unwrap();
            write(&file, b"n");
        },
        answer: ConflictResolution::Replace,
        seen: Mutex::new(0),
    };
    let r = run_with(std::slice::from_ref(&src), &dst, &move_opts(), &ui);
    assert!(file.exists(), "replaced source was deleted");
    assert!(
        r.report
            .errors
            .iter()
            .any(|e| matches!(e, CopyError::SourceChanged { path } if path == &file)),
        "{:?}",
        r.report.errors
    );
}

#[test]
fn clean_move_removes_the_whole_planned_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("d");
    sample_tree(&src);
    let before = snapshot(&src);
    let dst = tmp.path().join("dst");
    fs::create_dir_all(dst.join("d")).unwrap(); // force the copy path
    let r = run_with(
        std::slice::from_ref(&src),
        &dst,
        &move_opts(),
        &Recorder::new(ConflictResolution::Replace, ErrorAction::Abort),
    );
    assert!(r.report.is_clean(), "{:?}", r.report.errors);
    assert!(!src.exists());
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        snapshot(&dst.join("d")).keys().collect::<Vec<_>>()
    );
}
