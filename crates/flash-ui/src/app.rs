//! Single-instance application.
//!
//! Entry points (all converge on [`App::start`]):
//!  * D-Bus: `org.gtk.Actions.Activate("copy" | "move", [<(sas) dest_uri, source_uris>])`
//!    on the application object — used by the Nautilus extension; the app is
//!    D-Bus activatable (`--gapplication-service`).
//!  * CLI: `nautilus-flash copy|move DEST SOURCE...` (paths or URIs),
//!    forwarded to the primary instance by `GApplication`.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use flash_core::{CopyOptions, Operation};
use gtk::{gio, glib};

use crate::runner::{self, Spec};
use crate::window::OpsWindow;

pub const APP_ID: &str = "io.github.nautilus_flash.Flash";
const PARAM_TYPE: &str = "(sas)";

const USAGE: &str = "usage: nautilus-flash copy|move DEST SOURCE...";

/// Parse `(dest_uri, [source_uri…])` into local paths.
pub fn spec_from_uris(
    operation: Operation,
    dest: &str,
    sources: &[String],
) -> Result<Spec, String> {
    let to_path = |uri: &str| {
        gio::File::for_uri(uri)
            .path()
            .ok_or_else(|| format!("not a local file: {uri}"))
    };
    if sources.is_empty() {
        return Err("no sources given".to_owned());
    }
    Ok(Spec {
        operation,
        dest: to_path(dest)?,
        sources: sources
            .iter()
            .map(|s| to_path(s))
            .collect::<Result<_, _>>()?,
    })
}

/// Parse CLI words `copy|move DEST SOURCE...` (paths or URIs).
pub fn spec_from_args(args: &[String]) -> Result<Spec, String> {
    let (verb, rest) = args.split_first().ok_or(USAGE)?;
    let operation = match verb.as_str() {
        "copy" => Operation::Copy,
        "move" => Operation::Move,
        _ => return Err(USAGE.to_owned()),
    };
    let (dest, sources) = rest.split_first().ok_or(USAGE)?;
    if sources.is_empty() {
        return Err(USAGE.to_owned());
    }
    let to_path = |arg: &str| -> Result<PathBuf, String> {
        gio::File::for_commandline_arg(arg)
            .path()
            .ok_or_else(|| format!("not a local file: {arg}"))
    };
    Ok(Spec {
        operation,
        dest: to_path(dest)?,
        sources: sources
            .iter()
            .map(|s| to_path(s))
            .collect::<Result<_, _>>()?,
    })
}

/// Engine options. `FLASH_LIMIT_MIBPS` sets a bandwidth limit — a
/// development/testing knob for watching the dialog on fast disks.
fn options_from_env() -> CopyOptions {
    let limit = std::env::var("FLASH_LIMIT_MIBPS")
        .ok()
        .and_then(|v| match v.parse::<u64>() {
            Ok(mib) => mib
                .checked_mul(1024 * 1024)
                .and_then(std::num::NonZeroU64::new),
            Err(e) => {
                tracing::warn!(value = %v, error = %e, "ignoring invalid FLASH_LIMIT_MIBPS");
                None
            }
        });
    CopyOptions {
        bandwidth_limit: limit,
        ..CopyOptions::default()
    }
}

struct App {
    app: adw::Application,
    window: RefCell<Option<Rc<OpsWindow>>>,
}

impl App {
    fn start(&self, spec: Spec) {
        tracing::info!(?spec, "starting operation");
        let window = self
            .window
            .borrow_mut()
            .get_or_insert_with(|| OpsWindow::new(&self.app))
            .clone();
        match runner::start(spec, &options_from_env()) {
            Ok(handle) => window.add(handle),
            Err(e) => tracing::error!(error = %e, "could not spawn engine thread"),
        }
    }

    fn install_actions(self: &Rc<Self>) {
        for (name, op) in [("copy", Operation::Copy), ("move", Operation::Move)] {
            let action = gio::SimpleAction::new(
                name,
                Some(glib::VariantTy::new(PARAM_TYPE).expect("valid type")),
            );
            action.connect_activate(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, param| {
                    let Some((dest, sources)) =
                        param.and_then(glib::Variant::get::<(String, Vec<String>)>)
                    else {
                        tracing::error!(?param, "{name}: expected {PARAM_TYPE}");
                        return;
                    };
                    match spec_from_uris(op, &dest, &sources) {
                        Ok(spec) => this.start(spec),
                        Err(e) => tracing::error!(error = %e, "{name}: rejected request"),
                    }
                }
            ));
            self.app.add_action(&action);
        }
    }
}

pub fn run() -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    let state = Rc::new(App {
        app: app.clone(),
        window: RefCell::new(None),
    });
    state.install_actions();

    // org.freedesktop.Application.Activate (DBusActivatable launch): there is
    // no UI without an operation, so only raise the window if one exists.
    app.connect_activate(glib::clone!(
        #[strong]
        state,
        move |_| {
            if let Some(w) = state.window.borrow().as_ref() {
                w.present();
            } else {
                tracing::info!("activated with no operations; nothing to show");
            }
        }
    ));

    app.connect_command_line(glib::clone!(
        #[strong]
        state,
        move |_, cmdline| {
            let args: Vec<String> = cmdline
                .arguments()
                .iter()
                .skip(1)
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            if args.is_empty() {
                // Plain launch: nothing to do unless operations are showing.
                if let Some(w) = state.window.borrow().as_ref() {
                    w.present();
                }
                return glib::ExitCode::SUCCESS;
            }
            match spec_from_args(&args) {
                Ok(spec) => {
                    state.start(spec);
                    glib::ExitCode::SUCCESS
                }
                Err(e) => {
                    cmdline.printerr_literal(&format!("{e}\n"));
                    glib::ExitCode::from(2)
                }
            }
        }
    ));

    app.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn uris_to_paths() {
        let spec = spec_from_uris(
            Operation::Copy,
            "file:///tmp/dst",
            &s(&["file:///tmp/a%20b.txt"]),
        )
        .unwrap();
        assert_eq!(spec.dest, PathBuf::from("/tmp/dst"));
        assert_eq!(spec.sources, [PathBuf::from("/tmp/a b.txt")]);
    }

    #[test]
    fn non_local_uris_are_rejected() {
        assert!(spec_from_uris(Operation::Copy, "trash:///", &s(&["file:///a"])).is_err());
        assert!(spec_from_uris(Operation::Copy, "file:///d", &s(&["sftp://host/a"])).is_err());
        assert!(spec_from_uris(Operation::Copy, "file:///d", &[]).is_err());
    }

    #[test]
    fn cli_args() {
        let spec = spec_from_args(&s(&["move", "/tmp/d", "/tmp/a", "file:///tmp/b"])).unwrap();
        assert_eq!(spec.operation, Operation::Move);
        assert_eq!(
            spec.sources,
            [PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]
        );
        assert!(spec_from_args(&s(&["copy", "/tmp/d"])).is_err());
        assert!(spec_from_args(&s(&["rename", "/a", "/b"])).is_err());
        assert!(spec_from_args(&[]).is_err());
    }
}
