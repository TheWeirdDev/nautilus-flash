//! Tiny persisted UI preferences in `$XDG_CONFIG_HOME/nautilus-flash/ui.ini`.
//!
//! A key file instead of `GSettings`: no schema to install or compile, and the
//! Nautilus extension can read the same directory for its own flags.

use std::path::PathBuf;

use gtk::glib;

const GROUP: &str = "dialog";
const KEY_DETAILS: &str = "details-expanded";

fn path() -> PathBuf {
    glib::user_config_dir()
        .join("nautilus-flash")
        .join("ui.ini")
}

#[must_use]
pub fn details_expanded() -> bool {
    let kf = glib::KeyFile::new();
    match kf.load_from_file(path(), glib::KeyFileFlags::NONE) {
        Ok(()) => kf.boolean(GROUP, KEY_DETAILS).unwrap_or(false),
        Err(e) if e.matches(glib::FileError::Noent) => false,
        Err(e) => {
            tracing::warn!(error = %e, "cannot read UI settings; using defaults");
            false
        }
    }
}

pub fn set_details_expanded(expanded: bool) {
    let path = path();
    let kf = glib::KeyFile::new();
    // Preserve other keys; a missing file is fine.
    if let Err(e) = kf.load_from_file(&path, glib::KeyFileFlags::KEEP_COMMENTS) {
        if !e.matches(glib::FileError::Noent) {
            tracing::warn!(error = %e, "cannot read UI settings before saving");
        }
    }
    kf.set_boolean(GROUP, KEY_DETAILS, expanded);
    if let Some(dir) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::warn!(error = %e, dir = %dir.display(), "cannot create settings directory");
            return;
        }
    }
    if let Err(e) = kf.save_to_file(&path) {
        tracing::warn!(error = %e, path = %path.display(), "cannot save UI settings");
    }
}
