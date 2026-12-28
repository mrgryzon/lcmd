//! The margins around a row of a rendered document, which follow the width of
//! the view: a narrow one (Quick View) keeps its room for the text.

use std::cell::Cell;

use gtk::prelude::*;
use gtk::subclass::prelude::*;

/// The widest and the narrowest margin, in pixels.
const WIDE: i32 = 24;
const NARROW: i32 = 8;

fn margin(width: i32) -> i32 {
    (width / 25).clamp(NARROW, WIDE)
}

mod imp {
    use super::{Cell, LayoutManagerImpl, NARROW, WIDE, margin};
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    #[derive(Default)]
    pub struct PageLayout {
        /// The row is the first or the last of the document.
        pub(super) ends: Cell<(bool, bool)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PageLayout {
        const NAME: &'static str = "LcmdDocumentPage";
        type Type = super::PageLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for PageLayout {}

    impl PageLayout {
        /// The margins above and below a row this wide.
        fn ends(&self, side: i32) -> (i32, i32) {
            let (first, last) = self.ends.get();
            (i32::from(first) * side, i32::from(last) * side)
        }
    }

    impl LayoutManagerImpl for PageLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(child) = widget.first_child() else {
                return (0, 0, -1, -1);
            };
            if orientation == gtk::Orientation::Horizontal {
                let (minimum, natural, ..) = child.measure(orientation, -1);
                return (minimum + 2 * NARROW, natural + 2 * WIDE, -1, -1);
            }
            let (side, width) = if for_size < 0 {
                (WIDE, -1)
            } else {
                let side = margin(for_size);
                let minimum = child.measure(gtk::Orientation::Horizontal, -1).0;
                (side, (for_size - 2 * side).max(minimum))
            };
            let (minimum, natural, ..) = child.measure(orientation, width);
            let (top, bottom) = self.ends(side);
            (minimum + top + bottom, natural + top + bottom, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            let Some(child) = widget.first_child() else {
                return;
            };
            let side = margin(width);
            let (top, bottom) = self.ends(side);
            let minimum = child.measure(gtk::Orientation::Horizontal, -1).0;
            #[allow(clippy::cast_precision_loss)]
            let transform = gtk::gsk::Transform::new()
                .translate(&gtk::graphene::Point::new(side as f32, top as f32));
            child.allocate(
                (width - 2 * side).max(minimum),
                height - top - bottom,
                -1,
                Some(transform),
            );
        }
    }
}

glib::wrapper! {
    pub struct PageLayout(ObjectSubclass<imp::PageLayout>)
        @extends gtk::LayoutManager;
}

impl PageLayout {
    pub(super) fn new() -> Self {
        glib::Object::new()
    }

    pub(super) fn set_ends(&self, first: bool, last: bool) {
        if self.imp().ends.replace((first, last)) != (first, last) {
            self.layout_changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::margin;

    #[test]
    fn the_margin_shrinks_with_the_view() {
        assert_eq!([200, 350, 600, 2000].map(margin), [8, 14, 24, 24]);
    }
}
