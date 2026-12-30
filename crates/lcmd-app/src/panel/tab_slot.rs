//! The child of a tab's page: it knows its tab from the start and gets the
//! tab's view (list, columns, cells) when the tab is first shown.
//!
//! A tab that was never shown is a slot without a view. Whatever changes the
//! views of all tabs passes over it: the view takes the settings of its panel
//! when it is made, and everything else from the state at its first render.

use std::cell::Cell;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use super::PanelView;

mod imp {
    #[allow(clippy::wildcard_imports)]
    use super::*;

    #[derive(Default)]
    pub struct TabSlot {
        pub tab_id: Cell<u64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TabSlot {
        const NAME: &'static str = "LcmdTabSlot";
        type Type = super::TabSlot;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for TabSlot {}
    impl WidgetImpl for TabSlot {
        // The tab view maps the page it switches to before it gives it the
        // keyboard focus: the view has to be there by then.
        fn map(&self) {
            self.parent_map();
            let slot = self.obj();
            if slot.content().is_none()
                && let Some(host) = slot
                    .ancestor(PanelView::static_type())
                    .and_downcast::<PanelView>()
            {
                host.build_tab(&slot);
            }
        }
    }
    impl BinImpl for TabSlot {}
}

glib::wrapper! {
    pub struct TabSlot(ObjectSubclass<imp::TabSlot>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl TabSlot {
    pub(super) fn new(tab_id: u64) -> Self {
        let slot: Self = glib::Object::new();
        slot.imp().tab_id.set(tab_id);
        slot
    }

    pub(crate) fn tab_id(&self) -> u64 {
        self.imp().tab_id.get()
    }

    /// The tab's view; `None` while the tab was never shown.
    pub(crate) fn content(&self) -> Option<PanelView> {
        self.child().and_downcast()
    }
}
