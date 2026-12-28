//! Exporting a list of files ("Save file list…", "Copy file list"): which
//! items go in, which columns, and the text in one of four formats.
//!
//! The steps, all without GTK:
//!
//! 1. [`collect`] takes the items the panel offers (marked items, the focused
//!    item or the whole folder) and, with [`FileListConfig::recursive`], walks
//!    into folders through their [`Vfs`] (so archives and remote folders work
//!    too). It runs on a worker thread and stops when its [`CancelToken`]
//!    fires.
//! 2. [`read_comments`] fetches the comments of the items when the Comment
//!    column is wanted.
//! 3. [`render`] formats the rows: aligned text, one value per line, CSV
//!    (RFC 4180) or TSV.
//!
//! The dialog remembers its choices as [`FileListConfig`] (`[file_list]` in
//! `state.toml`).
//!
//! This is a plain data export. Nothing guards against spreadsheet "formula
//! injection": a file named `=1+1` is written as it is, because a guard would
//! change the names a script reads back. Whoever opens the file in a
//! spreadsheet decides how to treat cells.
//!
//! Names that are not UTF-8 are written lossily (invalid bytes become U+FFFD),
//! as the panel shows them.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthStr;

use crate::comments::{self, DescriptStore, FolderComments};
use crate::config::{CommentStorage, CommentsConfig};
use crate::i18n::gettext;
use crate::property::win_attr;
use crate::units::SizeFormat;
use crate::vfs::CancelToken;
use crate::{Entry, EntryKey, EntryKind, Location, Vfs, VfsError};

/// The U+FFFD that stands for a control character in the text formats.
const REPLACEMENT: char = '\u{fffd}';

/// What the aligned text puts between its columns.
const TEXT_GAP: &str = "  ";

/// One column of the list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Column {
    Name,
    /// The full path (the location as the panel shows it: a URI for remote
    /// items, `archive.zip!inner/path` inside an archive).
    Path,
    Size,
    Modified,
    /// Permissions (`drwxr-xr-x`) or the Windows attribute letters (`RHSA`).
    Attributes,
    Comment,
    /// A custom column of the panel, by its id.
    Custom(String),
}

impl Column {
    /// The columns every list can have, in the dialog's order.
    pub const BUILT_IN: [Self; 6] = [
        Self::Name,
        Self::Path,
        Self::Size,
        Self::Modified,
        Self::Attributes,
        Self::Comment,
    ];

    /// The id stored in `state.toml`; custom columns are `custom:<id>`, as in
    /// a view mode.
    #[must_use]
    pub fn id(&self) -> String {
        match self {
            Self::Name => "name".to_owned(),
            Self::Path => "path".to_owned(),
            Self::Size => "size".to_owned(),
            Self::Modified => "modified".to_owned(),
            Self::Attributes => "attributes".to_owned(),
            Self::Comment => "comment".to_owned(),
            Self::Custom(id) => crate::custom_column_view_id(id),
        }
    }

    /// The column with stored id `id`; `None` for an unknown one.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "name" => Self::Name,
            "path" => Self::Path,
            "size" => Self::Size,
            "modified" => Self::Modified,
            "attributes" => Self::Attributes,
            "comment" => Self::Comment,
            other => Self::Custom(crate::custom_column_id(other)?.to_owned()),
        })
    }

    /// The header text of a built-in column (translated). `title` gives the
    /// header of a custom column.
    #[must_use]
    pub fn header(&self, title: &dyn Fn(&str) -> String) -> String {
        match self {
            Self::Name => gettext("Name"),
            Self::Path => gettext("Path"),
            Self::Size => gettext("Size"),
            Self::Modified => gettext("Modified"),
            Self::Attributes => gettext("Attributes"),
            Self::Comment => gettext("Comment"),
            Self::Custom(id) => title(id),
        }
    }
}

/// The text format of the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// Columns padded to the display width of their widest value.
    #[default]
    Text,
    /// One value per line: the first chosen column only.
    Lines,
    /// Comma separated values, RFC 4180 (records end in CRLF).
    Csv,
    /// Tab separated values; see [`escape_tsv`].
    Tsv,
}

impl Format {
    pub const ALL: [Self; 4] = [Self::Text, Self::Lines, Self::Csv, Self::Tsv];

    /// The file name the save dialog offers.
    #[must_use]
    pub fn default_file_name(self) -> &'static str {
        match self {
            Self::Text | Self::Lines => "file-list.txt",
            Self::Csv => "file-list.csv",
            Self::Tsv => "file-list.tsv",
        }
    }
}

/// How sizes are written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeStyle {
    /// The number of bytes, digits only (`1234567`).
    #[default]
    Bytes,
    /// The panel's unit format (`1.18 MiB`).
    Human,
}

/// How modification times are written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateStyle {
    /// ISO 8601 with the local UTC offset (`2026-12-22T10:15:30+01:00`).
    #[default]
    Iso,
    /// The date format of the panels (`general.date_format`).
    Panel,
}

/// What the dialog remembers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileListConfig {
    /// Column ids, see [`Column::id`], in the order written.
    pub columns: Vec<String>,
    pub format: Format,
    pub sizes: SizeStyle,
    pub dates: DateStyle,
    /// A first record with the column titles (not in [`Format::Lines`]).
    pub header: bool,
    /// Walk into folders.
    pub recursive: bool,
}

impl Default for FileListConfig {
    fn default() -> Self {
        Self {
            columns: ["name", "size", "modified"].map(str::to_owned).to_vec(),
            format: Format::default(),
            sizes: SizeStyle::default(),
            dates: DateStyle::default(),
            header: true,
            recursive: false,
        }
    }
}

impl FileListConfig {
    /// The chosen columns, without unknown ids and repeats, in written order.
    #[must_use]
    pub fn columns(&self) -> Vec<Column> {
        let mut columns: Vec<Column> = Vec::new();
        for column in self.columns.iter().filter_map(|id| Column::from_id(id)) {
            if !columns.contains(&column) {
                columns.push(column);
            }
        }
        columns
    }

    /// Sets the chosen columns.
    pub fn set_columns(&mut self, columns: &[Column]) {
        self.columns = columns.iter().map(Column::id).collect();
    }
}

/// One line of the list: an item and what is known about it besides its entry.
#[derive(Clone, Debug)]
pub struct Row {
    pub entry: Arc<Entry>,
    pub comment: Option<String>,
}

/// The items [`collect`] found.
#[derive(Clone, Debug, Default)]
pub struct Collected {
    pub entries: Vec<Arc<Entry>>,
    /// Folders that could not be read while walking (the rest is complete).
    pub unreadable: usize,
}

/// `entries` and, with `recursive`, everything inside their folders, depth
/// first. A folder is followed right after itself; the items of a folder are
/// sorted by name (case-insensitive) when they come from a walk, the given
/// `entries` keep their order. Symbolic links are listed, never followed. The
/// ".." entry is dropped.
///
/// `resolve` gives the file system of a location. `progress` is told the
/// number of items found so far, after every folder.
///
/// # Errors
///
/// [`VfsError::Cancelled`] as soon as `cancel` fires. A folder that cannot be
/// listed only counts in [`Collected::unreadable`].
pub fn collect(
    entries: &[Arc<Entry>],
    recursive: bool,
    resolve: &dyn Fn(&Location) -> Arc<dyn Vfs>,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(usize),
) -> Result<Collected, VfsError> {
    let mut found = Collected::default();
    for entry in entries.iter().filter(|entry| entry.name != "..") {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        found.entries.push(Arc::clone(entry));
        if recursive && entry.is_dir() {
            walk(entry, resolve, cancel, progress, &mut found)?;
        }
    }
    progress(found.entries.len());
    Ok(found)
}

/// Appends the contents of the folder `folder`, depth first, with a stack of
/// iterators instead of recursion (a deep tree must not overflow the call
/// stack).
fn walk(
    folder: &Entry,
    resolve: &dyn Fn(&Location) -> Arc<dyn Vfs>,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(usize),
    found: &mut Collected,
) -> Result<(), VfsError> {
    let mut stack = vec![children(&folder.location, resolve, cancel, found)?.into_iter()];
    progress(found.entries.len());
    while let Some(top) = stack.last_mut() {
        let Some(child) = top.next() else {
            stack.pop();
            continue;
        };
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        found.entries.push(Arc::clone(&child));
        if child.is_dir() {
            stack.push(children(&child.location, resolve, cancel, found)?.into_iter());
            progress(found.entries.len());
        }
    }
    Ok(())
}

/// The items of the folder at `location`, sorted by name; none (and counted as
/// unreadable) when it cannot be listed.
fn children(
    location: &Location,
    resolve: &dyn Fn(&Location) -> Arc<dyn Vfs>,
    cancel: &CancelToken,
    found: &mut Collected,
) -> Result<Vec<Arc<Entry>>, VfsError> {
    if cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    let mut items: Vec<Entry> = Vec::new();
    match resolve(location).read_dir(location, cancel, &mut |batch| items.extend(batch)) {
        Ok(()) => {}
        Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
        Err(_) => found.unreadable += 1,
    }
    items.retain(|item| item.name != "..");
    let names = crate::name_order::NameOrder::current();
    items.sort_by(|left, right| names.compare_names(&left.name, &right.name, true));
    Ok(items.into_iter().map(Arc::new).collect())
}

/// The comment of each of `entries` (in the same order), from the folder's
/// `descript.ion` or the extended attribute, as `comments` says. A folder
/// whose comments cannot be read has none.
#[must_use]
pub fn read_comments(
    entries: &[Arc<Entry>],
    config: &CommentsConfig,
    resolve: &dyn Fn(&Location) -> Arc<dyn Vfs>,
    cancel: &CancelToken,
) -> Vec<Option<String>> {
    let storage = if config.storage == CommentStorage::Xattr && comments::xattr::supported() {
        CommentStorage::Xattr
    } else {
        CommentStorage::DescriptIon
    };
    let legacy = config.legacy_code_page();
    let mut by_folder: HashMap<Location, FolderComments> = HashMap::new();
    let mut result = Vec::with_capacity(entries.len());
    for entry in entries {
        if cancel.is_cancelled() {
            result.resize(entries.len(), None);
            return result;
        }
        let Some(folder) = crate::parent_location(&entry.location) else {
            result.push(None);
            continue;
        };
        let known = by_folder.entry(folder.clone()).or_insert_with(|| {
            read_folder(storage, legacy, &folder, entries, resolve, cancel).unwrap_or_default()
        });
        result.push(known.get_os(&entry.name).map(str::to_owned));
    }
    result
}

/// The comments of `folder`; for extended attributes those of the names of
/// `entries` that are in it.
fn read_folder(
    storage: CommentStorage,
    legacy: crate::code_page::CodePage,
    folder: &Location,
    entries: &[Arc<Entry>],
    resolve: &dyn Fn(&Location) -> Arc<dyn Vfs>,
    cancel: &CancelToken,
) -> Option<FolderComments> {
    match storage {
        CommentStorage::DescriptIon => {
            let vfs = resolve(folder);
            DescriptStore::new(&*vfs, legacy).read(folder, cancel).ok()
        }
        CommentStorage::Xattr => {
            let Location::Local(directory) = folder else {
                return None;
            };
            let names: Vec<_> = entries
                .iter()
                .filter(|entry| crate::parent_location(&entry.location).as_ref() == Some(folder))
                .map(|entry| entry.name.clone())
                .collect();
            Some(comments::xattr::read_names(directory, &names))
        }
    }
}

/// What [`render`] needs besides the rows.
pub struct RenderOptions<'a> {
    pub columns: &'a [Column],
    pub format: Format,
    pub sizes: SizeStyle,
    /// How [`SizeStyle::Human`] is written (the panel's setting); a grouped
    /// byte count is not human-readable here and falls back to binary units.
    pub size_format: SizeFormat,
    pub header: bool,
    /// A modification time as text (ISO or the panel's format).
    pub date: &'a dyn Fn(SystemTime) -> String,
    /// The value of the custom column `id` for an entry.
    pub custom: &'a dyn Fn(&str, &Arc<Entry>) -> String,
    /// The header of the custom column `id`.
    pub custom_title: &'a dyn Fn(&str) -> String,
    /// Calculated folder sizes (the panel's), for rows of folders.
    pub folder_sizes: &'a HashMap<EntryKey, u64>,
}

/// The text of the list: one record per row, a header record first when
/// `options.header` is set (never for [`Format::Lines`]).
#[must_use]
pub fn render(rows: &[Row], options: &RenderOptions) -> String {
    let columns = if options.format == Format::Lines {
        &options.columns[..options.columns.len().min(1)]
    } else {
        options.columns
    };
    let mut records: Vec<Vec<String>> = Vec::with_capacity(rows.len() + 1);
    if options.header && options.format != Format::Lines {
        records.push(
            columns
                .iter()
                .map(|column| column.header(options.custom_title))
                .collect(),
        );
    }
    records.extend(rows.iter().map(|row| {
        columns
            .iter()
            .map(|column| cell(column, row, options))
            .collect()
    }));
    match options.format {
        Format::Lines => records
            .iter()
            .map(|record| single_line(record.first().map_or("", String::as_str)) + "\n")
            .collect(),
        Format::Text => aligned(&records, columns),
        Format::Csv => records
            .iter()
            .map(|record| csv_record(record) + "\r\n")
            .collect(),
        Format::Tsv => records
            .iter()
            .map(|record| {
                record
                    .iter()
                    .map(|field| escape_tsv(field))
                    .collect::<Vec<_>>()
                    .join("\t")
                    + "\n"
            })
            .collect(),
    }
}

/// The value of `column` for `row`; empty when the entry has none.
fn cell(column: &Column, row: &Row, options: &RenderOptions) -> String {
    let entry = &row.entry;
    match column {
        Column::Name => entry.name.to_string_lossy().into_owned(),
        Column::Path => entry.location.to_string(),
        Column::Size => {
            let size = if entry.is_dir() {
                options.folder_sizes.get(&entry.key()).copied()
            } else {
                entry.size
            };
            size.map_or_else(String::new, |size| size_text(size, options))
        }
        Column::Modified => entry
            .modified
            .map_or_else(String::new, |time| (options.date)(time)),
        Column::Attributes => attributes_text(entry),
        Column::Comment => row.comment.clone().unwrap_or_default(),
        Column::Custom(id) => (options.custom)(id, entry),
    }
}

fn size_text(size: u64, options: &RenderOptions) -> String {
    match options.sizes {
        SizeStyle::Bytes => size.to_string(),
        SizeStyle::Human => match options.size_format {
            // A file or the clipboard: `.` whatever the user's locale.
            SizeFormat::Bytes => SizeFormat::AutoIec.format_plain(size),
            format => format.format_plain(size),
        },
    }
}

/// The permissions as `ls -l` shows them (`drwxr-xr-x`), else the Windows
/// attribute letters (`R` read-only, `H` hidden, `S` system, `A` archive),
/// else `R` for a read-only item; empty when nothing is known.
#[must_use]
pub fn attributes_text(entry: &Entry) -> String {
    if let Some(mode) = entry.attrs.unix_mode {
        let kind = match entry.kind {
            EntryKind::File => '-',
            EntryKind::Dir => 'd',
            EntryKind::Symlink { .. } => 'l',
            EntryKind::Special => '?',
        };
        return format!("{kind}{}", crate::perms::mode::to_symbolic(mode));
    }
    let flags = entry.attrs.windows_flags;
    let mut text = String::new();
    for (bit, letter) in [
        (win_attr::READONLY, 'R'),
        (win_attr::HIDDEN, 'H'),
        (win_attr::SYSTEM, 'S'),
        (win_attr::ARCHIVE, 'A'),
    ] {
        if flags & bit != 0 {
            text.push(letter);
        }
    }
    if text.is_empty() && entry.attrs.readonly {
        text.push('R');
    }
    text
}

/// `field` as one line: control characters (line breaks, tabs) become U+FFFD.
fn single_line(field: &str) -> String {
    field
        .chars()
        .map(|c| if c.is_control() { REPLACEMENT } else { c })
        .collect()
}

/// Columns padded with spaces to the display width of their widest value (wide
/// and combining characters counted by `unicode-width`). Sizes are aligned to
/// the right, the rest to the left; the last column is not padded, so no line
/// ends in spaces.
fn aligned(records: &[Vec<String>], columns: &[Column]) -> String {
    let cleaned: Vec<Vec<String>> = records
        .iter()
        .map(|record| record.iter().map(|field| single_line(field)).collect())
        .collect();
    let mut widths = vec![0usize; columns.len()];
    for record in &cleaned {
        for (width, field) in widths.iter_mut().zip(record) {
            *width = (*width).max(field.width());
        }
    }
    let mut out = String::new();
    for record in &cleaned {
        let last = record.len().saturating_sub(1);
        let mut line = String::new();
        for (column_index, (field, column)) in record.iter().zip(columns).enumerate() {
            let padding = widths[column_index].saturating_sub(field.width());
            let right = *column == Column::Size;
            if column_index > 0 {
                line.push_str(TEXT_GAP);
            }
            if right {
                line.push_str(&" ".repeat(padding));
                line.push_str(field);
            } else {
                line.push_str(field);
                if column_index != last {
                    line.push_str(&" ".repeat(padding));
                }
            }
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// One CSV record without its line end: fields with a comma, a double quote or
/// a line break are quoted, and quotes inside are doubled (RFC 4180).
#[must_use]
pub fn csv_record(fields: &[String]) -> String {
    fields
        .iter()
        .map(|field| csv_field(field))
        .collect::<Vec<_>>()
        .join(",")
}

/// `field` as a CSV field.
#[must_use]
pub fn csv_field(field: &str) -> String {
    if field.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

/// `field` as a TSV field. A tab or a line break in a name cannot be written
/// as it is, and rejecting the item would drop it from the list, so they are
/// escaped as in PostgreSQL's text format: `\t`, `\n`, `\r` and `\\` for a
/// backslash. [`unescape_tsv`] undoes it.
#[must_use]
pub fn escape_tsv(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    for c in field.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

/// The inverse of [`escape_tsv`]. An unknown escape stays as written.
#[must_use]
pub fn unescape_tsv(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('\\') | None => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

/// `time` as ISO 8601 in UTC (`2026-12-22T10:15:30Z`). The app writes local
/// time with its offset; this is the fallback for a time it cannot convert.
#[must_use]
pub fn iso8601_utc(time: SystemTime) -> String {
    let seconds = match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_secs()).unwrap_or(i64::MAX),
    };
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The proleptic Gregorian date of `days` since 1970-01-01 (Howard Hinnant's
/// `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = u32::try_from(day_of_year - (153 * shifted_month + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    })
    .unwrap_or(1);
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests;
