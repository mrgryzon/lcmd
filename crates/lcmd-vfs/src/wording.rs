//! The words of Windows for what the messages call by their names on Linux:
//! the Recycle Bin for the trash, and examples with Windows paths. On Windows
//! every lookup of such a message looks up the Windows one instead, so call
//! sites, statics and tables are written once.
//!
//! A catalog that has not got the Windows message yet shows its translation of
//! the other one, not English.

use crate::{n_, nn_};

/// A message and what Windows says instead.
const MESSAGES: &[(&str, &str)] = &[
    (n_!("Can trash"), n_!("Can move to the Recycle Bin")),
    (
        n_!("Comments cannot be kept in the Trash"),
        n_!("Comments cannot be kept in the Recycle Bin"),
    ),
    (
        n_!(
            "Copying a file or folder copies its comment too, moving or renaming it moves the comment, and deleting it (also to the trash) removes the comment. A comment of a replaced file is replaced; a skipped file keeps both. Not done into or out of archives. A comment that cannot be written is reported, the operation itself still succeeds."
        ),
        n_!(
            "Copying a file or folder copies its comment too, moving or renaming it moves the comment, and deleting it (also to the Recycle Bin) removes the comment. A comment of a replaced file is replaced; a skipped file keeps both. Not done into or out of archives. A comment that cannot be written is reported, the operation itself still succeeds."
        ),
    ),
    (
        n_!("Always move to the trash and don't ask again"),
        n_!("Always move to the Recycle Bin and don't ask again"),
    ),
    (n_!("Emptied the trash"), n_!("Emptied the Recycle Bin")),
    (n_!("Empty the trash?"), n_!("Empty the Recycle Bin?")),
    (n_!("Empty trash"), n_!("Empty Recycle Bin")),
    (n_!("Emptying the trash"), n_!("Emptying the Recycle Bin")),
    (
        n_!("From the trash to {destination}"),
        n_!("From the Recycle Bin to {destination}"),
    ),
    (
        n_!("From the trash: {name}"),
        n_!("From the Recycle Bin: {name}"),
    ),
    (
        n_!("From {source} to the trash"),
        n_!("From {source} to the Recycle Bin"),
    ),
    (
        n_!("Items in the trash can only be restored, copied out or deleted"),
        n_!("Items in the Recycle Bin can only be restored, copied out or deleted"),
    ),
    (
        n_!("Items inside a folder in the trash can only be copied out"),
        n_!("Items inside a folder in the Recycle Bin can only be copied out"),
    ),
    (
        n_!(
            "Items opened with administrator rights cannot be moved to the trash; delete them permanently instead"
        ),
        n_!(
            "Items opened with administrator rights cannot be moved to the Recycle Bin; delete them permanently instead"
        ),
    ),
    (
        n_!("MIME type reported by the file system"),
        n_!("Type of the file as Windows knows it"),
    ),
    (
        n_!("Move deletions to Trash"),
        n_!("Move deletions to the Recycle Bin"),
    ),
    (
        n_!("Move files to the trash, asking as Delete does"),
        n_!("Move files to the Recycle Bin, asking as Delete does"),
    ),
    (n_!("Move to trash"), n_!("Move to Recycle Bin")),
    (
        n_!("Move to trash undone"),
        n_!("Move to Recycle Bin undone"),
    ),
    (n_!("Moved to trash"), n_!("Moved to Recycle Bin")),
    (n_!("Moving to the trash"), n_!("Moving to the Recycle Bin")),
    (
        n_!("Nothing moved to the trash"),
        n_!("Nothing moved to the Recycle Bin"),
    ),
    (
        n_!(
            "Nothing to undo. Only moves, renames, moves to the trash, copies and new files, folders and links can be undone"
        ),
        n_!(
            "Nothing to undo. Only moves, renames, moves to the Recycle Bin, copies and new files, folders and links can be undone"
        ),
    ),
    (
        n_!("The backend can move this entry to the trash"),
        n_!("The backend can move this entry to the Recycle Bin"),
    ),
    (
        n_!("The folder of the skin is moved to the trash."),
        n_!("The folder of the skin is moved to the Recycle Bin."),
    ),
    (
        n_!(
            "The folder “{name}” is there again, and the one in the trash cannot be merged into it. Rename one of them to keep both."
        ),
        n_!(
            "The folder “{name}” is there again, and the one in the Recycle Bin cannot be merged into it. Rename one of them to keep both."
        ),
    ),
    (
        n_!("Restoring or moving out of the trash cannot be undone"),
        n_!("Restoring or moving out of the Recycle Bin cannot be undone"),
    ),
    (
        n_!("Restoring or moving out of the trash cannot be undone. Undo again for “{action}”."),
        n_!(
            "Restoring or moving out of the Recycle Bin cannot be undone. Undo again for “{action}”."
        ),
    ),
    (n_!("The trash is empty"), n_!("The Recycle Bin is empty")),
    (
        n_!("This works only in the trash"),
        n_!("This works only in the Recycle Bin"),
    ),
    (n_!("To the trash"), n_!("To the Recycle Bin")),
    (
        n_!("Items in the trash cannot be opened or read there. Restore the item first."),
        n_!("Items in the Recycle Bin cannot be opened or read there. Restore the item first."),
    ),
    (n_!("Trash"), n_!("Recycle Bin")),
    (n_!("Trash: {name}"), n_!("Recycle Bin: {name}")),
    (
        n_!("Use * and ? in the last part to rename, e.g. /backup/*.bak"),
        n_!("Use * and ? in the last part to rename, e.g. D:\\backup\\*.bak"),
    ),
    (
        n_!(
            "When off, Delete moves items to the trash without asking. Permanent deletion always asks, and so does Delete where there is no trash: on a server, in an archive or in administrator mode."
        ),
        n_!(
            "When off, Delete moves items to the Recycle Bin without asking. Permanent deletion always asks, and so does Delete where there is no Recycle Bin: on a server, in an archive or in administrator mode."
        ),
    ),
    (
        n_!(
            "When off, Delete removes items permanently (after asking) instead of moving them to the trash. Shift+Delete is always permanent."
        ),
        n_!(
            "When off, Delete removes items permanently (after asking) instead of moving them to the Recycle Bin. Shift+Delete is always permanent."
        ),
    ),
    (
        n_!("When the item was moved to the trash"),
        n_!("When the item was moved to the Recycle Bin"),
    ),
    (
        n_!("more than one item in the trash would be restored to {path}"),
        n_!("more than one item in the Recycle Bin would be restored to {path}"),
    ),
    (
        n_!("no trash folder could be found or used"),
        n_!("no Recycle Bin could be found or used"),
    ),
    (
        n_!("the top folder of a file system cannot be moved to the trash"),
        n_!("the top folder of a file system cannot be moved to the Recycle Bin"),
    ),
    (
        n_!("the folder holds the trash"),
        n_!("the folder holds the Recycle Bin"),
    ),
    (
        n_!("there is no trash for this location"),
        n_!("there is no Recycle Bin for this location"),
    ),
    (
        n_!("There is no trash for this location."),
        n_!("There is no Recycle Bin for this location."),
    ),
    (n_!("trash"), n_!("Recycle Bin")),
    (
        n_!("{name} is a link. Restore it or copy it out of the trash to open it."),
        n_!("{name} is a link. Restore it or copy it out of the Recycle Bin to open it."),
    ),
    (
        n_!("{subject} have no trash"),
        n_!("{subject} have no Recycle Bin"),
    ),
    (
        n_!("“{name}” is no longer in the trash"),
        n_!("“{name}” is no longer in the Recycle Bin"),
    ),
];

/// A message with plural forms: singular and plural, and Windows' two.
type Forms = (&'static str, &'static str);

const PLURAL_MESSAGES: &[(Forms, Forms)] = &[
    (
        nn_!(
            "{count} item cannot be moved to the trash. {reason} If it is deleted permanently, it cannot be restored.",
            "{count} items cannot be moved to the trash. {reason} If they are deleted permanently, they cannot be restored."
        ),
        nn_!(
            "{count} item cannot be moved to the Recycle Bin. {reason} If it is deleted permanently, it cannot be restored.",
            "{count} items cannot be moved to the Recycle Bin. {reason} If they are deleted permanently, they cannot be restored."
        ),
    ),
    (
        nn_!(
            "“Delete all” moves 1 item to the trash.",
            "“Delete all” moves {n} items to the trash."
        ),
        nn_!(
            "“Delete all” moves 1 item to the Recycle Bin.",
            "“Delete all” moves {n} items to the Recycle Bin."
        ),
    ),
    (
        nn_!(
            "From the trash to {destination} and 1 more",
            "From the trash to {destination} and {n} more"
        ),
        nn_!(
            "From the Recycle Bin to {destination} and 1 more",
            "From the Recycle Bin to {destination} and {n} more"
        ),
    ),
    (
        nn_!(
            "From the trash: {name} and 1 more",
            "From the trash: {name} and {n} more"
        ),
        nn_!(
            "From the Recycle Bin: {name} and 1 more",
            "From the Recycle Bin: {name} and {n} more"
        ),
    ),
    (
        nn_!(
            "From {source} and 1 more to the trash",
            "From {source} and {n} more to the trash"
        ),
        nn_!(
            "From {source} and 1 more to the Recycle Bin",
            "From {source} and {n} more to the Recycle Bin"
        ),
    ),
    (
        nn_!("Move 1 item to the trash?", "Move {n} items to the trash?"),
        nn_!(
            "Move 1 item to the Recycle Bin?",
            "Move {n} items to the Recycle Bin?"
        ),
    ),
    (
        nn_!(
            "Undo moving 1 item to the trash",
            "Undo moving {n} items to the trash"
        ),
        nn_!(
            "Undo moving 1 item to the Recycle Bin",
            "Undo moving {n} items to the Recycle Bin"
        ),
    ),
];

/// What Windows says instead of `msgid`, if it says something else.
#[must_use]
pub fn windows_message(msgid: &str) -> Option<&'static str> {
    MESSAGES
        .iter()
        .find(|(message, _)| *message == msgid)
        .map(|(_, windows)| *windows)
}

/// [`windows_message`] for a message with plural forms, by its singular.
#[must_use]
pub fn windows_forms(one: &str) -> Option<Forms> {
    PLURAL_MESSAGES
        .iter()
        .find(|((message, _), _)| *message == one)
        .map(|(_, windows)| *windows)
}

/// The translation of the Windows message `windows`, got with `translate`; of
/// `msgid` when there is one of that message only.
pub(crate) fn translated(msgid: &str, windows: &str, translate: impl Fn(&str) -> String) -> String {
    let text = translate(windows);
    if text != windows {
        return text;
    }
    let other = translate(msgid);
    if other == msgid { text } else { other }
}

#[cfg(test)]
mod tests;
