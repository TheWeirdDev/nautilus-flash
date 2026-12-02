//! Worker-thread <-> UI-thread bridge for engine questions.
//!
//! The engine asks conflict/error questions synchronously on a worker thread
//! (calls are already serialized by the engine). The bridge forwards each
//! question over an async channel to the GTK main loop and blocks the worker
//! on a one-shot reply. "Apply to all" answers are remembered so later
//! questions of the same kind are answered without bothering the user.
//!
//! GTK-free on purpose: unit-testable with a plain responder thread.

use std::path::PathBuf;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Mutex, PoisonError};

use flash_core::{Conflict, ConflictResolution, CopyError, EntryKind, ErrorAction, Interaction};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    Conflict {
        src: PathBuf,
        dst: PathBuf,
        src_kind: EntryKind,
        dst_kind: EntryKind,
    },
    Error {
        message: String,
        path: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Conflict {
        resolution: ConflictResolution,
        apply_to_all: bool,
    },
    Error {
        action: ErrorAction,
        apply_to_all: bool,
    },
}

/// A question plus the channel its single answer goes back on.
pub struct Pending {
    pub question: Question,
    reply: SyncSender<Answer>,
}

impl Pending {
    /// Deliver the answer. A dropped `Pending` (dialog destroyed) makes the
    /// worker fall back to a safe default instead of hanging.
    pub fn answer(self, answer: Answer) {
        if self.reply.send(answer).is_err() {
            tracing::warn!("worker stopped waiting before the answer arrived");
        }
    }
}

pub struct Bridge {
    tx: async_channel::Sender<Pending>,
    sticky_conflict: Mutex<Option<ConflictResolution>>,
    sticky_error: Mutex<Option<ErrorAction>>,
}

impl Bridge {
    #[must_use]
    pub fn new(tx: async_channel::Sender<Pending>) -> Self {
        Self {
            tx,
            sticky_conflict: Mutex::new(None),
            sticky_error: Mutex::new(None),
        }
    }

    fn ask(&self, question: Question) -> Option<Answer> {
        let (reply, rx) = sync_channel(1);
        if let Err(e) = self.tx.send_blocking(Pending { question, reply }) {
            tracing::error!(error = %e, "UI is gone; using safe default");
            return None;
        }
        if let Ok(a) = rx.recv() {
            Some(a)
        } else {
            tracing::warn!("question dismissed without an answer; using safe default");
            None
        }
    }
}

impl Interaction for Bridge {
    fn on_conflict(&self, c: &Conflict<'_>) -> ConflictResolution {
        if let Some(r) = *self
            .sticky_conflict
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            return r;
        }
        let question = Question::Conflict {
            src: c.src.to_path_buf(),
            dst: c.dst.to_path_buf(),
            src_kind: c.src_kind,
            dst_kind: c.dst_kind,
        };
        match self.ask(question) {
            Some(Answer::Conflict {
                resolution,
                apply_to_all,
            }) => {
                if apply_to_all {
                    *self
                        .sticky_conflict
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(resolution);
                }
                resolution
            }
            // Never overwrite anything without an explicit answer.
            Some(Answer::Error { .. }) | None => ConflictResolution::Skip,
        }
    }

    fn on_error(&self, e: &CopyError) -> ErrorAction {
        if let Some(a) = *self
            .sticky_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            return a;
        }
        let question = Question::Error {
            message: e.to_string(),
            path: e.path().map(PathBuf::from),
        };
        match self.ask(question) {
            Some(Answer::Error {
                action,
                apply_to_all,
            }) => {
                // "Retry for all" would loop on a permanent error.
                if apply_to_all && action != ErrorAction::Retry {
                    *self
                        .sticky_error
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(action);
                }
                action
            }
            Some(Answer::Conflict { .. }) | None => ErrorAction::Skip,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn conflict() -> Conflict<'static> {
        Conflict {
            src: Path::new("/s/a"),
            dst: Path::new("/d/a"),
            src_kind: EntryKind::File,
            dst_kind: EntryKind::File,
        }
    }

    /// Responder thread answering every question with `answer`; counts questions.
    fn responder(answer: Answer) -> (Bridge, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
        let (tx, rx) = async_channel::unbounded::<Pending>();
        let asked = Arc::new(AtomicUsize::new(0));
        let counter = asked.clone();
        let handle = std::thread::spawn(move || {
            while let Ok(p) = rx.recv_blocking() {
                counter.fetch_add(1, Ordering::SeqCst);
                p.answer(answer);
            }
        });
        (Bridge::new(tx), asked, handle)
    }

    #[test]
    fn forwards_conflict_answer() {
        let (bridge, asked, h) = responder(Answer::Conflict {
            resolution: ConflictResolution::Replace,
            apply_to_all: false,
        });
        assert_eq!(bridge.on_conflict(&conflict()), ConflictResolution::Replace);
        assert_eq!(bridge.on_conflict(&conflict()), ConflictResolution::Replace);
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        drop(bridge);
        h.join().unwrap();
    }

    #[test]
    fn apply_to_all_is_sticky() {
        let (bridge, asked, h) = responder(Answer::Conflict {
            resolution: ConflictResolution::KeepBoth,
            apply_to_all: true,
        });
        for _ in 0..5 {
            assert_eq!(
                bridge.on_conflict(&conflict()),
                ConflictResolution::KeepBoth
            );
        }
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        drop(bridge);
        h.join().unwrap();
    }

    #[test]
    fn retry_for_all_is_not_sticky() {
        let (bridge, asked, h) = responder(Answer::Error {
            action: ErrorAction::Retry,
            apply_to_all: true,
        });
        let e = CopyError::Cancelled;
        assert_eq!(bridge.on_error(&e), ErrorAction::Retry);
        assert_eq!(bridge.on_error(&e), ErrorAction::Retry);
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        drop(bridge);
        h.join().unwrap();
    }

    #[test]
    fn closed_ui_falls_back_to_safe_defaults() {
        let (tx, rx) = async_channel::unbounded::<Pending>();
        drop(rx);
        let bridge = Bridge::new(tx);
        assert_eq!(bridge.on_conflict(&conflict()), ConflictResolution::Skip);
        assert_eq!(bridge.on_error(&CopyError::Cancelled), ErrorAction::Skip);
    }

    #[test]
    fn dropped_pending_does_not_hang_the_worker() {
        let (tx, rx) = async_channel::unbounded::<Pending>();
        let h = std::thread::spawn(move || {
            while let Ok(p) = rx.recv_blocking() {
                drop(p); // dialog destroyed without answering
            }
        });
        let bridge = Bridge::new(tx);
        assert_eq!(bridge.on_conflict(&conflict()), ConflictResolution::Skip);
        drop(bridge);
        h.join().unwrap();
    }
}
