//! The layout of a table row. Every row of a table is a widget of its own (the
//! list builds only the rows in view), so the widths of the cells follow from
//! what the whole table needs and the width of the view alone: the rows line
//! up without seeing each other.

use std::cell::{Cell, RefCell};

use gtk::subclass::prelude::*;

/// A column narrower than this many characters is not readable: the cells are
/// then stacked.
const NARROWEST: i32 = 5;
/// Added to a column around its text, in pixels.
const PADDING: i32 = 20;

mod imp {
    use super::{
        Cell, LayoutManagerImpl, NARROWEST, PADDING, RefCell, shared_widths, wanted_width,
    };
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    #[derive(Default)]
    pub struct ColumnsLayout {
        /// The width each column needs, in characters.
        pub(super) chars: RefCell<Vec<u16>>,
        /// The width of one character, once measured.
        pub(super) char_width: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ColumnsLayout {
        const NAME: &'static str = "LcmdDocumentColumns";
        type Type = super::ColumnsLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for ColumnsLayout {}

    impl ColumnsLayout {
        fn char_width(&self, widget: &gtk::Widget) -> i32 {
            let metrics = widget.pango_context().metrics(None, None);
            // Generous: digits and bold headings are wider than the average.
            let width = metrics
                .approximate_char_width()
                .max(metrics.approximate_digit_width())
                .saturating_mul(6)
                / 5
                / gtk::pango::SCALE;
            self.char_width.set(width.max(1));
            width.max(1)
        }

        /// The widths of the columns for this width of the row; none when
        /// they would be too narrow.
        fn widths(&self, widget: &gtk::Widget, width: i32) -> Option<Vec<i32>> {
            let char_width = self.char_width(widget);
            let wanted: Vec<i32> = self
                .chars
                .borrow()
                .iter()
                .map(|&chars| wanted_width(chars, char_width))
                .collect();
            let narrowest = NARROWEST * char_width + PADDING;
            let count = i32::try_from(wanted.len()).unwrap_or(i32::MAX);
            (narrowest.saturating_mul(count) <= width).then(|| shared_widths(&wanted, width))
        }
    }

    fn children(widget: &gtk::Widget) -> impl Iterator<Item = gtk::Widget> {
        std::iter::successors(widget.first_child(), WidgetExt::next_sibling)
    }

    fn height_for(child: &gtk::Widget, width: i32) -> (i32, i32) {
        let minimum = child.measure(gtk::Orientation::Horizontal, -1).0;
        let width = width.max(minimum);
        let (_, natural, ..) = child.measure(gtk::Orientation::Vertical, width);
        (width, natural)
    }

    impl LayoutManagerImpl for ColumnsLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                // Never wider than the view: the narrowest cell alone.
                let minimum = children(widget)
                    .map(|child| child.measure(orientation, -1).0)
                    .max()
                    .unwrap_or(0);
                let char_width = self.char_width(widget);
                let natural: i32 = self
                    .chars
                    .borrow()
                    .iter()
                    .map(|&chars| wanted_width(chars, char_width))
                    .sum();
                return (minimum, natural.max(minimum), -1, -1);
            }
            if for_size < 0 {
                // No width yet: the height of the cells side by side and
                // unwrapped, not that of the narrowest ones.
                let height = children(widget)
                    .map(|child| child.measure(orientation, -1).1)
                    .max()
                    .unwrap_or(0);
                return (height, height, -1, -1);
            }
            let widths = self.widths(widget, for_size);
            let height = match widths {
                Some(widths) => children(widget)
                    .zip(widths)
                    .map(|(child, width)| height_for(&child, width).1)
                    .max()
                    .unwrap_or(0),
                None => children(widget)
                    .map(|child| height_for(&child, for_size).1)
                    .sum(),
            };
            (height, height, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            let place = |child: &gtk::Widget, x: i32, y: i32, width: i32, height: i32| {
                #[allow(clippy::cast_precision_loss)]
                let transform = gtk::gsk::Transform::new()
                    .translate(&gtk::graphene::Point::new(x as f32, y as f32));
                child.allocate(width, height, -1, Some(transform));
            };
            if let Some(widths) = self.widths(widget, width) {
                let mut x = 0;
                for (child, column) in children(widget).zip(widths) {
                    // The height for this width has to be asked for first.
                    let (column, _) = height_for(&child, column);
                    place(&child, x, 0, column, height);
                    x += column;
                }
            } else {
                let mut y = 0;
                for child in children(widget) {
                    let (width, height) = height_for(&child, width);
                    place(&child, 0, y, width, height);
                    y += height;
                }
            }
        }
    }
}

/// Gives each column what it wants when all fit; else the narrow ones what
/// they want and the others equal shares of the rest.
/// The width of a column of `chars` characters. A short one gets room for wide
/// letters on top: in few of them the average says little, and a word must not
/// break.
fn wanted_width(chars: u16, char_width: i32) -> i32 {
    let chars = i32::from(chars);
    chars * char_width + chars.min(4) * char_width * 4 / 5 + PADDING
}

fn shared_widths(wanted: &[i32], width: i32) -> Vec<i32> {
    if wanted.iter().map(|&w| i64::from(w)).sum::<i64>() <= i64::from(width) {
        return wanted.to_vec();
    }
    let mut order: Vec<usize> = (0..wanted.len()).collect();
    order.sort_by_key(|&column| wanted[column]);
    let mut widths = vec![0; wanted.len()];
    let mut left = width;
    for (done, &column) in order.iter().enumerate() {
        let share = left / i32::try_from(wanted.len() - done).unwrap_or(1).max(1);
        widths[column] = wanted[column].min(share);
        left -= widths[column];
    }
    widths
}

glib::wrapper! {
    pub struct ColumnsLayout(ObjectSubclass<imp::ColumnsLayout>)
        @extends gtk::LayoutManager;
}

impl ColumnsLayout {
    pub fn new(chars: &[u16]) -> Self {
        let layout: Self = glib::Object::new();
        layout.imp().chars.replace(chars.to_vec());
        layout
    }
}

#[cfg(test)]
mod tests {
    use super::shared_widths;

    #[test]
    fn columns_share_the_width() {
        assert_eq!(shared_widths(&[10, 20], 100), [10, 20]);
        assert_eq!(shared_widths(&[500, 20, 500], 100), [40, 20, 40]);
        assert_eq!(shared_widths(&[80, 80], 100), [50, 50]);
        assert_eq!(shared_widths(&[], 100), [0; 0]);
    }
}
