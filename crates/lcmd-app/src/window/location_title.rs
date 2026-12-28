//! Readable titles of locations that are not folders on disk: search results,
//! duplicate results, branch views and the trash. The path bar and the tab show
//! them instead of the internal `virtual://…` or `trash:///` text.

use lcmd_core::Location;

use crate::i18n::{Fill, gettext};

/// The title of a search result, branch, duplicate or trash location; `None` for
/// every other location (and for disk usage views, which have their own).
pub(crate) fn title(location: &Location) -> Option<String> {
    if let Some(names) = lcmd_core::trash::breadcrumb(location) {
        return Some(trash_title(&names));
    }
    if crate::tools::duplicates_view::is_results(location) {
        return Some(gettext("Duplicate files"));
    }
    if let Some(info) = crate::search::search_form::results_info(location) {
        let chip = lcmd_app::filter_indicator::describe_search(
            &info.form.name,
            info.form.name_regex,
            &info.form.content,
            &info.form.root,
        );
        let root = if info.form.root.trim().is_empty() {
            &info.origin
        } else {
            &Location::local(info.form.root.trim())
        };
        // Translators: title of search results shown in a panel. {search} is the search
        // description such as "Search results: *.pdf"; {folder} is the name of the
        // searched folder.
        return Some(
            gettext("{search} in {folder}")
                .fill(&[("search", &chip.label), ("folder", &folder_name(root))]),
        );
    }
    if let Some(root) = crate::tools::branch_view::root(location) {
        // Translators: title of a branch view (all files below a folder in one list);
        // {folder} is the name of that folder.
        return Some(gettext("Branch view: {folder}").fill(&[("folder", &folder_name(&root))]));
    }
    None
}

fn trash_title(names: &[String]) -> String {
    let mut text = gettext("Trash");
    for name in names {
        text.push_str(" › ");
        text.push_str(name);
    }
    text
}

fn folder_name(location: &Location) -> String {
    match location {
        Location::Local(path) => path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trash_titles_chain_the_item_and_its_folders() {
        let trash = if cfg!(windows) {
            "Recycle Bin"
        } else {
            "Trash"
        };
        assert_eq!(trash_title(&[]), trash);
        assert_eq!(
            trash_title(&["Photos".into(), "2020".into()]),
            format!("{trash} › Photos › 2020")
        );
        assert_eq!(title(&lcmd_core::trash::root()).as_deref(), Some(trash));
        assert_eq!(title(&Location::local("/tmp")), None);
        assert_eq!(
            title(&Location::Virtual {
                id: "unknown-1".into()
            }),
            None
        );
    }

    #[test]
    fn folder_names_use_the_last_component() {
        assert_eq!(
            folder_name(&Location::local("/home/u/Documents")),
            "Documents"
        );
        assert_eq!(folder_name(&Location::local("/")), "/");
    }
}
