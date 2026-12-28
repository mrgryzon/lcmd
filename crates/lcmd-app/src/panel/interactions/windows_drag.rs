//! Files dragged to Windows Explorer, the desktop and the folder tree. GTK
//! offers a drag as `text/uri-list` only, which Explorer does not read, and it
//! cannot offer `CF_HDROP`. A content type `application/x.windows.NAME` is
//! handed over as the format `NAME`, so lcmd offers Explorer's own "Shell
//! `IDList` Array", built when a program asks for it. The bytes are handled in
//! [`lcmd_core::windows_drag`].
//!
//! Explorer copies or moves the files itself, by its own rules and the keys;
//! lcmd never deletes a file after a drag.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use lcmd_core::windows_clipboard::explorer_path;
use lcmd_core::windows_drag::{item_id_list, same_file_name, shell_id_list};
use winsafe::co;
use winsafe::prelude::*;

/// The content type GDK registers as Explorer's format.
pub(super) const SHELL_ID_LIST: &str = "application/x.windows.Shell IDList Array";

/// Called with the file that cannot be handed over.
type Refused = Box<dyn Fn(&str)>;

/// The content of a drag of `paths` for Explorer. `refused` is called once if
/// a file cannot be handed over; then Explorer gets none of them.
pub(super) fn provider(
    paths: Vec<PathBuf>,
    refused: impl Fn(&str) + 'static,
) -> gtk::gdk::ContentProvider {
    let provider: ShellProvider = glib::Object::new();
    let imp = provider.imp();
    imp.paths.replace(Rc::new(paths));
    imp.refused.replace(Some(Box::new(refused)));
    provider.upcast()
}

/// The "Shell `IDList` Array" of `paths`, or the path that has none. Asks the
/// shell and so touches the files: not for the main thread.
pub(super) fn id_list_array(paths: &[PathBuf]) -> Result<Vec<u8>, String> {
    let name = || {
        paths
            .first()
            .map_or_else(String::new, |path| path.display().to_string())
    };
    // The shell needs COM; this thread belongs to a pool.
    let _com = winsafe::CoInitializeEx(co::COINIT::APARTMENTTHREADED).map_err(|_| name())?;
    let mut folder = None;
    let lists = paths
        .iter()
        .map(|path| absolute_list(path, &mut folder).ok_or_else(|| path.display().to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    shell_id_list(&lists).ok_or_else(name)
}

/// A folder and its shell item.
type Folder = Option<(String, winsafe::IShellItem)>;

/// The item ID list of the file at `path`. A shell item writes it to a stream,
/// which is how the bytes are had without `unsafe`. `folder` keeps the item of
/// the folder last used: the files of a drag are mostly in one, and asking for
/// them by name in it is some twenty times faster than by their paths, which
/// matters as the button must not be released before Explorer has the list.
fn absolute_list(path: &std::path::Path, folder: &mut Folder) -> Option<Vec<u8>> {
    let wide: Vec<u16> = path.to_str()?.encode_utf16().collect();
    let path = String::from_utf16(&explorer_path(&wide)).ok()?;
    let file = std::path::Path::new(&path);
    let (parent, name) = (file.parent()?.to_str()?, file.file_name()?.to_str()?);
    if folder.as_ref().is_none_or(|(known, _)| known != parent) {
        let item = winsafe::SHCreateItemFromParsingName::<winsafe::IShellItem>(
            parent,
            None::<&winsafe::IBindCtx>,
        )
        .ok()?;
        *folder = Some((parent.to_owned(), item));
    }
    let item = winsafe::SHCreateItemFromRelativeName::<winsafe::IShellItem>(
        &folder.as_ref()?.1,
        name,
        None::<&winsafe::IBindCtx>,
    )
    .ok()?;
    let found = item
        .GetDisplayName(co::SIGDN::DESKTOPABSOLUTEPARSING)
        .ok()?;
    if !same_file_name(&path, &found) {
        return None;
    }
    let stream = winsafe::SHCreateMemStream(&[]).ok()?;
    item.QueryInterface::<winsafe::IPersistStream>()
        .ok()?
        .Save(&stream, false)
        .ok()?;
    stream.Seek(0, co::STREAM_SEEK::SET).ok()?;
    let mut bytes = Vec::new();
    let mut buffer = [0; 1024];
    loop {
        let read = usize::try_from(stream.Read(&mut buffer).ok()?).ok()?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(buffer.get(..read)?);
    }
    item_id_list(&bytes).map(<[u8]>::to_vec)
}

mod imp {
    use super::{Cell, Future, PathBuf, Pin, Rc, RefCell, Refused, SHELL_ID_LIST, id_list_array};
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    #[derive(Default)]
    pub struct ShellProvider {
        pub(super) paths: RefCell<Rc<Vec<PathBuf>>>,
        /// Kept: Explorer asks several times during one drag.
        bytes: Rc<RefCell<Option<glib::Bytes>>>,
        pub(super) refused: RefCell<Option<Refused>>,
        told: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ShellProvider {
        const NAME: &'static str = "LcmdShellDragProvider";
        type Type = super::ShellProvider;
        type ParentType = gtk::gdk::ContentProvider;
    }

    impl ObjectImpl for ShellProvider {}

    impl ContentProviderImpl for ShellProvider {
        fn formats(&self) -> gtk::gdk::ContentFormats {
            gtk::gdk::ContentFormats::new(&[SHELL_ID_LIST])
        }

        fn write_mime_type_future(
            &self,
            mime_type: &str,
            stream: &gio::OutputStream,
            priority: glib::Priority,
        ) -> Pin<Box<dyn Future<Output = Result<(), glib::Error>> + 'static>> {
            let provider = self.obj().clone();
            let stream = stream.clone();
            let wanted = mime_type == SHELL_ID_LIST;
            let paths = self.paths.borrow().clone();
            let cache = self.bytes.clone();
            Box::pin(async move {
                let failed = |message: &str| glib::Error::new(gio::IOErrorEnum::Failed, message);
                if !wanted {
                    return Err(failed("unknown content type"));
                }
                let cached = cache.borrow().clone();
                let bytes = if let Some(bytes) = cached {
                    bytes
                } else {
                    let paths = paths.to_vec();
                    let built = gio::spawn_blocking(move || id_list_array(&paths))
                        .await
                        .map_err(|_| failed("the shell could not be asked"))?;
                    match built {
                        Ok(built) => {
                            let bytes = glib::Bytes::from_owned(built);
                            cache.replace(Some(bytes.clone()));
                            bytes
                        }
                        Err(path) => {
                            let imp = provider.imp();
                            if !imp.told.replace(true)
                                && let Some(refused) = imp.refused.borrow().as_ref()
                            {
                                refused(&path);
                            }
                            return Err(failed("a file has no item ID list"));
                        }
                    }
                };
                stream
                    .write_all_future(bytes, priority)
                    .await
                    .map_err(|(_, error)| error)
                    .and_then(|(_, _, error)| error.map_or(Ok(()), Err))
            })
        }
    }
}

glib::wrapper! {
    pub struct ShellProvider(ObjectSubclass<imp::ShellProvider>)
        @extends gtk::gdk::ContentProvider;
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// The lists a `CIDA` names: the parent folder's, then the items'.
    fn lists(bytes: &[u8]) -> Vec<&[u8]> {
        let number = |at: usize| {
            usize::try_from(u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())).unwrap()
        };
        let count = number(0);
        (0..=count)
            .map(|index| {
                let start = number(4 + 4 * index);
                let end = if index == count {
                    bytes.len()
                } else {
                    number(8 + 4 * index)
                };
                &bytes[start..end]
            })
            .collect()
    }

    fn holds_name(list: &[u8], name: &str) -> bool {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        list.windows(name.len()).any(|window| window == name)
    }

    fn item_sizes(mut list: &[u8]) -> Vec<u16> {
        let mut sizes = Vec::new();
        while let [low, high, ..] = *list {
            let size = u16::from_le_bytes([low, high]);
            sizes.push(size);
            if size == 0 {
                break;
            }
            list = &list[usize::from(size)..];
        }
        sizes
    }

    /// The item ID list a shortcut to `path` stores ([MS-SHLLINK] 2.2), read
    /// back to check the undocumented layout of a shell item's stream.
    fn shortcut_list(path: &Path) -> Vec<u8> {
        let _com = winsafe::CoInitializeEx(co::COINIT::APARTMENTTHREADED).unwrap();
        let link = winsafe::CoCreateInstance::<winsafe::IShellLink>(
            &co::CLSID::ShellLink,
            None::<&winsafe::IUnknown>,
            co::CLSCTX::INPROC_SERVER,
        )
        .unwrap();
        link.SetPath(path.to_str().unwrap()).unwrap();
        let stream = winsafe::SHCreateMemStream(&[]).unwrap();
        link.QueryInterface::<winsafe::IPersistStream>()
            .unwrap()
            .Save(&stream, false)
            .unwrap();
        stream.Seek(0, co::STREAM_SEEK::SET).unwrap();
        let mut bytes = vec![0; 64 * 1024];
        let read = stream.Read(&mut bytes).unwrap() as usize;
        bytes.truncate(read);
        let size = usize::from(u16::from_le_bytes([bytes[76], bytes[77]]));
        bytes[78..78 + size].to_vec()
    }

    fn folder(id: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn the_shell_names_files_folders_and_long_paths() {
        let root = folder("shelllist");
        let names = ["Zoë Müller 😀.txt", "plain file.txt"];
        let mut paths: Vec<PathBuf> = names.iter().map(|name| root.join(name)).collect();
        for path in &paths {
            std::fs::write(path, "x").unwrap();
        }
        let sub = root.join("a folder");
        std::fs::create_dir(&sub).unwrap();
        paths.push(sub);

        let bytes = id_list_array(&paths).unwrap();
        let found = lists(&bytes);
        assert_eq!(found.len(), 4);
        for (list, name) in found[1..].iter().zip([names[0], names[1], "a folder"]) {
            assert!(holds_name(list, name), "{name}");
        }
        // Parent and item together are the absolute list.
        let one = id_list_array(&paths[1..2]).unwrap();
        let found = lists(&one);
        let whole = [&found[0][..found[0].len() - 2], found[1]].concat();
        // The items hold times of access, which change between two calls:
        // compare their sizes and the name.
        let shortcut = shortcut_list(&paths[1]);
        assert_eq!(item_sizes(&whole), item_sizes(&shortcut));
        assert!(holds_name(&shortcut, names[1]));

        // Past the 260 characters of the old limit.
        let mut deep = root.clone();
        for _ in 0..6 {
            deep.push("l".repeat(50));
        }
        std::fs::create_dir_all(&deep).unwrap();
        let file = deep.join("deep.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(file.as_os_str().len() > 260);
        let bytes = id_list_array(std::slice::from_ref(&file)).unwrap();
        assert!(holds_name(lists(&bytes)[1], "deep.txt"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_name_the_shell_cannot_take_refuses_the_whole_list() {
        let root = folder("shellrefuse");
        let good = root.join("dot");
        std::fs::write(&good, "the other file").unwrap();
        // Only the `\\?\` form creates a name with a trailing dot; the shell
        // would take it for `dot`.
        let odd = root.join("dot.");
        let verbatim = PathBuf::from(format!(r"\\?\{}", odd.display()));
        std::fs::write(&verbatim, "x").unwrap();
        for refused in [odd, root.join("missing")] {
            assert_eq!(
                id_list_array(&[good.clone(), refused.clone()]),
                Err(refused.display().to_string())
            );
        }
        std::fs::remove_file(&verbatim).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }
}
