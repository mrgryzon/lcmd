//! Where Tab goes in a form, for GUI tests.

use gtk::prelude::*;

/// The widgets Tab (or Shift+Tab) comes to in one round that starts at `from`.
#[track_caller]
pub(crate) fn tab_stops(
    from: &impl IsA<gtk::Widget>,
    direction: gtk::DirectionType,
) -> Vec<gtk::Widget> {
    let window = from
        .root()
        .and_downcast::<gtk::Window>()
        .expect("in a window");
    from.grab_focus();
    let mut stops: Vec<gtk::Widget> = Vec::new();
    for _ in 0..80 {
        window.emit_by_name::<()>("move-focus", &[&direction]);
        let focus = gtk::prelude::GtkWindowExt::focus(&window).expect("a focus");
        if stops.contains(&focus) {
            return stops;
        }
        stops.push(focus);
    }
    panic!("Tab does not cycle: {stops:?}");
}
