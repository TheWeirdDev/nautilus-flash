//! Conflict ("Replace or skip files") and error questions as `adw::AlertDialog`s.

use adw::prelude::*;
use flash_core::{ConflictResolution, EntryKind, ErrorAction};
use gtk::glib;

use crate::bridge::{Answer, Pending, Question};

const R_REPLACE: &str = "replace";
const R_SKIP: &str = "skip";
const R_KEEP: &str = "keep-both";
const R_RETRY: &str = "retry";
const R_CANCEL: &str = "cancel";

fn kind_word(k: EntryKind) -> &'static str {
    match k {
        EntryKind::Dir => "folder",
        EntryKind::Symlink => "link",
        EntryKind::File => "file",
    }
}

fn name_of(p: &std::path::Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn folder_of(p: &std::path::Path) -> String {
    p.parent().map(name_of).unwrap_or_default()
}

/// Present `pending` over `parent` and answer it when the user responds.
/// Closing the dialog without a choice answers with the safe option.
pub fn present(parent: &impl IsA<gtk::Widget>, pending: Pending) {
    let (dialog, all) = match &pending.question {
        Question::Conflict {
            src,
            dst,
            src_kind,
            dst_kind,
        } => {
            let d = adw::AlertDialog::new(
                Some("Replace or Skip?"),
                Some(&format!(
                    "The destination already has a {} named “{}” in “{}”.\nSource: {} “{}”.",
                    kind_word(*dst_kind),
                    name_of(dst),
                    folder_of(dst),
                    kind_word(*src_kind),
                    src.display(),
                )),
            );
            d.add_responses(&[
                (R_SKIP, "_Skip"),
                (R_KEEP, "_Keep Both"),
                (R_REPLACE, "_Replace"),
            ]);
            d.set_response_appearance(R_REPLACE, adw::ResponseAppearance::Destructive);
            d.set_default_response(Some(R_KEEP));
            d.set_close_response(R_SKIP);
            let all = gtk::CheckButton::with_mnemonic("_Do this for all conflicts");
            d.set_extra_child(Some(&all));
            (d, all)
        }
        Question::Error { message, .. } => {
            let d = adw::AlertDialog::new(Some("An Error Occurred"), Some(message));
            d.add_responses(&[
                (R_CANCEL, "_Cancel Operation"),
                (R_SKIP, "_Skip"),
                (R_RETRY, "_Retry"),
            ]);
            d.set_response_appearance(R_CANCEL, adw::ResponseAppearance::Destructive);
            d.set_default_response(Some(R_RETRY));
            d.set_close_response(R_SKIP);
            let all = gtk::CheckButton::with_mnemonic("_Skip all errors");
            d.set_extra_child(Some(&all));
            (d, all)
        }
    };

    let is_conflict = matches!(pending.question, Question::Conflict { .. });
    // `choose` gives exactly one callback; move the Pending into it so it is
    // answered (or dropped -> safe default) exactly once.
    let pending = std::cell::Cell::new(Some(pending));
    dialog.choose(
        Some(parent),
        None::<&gtk::gio::Cancellable>,
        glib::clone!(
            #[weak]
            all,
            move |response| {
                let Some(pending) = pending.take() else {
                    return;
                };
                let apply_to_all = all.is_active();
                let answer = if is_conflict {
                    let resolution = match response.as_str() {
                        R_REPLACE => ConflictResolution::Replace,
                        R_KEEP => ConflictResolution::KeepBoth,
                        _ => ConflictResolution::Skip,
                    };
                    Answer::Conflict {
                        resolution,
                        apply_to_all,
                    }
                } else {
                    let action = match response.as_str() {
                        R_RETRY => ErrorAction::Retry,
                        R_CANCEL => ErrorAction::Abort,
                        _ => ErrorAction::Skip,
                    };
                    // The checkbox only means "skip all".
                    Answer::Error {
                        action,
                        apply_to_all: apply_to_all && action == ErrorAction::Skip,
                    }
                };
                tracing::info!(?answer, "user answered");
                pending.answer(answer);
            }
        ),
    );
}
