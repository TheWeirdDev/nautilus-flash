//! The operations window: stacks one panel per running operation (like
//! Windows' combined copy dialog), removes clean ones shortly after they
//! finish, and closes itself when empty.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use flash_core::Control;
use gtk::glib;

use crate::op_view;
use crate::runner::Handle;

const CLEAN_LINGER: Duration = Duration::from_millis(1500);
/// Fixed content width; the height always follows the content.
const CONTENT_WIDTH: i32 = 480;
const R_STOP: &str = "stop";
const R_KEEP: &str = "keep";

struct Entry {
    panel: gtk::Box,
    control: Arc<Control>,
    finished: bool,
}

pub struct OpsWindow {
    window: adw::ApplicationWindow,
    list: gtk::Box,
    entries: RefCell<Vec<Entry>>,
}

impl OpsWindow {
    pub fn new(app: &adw::Application) -> Rc<Self> {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        list.set_size_request(CONTENT_WIDTH, -1);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(640)
            .child(&list)
            .build();
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&scroller));

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("File Operations")
            // Non-resizable GTK 4 windows are sized to their content on every
            // relayout, so expanding/collapsing details (or adding/removing
            // panels) grows *and* shrinks the window. A resizable window
            // would only ever grow.
            .resizable(false)
            .content(&toolbar)
            .build();

        let this = Rc::new(Self {
            window,
            list,
            entries: RefCell::new(Vec::new()),
        });
        this.window.connect_close_request(glib::clone!(
            #[weak]
            this,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| this.on_close_request()
        ));
        this
    }

    pub fn present(&self) {
        self.window.present();
        schedule_debug_snapshot(&self.window);
    }

    /// Add a panel for a freshly started operation.
    pub fn add(self: &Rc<Self>, handle: Handle) {
        let control = handle.control.clone();
        let weak = Rc::downgrade(self);
        let panel = op_view::build(handle, move |panel, clean| {
            let Some(this) = weak.upgrade() else { return };
            this.on_finished(panel, clean);
        });
        if !self.entries.borrow().is_empty() {
            self.list
                .append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        }
        self.list.append(&panel);
        self.entries.borrow_mut().push(Entry {
            panel,
            control,
            finished: false,
        });
        self.update_title();
        self.present();
    }

    fn on_finished(self: &Rc<Self>, panel: &gtk::Box, clean: bool) {
        let already = {
            let mut entries = self.entries.borrow_mut();
            match entries.iter_mut().find(|e| &e.panel == panel) {
                Some(e) if e.finished => true,
                Some(e) => {
                    e.finished = true;
                    false
                }
                // Dismissed already.
                None => return,
            }
        };
        self.update_title();
        if already {
            // Second call = user pressed "Dismiss".
            self.remove(panel);
        } else if clean {
            glib::timeout_add_local_once(
                CLEAN_LINGER,
                glib::clone!(
                    #[weak(rename_to = this)]
                    self,
                    #[weak]
                    panel,
                    move || this.remove(&panel)
                ),
            );
        }
    }

    fn remove(&self, panel: &gtk::Box) {
        let now_empty = {
            let mut entries = self.entries.borrow_mut();
            let Some(pos) = entries.iter().position(|e| &e.panel == panel) else {
                return;
            };
            entries.remove(pos);
            entries.is_empty()
        };
        // Drop the separator that preceded (or, for the first, followed) the panel.
        let sep = panel.prev_sibling().or_else(|| panel.next_sibling());
        self.list.remove(panel);
        if let Some(sep) = sep.filter(glib::object::ObjectExt::is::<gtk::Separator>) {
            self.list.remove(&sep);
        }
        if now_empty {
            self.window.close();
        } else {
            self.update_title();
        }
    }

    fn running(&self) -> usize {
        self.entries.borrow().iter().filter(|e| !e.finished).count()
    }

    fn update_title(&self) {
        let title = match self.running() {
            0 => "File Operations".to_owned(),
            1 => "1 Operation Running".to_owned(),
            n => format!("{n} Operations Running"),
        };
        self.window.set_title(Some(&title));
    }

    fn on_close_request(self: &Rc<Self>) -> glib::Propagation {
        let running = self.running();
        if running == 0 {
            return glib::Propagation::Proceed;
        }
        let dialog = adw::AlertDialog::new(
            Some("Stop Running Operations?"),
            Some(&format!(
                "{running} operation(s) are still running. Files copied so far are kept; \
                 partially copied files are removed."
            )),
        );
        dialog.add_responses(&[(R_KEEP, "_Keep Running"), (R_STOP, "_Stop All")]);
        dialog.set_response_appearance(R_STOP, adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some(R_KEEP));
        dialog.set_close_response(R_KEEP);
        dialog.choose(
            Some(&self.window),
            None::<&gtk::gio::Cancellable>,
            glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |response| {
                    if response == R_STOP {
                        tracing::info!("user stopped all operations from the window");
                        for e in this.entries.borrow().iter().filter(|e| !e.finished) {
                            e.control.cancel();
                        }
                    }
                }
            ),
        );
        glib::Propagation::Stop
    }
}

/// Development hook: `FLASH_SNAPSHOT_PNG=/path.png` renders the window
/// offscreen through its own GSK renderer after `FLASH_SNAPSHOT_DELAY_MS`
/// (default 3000). Lets the dialog be inspected without capturing the screen.
/// With `FLASH_SNAPSHOT_TOGGLE=1` it then flips every expander and writes a
/// second `<path>.toggled.png`, logging both window heights.
fn schedule_debug_snapshot(window: &adw::ApplicationWindow) {
    let Ok(path) = std::env::var("FLASH_SNAPSHOT_PNG") else {
        return;
    };
    let delay = std::env::var("FLASH_SNAPSHOT_DELAY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    glib::timeout_add_local_once(
        Duration::from_millis(delay),
        glib::clone!(
            #[weak]
            window,
            move || {
                debug_snapshot(&window, &path);
                if std::env::var_os("FLASH_SNAPSHOT_TOGGLE").is_none() {
                    return;
                }
                for e in expanders(window.upcast_ref()) {
                    e.set_expanded(!e.is_expanded());
                }
                glib::timeout_add_local_once(
                    Duration::from_millis(500),
                    glib::clone!(
                        #[weak]
                        window,
                        move || debug_snapshot(&window, &format!("{path}.toggled.png"))
                    ),
                );
            }
        ),
    );
}

fn debug_snapshot(window: &adw::ApplicationWindow, path: &str) {
    match render_png(window, path) {
        Ok(()) => tracing::info!(
            %path,
            width = window.width(),
            height = window.height(),
            "debug snapshot written"
        ),
        Err(e) => tracing::error!(%path, error = %e, "debug snapshot failed"),
    }
}

fn expanders(root: &gtk::Widget) -> Vec<gtk::Expander> {
    let mut found = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(w) = stack.pop() {
        if let Some(e) = w.downcast_ref::<gtk::Expander>() {
            found.push(e.clone());
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            stack.push(c);
        }
    }
    found
}

fn render_png(window: &adw::ApplicationWindow, path: &str) -> Result<(), String> {
    let (w, h) = (window.width(), window.height());
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, f64::from(w), f64::from(h));
    let node = snapshot.to_node().ok_or("window produced no render node")?;
    let renderer = window.renderer().ok_or("window is not realized")?;
    let texture = renderer.render_texture(&node, None);
    texture.save_to_png(path).map_err(|e| e.to_string())
}
