//! The Details page: metadata of images, audio, video, text and PDF files,
//! extracted on a worker thread from local files only (remote files are never
//! downloaded for it), and the fields of metadata plugins, a group for each
//! one that takes the file or folder.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::plugin_fields::Provider;
use lcmd_core::{Entry, Location, Metadata, MetadataError, MetadataLimits};
use libadwaita as adw;

use crate::i18n::gettext;
use crate::plugins::fields;

use super::{Context, column, group, info_row, page, spawn};

pub(super) struct Details {
    pub widget: gtk::ScrolledWindow,
    column: gtk::Box,
    spinner: libadwaita::Spinner,
    page: RefCell<Option<adw::ViewStackPage>>,
    /// The content type suggests metadata: the page shows its spinner at once.
    expected: bool,
}

impl Details {
    /// Gives the stack page, which is hidden again if there is no metadata.
    pub fn attach(self: &Rc<Self>, page: &adw::ViewStackPage) {
        page.set_visible(self.expected);
        *self.page.borrow_mut() = Some(page.clone());
    }
}

/// Whether the content type is one the extractor handles; the page then shows
/// a spinner at once instead of appearing later.
fn likely(content_type: &str) -> bool {
    ["image/", "audio/", "video/", "text/"]
        .iter()
        .any(|prefix| content_type.starts_with(prefix))
        || matches!(
            content_type,
            "application/pdf"
                | "application/x-executable"
                | "application/x-pie-executable"
                | "application/x-sharedlib"
                | "application/x-object"
                | "application/x-core"
                | "application/x-mach-binary"
                | "application/x-msdownload"
                | "application/x-ms-dos-executable"
                | "application/vnd.microsoft.portable-executable"
                | "application/x-dosexec"
                | "application/x-ms-ne-executable"
                | "application/x-sharedlib-efi"
                | "application/efi"
                | "application/x-iso9660-image"
                | "application/x-cd-image"
                | "application/x-cue"
                | "application/x-raw-disk-image"
                | "application/x-qemu-disk"
                | "application/x-vhd"
                | "application/x-vhdx"
                | "application/x-virtualbox-vdi"
                | "application/x-vmdk"
                | "application/x-vmdk-disk"
        )
}

pub(super) fn build(ctx: &Rc<Context>) -> Option<Rc<Details>> {
    if !ctx.single() {
        return None;
    }
    let entry = ctx.first();
    let Location::Local(path) = entry.location.clone() else {
        return None;
    };
    let entry = Arc::new(entry);
    let providers: Vec<Provider> = fields::store()
        .providers()
        .iter()
        .filter(|provider| fields::store().applies(provider, &entry))
        .cloned()
        .collect();
    if entry.is_dir() && providers.is_empty() {
        return None;
    }
    let outer = column();
    outer.set_widget_name("properties-details");
    // The fields of plugins come after what lcmd reads itself, whichever is
    // there first.
    let column = if providers.is_empty() {
        outer.clone()
    } else {
        let own = gtk::Box::new(gtk::Orientation::Vertical, 18);
        outer.append(&own);
        own
    };
    let spinner = libadwaita::Spinner::new();
    spinner.set_size_request(32, 32);
    spinner.set_halign(gtk::Align::Center);
    spinner.set_margin_top(24);
    column.append(&spinner);
    let content_type = entry.content_type.clone().unwrap_or_else(|| {
        gio::content_type_guess(Some(&entry.name), None)
            .0
            .to_string()
    });
    let details = Rc::new(Details {
        widget: page(&outer),
        column: column.clone(),
        spinner,
        page: RefCell::new(None),
        expected: likely(&content_type) || !providers.is_empty(),
    });
    let plugins = !providers.is_empty();
    append_plugin_fields(&details.widget, &outer, &entry, providers);
    if entry.is_dir() {
        details.column.remove(&details.spinner);
        return Some(details);
    }
    // The closure keeps the page state alive until the result is shown.
    let details_for_result = details.clone();
    spawn(
        move || lcmd_core::metadata::extract_path(&path, &MetadataLimits::default()),
        move |result: Result<Option<Metadata>, MetadataError>| {
            let details = details_for_result;
            details.column.remove(&details.spinner);
            let visible = match &result {
                Ok(Some(metadata)) => {
                    crate::viewer::metadata_view::append_metadata(
                        &details.column,
                        metadata,
                        "properties-field",
                    );
                    true
                }
                Ok(None) => plugins,
                Err(error) => {
                    crate::viewer::metadata_view::append_error(
                        &details.column,
                        &gettext("Details unavailable"),
                        &error.to_string(),
                    );
                    true
                }
            };
            if let Some(page) = details.page.borrow().as_ref() {
                page.set_visible(visible || plugins);
            }
        },
    );
    Some(details)
}

/// A group for each provider, filled once its fields are read. Closing the
/// editor gives up what is not read yet.
fn append_plugin_fields(
    page: &gtk::ScrolledWindow,
    column: &gtk::Box,
    entry: &Arc<Entry>,
    providers: Vec<Provider>,
) {
    let waiting = Rc::new(RefCell::new(Vec::new()));
    let plugins: Vec<String> = providers.iter().map(|one| one.plugin.clone()).collect();
    for provider in providers {
        // The name of the table tells groups of one plugin apart; under an
        // only one it says the title again.
        let several = plugins.iter().filter(|id| **id == provider.plugin).count() > 1;
        let group = group(
            &glib::markup_escape_text(&provider.plugin_name),
            several.then_some(provider.name.as_str()),
        );
        group.set_widget_name(&format!(
            "properties-plugin-{}.{}",
            provider.plugin, provider.table.id
        ));
        column.append(&group);
        let keys: Vec<String> = provider
            .table
            .fields
            .iter()
            .map(|field| provider.key(&field.id))
            .collect();
        match fields::request(entry, &keys, true) {
            Some(request) => {
                let reading = info_row(&gettext("Reading…"), "");
                group.add(&reading);
                let (group, entry) = (group.downgrade(), Arc::clone(entry));
                waiting
                    .borrow_mut()
                    .push(fields::when_done(vec![request], move |_| {
                        if let Some(group) = group.upgrade() {
                            group.remove(&reading);
                            fill(&group, &provider, &entry);
                        }
                    }));
            }
            None => fill(&group, &provider, entry),
        }
    }
    page.connect_unrealize(move |_| {
        let old = waiting.take();
        drop(old);
    });
}

/// The values read, or why there are none. A group without both is hidden.
fn fill(group: &adw::PreferencesGroup, provider: &Provider, entry: &Entry) {
    let store = fields::store();
    let mut any = false;
    for field in &provider.table.fields {
        let key = provider.key(&field.id);
        if let Some(info) = store.field(&key)
            && let Some(value) = store.value(entry, &key)
        {
            let row = info_row(&info.label, &fields::text(&info, &value));
            row.set_widget_name(&format!("properties-field-{key}"));
            group.add(&row);
            any = true;
        }
    }
    if let Some(error) = store.error(provider, entry) {
        let row = info_row(&gettext("Details unavailable"), &error);
        row.add_css_class("dim-label");
        group.add(&row);
        any = true;
    }
    group.set_visible(any);
}
