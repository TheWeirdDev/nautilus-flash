//! Starts one engine run on its own thread and exposes everything the UI
//! needs: lock-free progress, pause/cancel control, the question stream and
//! the final result.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use flash_core::{Control, CopyError, CopyOptions, Operation, Progress, Report};

use crate::bridge::{Bridge, Pending};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub operation: Operation,
    pub sources: Vec<PathBuf>,
    pub dest: PathBuf,
}

impl Spec {
    /// "Copying 3 items from Downloads to Documents".
    #[must_use]
    pub fn title(&self, done: bool) -> String {
        let verb = match (self.operation, done) {
            (Operation::Copy, false) => "Copying",
            (Operation::Move, false) => "Moving",
            (Operation::Copy, true) => "Copied",
            (Operation::Move, true) => "Moved",
        };
        let what = match self.sources.as_slice() {
            [one] => format!("“{}”", display_name(one)),
            many => crate::format::items(many.len() as u64),
        };
        let from = self
            .sources
            .first()
            .and_then(|p| p.parent())
            .map(display_name);
        let to = display_name(&self.dest);
        match from {
            Some(from) => format!("{verb} {what} from {from} to {to}"),
            None => format!("{verb} {what} to {to}"),
        }
    }
}

fn display_name(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

pub type Outcome = Result<Report, CopyError>;

pub struct Handle {
    pub spec: Spec,
    pub progress: Arc<Progress>,
    pub control: Arc<Control>,
    pub questions: async_channel::Receiver<Pending>,
    pub done: async_channel::Receiver<Outcome>,
}

/// Spawn the engine. Errors only if the OS refuses to create a thread.
pub fn start(spec: Spec, opts: &CopyOptions) -> std::io::Result<Handle> {
    let progress = Arc::new(Progress::new());
    let control = Arc::new(Control::new());
    let (q_tx, q_rx) = async_channel::unbounded();
    let (done_tx, done_rx) = async_channel::bounded(1);

    let (p, c, s) = (progress.clone(), control.clone(), spec.clone());
    let opts = CopyOptions {
        operation: spec.operation,
        ..opts.clone()
    };
    std::thread::Builder::new()
        .name("flash-run".into())
        .spawn(move || {
            let bridge = Bridge::new(q_tx);
            let outcome = flash_core::run(&s.sources, &s.dest, &opts, &p, &c, &bridge);
            match &outcome {
                Ok(r) => tracing::info!(
                    errors = r.errors.len(),
                    cancelled = r.cancelled,
                    "run finished"
                ),
                Err(e) => tracing::error!(error = %e, "run failed before starting"),
            }
            if done_tx.send_blocking(outcome).is_err() {
                tracing::warn!("UI closed before the run finished");
            }
        })?;

    Ok(Handle {
        spec,
        progress,
        control,
        questions: q_rx,
        done: done_rx,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(op: Operation, sources: &[&str], dest: &str) -> Spec {
        Spec {
            operation: op,
            sources: sources.iter().map(PathBuf::from).collect(),
            dest: PathBuf::from(dest),
        }
    }

    #[test]
    fn titles() {
        let s = spec(
            Operation::Copy,
            &["/home/u/Downloads/a.iso"],
            "/home/u/Documents",
        );
        assert_eq!(
            s.title(false),
            "Copying “a.iso” from Downloads to Documents"
        );
        let s = spec(Operation::Move, &["/a/x", "/a/y"], "/b");
        assert_eq!(s.title(false), "Moving 2 items from a to b");
        assert_eq!(s.title(true), "Moved 2 items from a to b");
    }

    #[test]
    fn root_destination_uses_full_path() {
        let s = spec(Operation::Copy, &["/a/x"], "/");
        assert_eq!(s.title(false), "Copying “x” from a to /");
    }

    #[test]
    fn end_to_end_run_reports_through_channels() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("f.txt");
        std::fs::write(&src, b"data").unwrap();
        let dst = tmp.path().join("out");
        std::fs::create_dir(&dst).unwrap();

        let h = start(
            spec(
                Operation::Copy,
                &[src.to_str().unwrap()],
                dst.to_str().unwrap(),
            ),
            &CopyOptions::default(),
        )
        .unwrap();
        let report = h.done.recv_blocking().unwrap().unwrap();
        assert!(report.is_clean());
        assert_eq!(std::fs::read(dst.join("f.txt")).unwrap(), b"data");
        assert_eq!(h.progress.snapshot().phase, flash_core::Phase::Done);
    }
}
