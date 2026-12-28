//! What the viewer widget does for full screen: only the image stays, and the
//! "Full screen" button and the image's menu ask the host for it.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;

use super::{Inner, ViewerWidget, apply_image_transform, hex_goto, mark_mode, show_page};
use crate::i18n::gettext;
use crate::viewer::viewer_widget::ViewerMode;

type Handler = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

/// The "Full screen" button of the image controls and the image's menu.
pub(super) struct FullScreenMenu {
    button: gtk::Button,
    popover: gtk::PopoverMenu,
    menu: gio::Menu,
    accel: RefCell<Option<String>>,
    handler: Handler,
}

impl FullScreenMenu {
    pub(super) fn new(image: &gtk::ScrolledWindow) -> Self {
        let handler: Handler = Rc::default();
        let run = {
            let handler = handler.clone();
            move || {
                let handler = handler.borrow().clone();
                if let Some(handler) = handler {
                    handler();
                }
            }
        };
        let button = gtk::Button::from_icon_name("view-fullscreen-symbolic");
        button.set_widget_name("viewer-full-screen");
        button.update_property(&[gtk::accessible::Property::Label(&gettext("Full screen"))]);
        button.connect_clicked({
            let run = run.clone();
            move |_| run()
        });
        let action = gio::SimpleAction::new("full-screen", None);
        action.connect_activate(move |_, _| run());
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&action);
        image.insert_action_group("viewer", Some(&actions));
        let menu = gio::Menu::new();
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.set_has_arrow(false);
        popover.set_halign(gtk::Align::Start);
        popover.set_parent(image);
        image.connect_destroy({
            let popover = popover.clone();
            move |_| popover.unparent()
        });
        let click = gtk::GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_SECONDARY);
        click.connect_pressed({
            let popover = popover.clone();
            move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                #[allow(clippy::cast_possible_truncation)]
                popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
                popover.popup();
            }
        });
        image.add_controller(click);
        Self {
            button,
            popover,
            menu,
            accel: RefCell::new(None),
            handler,
        }
    }

    pub(super) fn button(&self) -> &gtk::Button {
        &self.button
    }

    /// Opens the menu from the keyboard, in the middle of the image.
    pub(super) fn popup(&self) {
        if let Some(parent) = self.popover.parent() {
            self.popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(
                parent.width() / 2,
                parent.height() / 2,
                1,
                1,
            )));
        }
        self.popover.popup();
    }

    /// The menu's one item, named for what it does now.
    fn label(&self, immersive: bool) {
        let label = if immersive {
            gettext("Leave full screen")
        } else {
            gettext("Full screen")
        };
        let item = gio::MenuItem::new(Some(&label), Some("viewer.full-screen"));
        if let Some(accel) = self.accel.borrow().as_ref() {
            item.set_attribute_value("accel", Some(&accel.to_variant()));
        }
        self.menu.remove_all();
        self.menu.append_item(&item);
    }
}

/// Takes away the image held over the content while this one loaded.
pub(super) fn release(inner: &Inner) {
    inner.held.set_visible(false);
    inner.held.set_paintable(None::<&gtk::gdk::Paintable>);
}

/// Puts `text` in place of the content of a viewer in full screen.
pub(super) fn show_error(inner: &Rc<Inner>, text: &str) {
    if inner.immersive.get() {
        mark_mode(inner, ViewerMode::Preview);
        inner.error_label.set_text(text);
        show_page(inner, "error");
        crate::a11y::announce(&inner.error_label, text);
    }
}

impl ViewerWidget {
    /// The image on screen, for the viewer that replaces this one to hold
    /// until its own has arrived. None when it is not shown as it is (turned
    /// or at another size).
    pub fn shown_image(&self) -> Option<gtk::gdk::Paintable> {
        let inner = &self.inner;
        // Still held: this file has not arrived, perhaps not even its kind.
        if let Some(held) = inner.held.paintable() {
            return Some(held);
        }
        if !super::preview::shows_picture(inner) {
            return None;
        }
        inner
            .image
            .paintable()
            .filter(|_| inner.image_fit.get() && inner.image_rotation.get() == 0)
            // A drawing on a screen of a higher scale has more pixels than its
            // size: held without its scale it would be too large.
            .filter(|image| {
                inner
                    .image_size
                    .get()
                    .is_some_and(|(width, _)| image.intrinsic_width() <= width)
            })
    }

    /// Shows `image` until the file of this viewer has arrived.
    pub fn hold_image(&self, image: &gtk::gdk::Paintable) {
        self.inner.held.set_paintable(Some(image));
        self.inner.held.set_visible(true);
    }

    /// `handler` runs on the "Full screen" button and menu item; `accel` is
    /// the command's shortcut, shown in the menu.
    pub fn set_full_screen_handler(
        &self,
        tooltip: &str,
        accel: Option<String>,
        handler: impl Fn() + 'static,
    ) {
        let menu = &self.inner.full_screen;
        menu.button.set_tooltip_text(Some(tooltip));
        menu.accel.replace(accel);
        menu.handler.replace(Some(Rc::new(handler)));
        menu.label(self.inner.immersive.get());
    }

    /// Shows only the image, fitted to the view (`true`), or the whole viewer
    /// again with the image scale it had.
    pub fn set_immersive(&self, immersive: bool) {
        let inner = &self.inner;
        if inner.immersive.replace(immersive) == immersive {
            return;
        }
        self.toolbar.set_visible(!immersive);
        inner.status.set_visible(!immersive);
        inner.full_screen.label(immersive);
        if immersive {
            inner.fit_before_immersive.set(inner.image_fit.get());
            inner.image_fit.set(true);
        } else {
            release(inner);
            inner.image_fit.set(inner.fit_before_immersive.get());
            if !inner.image_fit.get() {
                inner.image_zoom.set(1.0);
            }
            // The error page is for full screen: back to the bytes, unless the
            // image has no decoder, which the page says outside it too.
            if inner.stack.visible_child_name().as_deref() == Some("error")
                && !inner.no_decoder.get()
            {
                mark_mode(inner, ViewerMode::Hex);
                inner.fallback.set(true);
                show_page(inner, "hex");
                hex_goto(inner, 0);
            }
        }
        apply_image_transform(inner);
    }
}
