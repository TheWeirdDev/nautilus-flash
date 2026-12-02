//! `FlashThroughputChart`: Windows-style speed graph drawn with GSK.
//!
//! Layers (back to front): completed-region tint, throughput area + top
//! stroke, current-speed rule with its label, frame. All geometry comes from
//! [`ThroughputModel`]; drawing is O(BUCKETS) per frame.

use std::cell::{Cell, RefCell};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

use super::model::{BUCKETS, ThroughputModel};
use crate::format;

const MIN_HEIGHT: i32 = 72;
const NAT_HEIGHT: i32 = 96;
const MIN_WIDTH: i32 = 240;
const NAT_WIDTH: i32 = 420;
const LABEL_PAD: f32 = 4.0;

#[allow(clippy::wildcard_imports)] // idiomatic gtk-rs subclass module
mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ThroughputChart {
        pub model: RefCell<ThroughputModel>,
        pub fraction: Cell<f64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ThroughputChart {
        const NAME: &'static str = "FlashThroughputChart";
        type Type = super::ThroughputChart;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("throughput-chart");
            klass.set_accessible_role(gtk::AccessibleRole::Img);
        }
    }

    impl ObjectImpl for ThroughputChart {}

    impl WidgetImpl for ThroughputChart {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (MIN_WIDTH, NAT_WIDTH, -1, -1),
                _ => (MIN_HEIGHT, NAT_HEIGHT, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            #[allow(clippy::cast_precision_loss)]
            let (w, h) = (widget.width() as f32, widget.height() as f32);
            if w <= 1.0 || h <= 1.0 {
                return;
            }
            let model = self.model.borrow();
            let palette = Palette::for_widget(&widget);
            draw(
                snapshot,
                &widget,
                &model,
                self.fraction.get(),
                w,
                h,
                &palette,
            );
        }
    }
}

glib::wrapper! {
    pub struct ThroughputChart(ObjectSubclass<imp::ThroughputChart>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for ThroughputChart {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl ThroughputChart {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one progress sample; redraws only if mapped (cheap when collapsed).
    pub fn push(&self, t: f64, bytes_done: u64, total_bytes: u64) {
        let imp = self.imp();
        imp.model.borrow_mut().push(t, bytes_done, total_bytes);
        #[allow(clippy::cast_precision_loss)]
        let fraction = if total_bytes == 0 {
            0.0
        } else {
            (bytes_done as f64 / total_bytes as f64).clamp(0.0, 1.0)
        };
        imp.fraction.set(fraction);
        let rate = imp.model.borrow().current_rate().unwrap_or(0.0);
        self.update_property(&[gtk::accessible::Property::Description(&format!(
            "Transfer speed {}",
            format::rate(rate)
        ))]);
        if self.is_mapped() {
            self.queue_draw();
        }
    }

    pub fn rebase(&self) {
        self.imp().model.borrow_mut().rebase();
    }

    #[must_use]
    pub fn current_rate(&self) -> Option<f64> {
        self.imp().model.borrow().current_rate()
    }

    #[must_use]
    pub fn eta(&self, bytes_done: u64, total_bytes: u64) -> Option<f64> {
        self.imp().model.borrow().eta(bytes_done, total_bytes)
    }
}

struct Palette {
    accent: gdk::RGBA,
    fg: gdk::RGBA,
}

impl Palette {
    fn for_widget(widget: &ThroughputChart) -> Self {
        let accent = adw::StyleManager::default().accent_color_rgba();
        Self {
            accent,
            fg: widget.color(),
        }
    }

    fn accent_alpha(&self, a: f32) -> gdk::RGBA {
        self.accent.with_alpha(a)
    }

    fn fg_alpha(&self, a: f32) -> gdk::RGBA {
        self.fg.with_alpha(a)
    }
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn draw(
    snapshot: &gtk::Snapshot,
    widget: &ThroughputChart,
    model: &ThroughputModel,
    fraction: f64,
    w: f32,
    h: f32,
    p: &Palette,
) {
    let y_max = model.y_max();
    let y_of = |rate: f64| h - ((rate / y_max).clamp(0.0, 1.0) as f32) * (h - 1.0);

    // 1. Completed region tint (the "progress" part of the Windows chart).
    snapshot.append_color(
        &p.accent_alpha(0.10),
        &graphene::Rect::new(0.0, 0.0, w * fraction as f32, h),
    );

    // 2. Throughput area: one vertex per filled bucket, closed along the baseline.
    let step = w / BUCKETS as f32;
    let points: Vec<(f32, f32)> = model
        .buckets()
        .iter()
        .enumerate()
        .filter_map(|(i, b)| b.map(|b| ((i as f32 + 0.5) * step, y_of(b.rate))))
        .collect();
    if let (Some(&(x0, _)), Some(&(x1, _))) = (points.first(), points.last()) {
        let area = gsk::PathBuilder::new();
        area.move_to(x0, h);
        for &(x, y) in &points {
            area.line_to(x, y);
        }
        area.line_to(x1, h);
        area.close();
        snapshot.append_fill(
            &area.to_path(),
            gsk::FillRule::Winding,
            &p.accent_alpha(0.45),
        );

        let line = gsk::PathBuilder::new();
        line.move_to(points[0].0, points[0].1);
        for &(x, y) in &points[1..] {
            line.line_to(x, y);
        }
        snapshot.append_stroke(&line.to_path(), &gsk::Stroke::new(1.5), &p.accent);
    }

    // 3. Current speed rule + label ("Speed: 120.4 MB/s").
    if let Some(rate) = model.current_rate() {
        let y = y_of(rate).clamp(1.0, h - 1.0);
        snapshot.append_color(
            &p.fg_alpha(0.55),
            &graphene::Rect::new(0.0, y - 0.5, w, 1.0),
        );
        let layout = widget.create_pango_layout(Some(&format!("Speed: {}", format::rate(rate))));
        let (_, logical) = layout.pixel_extents();
        let (lw, lh) = (logical.width() as f32, logical.height() as f32);
        let lx = (w - lw - LABEL_PAD).max(LABEL_PAD);
        // Above the rule when there is room, otherwise below it.
        let ly = if y - lh - LABEL_PAD >= 0.0 {
            y - lh - LABEL_PAD / 2.0
        } else {
            y + LABEL_PAD / 2.0
        };
        snapshot.save();
        snapshot.translate(&graphene::Point::new(lx, ly));
        snapshot.append_layout(&layout, &p.fg);
        snapshot.restore();
    }

    // 4. Frame.
    let frame = gsk::PathBuilder::new();
    frame.add_rect(&graphene::Rect::new(0.5, 0.5, w - 1.0, h - 1.0));
    snapshot.append_stroke(&frame.to_path(), &gsk::Stroke::new(1.0), &p.fg_alpha(0.25));
}
