use crate::{Capabilities, FsInfo, VfsCaps};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuAction {
    Open,
    OpenWith,
    /// Browse a file like a folder (archive, disk image, …), by its content.
    BrowseInside,
    Cut,
    Copy,
    Paste,
    /// Copy the full paths of the items to the clipboard as text.
    CopyPath,
    /// Copy the names of the items to the clipboard as text.
    CopyName,
    Rename,
    Trash,
    Delete,
    Properties,
    CalculateSize,
    ChangeAttributes,
    Pack,
    /// Create symbolic or hard links to the items in the other panel.
    CreateLink,
    /// Folder menu: create a folder in the current folder.
    NewFolder,
    /// Folder menu: create an empty file in the current folder.
    NewFile,
    /// Folder menu: create an empty disk image in the current folder.
    NewDiskImage,
    /// Folder menu: open a terminal in the current folder.
    OpenTerminal,
    /// Folder menu: re-read the current folder.
    Refresh,
    /// Trash: move the items back to where they were deleted from.
    Restore,
    /// Trash folder menu: delete everything in the trash for good.
    EmptyTrash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenuModel {
    pub actions: Vec<ContextMenuAction>,
}

impl ContextMenuModel {
    /// The menu of an item. `has_file_ops` is true where the item can be the
    /// subject of file operations at all (local files and archive members): the
    /// operation policy greys out what the location does not allow. Elsewhere
    /// (servers, cloud storage) the menu has what works there: Cut, Copy and
    /// Paste, Rename and Delete (greyed by the policy too), and what `info`,
    /// the panel's location, says it can do: the trash and changing attributes.
    pub fn for_entry(
        capabilities: &Capabilities,
        is_directory: bool,
        has_file_ops: bool,
        info: Option<&FsInfo>,
    ) -> Self {
        let is_local = has_file_ops;
        let location_allows = |cap| info.is_some_and(|info| info.allows(cap));
        let trash = if is_local {
            capabilities.trash
        } else {
            location_allows(VfsCaps::TRASH)
        };
        let change_attributes = if is_local {
            capabilities.unix_perms || capabilities.windows_attrs
        } else {
            location_allows(VfsCaps::CHANGE_ATTRIBUTES)
        };
        let mut actions = Vec::new();
        if is_local {
            actions.push(ContextMenuAction::Open);
        }
        if is_local && !is_directory {
            actions.push(ContextMenuAction::OpenWith);
        }
        if is_local && !is_directory {
            actions.push(ContextMenuAction::BrowseInside);
        }
        // Paste is always listed; the UI greys it out while the clipboard has
        // no files.
        actions.extend([
            ContextMenuAction::Cut,
            ContextMenuAction::Copy,
            ContextMenuAction::Paste,
            ContextMenuAction::CopyPath,
            ContextMenuAction::CopyName,
            ContextMenuAction::Rename,
        ]);
        if trash {
            actions.push(ContextMenuAction::Trash);
        }
        actions.push(ContextMenuAction::Delete);
        actions.push(ContextMenuAction::Properties);
        if is_directory && is_local {
            actions.push(ContextMenuAction::CalculateSize);
        }
        if change_attributes {
            actions.push(ContextMenuAction::ChangeAttributes);
        }
        actions.push(ContextMenuAction::Pack);
        if is_local {
            actions.push(ContextMenuAction::CreateLink);
        }
        Self { actions }
    }

    /// The menu of an item in the trash: it can only be taken out again (restored,
    /// copied out) or deleted for good, never changed.
    pub fn for_trash_entry(is_directory: bool) -> Self {
        let mut actions = vec![
            ContextMenuAction::Restore,
            ContextMenuAction::Copy,
            ContextMenuAction::CopyPath,
            ContextMenuAction::CopyName,
            ContextMenuAction::Delete,
        ];
        actions.push(ContextMenuAction::Properties);
        if is_directory {
            actions.push(ContextMenuAction::CalculateSize);
        }
        Self { actions }
    }

    /// The menu of the empty space of the trash.
    pub fn for_trash_folder() -> Self {
        Self {
            actions: vec![ContextMenuAction::EmptyTrash, ContextMenuAction::Refresh],
        }
    }

    /// The menu of the empty space of a panel: it acts on the current folder.
    pub fn for_folder(is_local: bool) -> Self {
        let mut actions = vec![
            ContextMenuAction::Paste,
            ContextMenuAction::NewFolder,
            ContextMenuAction::NewFile,
            ContextMenuAction::NewDiskImage,
        ];
        if is_local {
            actions.push(ContextMenuAction::OpenTerminal);
        }
        actions.push(ContextMenuAction::Refresh);
        actions.push(ContextMenuAction::Properties);
        Self { actions }
    }

    pub fn contains(&self, action: ContextMenuAction) -> bool {
        self.actions.contains(&action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_actions_follow_item_and_platform_capabilities() {
        let capabilities = Capabilities {
            trash: true,
            unix_perms: true,
            ..Capabilities::default()
        };
        let file = ContextMenuModel::for_entry(&capabilities, false, true, None);
        assert!(file.contains(ContextMenuAction::OpenWith));
        assert!(file.contains(ContextMenuAction::BrowseInside));
        assert!(file.contains(ContextMenuAction::Paste));
        assert!(file.contains(ContextMenuAction::Trash));
        assert!(file.contains(ContextMenuAction::ChangeAttributes));
        assert!(!file.contains(ContextMenuAction::CalculateSize));

        let directory = ContextMenuModel::for_entry(&Capabilities::default(), true, true, None);
        assert!(!directory.contains(ContextMenuAction::OpenWith));
        assert!(!directory.contains(ContextMenuAction::BrowseInside));
        assert!(directory.contains(ContextMenuAction::Rename));
        assert!(!directory.contains(ContextMenuAction::Trash));
        assert!(directory.contains(ContextMenuAction::CalculateSize));
        assert!(directory.contains(ContextMenuAction::Paste));

        let remote = ContextMenuModel::for_entry(&capabilities, false, false, None);
        assert!(!remote.contains(ContextMenuAction::Open));
        assert!(!remote.contains(ContextMenuAction::OpenWith));
        assert!(!remote.contains(ContextMenuAction::BrowseInside));
        assert!(remote.contains(ContextMenuAction::Cut));
        assert!(remote.contains(ContextMenuAction::Copy));
        assert!(remote.contains(ContextMenuAction::Paste));
        // Links need local items; names and paths can be copied from anywhere.
        assert!(file.contains(ContextMenuAction::CreateLink));
        assert!(!remote.contains(ContextMenuAction::CreateLink));
        for menu in [&file, &remote] {
            assert!(menu.contains(ContextMenuAction::CopyPath));
            assert!(menu.contains(ContextMenuAction::CopyName));
        }
    }

    #[test]
    fn server_items_get_what_their_location_can_do() {
        let capabilities = Capabilities {
            trash: true,
            unix_perms: true,
            ..Capabilities::default()
        };
        let menu = |caps| {
            let info = FsInfo::basic(caps);
            ContextMenuModel::for_entry(&capabilities, false, false, Some(&info))
        };
        let plain = menu(VfsCaps::READ | VfsCaps::PERMISSIONS);
        assert!(plain.contains(ContextMenuAction::Rename));
        assert!(plain.contains(ContextMenuAction::Delete));
        assert!(!plain.contains(ContextMenuAction::Trash));
        assert!(!plain.contains(ContextMenuAction::ChangeAttributes));

        let sftp = menu(VfsCaps::READ | VfsCaps::CHANGE_ATTRIBUTES);
        let changes: Vec<_> = sftp
            .actions
            .iter()
            .skip_while(|action| **action != ContextMenuAction::Rename)
            .copied()
            .collect();
        assert_eq!(
            changes,
            [
                ContextMenuAction::Rename,
                ContextMenuAction::Delete,
                ContextMenuAction::Properties,
                ContextMenuAction::ChangeAttributes,
                ContextMenuAction::Pack,
            ]
        );
        assert!(menu(VfsCaps::TRASH).contains(ContextMenuAction::Trash));
    }

    #[test]
    fn folder_menu_always_lists_paste() {
        let with = ContextMenuModel::for_folder(true);
        assert_eq!(
            with.actions,
            [
                ContextMenuAction::Paste,
                ContextMenuAction::NewFolder,
                ContextMenuAction::NewFile,
                ContextMenuAction::NewDiskImage,
                ContextMenuAction::OpenTerminal,
                ContextMenuAction::Refresh,
                ContextMenuAction::Properties,
            ]
        );
        let without = ContextMenuModel::for_folder(false);
        assert!(without.contains(ContextMenuAction::Paste));
        assert!(!without.contains(ContextMenuAction::OpenTerminal));
        assert!(without.contains(ContextMenuAction::Refresh));
    }

    #[test]
    fn trash_menus_only_take_things_out() {
        let item = ContextMenuModel::for_trash_entry(false);
        assert!(item.contains(ContextMenuAction::Restore));
        assert!(item.contains(ContextMenuAction::Delete));
        for action in [
            ContextMenuAction::Cut,
            ContextMenuAction::Paste,
            ContextMenuAction::Rename,
            ContextMenuAction::Trash,
        ] {
            assert!(!item.contains(action), "{action:?}");
        }
        let folder = ContextMenuModel::for_trash_folder();
        assert!(folder.contains(ContextMenuAction::EmptyTrash));
        assert!(!folder.contains(ContextMenuAction::NewFolder));
    }

    #[test]
    fn item_menu_keeps_the_common_actions_in_order() {
        let capabilities = Capabilities {
            trash: true,
            ..Capabilities::default()
        };
        let file = ContextMenuModel::for_entry(&capabilities, false, true, None);
        let position = |action| file.actions.iter().position(|a| *a == action).unwrap();
        assert!(position(ContextMenuAction::Open) < position(ContextMenuAction::Cut));
        assert!(position(ContextMenuAction::Copy) < position(ContextMenuAction::Paste));
        assert!(position(ContextMenuAction::Rename) < position(ContextMenuAction::Trash));
        assert!(position(ContextMenuAction::Delete) < position(ContextMenuAction::Properties));
    }
}
