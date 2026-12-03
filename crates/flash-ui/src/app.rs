//! Single-instance application.
//!
//! Entry points (all converge on [`App::start`]):
//!  * D-Bus: `org.gtk.Actions.Activate("copy" | "move", [<(sas) dest_uri, source_uris>])`
//!    on the application object — used by the Nautilus extension; the app is
//!    D-Bus activatable (`--gapplication-service`).
//!  * CLI: `nautilus-flash copy|move DEST SOURCE...` (paths or URIs),
//!    forwarded to the primary instance by `GApplication`.

use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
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
///
/// Relative paths resolve against *this* process's working directory.
#[deprecated(note = "resolves relative paths in the primary instance's cwd; use spec_from_cmdline")]
#[allow(dead_code)] // kept for the deprecation period; no callers left
pub fn spec_from_args(args: &[String]) -> Result<Spec, String> {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    spec_from_cmdline(&args, |arg| gio::File::for_commandline_arg(arg))
}

/// Parse CLI words `copy|move DEST SOURCE...` (paths or URIs). `resolve`
/// turns each path argument into a file; pass
/// [`gio::ApplicationCommandLine::create_file_for_arg`] so relative paths
/// resolve in the *invoking* shell's directory, not the primary instance's.
pub fn spec_from_cmdline(
    args: &[OsString],
    resolve: impl Fn(&OsStr) -> gio::File,
) -> Result<Spec, String> {
    let (verb, rest) = args.split_first().ok_or(USAGE)?;
    let operation = match verb.to_str() {
        Some("copy") => Operation::Copy,
        Some("move") => Operation::Move,
        _ => return Err(USAGE.to_owned()),
    };
    let (dest, sources) = rest.split_first().ok_or(USAGE)?;
    if sources.is_empty() {
        return Err(USAGE.to_owned());
    }
    let to_path = |arg: &OsString| -> Result<PathBuf, String> {
        resolve(arg)
            .path()
            .ok_or_else(|| format!("not a local file: {}", arg.to_string_lossy()))
    };
    Ok(Spec {
        operation,
        dest: to_path(dest)?,
        sources: sources.iter().map(to_path).collect::<Result<_, _>>()?,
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
            // Kept as OsString: non-UTF-8 file names are legal.
            let args: Vec<OsString> = cmdline.arguments().into_iter().skip(1).collect();
            if args.is_empty() {
                // Plain launch: nothing to do unless operations are showing.
                if let Some(w) = state.window.borrow().as_ref() {
                    w.present();
                }
                return glib::ExitCode::SUCCESS;
            }
            match spec_from_cmdline(&args, |arg| cmdline.create_file_for_arg(arg)) {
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

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    fn in_dir(cwd: &'static str) -> impl Fn(&OsStr) -> gio::File {
        move |arg| gio::File::for_commandline_arg_and_cwd(arg, cwd)
    }

    #[test]
    fn relative_args_resolve_in_the_callers_directory() {
        let spec =
            spec_from_cmdline(&os(&["move", "../dst", "a.txt"]), in_dir("/home/u/work")).unwrap();
        assert_eq!(spec.dest, PathBuf::from("/home/u/dst"));
        assert_eq!(spec.sources, [PathBuf::from("/home/u/work/a.txt")]);
    }

    #[test]
    fn non_utf8_args_survive() {
        use std::os::unix::ffi::OsStrExt;
        let name = OsStr::from_bytes(b"/tmp/\xe9t\xe9");
        let args = vec![
            OsString::from("copy"),
            OsString::from("/tmp/d"),
            name.to_owned(),
        ];
        let spec = spec_from_cmdline(&args, in_dir("/")).unwrap();
        assert_eq!(spec.sources, [PathBuf::from(name)]);
    }

    #[test]
    fn cmdline_args() {
        let spec = spec_from_cmdline(
            &os(&["move", "/tmp/d", "/tmp/a", "file:///tmp/b"]),
            in_dir("/"),
        )
        .unwrap();
        assert_eq!(spec.operation, Operation::Move);
        assert_eq!(
            spec.sources,
            [PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]
        );
        assert!(spec_from_cmdline(&os(&["copy", "/tmp/d"]), in_dir("/")).is_err());
        assert!(spec_from_cmdline(&os(&["rename", "/a", "/b"]), in_dir("/")).is_err());
        assert!(spec_from_cmdline(&[], in_dir("/")).is_err());
    }

    #[test]
    #[allow(deprecated)]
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
