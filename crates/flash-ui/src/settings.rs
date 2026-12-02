//! Tiny persisted UI preferences in `$XDG_CONFIG_HOME/nautilus-flash/ui.ini`.
//!
//! A key file instead of `GSettings`: no schema to install or compile, and the
//! Nautilus extension can read the same directory for its own flags.

use std::path::{Path, PathBuf};

use gtk::glib;

const GROUP: &str = "dialog";
const KEY_DETAILS: &str = "details-expanded";
/// Details (with the chart) are shown until the user collapses them.
const DETAILS_DEFAULT: bool = true;

fn path() -> PathBuf {
    glib::user_config_dir()
        .join("nautilus-flash")
        .join("ui.ini")
}

#[must_use]
pub fn details_expanded() -> bool {
    details_expanded_in(&path())
}

pub fn set_details_expanded(expanded: bool) {
    set_details_expanded_in(&path(), expanded);
}

fn details_expanded_in(path: &Path) -> bool {
    let kf = glib::KeyFile::new();
    match kf.load_from_file(path, glib::KeyFileFlags::NONE) {
        Ok(()) => match kf.boolean(GROUP, KEY_DETAILS) {
            Ok(v) => v,
            Err(e)
                if e.matches(glib::KeyFileError::KeyNotFound)
                    || e.matches(glib::KeyFileError::GroupNotFound) =>
            {
                DETAILS_DEFAULT
            }
            Err(e) => {
                tracing::warn!(error = %e, "invalid {KEY_DETAILS}; using default");
                DETAILS_DEFAULT
            }
        },
        Err(e) if e.matches(glib::FileError::Noent) => DETAILS_DEFAULT,
        Err(e) => {
            tracing::warn!(error = %e, "cannot read UI settings; using defaults");
            DETAILS_DEFAULT
        }
    }
}

fn set_details_expanded_in(path: &Path, expanded: bool) {
    let kf = glib::KeyFile::new();
    // Preserve other keys; a missing file is fine.
    if let Err(e) = kf.load_from_file(path, glib::KeyFileFlags::KEEP_COMMENTS) {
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
    if let Err(e) = kf.save_to_file(path) {
        tracing::warn!(error = %e, path = %path.display(), "cannot save UI settings");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_default_to_expanded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nautilus-flash").join("ui.ini");
        assert!(details_expanded_in(&path), "missing file");

        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[other]\nx=1\n").unwrap();
        assert!(details_expanded_in(&path), "missing group");

        std::fs::write(&path, "[dialog]\n").unwrap();
        assert!(details_expanded_in(&path), "missing key");

        std::fs::write(&path, "[dialog]\ndetails-expanded=maybe\n").unwrap();
        assert!(details_expanded_in(&path), "invalid value");
    }

    #[test]
    fn stored_choice_round_trips_and_keeps_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nautilus-flash").join("ui.ini");
        set_details_expanded_in(&path, false);
        assert!(!details_expanded_in(&path));

        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("# note\n{text}[other]\nx=1\n")).unwrap();
        set_details_expanded_in(&path, true);
        assert!(details_expanded_in(&path));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# note") && text.contains("x=1"), "{text}");
    }
}
