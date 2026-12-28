//! What the job list says of where a job takes its items from and to: one line
//! for the source and one for the destination, each with the parts that tell
//! jobs apart, and the whole story for the tooltip and screen readers.

use lcmd_core::{Location, Route};

use super::failure_details::{full_item_name, short_name};
use crate::i18n::{Fill, gettext, ngettext};

/// The most characters of an item's name in a line of the list.
const NAME_SHOWN: usize = 30;
/// The most characters of a folder in a line: its end is what is kept.
const FOLDER_SHOWN: usize = 30;

/// The route of one job as its row shows it.
#[derive(Clone, Debug)]
pub(super) struct RouteText {
    /// One or two lines, shortened so that names and counts stay visible.
    pub(super) lines: Vec<String>,
    /// Everything, with full paths.
    pub(super) full: String,
}

impl RouteText {
    pub(super) fn of(route: &Route) -> Self {
        Self {
            lines: lines(route),
            full: full(route),
        }
    }

    /// The route of a synchronization, which goes both ways.
    pub(super) fn between(left: &Location, right: &Location) -> Self {
        let (left_full, right_full) = (left.to_string(), right.to_string());
        Self {
            lines: vec![
                // Translators: in the job list, the first folder of a synchronization.
                gettext("Left: {folder}").fill(&[("folder", &short_folder(&left_full))]),
                // Translators: in the job list, the second folder of a synchronization.
                gettext("Right: {folder}").fill(&[("folder", &short_folder(&right_full))]),
            ],
            // Translators: a synchronization in the job list; {left} and {right} are the two folders.
            full: gettext("Between {left} and {right}")
                .fill(&[("left", &left_full), ("right", &right_full)]),
        }
    }
}

/// `path` cut at its start so that its last folders stay: "…/Projects/2026".
fn short_folder(path: &str) -> String {
    let count = path.chars().count();
    if count <= FOLDER_SHOWN {
        return path.to_owned();
    }
    let separator = |c: char| c == '/' || c == '\\';
    let tail: String = path.chars().skip(count - (FOLDER_SHOWN - 1)).collect();
    match tail.find(separator) {
        // Whole folders only, where one fits.
        Some(at) if at + 1 < tail.len() => format!("\u{2026}{}", &tail[at..]),
        _ => {
            let trimmed = path.trim_end_matches(separator);
            let last = trimmed.rsplit(separator).next().unwrap_or(trimmed);
            format!("\u{2026}/{}", short_name(last, FOLDER_SHOWN - 2))
        }
    }
}

/// The name of `location` and the folder it is in, both shortened.
fn name_and_folder(location: &Location) -> (String, Option<String>) {
    let name = short_name(
        &lcmd_core::shown_name(&full_item_name(location)),
        NAME_SHOWN,
    );
    let folder =
        lcmd_core::parent_location(location).map(|folder| short_folder(&folder.to_string()));
    (name, folder)
}

fn lines(route: &Route) -> Vec<String> {
    let more = route.items.saturating_sub(1);
    let Some(destination) = &route.destination else {
        let (name, folder) = name_and_folder(&route.source);
        return vec![match folder {
            None if more == 0 => name,
            // Translators: in the job list; {name} is the first file or folder of a job, {n} how many more it has.
            None => {
                ngettext("{name} and 1 more", "{name} and {n} more", more).fill(&[("name", &name)])
            }
            Some(folder) if more == 0 => {
                // Translators: in the job list; {name} is a file or folder, {folder} the folder it is in.
                gettext("{name} in {folder}").fill(&[("name", &name), ("folder", &folder)])
            }
            // Translators: in the job list; {name} is the first file or folder of a job, {n} how many more it has, {folder} the folder it is in.
            Some(folder) => ngettext(
                "{name} and 1 more in {folder}",
                "{name} and {n} more in {folder}",
                more,
            )
            .fill(&[("name", &name), ("folder", &folder)]),
        }];
    };
    if lcmd_core::trash::is_trash(&route.source) {
        // Restoring: the destination is the original place of the first item.
        let (name, folder) = name_and_folder(destination);
        let source = if more == 0 {
            // Translators: in the job list, for restoring from the trash; {name} is a file or folder.
            gettext("From the trash: {name}")
        } else {
            // Translators: in the job list, for restoring from the trash; {name} is the first file or folder, {n} how many more there are.
            ngettext(
                "From the trash: {name} and 1 more",
                "From the trash: {name} and {n} more",
                more,
            )
        }
        .fill(&[("name", &name)]);
        return std::iter::once(source)
            .chain(folder.map(|folder| to_folder(&folder)))
            .collect();
    }
    let (name, folder) = name_and_folder(&route.source);
    let source = match folder {
        // Translators: in the job list; {name} is a file or folder.
        None if more == 0 => gettext("From {name}").fill(&[("name", &name)]),
        // Translators: in the job list; {name} is the first file or folder of a job, {n} how many more it has.
        None => ngettext("From {name} and 1 more", "From {name} and {n} more", more)
            .fill(&[("name", &name)]),
        Some(folder) if more == 0 => {
            // Translators: in the job list; {name} is a file or folder, {folder} the folder it is in.
            gettext("From {name} in {folder}").fill(&[("name", &name), ("folder", &folder)])
        }
        // Translators: in the job list; {name} is the first file or folder of a job, {n} how many more it has, {folder} the folder it is in.
        Some(folder) => ngettext(
            "From {name} and 1 more in {folder}",
            "From {name} and {n} more in {folder}",
            more,
        )
        .fill(&[("name", &name), ("folder", &folder)]),
    };
    let target = if lcmd_core::trash::is_trash(destination) {
        // Translators: in the job list, under the source of a job that moves to the trash.
        gettext("To the trash")
    } else {
        to_folder(&short_folder(&destination.to_string()))
    };
    vec![source, target]
}

fn to_folder(folder: &str) -> String {
    // Translators: in the job list, under the source of a job; {folder} is where the items go.
    gettext("To {folder}").fill(&[("folder", &folder)])
}

/// One sentence with full paths.
fn full(route: &Route) -> String {
    let more = route.items.saturating_sub(1);
    let source = route.source.to_string();
    let Some(destination) = &route.destination else {
        if more == 0 {
            return source;
        }
        // Translators: in the job list; {source} is the first file or folder of a job, {n} how many more it has.
        return ngettext("{source} and 1 more", "{source} and {n} more", more)
            .fill(&[("source", &source)]);
    };
    let destination_text = destination.to_string();
    let values: [(&str, &dyn std::fmt::Display); 2] =
        [("source", &source), ("destination", &destination_text)];
    let text = if lcmd_core::trash::is_trash(destination) {
        if more == 0 {
            // Translators: in the job list; {source} is a file or folder.
            gettext("From {source} to the trash")
        } else {
            // Translators: in the job list; {source} is the first file or folder of a job, {n} how many more it has.
            ngettext(
                "From {source} and 1 more to the trash",
                "From {source} and {n} more to the trash",
                more,
            )
        }
    } else if lcmd_core::trash::is_trash(&route.source) {
        if more == 0 {
            // Translators: in the job list, for restoring from the trash; {destination} is where the item goes.
            gettext("From the trash to {destination}")
        } else {
            // Translators: in the job list, for restoring from the trash; {destination} is where the first item goes, {n} how many more there are.
            ngettext(
                "From the trash to {destination} and 1 more",
                "From the trash to {destination} and {n} more",
                more,
            )
        }
    } else if more == 0 {
        // Translators: in the job list; {source} is a file or folder, {destination} where it goes.
        gettext("From {source} to {destination}")
    } else {
        // Translators: in the job list; {source} is the first file or folder of a job, {n} how many more it has, {destination} where they go.
        ngettext(
            "From {source} and 1 more to {destination}",
            "From {source} and {n} more to {destination}",
            more,
        )
    };
    text.fill(&values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_names_and_folders_keep_what_tells_jobs_apart() {
        let folder = "/tmp/a-rather-long-folder/Documents/Projects/2026";
        let route = Route {
            source: Location::local(format!("{folder}/report-final.txt")),
            items: 1000,
            destination: Some(Location::local(format!("{folder}/backup"))),
        };
        let text = RouteText::of(&route);
        assert_eq!(
            text.lines,
            [
                "From report-final.txt and 999 more in \u{2026}/Documents/Projects/2026",
                "To \u{2026}/Projects/2026/backup",
            ]
        );
        assert!(text.full.contains(folder));
        let name = format!("{}-final.txt", "n".repeat(100));
        let text = RouteText::of(&Route {
            source: Location::local(format!("{folder}/{name}")),
            items: 1,
            destination: Some(Location::local(format!("{folder}/{name}"))),
        });
        assert!(text.lines[0].contains("-final.txt in "), "{:?}", text.lines);
        assert!(
            text.lines[1].starts_with("To \u{2026}/"),
            "{:?}",
            text.lines
        );
        assert!(text.lines[1].ends_with("-final.txt"), "{:?}", text.lines);
        assert!(text.lines[1].chars().count() <= 3 + FOLDER_SHOWN);
    }

    #[test]
    fn the_trash_is_named_as_such() {
        let route = Route {
            source: lcmd_core::trash::root(),
            items: 2,
            destination: Some(Location::local("/home/me/a.txt")),
        };
        assert_eq!(
            RouteText::of(&route).lines,
            [
                if cfg!(windows) {
                    "From the Recycle Bin: a.txt and 1 more"
                } else {
                    "From the trash: a.txt and 1 more"
                },
                "To /home/me"
            ]
        );
        let route = Route {
            source: Location::local("/home/me/a.txt"),
            items: 1,
            destination: Some(lcmd_core::trash::root()),
        };
        assert_eq!(
            RouteText::of(&route).lines,
            [
                "From a.txt in /home/me",
                if cfg!(windows) {
                    "To the Recycle Bin"
                } else {
                    "To the trash"
                }
            ]
        );
    }
}
