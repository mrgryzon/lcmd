use crate::tests::patience::PATIENCE;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{Attrs, Entry, EntryKind, Listing, Location, TabState};

use super::PanelView;
use glib::subclass::prelude::ObjectSubclassIsExt;

const COUNT: usize = 100_000;
const STEPS: usize = 20;

fn pump_until(mut ready: impl FnMut() -> bool, timeout: Duration) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + timeout;
    while !ready() {
        while context.pending() {
            context.iteration(false);
        }
        assert!(Instant::now() < deadline, "scroll smoke timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}

// Run each mode in a fresh process under a display:
// LCMD_SCROLL_MODE=full xvfb-run -a cargo test -p lcmd-app --bin lcmd \
//   scroll_100k_smoke -- --ignored --nocapture --test-threads=1
// Modes are full, brief and thumbnails. Tick gaps are not presented-frame FPS;
// synthetic non-image entries do not exercise thumbnail decoding or filesystem I/O.
#[test]
#[ignore = "requires a display and a dedicated GTK thread; creates 100,000 entries"]
#[allow(clippy::too_many_lines)]
fn scroll_100k_smoke() {
    gtk::init().expect("run under Xvfb or another display");
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();

    let location = Location::local("scroll-smoke");
    let entries = (0..COUNT)
        .map(|index| {
            let name = format!("entry-{index:06}.txt");
            Arc::new(Entry {
                location: Location::local(format!("scroll-smoke/{name}")),
                name: name.into(),
                kind: EntryKind::File,
                size: Some(1234),
                modified: None,
                created: None,
                attrs: Attrs::default(),
                content_type: None,
                extra: lcmd_core::Properties::default(),
            })
        })
        .collect();
    let mut tab = TabState::new(location.clone(), 1);
    tab.listing = Arc::new(Listing {
        location,
        entries,
        generation: 1,
        complete: true,
    });

    let panel: PanelView = glib::Object::new();
    panel.set_tab_content(1);
    let window = gtk::Window::builder()
        .default_width(1000)
        .default_height(700)
        .child(&panel)
        .build();
    let mode = std::env::var("LCMD_SCROLL_MODE").unwrap_or_else(|_| "full".into());
    assert!(matches!(mode.as_str(), "full" | "brief" | "thumbnails"));
    {
        panel.configure_mode(&mode, None);
        assert_eq!(panel.is_thumbnail_mode(), mode == "thumbnails");
        let render_started = Instant::now();
        panel.render(&tab);
        let render_elapsed = render_started.elapsed();
        assert_eq!(
            panel
                .imp()
                .view_stack
                .get()
                .unwrap()
                .visible_child_name()
                .as_deref(),
            Some(if mode == "full" { "full" } else { "brief" })
        );
        window.present();
        assert_eq!(panel.selection().n_items(), u32::try_from(COUNT).unwrap());
        let widget: gtk::Widget = if mode == "full" {
            panel.view().upcast()
        } else {
            panel.grid().upcast()
        };
        let adjustment = widget
            .ancestor(gtk::ScrolledWindow::static_type())
            .unwrap()
            .downcast::<gtk::ScrolledWindow>()
            .unwrap()
            .vadjustment();
        pump_until(
            || {
                widget.is_mapped()
                    && widget.width() > 0
                    && widget.height() > 0
                    && adjustment.upper() > adjustment.page_size()
                    && adjustment.page_size() > 0.0
            },
            PATIENCE,
        );
        assert!(
            f64::from(widget.height()) <= adjustment.page_size() + 100.0,
            "scrollable view must be allocated near viewport height"
        );
        adjustment.set_value(0.0);
        let samples = Rc::new(RefCell::new(Vec::<Duration>::new()));
        let progress = Rc::new(RefCell::new(Vec::<f64>::new()));
        let started = Instant::now();
        let previous = Cell::new(None);
        let samples_cb = samples.clone();
        let progress_cb = progress.clone();
        let adj = adjustment.clone();
        eprintln!(
            "scroll-100k: mode={mode} start mapped={} allocation={}x{} upper={} page={}",
            widget.is_mapped(),
            widget.width(),
            widget.height(),
            adjustment.upper(),
            adjustment.page_size()
        );
        widget.add_tick_callback(move |_, _| {
            let now = Instant::now();
            if let Some(last) = previous.replace(Some(now)) {
                samples_cb.borrow_mut().push(now.duration_since(last));
            }
            let old = adj.value();
            adj.set_value(old + 120.0);
            progress_cb.borrow_mut().push(adj.value());
            if progress_cb.borrow().len() >= STEPS {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
        pump_until(|| progress.borrow().len() >= STEPS, Duration::from_secs(90));
        let elapsed = started.elapsed();
        let values = progress.borrow();
        assert!(values.windows(2).all(|pair| pair[1] > pair[0]));
        let mut gaps = samples.borrow().clone();
        gaps.sort_unstable();
        eprintln!(
            "scroll-100k: mode={mode} render={render_elapsed:?} steps={STEPS} \
             elapsed={elapsed:?} distance={:.0}px tick-gap-median={:?} tick-gap-p95={:?} tick-gap-max={:?}",
            values.last().unwrap() - values.first().unwrap(),
            gaps[gaps.len() / 2],
            gaps[gaps.len() * 95 / 100],
            gaps.last().unwrap()
        );
        drop(values);

        let end = adjustment.upper() - adjustment.page_size();
        adjustment.set_value(end);
        let frame_after_jump = Rc::new(Cell::new(false));
        let frame_after_jump_cb = frame_after_jump.clone();
        widget.add_tick_callback(move |_, _| {
            frame_after_jump_cb.set(true);
            glib::ControlFlow::Break
        });
        pump_until(|| frame_after_jump.get(), PATIENCE);
        assert!(adjustment.value() > 0.99 * (adjustment.upper() - adjustment.page_size()));
        assert_eq!(panel.selection().n_items(), u32::try_from(COUNT).unwrap());
    }
    window.close();
}
