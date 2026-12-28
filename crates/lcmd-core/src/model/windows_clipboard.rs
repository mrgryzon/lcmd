//! The clipboard data Windows Explorer uses for files: a `DROPFILES` block
//! (`CF_HDROP`) and "Preferred `DropEffect`". Only the bytes are handled here,
//! on every platform; the Windows calls are in the app. Paths are UTF-16 units
//! as Windows has them, so that a name with a lone surrogate survives.

/// Largest `DROPFILES` block that is read.
pub const MAX_BYTES: usize = 32 * 1024 * 1024;
/// Most paths one block may name.
pub const MAX_PATHS: usize = 100_000;
/// Longest path Windows knows, in UTF-16 units.
const MAX_PATH_UNITS: usize = 32_767;
/// Size of the `DROPFILES` header: the offset of the list, a point, two flags.
const HEADER: usize = 20;

const EFFECT_COPY: u32 = 1;
const EFFECT_MOVE: u32 = 2;
const EFFECT_LINK: u32 = 4;

/// Why a `DROPFILES` block cannot be used. Nothing of such a block is pasted:
/// a part of a selection must not be copied or moved silently.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DropFilesError {
    #[error("the file list is damaged")]
    Malformed,
    #[error("the file list is too long")]
    TooLarge,
    #[error("the file list holds a path that is not accepted")]
    Path,
}

/// The paths of a `DROPFILES` block, each one checked by [`accepted_path`].
///
/// # Errors
///
/// When the block is damaged, too large, or names a path that is not accepted.
pub fn parse_drop_files(data: &[u8]) -> Result<Vec<Vec<u16>>, DropFilesError> {
    use DropFilesError::{Malformed, Path, TooLarge};
    if data.len() > MAX_BYTES {
        return Err(TooLarge);
    }
    let field = |at: usize| {
        data.get(at..at + 4)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_le_bytes)
            .ok_or(Malformed)
    };
    let offset = usize::try_from(field(0)?).map_err(|_| Malformed)?;
    let wide = field(16)? != 0;
    if offset < HEADER {
        return Err(Malformed);
    }
    let list = data.get(offset..).ok_or(Malformed)?;
    let units: Vec<u16> = if wide {
        list.as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect()
    } else {
        // The ANSI form needs the writer's code page: only ASCII is certain.
        list.iter().map(|&byte| u16::from(byte)).collect()
    };
    let mut paths = Vec::new();
    let mut rest = units.as_slice();
    loop {
        let end = rest.iter().position(|&unit| unit == 0).ok_or(Malformed)?;
        if end == 0 {
            break;
        }
        if paths.len() == MAX_PATHS {
            return Err(TooLarge);
        }
        let path = &rest[..end];
        if !accepted_path(path) || (!wide && path.iter().any(|&unit| unit > 0x7f)) {
            return Err(Path);
        }
        paths.push(path.to_vec());
        rest = &rest[end + 1..];
    }
    Ok(paths)
}

/// A `DROPFILES` block naming `paths` (see [`explorer_path`]).
#[must_use]
pub fn encode_drop_files(paths: &[Vec<u16>]) -> Vec<u8> {
    let mut data = vec![0_u8; HEADER];
    data[0] = 20; // offset of the list (`HEADER`)
    data[16] = 1; // UTF-16
    for path in paths {
        data.extend(path.iter().chain([&0]).flat_map(|unit| unit.to_le_bytes()));
    }
    data.extend([0, 0]);
    data
}

/// `path` as other programs expect it: without the `\\?\` prefix.
#[must_use]
pub fn explorer_path(path: &[u16]) -> Vec<u16> {
    let units = |text: &str| text.encode_utf16().collect::<Vec<_>>();
    if let Some(rest) = path.strip_prefix(units(r"\\?\UNC\").as_slice()) {
        let mut result = units(r"\\");
        result.extend_from_slice(rest);
        result
    } else {
        path.strip_prefix(units(r"\\?\").as_slice())
            .unwrap_or(path)
            .to_vec()
    }
}

/// Whether `path`, read from another program, names a file or folder lcmd may
/// copy or move: `C:\…\name` or `\\server\share\…\name`. No relative paths,
/// device paths (`\\.\`, `\\?\`), `.` or `..`, streams, drives or shares as a
/// whole.
#[must_use]
pub fn accepted_path(path: &[u16]) -> bool {
    if path.len() > MAX_PATH_UNITS {
        return false;
    }
    let is = |unit: u16, character: char| u32::from(unit) == u32::from(character);
    let (rest, minimum) = match path {
        [drive, colon, slash, rest @ ..]
            if u8::try_from(*drive).is_ok_and(|drive| drive.is_ascii_alphabetic())
                && is(*colon, ':')
                && is(*slash, '\\') =>
        {
            (rest, 1)
        }
        // Server and share, then at least one name.
        [first, second, rest @ ..] if is(*first, '\\') && is(*second, '\\') => (rest, 3),
        _ => return false,
    };
    let mut names = 0;
    for name in rest.split(|&unit| is(unit, '\\')) {
        let only_dots = name.iter().all(|&unit| is(unit, '.') || is(unit, ' '));
        let forbidden = name
            .iter()
            .any(|&unit| unit < 32 || r#"<>:"/|?*"#.chars().any(|c| is(unit, c)));
        if name.is_empty() || only_dots || forbidden {
            return false;
        }
        names += 1;
    }
    names >= minimum
}

/// Whether "Preferred `DropEffect`" asks for a move (a cut). Missing or damaged
/// data means a copy, which loses nothing.
#[must_use]
pub fn is_move(effect: &[u8]) -> bool {
    effect
        .get(..4)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_le_bytes)
        .is_some_and(|effect| effect & EFFECT_MOVE != 0 && effect & EFFECT_COPY == 0)
}

/// "Preferred `DropEffect`" for a cut or a copy, as Explorer writes it.
#[must_use]
pub fn drop_effect(cut: bool) -> [u8; 4] {
    if cut {
        EFFECT_MOVE
    } else {
        EFFECT_COPY | EFFECT_LINK
    }
    .to_le_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn block(wide: bool, list: &[u8]) -> Vec<u8> {
        let mut data = vec![0_u8; HEADER];
        data[0] = 20;
        data[16] = u8::from(wide);
        data.extend_from_slice(list);
        data
    }

    #[test]
    fn a_list_survives_encoding() {
        let long = format!(r"C:\{}\end.txt", vec!["folder"; 60].join(r"\"));
        let mut surrogate = units(r"D:\odd");
        surrogate.push(0xd800);
        let paths = vec![
            units(r"C:\Users\Zoë Müller\a file 😀.txt"),
            units(&long),
            units(r"\\server\share\folder"),
            surrogate,
        ];
        assert_eq!(parse_drop_files(&encode_drop_files(&paths)), Ok(paths));
        assert_eq!(parse_drop_files(&encode_drop_files(&[])), Ok(Vec::new()));
    }

    #[test]
    fn an_ansi_list_is_taken_only_when_ascii() {
        assert_eq!(
            parse_drop_files(&block(false, b"C:\\a\0C:\\b\0\0")),
            Ok(vec![units(r"C:\a"), units(r"C:\b")])
        );
        assert_eq!(
            parse_drop_files(&block(false, b"C:\\\xe4\0\0")),
            Err(DropFilesError::Path)
        );
    }

    #[test]
    fn damaged_blocks_are_refused() {
        let whole = encode_drop_files(&[units(r"C:\a")]);
        for length in 0..whole.len() {
            assert_eq!(
                parse_drop_files(&whole[..length]),
                Err(DropFilesError::Malformed),
                "{length}"
            );
        }
        for offset in [0_u32, 19, 1000, u32::MAX] {
            let mut data = whole.clone();
            data[..4].copy_from_slice(&offset.to_le_bytes());
            assert_eq!(parse_drop_files(&data), Err(DropFilesError::Malformed));
        }
    }

    #[test]
    fn long_lists_are_refused() {
        let paths = vec![units(r"C:\a"); MAX_PATHS + 1];
        assert_eq!(
            parse_drop_files(&encode_drop_files(&paths)),
            Err(DropFilesError::TooLarge)
        );
        assert_eq!(
            parse_drop_files(&vec![0; MAX_BYTES + 1]),
            Err(DropFilesError::TooLarge)
        );
    }

    #[test]
    fn only_full_paths_of_files_and_folders_are_accepted() {
        for path in [r"C:\a", r"z:\a b\c.d", r"\\host\share\name", r"C:\..a"] {
            assert!(accepted_path(&units(path)), "{path}");
        }
        for path in [
            "",
            "a",
            r"a\b",
            r"\a",
            "C:",
            r"C:\",
            "C:a",
            r"C:\a\",
            r"C:\a\..\b",
            r"C:\a\.",
            r"C:\a\.. ",
            r"C:\a:stream",
            r"C:\a*",
            "C:/a",
            "C:\\a\u{1}",
            r"\\host",
            r"\\host\share",
            r"\\host\share\",
            r"\\?\C:\a",
            r"\\.\PhysicalDrive0",
            r"\\.\C:\a",
            r"\\?\Volume{0}\a",
        ] {
            assert!(!accepted_path(&units(path)), "{path}");
        }
        let endless = format!(r"C:\{}", "a".repeat(MAX_PATH_UNITS));
        assert!(!accepted_path(&units(&endless)));
        // One bad path refuses the whole list.
        let list = encode_drop_files(&[units(r"C:\a"), units(r"\\.\nul\x")]);
        assert_eq!(parse_drop_files(&list), Err(DropFilesError::Path));
    }

    #[test]
    fn the_verbatim_prefix_is_removed() {
        for (path, expected) in [
            (r"\\?\C:\a", r"C:\a"),
            (r"\\?\UNC\host\share\a", r"\\host\share\a"),
            (r"C:\a", r"C:\a"),
        ] {
            assert_eq!(explorer_path(&units(path)), units(expected));
        }
    }

    #[test]
    fn a_move_is_only_what_says_move() {
        assert!(is_move(&drop_effect(true)));
        assert!(!is_move(&drop_effect(false)));
        assert!(is_move(&2_u32.to_le_bytes()));
        for effect in [0_u32, 1, 3, 4, 5] {
            assert!(!is_move(&effect.to_le_bytes()), "{effect}");
        }
        assert!(!is_move(&[2]));
    }

    proptest::proptest! {
        #[test]
        fn any_bytes_are_parsed_without_panic(data in proptest::collection::vec(0_u8.., 0..200)) {
            if let Ok(paths) = parse_drop_files(&data) {
                proptest::prop_assert!(paths.iter().all(|path| accepted_path(path)));
            }
        }
    }
}
