//! The File system page: what the file system of the item is and allows
//! (type, mount, space, names, features), from the core's `fs_properties`.

use std::rc::Rc;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::BasicPlatform;
use lcmd_core::perms::fs_properties::{PropertyGroup, fs_properties};
use libadwaita as adw;

use crate::i18n::gettext;

use super::{Context, column, group, info_row, page, spawn};

pub(super) fn build(ctx: &Rc<Context>) -> gtk::ScrolledWindow {
    let column = column();
    column.set_widget_name("properties-filesystem");
    let loading = libadwaita::Spinner::new();
    loading.set_size_request(32, 32);
    loading.set_halign(gtk::Align::Center);
    loading.set_margin_top(24);
    column.append(&loading);
    let Some(window) = ctx.window.upgrade() else {
        return page(&column);
    };
    let registry = window.registry();
    let location = ctx.first().location;
    let several = !ctx.single();
    let size_format = ctx.size_units;
    let column_for_result = column.clone();
    spawn(
        move || fs_properties(&registry, &BasicPlatform, &location, size_format),
        move |groups: Vec<PropertyGroup>| {
            column_for_result.remove(&loading);
            if several {
                let note = group(
                    "",
                    Some(&gettext(
                        "Showing the file system of the first item; the others may be elsewhere",
                    )),
                );
                column_for_result.append(&note);
            }
            if groups.is_empty() {
                let empty = group(
                    "",
                    Some(&gettext("Nothing is known about this file system")),
                );
                column_for_result.append(&empty);
            }
            for found in groups {
                let group = group(&gettext(found.title), None);
                for row in found.rows {
                    group.add(&info_row(&gettext(row.label), &row.value));
                }
                column_for_result.append(&group);
            }
        },
    );
    page(&column)
}
