//! The Permissions page: Unix mode bits (tri-state for several items), octal
//! and symbolic forms, owner and group, modification time, Windows attributes,
//! and how far a change reaches into folders.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::PermissionModel;
use lcmd_core::perms::accounts::{self, Account, AssignableGroups};
use lcmd_core::perms::mode::{self, PERMISSION_BITS};
use lcmd_core::perms::{
    BitSummary, ChangeAttributes, Common, PermissionChange, PermissionSummary, Recursion,
    ReportedPermissions, Tri, win,
};
use lcmd_core::policy::Denial;
use libadwaita as adw;

use crate::i18n::{gettext, pgettext};

use super::{Context, column, group, page, spawn};

/// Which bits a check button edits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Bits {
    Mode,
    Attributes,
}

#[derive(Clone)]
pub(super) struct Permissions {
    pub widget: gtk::ScrolledWindow,
    inner: Rc<Inner>,
}

struct Inner {
    ctx: Rc<Context>,
    edited: RefCell<PermissionSummary>,
    /// Every tri-state check with its mask, for syncing from the text forms.
    checks: RefCell<Vec<(gtk::CheckButton, u32)>>,
    octal: adw::EntryRow,
    symbolic: adw::EntryRow,
    mode_enabled: Cell<bool>,
    /// Set while the code (not the user) changes the controls.
    updating: Cell<bool>,
    recursion: adw::ComboRow,
    exec_only: adw::SwitchRow,
    time: adw::EntryRow,
    time_initial: RefCell<String>,
    time_invalid: Cell<bool>,
    owner_ids: RefCell<Vec<Option<u32>>>,
    group_ids: RefCell<Vec<Option<u32>>>,
}

impl Inner {
    fn change(&self) -> PermissionChange {
        self.ctx.summary.change_to(&self.edited.borrow())
    }

    /// Recomputes whether anything is edited and tells the editor.
    fn notify(&self) {
        self.ctx
            .perms_dirty
            .set(!self.change().is_empty() || self.time_invalid.get());
        self.ctx.perms_valid.set(!self.time_invalid.get());
        self.ctx.changed();
    }

    fn set_bit(&self, bits: Bits, mask: u32, on: bool) {
        let state = if on { Tri::On } else { Tri::Off };
        {
            let mut edited = self.edited.borrow_mut();
            let target = match bits {
                Bits::Mode => &mut edited.mode,
                Bits::Attributes => &mut edited.attributes,
            };
            if let Some(target) = target {
                target.set(mask, state);
            }
        }
        if bits == Bits::Mode {
            self.refresh_texts();
        }
        self.notify();
    }

    /// Writes the octal and symbolic forms from the edited bits, or empties
    /// and disables them while bits are mixed.
    fn refresh_texts(&self) {
        let mode = self.edited.borrow().mode;
        let mixed = mode.is_none_or(|bits| bits.mixed & PERMISSION_BITS != 0);
        self.updating.set(true);
        self.octal.set_sensitive(self.mode_enabled.get() && !mixed);
        self.symbolic
            .set_sensitive(self.mode_enabled.get() && !mixed);
        if mixed {
            self.octal.set_text("");
            self.symbolic.set_text("");
        } else if let Some(bits) = mode {
            self.octal.set_text(&mode::to_octal(bits.on));
            self.symbolic.set_text(&mode::to_symbolic(bits.on));
        }
        self.octal.remove_css_class("error");
        self.symbolic.remove_css_class("error");
        self.updating.set(false);
    }

    /// Sets all mode bits to `value` (typed as octal or symbolic text).
    fn set_mode(&self, value: u32, from: Option<&adw::EntryRow>) {
        self.updating.set(true);
        for (check, mask) in self.checks.borrow().iter() {
            check.set_inconsistent(false);
            check.set_active(value & mask == *mask);
        }
        self.edited.borrow_mut().mode = Some(BitSummary::of(value & PERMISSION_BITS));
        let value = value & PERMISSION_BITS;
        if from != Some(&self.octal) {
            self.octal.set_text(&mode::to_octal(value));
        }
        if from != Some(&self.symbolic) {
            self.symbolic.set_text(&mode::to_symbolic(value));
        }
        self.updating.set(false);
        self.notify();
    }
}

impl Permissions {
    /// The job for the edits, if there are valid ones.
    pub fn operation(&self) -> Option<ChangeAttributes> {
        let inner = &self.inner;
        let change = inner.change();
        if change.is_empty() || inner.time_invalid.get() {
            return None;
        }
        let recursion = match inner.recursion.selected() {
            1 => Recursion::All,
            2 => Recursion::FilesOnly,
            3 => Recursion::FoldersOnly,
            _ => Recursion::None,
        };
        let mut operation =
            ChangeAttributes::new(inner.ctx.locations(), change).with_recursion(recursion);
        if inner.exec_only.is_active() && change.mode.set & mode::ALL_EXEC != 0 {
            operation = operation.exec_only_for_folders();
        }
        Some(operation)
    }
}

pub(super) fn build(ctx: &Rc<Context>) -> Permissions {
    let column = column();
    column.set_widget_name("properties-permissions");
    let recursion = adw::ComboRow::new();
    recursion.set_widget_name("properties-recursion");
    let exec_only = adw::SwitchRow::new();
    exec_only.set_widget_name("properties-exec-only");
    let time = adw::EntryRow::new();
    time.set_widget_name("properties-modified");
    let inner = Rc::new(Inner {
        ctx: ctx.clone(),
        edited: RefCell::new(ctx.summary.clone()),
        checks: RefCell::new(Vec::new()),
        octal: adw::EntryRow::new(),
        symbolic: adw::EntryRow::new(),
        mode_enabled: Cell::new(false),
        updating: Cell::new(false),
        recursion,
        exec_only,
        time,
        time_initial: RefCell::new(String::new()),
        time_invalid: Cell::new(false),
        owner_ids: RefCell::new(Vec::new()),
        group_ids: RefCell::new(Vec::new()),
    });
    let reported = ReportedPermissions::of(&ctx.entries.borrow());
    let unknown = ctx.summary.mode.is_none() && ctx.summary.owner == Common::Unknown;
    match ctx.editable.model {
        // Members of archives and files in disk images: shown only.
        PermissionModel::Posix | PermissionModel::None if unknown && !reported.is_empty() => {
            reported_section(&inner, &column, &reported);
        }
        // Entries without any permission data: say why.
        PermissionModel::Posix if unknown => explanation(&inner, &column),
        PermissionModel::Posix => {
            unix_section(&inner, &column);
            ownership_section(&inner, &column);
        }
        PermissionModel::WindowsAttributes => windows_section(&inner, &column),
        PermissionModel::None => explanation(&inner, &column),
    }
    times_section(&inner, &column);
    contained_section(&inner, &column);
    Permissions {
        widget: page(&column),
        inner,
    }
}

fn reason(result: &Result<(), Denial>) -> Option<String> {
    result.as_ref().err().map(|denial| denial.reason.clone())
}

/// Why the permissions cannot be changed here.
fn permission_reason(ctx: &Context) -> String {
    reason(&ctx.editable.permissions)
        .or_else(|| reason(&ctx.editable.windows_attributes))
        .unwrap_or_else(|| gettext("This file system has no permissions"))
}

/// The bits of one class of users (`shift`) in words.
fn access_text(bits: BitSummary, shift: u32) -> String {
    if bits.mixed & (0o7 << shift) != 0 {
        return gettext("Mixed");
    }
    let names: Vec<String> = [
        (gettext("Read"), 0o4),
        (gettext("Write"), 0o2),
        (gettext("Execute"), 0o1),
    ]
    .into_iter()
    .filter(|(_, bit)| bits.on & (bit << shift) != 0)
    .map(|(name, _)| name)
    .collect();
    if names.is_empty() {
        gettext("None")
    } else {
        names.join(", ")
    }
}

/// Permissions the entries only report ([`ReportedPermissions`]): rows of
/// text, focusable and selectable, with the reason why nothing can be changed.
fn reported_section(inner: &Rc<Inner>, column: &gtk::Box, reported: &ReportedPermissions) {
    let why = permission_reason(&inner.ctx);
    let add = |group: &adw::PreferencesGroup, title: &str, name: &str, text: &str| {
        let row = adw::ActionRow::new();
        row.set_widget_name(name);
        row.set_use_markup(false);
        row.set_title(title);
        row.set_subtitle(text);
        row.set_subtitle_selectable(true);
        row.add_css_class("property");
        group.add(&row);
    };
    if let Some(bits) = reported.mode {
        let group = group(&gettext("Permissions"), Some(&why));
        group.set_widget_name("properties-reported-mode");
        for (title, name, shift) in [
            (
                pgettext("permissions row", "Owner"),
                "properties-reported-owner-access",
                6,
            ),
            (
                pgettext("permissions row", "Group"),
                "properties-reported-group-access",
                3,
            ),
            (gettext("Others"), "properties-reported-others-access", 0),
        ] {
            add(&group, &title, name, &access_text(bits, shift));
        }
        let special: Vec<String> = [
            (gettext("Set user ID"), mode::SETUID),
            (gettext("Set group ID"), mode::SETGID),
            (gettext("Sticky"), mode::STICKY),
        ]
        .into_iter()
        .filter(|(_, mask)| bits.on & mask != 0)
        .map(|(name, _)| name)
        .collect();
        if !special.is_empty() {
            add(
                &group,
                &gettext("Special"),
                "properties-reported-special",
                &special.join(", "),
            );
        }
        if bits.mixed & PERMISSION_BITS == 0 {
            for (title, name, text) in [
                (
                    gettext("Octal"),
                    "properties-reported-octal",
                    mode::to_octal(bits.on),
                ),
                (
                    gettext("Symbolic"),
                    "properties-reported-letters",
                    mode::to_symbolic(bits.on),
                ),
            ] {
                add(&group, &title, name, &text);
            }
        }
        column.append(&group);
    }
    if reported.owner == Common::Unknown && reported.group == Common::Unknown {
        return;
    }
    let note = reported.mode.is_none().then_some(why.as_str());
    let group = group(&gettext("Ownership"), note);
    for (title, name, account) in [
        (
            pgettext("permissions row", "Owner"),
            "properties-reported-owner",
            &reported.owner,
        ),
        (
            pgettext("permissions row", "Group"),
            "properties-reported-group",
            &reported.group,
        ),
    ] {
        let text = match account {
            Common::Same(account) => account.clone(),
            Common::Mixed => gettext("Mixed"),
            Common::Unknown => gettext("Unknown"),
        };
        add(&group, &title, name, &text);
    }
    column.append(&group);
}

fn explanation(inner: &Rc<Inner>, column: &gtk::Box) {
    let ctx = &inner.ctx;
    let text = permission_reason(ctx);
    let group = group(&gettext("Permissions"), None);
    let row = adw::ActionRow::new();
    row.set_widget_name("properties-no-permissions");
    row.set_title(&gettext("Permissions cannot be shown or changed here"));
    row.set_use_markup(false);
    row.set_subtitle(&text);
    row.set_subtitle_selectable(true);
    group.add(&row);
    column.append(&group);
}

/// A check button for `mask`: on, off or inconsistent (mixed) and editing the
/// bits when toggled. A click on a mixed one makes it on.
fn tri_check(
    inner: &Rc<Inner>,
    label: &str,
    bits: Bits,
    mask: u32,
    enabled: bool,
) -> gtk::CheckButton {
    let edited = inner.edited.borrow();
    let summary = match bits {
        Bits::Mode => edited.mode,
        Bits::Attributes => edited.attributes,
    }
    .unwrap_or_default();
    drop(edited);
    let check = gtk::CheckButton::with_label(label);
    check.set_widget_name(&format!("properties-bit-{mask:04o}"));
    match summary.get(mask) {
        Tri::On => check.set_active(true),
        Tri::Mixed => check.set_inconsistent(true),
        Tri::Off => {}
    }
    check.set_sensitive(enabled);
    let weak = Rc::downgrade(inner);
    check.connect_toggled(move |check| {
        let Some(inner) = weak.upgrade() else { return };
        if inner.updating.get() {
            return;
        }
        check.set_inconsistent(false);
        inner.set_bit(bits, mask, check.is_active());
    });
    inner.checks.borrow_mut().push((check.clone(), mask));
    check
}

/// Keeps a short row title on one line in a narrow window: the checkboxes
/// wrap, not "Own-er".
fn keep_title_whole(row: &gtk::Widget, title: &str) {
    if let Some(label) = row.downcast_ref::<gtk::Label>()
        && label.label() == title
    {
        label.set_width_chars(i32::try_from(title.chars().count()).unwrap_or(-1));
    }
    let mut child = row.first_child();
    while let Some(current) = child {
        keep_title_whole(&current, title);
        child = current.next_sibling();
    }
}

/// The checkboxes of a permissions row, on several lines where one does not
/// fit a narrow window.
fn check_line() -> adw::WrapBox {
    let checks = adw::WrapBox::new();
    checks.set_child_spacing(12);
    checks.set_line_spacing(6);
    checks.set_valign(gtk::Align::Center);
    checks
}

fn unix_section(inner: &Rc<Inner>, column: &gtk::Box) {
    let ctx = &inner.ctx;
    let denial = reason(&ctx.editable.permissions);
    let has_bits = ctx.summary.mode.is_some();
    let note = denial.clone().or_else(|| {
        (!has_bits).then(|| gettext("Symbolic links have no permissions of their own"))
    });
    let enabled = denial.is_none() && has_bits;
    inner.mode_enabled.set(enabled);
    let group = group(&gettext("Permissions"), note.as_deref());
    group.set_widget_name("properties-mode-group");
    for (who, shift) in [
        (pgettext("permissions row", "Owner"), 6),
        (pgettext("permissions row", "Group"), 3),
        (gettext("Others"), 0),
    ] {
        let row = adw::ActionRow::new();
        row.set_title(&who);
        keep_title_whole(row.upcast_ref(), &who);
        let checks = check_line();
        for (label, bit) in [
            (gettext("Read"), 0o4),
            (gettext("Write"), 0o2),
            (gettext("Execute"), 0o1),
        ] {
            checks.append(&tri_check(inner, &label, Bits::Mode, bit << shift, enabled));
        }
        row.add_suffix(&checks);
        group.add(&row);
    }
    let special = adw::ActionRow::new();
    special.set_title(&gettext("Special"));
    keep_title_whole(special.upcast_ref(), &gettext("Special"));
    let checks = check_line();
    for (label, mask) in [
        (gettext("Set user ID"), mode::SETUID),
        (gettext("Set group ID"), mode::SETGID),
        (gettext("Sticky"), mode::STICKY),
    ] {
        checks.append(&tri_check(inner, &label, Bits::Mode, mask, enabled));
    }
    special.add_suffix(&checks);
    group.add(&special);

    inner.octal.set_title(&gettext("Octal"));
    inner.octal.set_widget_name("properties-octal");
    inner.symbolic.set_title(&gettext("Symbolic"));
    inner.symbolic.set_widget_name("properties-symbolic-mode");
    group.add(&inner.octal);
    group.add(&inner.symbolic);
    inner.refresh_texts();
    for row in [&inner.octal, &inner.symbolic] {
        let weak = Rc::downgrade(inner);
        let octal = row == &inner.octal;
        row.connect_changed(move |row| {
            let Some(inner) = weak.upgrade() else { return };
            if inner.updating.get() {
                return;
            }
            let text = row.text();
            let parsed = if octal {
                mode::parse_octal(&text)
            } else {
                mode::parse_symbolic(&text)
            };
            match parsed {
                Ok(value) => {
                    row.remove_css_class("error");
                    inner.set_mode(value, Some(row));
                }
                Err(error) => {
                    row.add_css_class("error");
                    row.set_tooltip_text(Some(&error.to_string()));
                }
            }
        });
    }
    column.append(&group);
}

fn windows_section(inner: &Rc<Inner>, column: &gtk::Box) {
    let ctx = &inner.ctx;
    let denial = reason(&ctx.editable.windows_attributes);
    let enabled = denial.is_none() && ctx.summary.attributes.is_some();
    let group = group(&gettext("Attributes"), denial.as_deref());
    for (label, mask) in [
        (gettext("Read-only"), win::READONLY),
        (gettext("Hidden"), win::HIDDEN),
        (gettext("System"), win::SYSTEM),
        (gettext("Archive"), win::ARCHIVE),
        (gettext("Temporary"), win::TEMPORARY),
        (gettext("Offline"), win::OFFLINE),
        (gettext("Not indexed for search"), win::NOT_CONTENT_INDEXED),
    ] {
        let row = adw::ActionRow::new();
        row.set_title(&label);
        let check = tri_check(inner, "", Bits::Attributes, mask, enabled);
        check.set_valign(gtk::Align::Center);
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        group.add(&row);
    }
    // Shown, but not changeable with the attribute API.
    let attributes = ctx.summary.attributes.unwrap_or_default();
    for (label, mask) in [
        (gettext("Compressed"), win::COMPRESSED),
        (gettext("Encrypted"), win::ENCRYPTED),
    ] {
        let row = adw::ActionRow::new();
        row.set_title(&label);
        row.set_subtitle(&gettext("Shown only"));
        let check = gtk::CheckButton::new();
        check.set_valign(gtk::Align::Center);
        match attributes.get(mask) {
            Tri::On => check.set_active(true),
            Tri::Mixed => check.set_inconsistent(true),
            Tri::Off => {}
        }
        check.set_sensitive(false);
        row.add_prefix(&check);
        group.add(&row);
    }
    column.append(&group);
}

/// What the worker found out about accounts.
struct Accounts {
    can_owner: Result<(), Denial>,
    users: Vec<Account>,
    owner: Option<Account>,
    can_group: Result<(), Denial>,
    groups: Result<AssignableGroups, Denial>,
    group: Option<Account>,
}

fn ownership_section(inner: &Rc<Inner>, column: &gtk::Box) {
    let ctx = &inner.ctx;
    let denial = reason(&ctx.editable.ownership);
    let group_box = group(&gettext("Ownership"), denial.as_deref());
    group_box.set_widget_name("properties-ownership");
    let owner = combo(&pgettext("permissions row", "Owner"), "properties-owner");
    let group_row = combo(&pgettext("permissions row", "Group"), "properties-group");
    // Until the accounts are known: the ids, not editable.
    let placeholder = |common: &Common<u32>| match common {
        Common::Same(id) => id.to_string(),
        Common::Mixed => gettext("Mixed"),
        Common::Unknown => gettext("Unknown"),
    };
    for (row, common) in [(&owner, ctx.summary.owner), (&group_row, ctx.summary.group)] {
        row.set_model(Some(&gtk::StringList::new(&[&placeholder(&common)])));
        row.set_sensitive(false);
    }
    group_box.add(&owner);
    group_box.add(&group_row);
    column.append(&group_box);
    if denial.is_some() {
        return;
    }

    let file_owner = ctx.summary.owner.same().copied();
    let (uid, gid) = (ctx.summary.owner, ctx.summary.group);
    let weak = Rc::downgrade(inner);
    spawn(
        move || Accounts {
            can_owner: accounts::can_change_owner(),
            users: if accounts::can_change_owner().is_ok() {
                accounts::users()
            } else {
                Vec::new()
            },
            owner: uid.same().map(|id| accounts::user(*id)),
            can_group: accounts::can_change_group(file_owner),
            groups: accounts::assignable_groups(),
            group: gid.same().map(|id| accounts::group(*id)),
        },
        move |found| {
            let Some(inner) = weak.upgrade() else { return };
            let mut notes = Vec::new();
            if let Err(denial) = &found.can_owner {
                notes.push(denial.reason.clone());
            }
            let group_list = match &found.groups {
                Ok(groups) => {
                    if let Some(limited) = &groups.limited {
                        notes.push(limited.clone());
                    }
                    groups.groups.clone()
                }
                Err(denial) => {
                    notes.push(denial.reason.clone());
                    Vec::new()
                }
            };
            if let Err(denial) = &found.can_group
                && !notes.contains(&denial.reason)
            {
                notes.push(denial.reason.clone());
            }
            if !notes.is_empty() {
                // The description is markup, reasons may quote a name.
                group_box.set_description(Some(&glib::markup_escape_text(&notes.join(". "))));
            }
            let owner_list = if found.can_owner.is_ok() {
                found.users.clone()
            } else {
                Vec::new()
            };
            fill(
                &inner,
                &owner,
                &inner.owner_ids,
                inner.ctx.summary.owner,
                found.owner,
                &owner_list,
                found.can_owner.is_ok(),
                Which::Owner,
            );
            fill(
                &inner,
                &group_row,
                &inner.group_ids,
                inner.ctx.summary.group,
                found.group,
                &group_list,
                found.can_group.is_ok() && found.groups.is_ok(),
                Which::Group,
            );
        },
    );
}

#[derive(Clone, Copy)]
enum Which {
    Owner,
    Group,
}

fn combo(title: &str, name: &str) -> adw::ComboRow {
    let row = adw::ComboRow::new();
    row.set_title(title);
    row.set_widget_name(name);
    row.set_use_subtitle(true);
    row.set_enable_search(true);
    row.set_expression(Some(&gtk::PropertyExpression::new(
        gtk::StringObject::static_type(),
        None::<gtk::Expression>,
        "string",
    )));
    row
}

#[allow(clippy::too_many_arguments)]
fn fill(
    inner: &Rc<Inner>,
    row: &adw::ComboRow,
    ids: &RefCell<Vec<Option<u32>>>,
    current: Common<u32>,
    current_account: Option<Account>,
    list: &[Account],
    enabled: bool,
    which: Which,
) {
    let mut choices: Vec<(Option<u32>, String)> = Vec::new();
    match current {
        Common::Mixed => choices.push((None, gettext("Mixed"))),
        Common::Unknown => choices.push((None, gettext("Unknown"))),
        Common::Same(_) => {}
    }
    for account in list {
        choices.push((Some(account.id), account.label()));
    }
    if let (Common::Same(id), Some(account)) = (current, current_account)
        && !choices.iter().any(|(choice, _)| *choice == Some(id))
    {
        choices.push((Some(id), account.label()));
    }
    let selected = match current {
        Common::Same(id) => choices.iter().position(|(choice, _)| *choice == Some(id)),
        _ => Some(0),
    }
    .unwrap_or(0);
    let labels: Vec<&str> = choices.iter().map(|(_, label)| label.as_str()).collect();
    inner.updating.set(true);
    row.set_model(Some(&gtk::StringList::new(&labels)));
    row.set_selected(u32::try_from(selected).unwrap_or(0));
    inner.updating.set(false);
    *ids.borrow_mut() = choices.iter().map(|(id, _)| *id).collect();
    row.set_sensitive(enabled);
    let weak = Rc::downgrade(inner);
    row.connect_selected_notify(move |row| {
        let Some(inner) = weak.upgrade() else { return };
        if inner.updating.get() {
            return;
        }
        let ids = match which {
            Which::Owner => inner.owner_ids.borrow(),
            Which::Group => inner.group_ids.borrow(),
        };
        let chosen = ids.get(row.selected() as usize).copied().flatten();
        drop(ids);
        {
            let original = match which {
                Which::Owner => inner.ctx.summary.owner,
                Which::Group => inner.ctx.summary.group,
            };
            let mut edited = inner.edited.borrow_mut();
            let target = match which {
                Which::Owner => &mut edited.owner,
                Which::Group => &mut edited.group,
            };
            *target = chosen.map_or(original, Common::Same);
        }
        inner.notify();
    });
}

const TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

fn format_local(time: SystemTime) -> Option<String> {
    let seconds =
        i64::try_from(time.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs()).ok()?;
    glib::DateTime::from_unix_local(seconds)
        .ok()?
        .format(TIME_FORMAT)
        .ok()
        .map(|text| text.to_string())
}

/// "2024-05-17 13:45:00" (or with `T`, or without seconds) in local time.
fn parse_local(text: &str) -> Option<SystemTime> {
    let (date, clock) = text.trim().split_once([' ', 'T'])?;
    let mut date = date.split('-').map(|part| part.parse::<i32>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    if date.next().is_some() {
        return None;
    }
    let mut clock = clock.trim().split(':').map(|part| part.parse::<i32>().ok());
    let (hour, minute) = (clock.next()??, clock.next()??);
    let second = clock.next().unwrap_or(Some(0))?;
    if clock.next().is_some() {
        return None;
    }
    let moment = glib::DateTime::new(
        &glib::TimeZone::local(),
        year,
        month,
        day,
        hour,
        minute,
        f64::from(second),
    )
    .ok()?;
    let seconds = u64::try_from(moment.to_unix()).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
}

fn times_section(inner: &Rc<Inner>, column: &gtk::Box) {
    let ctx = &inner.ctx;
    let denial = reason(&ctx.editable.times);
    // Archives and the like: nothing to edit and nothing worth a group.
    if denial.is_some()
        && (ctx.editable.model == PermissionModel::None || ctx.summary.modified.same().is_none())
    {
        return;
    }
    let group = group(&gettext("Modification time"), denial.as_deref());
    let row = &inner.time;
    row.set_title(&match ctx.summary.modified {
        Common::Mixed => gettext("Modified (differs between the items)"),
        _ => gettext("Modified"),
    });
    if let Common::Same(time) = ctx.summary.modified {
        let text = format_local(time).unwrap_or_default();
        row.set_text(&text);
        *inner.time_initial.borrow_mut() = text;
    }
    row.set_sensitive(denial.is_none());
    let now = gtk::Button::with_label(&gettext("Set to now"));
    now.set_widget_name("properties-modified-now");
    now.set_valign(gtk::Align::Center);
    now.add_css_class("flat");
    now.set_tooltip_text(Some(&gettext(
        "Set the modification time to the current time",
    )));
    {
        // Weak: the button is in the row.
        let row = row.downgrade();
        now.connect_clicked(move |_| {
            if let Some(row) = row.upgrade() {
                row.set_text(&format_local(SystemTime::now()).unwrap_or_default());
            }
        });
    }
    row.add_suffix(&now);
    let weak = Rc::downgrade(inner);
    row.connect_changed(move |row| {
        let Some(inner) = weak.upgrade() else { return };
        let text = row.text();
        let unchanged = text.as_str() == inner.time_initial.borrow().as_str();
        let parsed = parse_local(&text);
        {
            let mut edited = inner.edited.borrow_mut();
            edited.modified = match (unchanged, parsed) {
                (false, Some(time)) => Common::Same(time),
                _ => inner.ctx.summary.modified,
            };
        }
        // An empty text on mixed times means "keep".
        let invalid = !unchanged && !text.is_empty() && parsed.is_none();
        inner.time_invalid.set(invalid);
        if invalid {
            row.add_css_class("error");
            row.set_tooltip_text(Some(&gettext(
                "Enter a date and time like 2024-05-17 13:45:00",
            )));
        } else {
            row.remove_css_class("error");
            row.set_tooltip_text(None);
        }
        inner.notify();
    });
    group.add(row);
    column.append(&group);
}

fn contained_section(inner: &Rc<Inner>, column: &gtk::Box) {
    let ctx = &inner.ctx;
    if ctx.summary.folders == 0 || !ctx.editable.any() {
        return;
    }
    let group = group(
        &gettext("Contained items"),
        Some(&gettext(
            "Changes made above also reach what is inside the selected folders",
        )),
    );
    let recursion = &inner.recursion;
    recursion.set_title(&gettext("Apply to"));
    // Before the model: libadwaita fills the subtitle only when the selected
    // item changes afterwards.
    recursion.set_use_subtitle(true);
    recursion.set_model(Some(&gtk::StringList::new(&[
        &gettext("Only the selected items"),
        &gettext("All contained items"),
        &gettext("Contained files only"),
        &gettext("Contained folders only"),
    ])));
    group.add(recursion);
    if ctx.editable.model == PermissionModel::Posix {
        let exec = &inner.exec_only;
        exec.set_title(&gettext("Execute only for folders"));
        exec.set_subtitle(&gettext("Set execute bits on folders, not on files"));
        group.add(exec);
    }
    column.append(&group);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_times_round_trip_and_bad_text_is_rejected() {
        let time = parse_local("2024-05-17 13:45:30").expect("valid");
        assert_eq!(format_local(time).as_deref(), Some("2024-05-17 13:45:30"));
        let without_seconds = parse_local("2024-05-17T13:45").expect("valid");
        assert_eq!(
            format_local(without_seconds).as_deref(),
            Some("2024-05-17 13:45:00")
        );
        for bad in [
            "",
            "2024-05-17",
            "13:45",
            "2024-13-40 10:00:00",
            "a-b-c d:e",
        ] {
            assert!(parse_local(bad).is_none(), "{bad}");
        }
    }
}
