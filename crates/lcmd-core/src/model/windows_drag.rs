//! The bytes of a drag to Windows Explorer: its "Shell `IDList` Array" format
//! (the `CIDA` structure), built from the item ID lists the shell gives.
//! Pure, so that it is tested on every platform; the shell calls are in the
//! application.

/// The size in bytes of the count in front of an item ID list.
const LENGTH: usize = 2;

/// The item ID list in `stream`, what a shell item writes to a stream: its
/// size (16 bits, little endian), the list, and bytes of no interest. This
/// layout is not documented, so the list is taken only if its items fill
/// exactly the size named: each starts with its own size, and an item of size
/// zero ends the list. `None` for anything else, also an empty list (that is
/// the desktop, not a file).
#[must_use]
pub fn item_id_list(stream: &[u8]) -> Option<&[u8]> {
    let size = usize::from(u16::from_le_bytes(stream.get(..LENGTH)?.try_into().ok()?));
    let list = stream.get(LENGTH..LENGTH + size)?;
    split(list).map(|_| list)
}

/// The items of a well-formed, non-empty list, without the terminator.
fn split(list: &[u8]) -> Option<Vec<&[u8]>> {
    let mut items = Vec::new();
    let mut rest = list;
    loop {
        let size = usize::from(u16::from_le_bytes(rest.get(..LENGTH)?.try_into().ok()?));
        if size == 0 {
            return (rest.len() == LENGTH && !items.is_empty()).then_some(items);
        }
        if size <= LENGTH || size > rest.len() {
            return None;
        }
        let (item, after) = rest.split_at(size);
        items.push(item);
        rest = after;
    }
}

fn terminated(items: &[&[u8]]) -> Vec<u8> {
    let mut list = items.concat();
    list.extend_from_slice(&[0; LENGTH]);
    list
}

/// The "Shell `IDList` Array" of the items `lists` (absolute item ID lists, see
/// [`item_id_list`]): how many there are, the offset of a parent folder and of
/// each item, then those lists. Items of one folder are named relative to it,
/// as Explorer does; otherwise the parent is the desktop. `None` when there is
/// nothing, a list is malformed or the result would be too big for its offsets.
#[must_use]
pub fn shell_id_list(lists: &[Vec<u8>]) -> Option<Vec<u8>> {
    let items = lists
        .iter()
        .map(|list| split(list))
        .collect::<Option<Vec<_>>>()?;
    let first = items.first()?;
    let folder = &first[..first.len() - 1];
    let one_folder = items.iter().all(|item| &item[..item.len() - 1] == folder);
    let mut parts = vec![terminated(if one_folder { folder } else { &[] })];
    for item in &items {
        let start = if one_folder { folder.len() } else { 0 };
        parts.push(terminated(&item[start..]));
    }
    let count = u32::try_from(items.len()).ok()?;
    let mut offset = 4 * (parts.len() + 1);
    let mut result = count.to_le_bytes().to_vec();
    for part in &parts {
        result.extend_from_slice(&u32::try_from(offset).ok()?.to_le_bytes());
        offset += part.len();
    }
    for part in parts {
        result.extend_from_slice(&part);
    }
    Some(result)
}

/// Whether the shell, asked for `requested`, found the file of that name. It
/// reads some names as others (it drops trailing dots and spaces), and then
/// Explorer would copy or move another file than the one dragged. `found` is
/// the path of the shell's item; its folders may be written differently.
#[must_use]
pub fn same_file_name(requested: &str, found: &str) -> bool {
    let name = |path: &'_ str| path.rsplit('\\').next().map(str::to_owned);
    match (name(requested), name(found)) {
        (Some(requested), Some(found)) => !requested.is_empty() && requested == found,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list of items with these contents.
    fn list(items: &[&str]) -> Vec<u8> {
        let mut list = Vec::new();
        for item in items {
            let size = u16::try_from(item.len() + LENGTH).expect("short item");
            list.extend_from_slice(&size.to_le_bytes());
            list.extend_from_slice(item.as_bytes());
        }
        list.extend_from_slice(&[0, 0]);
        list
    }

    fn stream(list: &[u8]) -> Vec<u8> {
        let size = u16::try_from(list.len()).expect("short list");
        let mut stream = size.to_le_bytes().to_vec();
        stream.extend_from_slice(list);
        stream.extend_from_slice(&[0; 4]);
        stream
    }

    /// The parent and the items a `CIDA` names.
    fn read(bytes: &[u8]) -> Vec<Vec<u8>> {
        let number = |at: usize| {
            usize::try_from(u32::from_le_bytes(
                bytes[at..at + 4].try_into().expect("four bytes"),
            ))
            .expect("fits")
        };
        let count = number(0);
        let offsets: Vec<_> = (0..=count).map(|index| number(4 + 4 * index)).collect();
        assert_eq!(offsets[0], 4 * (count + 2));
        offsets
            .iter()
            .enumerate()
            .map(|(index, &start)| {
                let end = offsets.get(index + 1).copied().unwrap_or(bytes.len());
                bytes[start..end].to_vec()
            })
            .collect()
    }

    #[test]
    fn a_list_is_read_from_the_stream_of_a_shell_item() {
        let list = list(&["drive", "file"]);
        assert_eq!(item_id_list(&stream(&list)), Some(list.as_slice()));
    }

    #[test]
    fn a_stream_of_another_layout_is_refused() {
        assert_eq!(item_id_list(&[]), None);
        assert_eq!(item_id_list(&[9]), None);
        // The desktop.
        assert_eq!(item_id_list(&stream(&[0, 0])), None);
        // Longer than the stream.
        assert_eq!(item_id_list(&[200, 0, 1, 2]), None);
        let good = list(&["drive", "file"]);
        // A size that does not end at the terminator.
        for wrong in [good.len() - 1, good.len() + 1] {
            let mut stream = stream(&good);
            stream[0] = u8::try_from(wrong).expect("short");
            assert_eq!(item_id_list(&stream), None);
        }
        // Items too small to be one, or longer than the rest.
        for size in [1, 2, 200] {
            let mut list = good.clone();
            list[0] = size;
            assert_eq!(item_id_list(&stream(&list)), None);
        }
    }

    #[test]
    fn items_of_one_folder_are_relative_to_it() {
        let lists = [list(&["C", "dir", "one"]), list(&["C", "dir", "two"])];
        let bytes = shell_id_list(&lists).expect("bytes");
        assert_eq!(
            read(&bytes),
            [list(&["C", "dir"]), list(&["one"]), list(&["two"])]
        );
    }

    #[test]
    fn items_of_several_folders_are_relative_to_the_desktop() {
        let lists = [list(&["C", "dir", "one"]), list(&["C", "two"])];
        let bytes = shell_id_list(&lists).expect("bytes");
        assert_eq!(
            read(&bytes),
            [vec![0, 0], lists[0].clone(), lists[1].clone()]
        );
    }

    #[test]
    fn nothing_and_malformed_lists_give_no_bytes() {
        assert_eq!(shell_id_list(&[]), None);
        assert_eq!(shell_id_list(&[list(&["a"]), vec![0, 0]]), None);
        assert_eq!(shell_id_list(&[list(&["a"]), vec![7]]), None);
    }

    #[test]
    fn a_name_the_shell_reads_as_another_is_noticed() {
        assert!(same_file_name(r"C:\a\file.txt", r"C:\a\file.txt"));
        assert!(same_file_name(
            r"c:\DIR~1\file.txt",
            r"C:\directory\file.txt"
        ));
        assert!(same_file_name(r"\\server\share\x", r"\\server\share\x"));
        assert!(!same_file_name(r"C:\a\dot.", r"C:\a\dot"));
        assert!(!same_file_name(r"C:\a\space ", r"C:\a\space"));
        assert!(!same_file_name(r"C:\a\A", r"C:\a\a"));
        assert!(!same_file_name("C:\\", "C:\\"));
    }
}
