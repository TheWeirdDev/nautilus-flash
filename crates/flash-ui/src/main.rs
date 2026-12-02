//! `nautilus-flash`: the copy dialog and engine host for the Nautilus extension.

mod app;
mod bridge;
mod chart;
mod dialogs;
mod format;
mod op_view;
mod runner;
mod settings;
mod window;

fn main() -> gtk::glib::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("FLASH_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "nautilus-flash starting"
    );
    app::run()
}
