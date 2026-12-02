//! One operation's panel, laid out like the Windows 10 copy dialog:
//!
//! ```text
//! Copying 3 items from Downloads to Documents
//! 45% complete                                   [⏸] [✕]
//! ▓▓▓▓▓▓▓▓▓░░░░░░░░░░  (bar when collapsed / chart when expanded)
//! ▸ More details
//!     Name: big.iso   Time remaining: About 2 minutes
//!     Items remaining: 12 (1.2 GB)
//! ```

use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::rc::Rc;
use std::time::{Duration, Instant};

use flash_core::{CopyError, Phase, Report};
use gtk::glib;
use gtk::prelude::*;

use crate::chart::ThroughputChart;
use crate::dialogs;
use crate::format;
use crate::runner::{Handle, Outcome};

const SAMPLE_EVERY: Duration = Duration::from_millis(100);

struct Widgets {
    root: gtk::Box,
    title: gtk::Label,
    percent: gtk::Label,
    pause: gtk::Button,
    cancel: gtk::Button,
    bar: gtk::ProgressBar,
    chart: ThroughputChart,
    name: gtk::Label,
    remaining: gtk::Label,
    items: gtk::Label,
    summary: gtk::Label,
}

/// Wall clock that stops while paused (the chart's x is completion, but the
/// rate and ETA need active time only).
#[derive(Default)]
struct ActiveClock {
    started: Option<Instant>,
    paused_at: Option<Instant>,
    paused_total: Duration,
}

impl ActiveClock {
    fn now(&mut self) -> f64 {
        let start = *self.started.get_or_insert_with(Instant::now);
        let end = self.paused_at.unwrap_or_else(Instant::now);
        end.saturating_duration_since(start)
            .saturating_sub(self.paused_total)
            .as_secs_f64()
    }

    fn pause(&mut self) {
        self.paused_at.get_or_insert_with(Instant::now);
    }

    fn resume(&mut self) {
        if let Some(at) = self.paused_at.take() {
            self.paused_total += at.elapsed();
        }
    }
}

fn label(css: &[&str]) -> gtk::Label {
    let l = gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .build();
    for c in css {
        l.add_css_class(c);
    }
    l
}

fn detail_row(grid: &gtk::Grid, row: i32, caption: &str) -> gtk::Label {
    let cap = gtk::Label::builder().label(caption).xalign(1.0).build();
    cap.add_css_class("dim-label");
    let value = label(&[]);
    value.set_hexpand(true);
    grid.attach(&cap, 0, row, 1, 1);
    grid.attach(&value, 1, row, 1, 1);
    value
}

fn build_widgets(title_text: &str) -> Widgets {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
    root.add_css_class("operation");
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    root.set_margin_start(12);
    root.set_margin_end(12);

    let title = label(&[]);
    title.set_text(title_text);

    let percent = label(&["title-3"]);
    percent.set_hexpand(true);
    percent.set_text("Calculating…");
    let pause = gtk::Button::from_icon_name("media-playback-pause-symbolic");
    pause.set_tooltip_text(Some("Pause"));
    let cancel = gtk::Button::from_icon_name("window-close-symbolic");
    cancel.set_tooltip_text(Some("Cancel"));
    for b in [&pause, &cancel] {
        b.add_css_class("circular");
        b.add_css_class("flat");
        b.set_valign(gtk::Align::Center);
    }
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    head.append(&percent);
    head.append(&pause);
    head.append(&cancel);

    let bar = gtk::ProgressBar::new();
    let chart = ThroughputChart::new();
    chart.set_visible(false);

    let grid = gtk::Grid::builder()
        .column_spacing(12)
        .row_spacing(4)
        .margin_top(6)
        .build();
    let name = detail_row(&grid, 0, "Name:");
    let remaining = detail_row(&grid, 1, "Time remaining:");
    let items = detail_row(&grid, 2, "Items remaining:");
    let details = gtk::Box::new(gtk::Orientation::Vertical, 6);
    details.append(&grid);
    let expander = gtk::Expander::builder()
        .label("More details")
        .child(&details)
        .build();
    // Windows swaps the thin bar for the chart when details are shown.
    expander.connect_expanded_notify(glib::clone!(
        #[weak]
        bar,
        #[weak]
        chart,
        move |e| {
            chart.set_visible(e.is_expanded());
            bar.set_visible(!e.is_expanded());
            crate::settings::set_details_expanded(e.is_expanded());
        }
    ));
    // Remembered like Windows does; set after connecting so visibility syncs.
    let start_expanded = crate::settings::details_expanded();
    expander.set_expanded(start_expanded);
    chart.set_visible(start_expanded);
    bar.set_visible(!start_expanded);

    let summary = label(&["dim-label"]);
    summary.set_wrap(true);
    summary.set_visible(false);

    root.append(&title);
    root.append(&head);
    root.append(&bar);
    root.append(&chart);
    root.append(&expander);
    root.append(&summary);
    Widgets {
        root,
        title,
        percent,
        pause,
        cancel,
        bar,
        chart,
        name,
        remaining,
        items,
        summary,
    }
}

fn summarize(outcome: &Outcome) -> (String, bool) {
    match outcome {
        Err(e) => (format!("Could not start: {e}"), false),
        Ok(r) if r.aborted => (format!("Stopped after an error. {}", error_tail(r)), false),
        Ok(r) if r.cancelled => ("Cancelled.".to_owned(), false),
        Ok(r) if !r.errors.is_empty() => (error_tail(r), false),
        Ok(r) => (finished_text(r), true),
    }
}

fn error_tail(r: &Report) -> String {
    let list: Vec<String> = r.errors.iter().take(3).map(CopyError::to_string).collect();
    let more = r.errors.len().saturating_sub(3);
    let mut s = format!("{} problem(s): {}", r.errors.len(), list.join("; "));
    if more > 0 {
        let _ = write!(s, " … and {more} more"); // writing to a String cannot fail
    }
    s
}

fn finished_text(r: &Report) -> String {
    let secs = r.elapsed.as_secs_f64().max(1e-3);
    #[allow(clippy::cast_precision_loss)]
    let avg = r.bytes_copied as f64 / secs;
    format!(
        "Done: {} in {:.1} s ({} average).",
        format::size(r.bytes_copied),
        secs,
        format::rate(avg)
    )
}

/// Pause/resume and cancel buttons.
fn wire_controls(
    w: &Rc<Widgets>,
    handle: &Rc<Handle>,
    clock: &Rc<RefCell<ActiveClock>>,
    paused: &Rc<Cell<bool>>,
) {
    let (w, handle, clock, paused) = (w.clone(), handle.clone(), clock.clone(), paused.clone());
    w.pause.connect_clicked(glib::clone!(
        #[strong]
        handle,
        #[strong]
        clock,
        #[strong]
        paused,
        #[strong]
        w,
        move |b| {
            if paused.get() {
                handle.control.resume();
                clock.borrow_mut().resume();
                w.chart.rebase();
                b.set_icon_name("media-playback-pause-symbolic");
                b.set_tooltip_text(Some("Pause"));
            } else {
                handle.control.pause();
                clock.borrow_mut().pause();
                b.set_icon_name("media-playback-start-symbolic");
                b.set_tooltip_text(Some("Resume"));
                w.percent.set_text("Paused");
            }
            paused.set(!paused.get());
        }
    ));

    w.cancel.connect_clicked(glib::clone!(
        #[strong]
        handle,
        move |b| {
            b.set_sensitive(false);
            handle.control.cancel();
        }
    ));
}

/// Builds the panel and wires it to the running operation. `on_done` gets
/// `true` when the operation finished cleanly (the window may auto-remove it).
pub fn build(handle: Handle, on_done: impl Fn(&gtk::Box, bool) + 'static) -> gtk::Box {
    let w = Rc::new(build_widgets(&handle.spec.title(false)));
    let clock = Rc::new(RefCell::new(ActiveClock::default()));
    let paused = Rc::new(Cell::new(false));
    let handle = Rc::new(handle);

    wire_controls(&w, &handle, &clock, &paused);

    // Questions from the engine -> dialogs (one at a time; engine serializes).
    glib::spawn_future_local(glib::clone!(
        #[strong]
        handle,
        #[weak(rename_to = root)]
        w.root,
        async move {
            while let Ok(pending) = handle.questions.recv().await {
                dialogs::present(&root, pending);
            }
        }
    ));

    // 10 Hz sampler: lock-free snapshot -> labels + chart.
    let sampler = glib::timeout_add_local(
        SAMPLE_EVERY,
        glib::clone!(
            #[strong]
            handle,
            #[strong]
            clock,
            #[strong]
            paused,
            #[strong]
            w,
            move || {
                let s = handle.progress.snapshot();
                if !paused.get() {
                    let t = clock.borrow_mut().now();
                    w.chart.push(t, s.bytes_done, s.total_bytes);
                    match s.phase {
                        Phase::Planning => w.percent.set_text("Calculating…"),
                        Phase::Finishing => w.percent.set_text("Finishing…"),
                        Phase::Copying | Phase::Done => {
                            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                            let pct = (s.fraction() * 100.0).floor() as u32;
                            w.percent.set_text(&format!("{pct}% complete"));
                        }
                    }
                    w.remaining
                        .set_text(&format::remaining(w.chart.eta(s.bytes_done, s.total_bytes)));
                }
                w.bar.set_fraction(s.fraction());
                if let Some(cur) = &s.current {
                    w.name.set_text(
                        &cur.file_name()
                            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                    );
                }
                let left_items = s.total_files.saturating_sub(s.files_done);
                let left_bytes = s.total_bytes.saturating_sub(s.bytes_done);
                w.items
                    .set_text(&format!("{} ({})", left_items, format::size(left_bytes)));
                glib::ControlFlow::Continue
            }
        ),
    );

    // Completion.
    let on_done = Rc::new(on_done);
    glib::spawn_future_local(glib::clone!(
        #[strong]
        handle,
        #[strong]
        w,
        async move {
            let outcome = handle.done.recv().await.unwrap_or_else(|e| {
                tracing::error!(error = %e, "engine thread vanished");
                Err(CopyError::Cancelled)
            });
            sampler.remove();
            let (text, clean) = summarize(&outcome);
            w.title.set_text(&handle.spec.title(true));
            w.percent
                .set_text(if clean { "100% complete" } else { "Incomplete" });
            if clean {
                w.bar.set_fraction(1.0);
            }
            w.pause.set_visible(false);
            w.cancel.set_icon_name("object-select-symbolic");
            w.cancel.set_tooltip_text(Some("Dismiss"));
            w.cancel.set_sensitive(true);
            w.summary.set_text(&text);
            w.summary.set_visible(true);
            on_done(&w.root, clean);
            let dismiss = on_done.clone();
            w.cancel.connect_clicked(glib::clone!(
                #[weak(rename_to = root)]
                w.root,
                move |_| dismiss(&root, true)
            ));
        }
    ));

    w.root.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_excludes_paused_time() {
        let mut c = ActiveClock::default();
        let t0 = c.now();
        c.pause();
        std::thread::sleep(Duration::from_millis(30));
        let during = c.now();
        c.resume();
        let after = c.now();
        assert!(
            during - t0 < 0.02,
            "clock advanced while paused: {}",
            during - t0
        );
        assert!(
            after - t0 < 0.02,
            "pause leaked into active time: {}",
            after - t0
        );
    }

    #[test]
    fn summaries() {
        let clean = Report {
            bytes_copied: 2_000_000,
            elapsed: Duration::from_secs(2),
            ..Report::default()
        };
        let (text, ok) = summarize(&Ok(clean));
        assert!(ok);
        assert_eq!(text, "Done: 2.0 MB in 2.0 s (1.0 MB/s average).");

        let cancelled = Report {
            cancelled: true,
            ..Report::default()
        };
        assert_eq!(summarize(&Ok(cancelled)), ("Cancelled.".to_owned(), false));

        let mut errs = Report::default();
        for _ in 0..5 {
            errs.errors.push(CopyError::Cancelled);
        }
        let (text, ok) = summarize(&Ok(errs));
        assert!(!ok);
        assert!(text.starts_with("5 problem(s): "), "{text}");
        assert!(text.ends_with("… and 2 more"), "{text}");
    }
}
