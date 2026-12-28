//! What all kinds of Total Commander plugins have in common: loading the library, its
//! functions for narrow and wide characters, and the parameters with the settings file.

use std::ffi::c_int;
use std::path::Path;
use std::ptr;

use libloading::Library;

use super::abi::{self, Ansi, DefaultParams, Wide};
use super::system::{to_ansi, to_ansi_exactly};
use crate::text::Text;

/// Loads the plugin at the absolute path `path`, which runs its code.
pub fn load(path: &Path) -> Result<&'static Library, String> {
    // SAFETY: the user turned this plugin on, that is what loading asks for. What its
    // start does cannot be checked.
    let library = unsafe { open_library(path) }.map_err(|error| why(&error))?;
    // Never unloaded: a plugin may have threads or handlers that still run.
    Ok(Box::leak(Box::new(library)))
}

/// A function that newer plugins have for wide characters. The wide one is used when
/// there is one, for each function on its own.
pub enum Either<A, W> {
    Ansi(A),
    Wide(W),
}

/// Text for a plugin, ending with a NUL, in memory of its own: the interface has
/// pointers a plugin could write to.
pub enum Characters {
    Ansi(Vec<u8>),
    Wide(Vec<u16>),
}

impl Characters {
    pub fn ansi(text: &str) -> Option<Self> {
        let mut bytes = to_ansi(text)?;
        bytes.push(0);
        Some(Self::Ansi(bytes))
    }

    pub fn wide(text: &str) -> Self {
        Self::Wide(text.encode_utf16().chain([0]).collect())
    }

    /// `None`: the text has characters the plugin cannot be told.
    pub fn like<A, W>(function: &Either<A, W>, text: &str) -> Option<Self> {
        match function {
            Either::Ansi(_) => Self::ansi(text),
            Either::Wide(_) => Some(Self::wide(text)),
        }
    }

    /// With the final NUL.
    pub fn len(&self) -> usize {
        match self {
            Self::Ansi(bytes) => bytes.len(),
            Self::Wide(units) => units.len(),
        }
    }

    /// The same with zeros up to `room` characters: some plugins write to the names they
    /// get. `None` when the text is longer.
    pub fn padded(mut self, room: usize) -> Option<Self> {
        let length = self.len();
        match &mut self {
            Self::Ansi(bytes) => bytes.resize(room, 0),
            Self::Wide(units) => units.resize(room, 0),
        }
        (length <= room).then_some(self)
    }

    /// `None`: the text has characters the plugin cannot be told, not even with the short
    /// form of a path.
    pub fn exactly<A, W>(function: &Either<A, W>, text: &str) -> Option<Self> {
        match function {
            Either::Ansi(_) => {
                let mut bytes = to_ansi_exactly(text)?;
                bytes.push(0);
                Some(Self::Ansi(bytes))
            }
            Either::Wide(_) => Some(Self::wide(text)),
        }
    }

    /// Names, each with a final NUL, and one more at the end. The place of the first one
    /// that the plugin cannot be told is the error.
    pub fn list<A, W>(function: &Either<A, W>, names: &[Text]) -> Result<Self, usize> {
        fn join<C: Default + PartialEq>(
            names: &[Text],
            encode: impl Fn(&Text) -> Option<Vec<C>>,
        ) -> Result<Vec<C>, usize> {
            let mut all = Vec::new();
            for (place, name) in names.iter().enumerate() {
                let name = encode(name).filter(|name| {
                    // Either would end the list.
                    !name.is_empty() && !name.contains(&C::default())
                });
                all.extend(name.ok_or(place)?);
                all.push(C::default());
            }
            all.push(C::default());
            Ok(all)
        }
        match function {
            Either::Ansi(_) => join(names, |name| match name {
                Text::Unicode(name) => to_ansi_exactly(name),
                Text::Bytes(bytes) => Some(bytes.clone()),
            })
            .map(Self::Ansi),
            Either::Wide(_) => join(names, |name| match name {
                Text::Unicode(name) => Some(name.encode_utf16().collect()),
                Text::Bytes(_) => None,
            })
            .map(Self::Wide),
        }
    }

    pub fn as_ansi(&mut self) -> *mut Ansi {
        match self {
            Self::Ansi(bytes) => bytes.as_mut_ptr().cast(),
            Self::Wide(_) => ptr::null_mut(),
        }
    }

    pub fn as_wide(&mut self) -> *mut Wide {
        match self {
            Self::Wide(units) => units.as_mut_ptr(),
            Self::Ansi(_) => ptr::null_mut(),
        }
    }
}

/// The function `name` of the plugin, which has `count` parameters.
///
/// # Safety
///
/// `F` must be the type of that function: `unsafe extern "system" fn(…)`.
pub unsafe fn function<F: Copy>(library: &Library, name: &str, count: usize) -> Option<F> {
    let find = |name: &str| {
        // SAFETY: a function pointer in an `Option` may be null; its type is up to the
        // caller.
        unsafe { library.get::<Option<F>>(name) }
            .ok()
            .and_then(|symbol| *symbol)
    };
    find(name).or_else(|| {
        cfg!(all(windows, target_arch = "x86"))
            .then(|| find(&decorated(name, count)))
            .flatten()
    })
}

/// The name a compiler for 32-bit Windows gives a `stdcall` function whose author did
/// not choose one: with the bytes of the parameters, four for each.
fn decorated(name: &str, count: usize) -> String {
    format!("_{name}@{}", 4 * count)
}

/// Why a library cannot be loaded, in words where the system has only a number.
fn why(error: &libloading::Error) -> String {
    let mut text = error.to_string();
    let mut cause = std::error::Error::source(error);
    while let Some(error) = cause {
        text = format!("{text}: {error}");
        cause = error.source();
    }
    // The file itself was read a moment ago.
    if text.contains("(os error 126)") {
        let bits = usize::BITS;
        text = format!(
            "A library (DLL) it needs is missing. Many plugins need the Microsoft Visual \
             C++ Redistributable ({bits}-bit) with VCRUNTIME140.dll, which Microsoft offers \
             for download; others need a file that belongs next to the plugin. ({text})"
        );
    }
    text
}

/// The parameters with the version of the interface, 2 and `low` hundredths, and the path
/// of the settings file; `None` when that does not fit, the plugin then uses its own idea
/// of a place.
pub fn default_params(ini: &str, low: u32) -> Option<DefaultParams> {
    let ini = to_ansi(ini).filter(|ini| ini.len() < abi::MAX_PATH)?;
    let mut params = DefaultParams {
        size: c_int::try_from(size_of::<DefaultParams>()).ok()?,
        version_low: low,
        version_high: 2,
        default_ini: [0; abi::MAX_PATH],
    };
    params.default_ini[..ini.len()].copy_from_slice(&ini);
    Some(params)
}

/// # Safety
///
/// Runs the code of the library.
#[cfg(unix)]
unsafe fn open_library(path: &Path) -> Result<Library, libloading::Error> {
    use libloading::os::unix;
    // SAFETY: up to the caller. Its symbols stay its own (`RTLD_LOCAL`).
    unsafe { unix::Library::open(Some(path), unix::RTLD_NOW | unix::RTLD_LOCAL) }.map(Into::into)
}

/// # Safety
///
/// Runs the code of the library.
#[cfg(windows)]
unsafe fn open_library(path: &Path) -> Result<Library, libloading::Error> {
    use libloading::os::windows;
    // Libraries next to the plugin are found, those in the current folder or `PATH` are
    // not. That is for those Windows loads together with the plugin; the plugin may ask
    // for others later.
    if let Some(folder) = path.parent() {
        super::system::find_libraries_in(folder);
    }
    let flags =
        windows::LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | windows::LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
    // SAFETY: up to the caller.
    unsafe { windows::Library::load_with_flags(path, flags) }.map(Into::into)
}

/// The function that newer plugins have for wide characters, else the narrow one; `None`
/// when there is neither. To be used in an `unsafe` block, for the reason of
/// [`function`].
macro_rules! either {
    ($library:expr, $name:literal, $count:literal) => {
        crate::native::library::function($library, concat!($name, "W"), $count)
            .map(crate::native::library::Either::Wide)
            .or_else(|| {
                crate::native::library::function($library, $name, $count)
                    .map(crate::native::library::Either::Ansi)
            })
    };
}
pub(super) use either;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::until_nul;

    #[test]
    fn names_of_32_bit_functions_can_be_decorated() {
        assert_eq!(decorated("ReadHeader", 2), "_ReadHeader@8");
        assert_eq!(decorated("GetPackerCaps", 0), "_GetPackerCaps@0");
    }

    #[test]
    fn a_list_of_names_ends_with_two_nuls() {
        type Function = Either<(), ()>;
        let (ansi, wide): (Function, Function) = (Either::Ansi(()), Either::Wide(()));
        let names = [Text::Unicode("a".into()), Text::Unicode("b/".into())];
        let list = Characters::list(&wide, &names).ok();
        let units = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        assert!(matches!(list, Some(Characters::Wide(list)) if list == units("a\0b/\0\0")));
        let names = [Text::Unicode("a".into()), Text::Bytes(vec![0xff])];
        let list = Characters::list(&ansi, &names).ok();
        assert!(matches!(list, Some(Characters::Ansi(list)) if list == b"a\0\xff\0\0"));
        assert_eq!(Characters::list(&wide, &names).err(), Some(1));
        for bad in ["", "a\0b"] {
            let names = [Text::Unicode(bad.into())];
            assert_eq!(Characters::list(&wide, &names).err(), Some(0));
        }
    }

    #[test]
    fn a_path_of_settings_that_does_not_fit_is_left_out() {
        let params = default_params("/a/b.ini", 22).unwrap();
        assert_eq!(params.size, 272);
        assert_eq!(until_nul(&params.default_ini), b"/a/b.ini");
        assert!(default_params(&"a".repeat(259), 22).is_some());
        assert!(default_params(&"a".repeat(260), 22).is_none());
    }
}
