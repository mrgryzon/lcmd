use std::collections::HashMap;

use proptest::prelude::*;

use super::CodePage;
use crate::archive::member_names::normalize;

/// The upper halves as glibc iconv decodes them: code page number, byte →
/// code point (`None`: iconv refuses the byte).
fn iconv_reference() -> HashMap<(u16, u8), Option<u32>> {
    let mut reference = HashMap::new();
    for line in include_str!("iconv_reference.txt").lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(fields.len(), 3, "{line}");
        let number: u16 = fields[0].strip_prefix("cp").unwrap().parse().unwrap();
        let byte = u8::from_str_radix(fields[1], 16).unwrap();
        let code = (fields[2] != "-").then(|| u32::from_str_radix(fields[2], 16).unwrap());
        assert!(reference.insert((number, byte), code).is_none(), "{line}");
    }
    reference
}

#[test]
fn every_table_entry_matches_glibc_iconv() {
    let reference = iconv_reference();
    assert_eq!(
        reference.len(),
        (CodePage::ALL.len() + CodePage::ANSI.len()) * 128
    );
    for page in CodePage::ALL.into_iter().chain(CodePage::ANSI) {
        for byte in 0x80..=0xFF_u8 {
            let expected = reference[&(page.number(), byte)];
            let actual = page.char(byte).map(u32::from);
            assert_eq!(actual, expected, "{page} byte {byte:#04X}");
        }
    }
}

#[test]
fn ascii_stays_ascii_and_the_upper_half_never_becomes_ascii() {
    for page in CodePage::ALL {
        for byte in 0..0x80_u8 {
            assert_eq!(page.char(byte), Some(char::from(byte)), "{page}");
        }
        for byte in 0x80..=0xFF_u8 {
            let Some(ch) = page.char(byte) else {
                continue;
            };
            // Nothing ASCII or a control character (C1), so never a
            // separator, a dot, a drive colon or NUL; nor the look-alikes
            // lcmd uses for characters Windows refuses, nor bidirectional
            // overrides.
            assert!(u32::from(ch) >= 0xA0, "{page} byte {byte:#04X}: {ch:?}");
            assert!(
                !matches!(
                    ch,
                    '\u{2024}'..='\u{2026}'
                        | '\u{2044}'
                        | '\u{2215}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{2400}'..='\u{2420}'
                        | '\u{FF01}'..='\u{FF5E}'
                        | '\u{FFFD}'
                ),
                "{page} byte {byte:#04X}: {ch:?}"
            );
        }
    }
}

#[test]
fn ansi_pages_keep_ascii_and_decode_text_lossily() {
    for page in CodePage::ANSI {
        for byte in 0..0x80_u8 {
            assert_eq!(page.char(byte), Some(char::from(byte)), "{page}");
        }
    }
    // "Zażółć" as Windows stores it in 1250; 0x81 is undefined there.
    assert_eq!(
        CodePage::Cp1250.decode_lossy(b"Za\xbf\xf3\xb3\xe6"),
        "Zażółć"
    );
    assert_eq!(CodePage::Cp1250.decode_lossy(b"a\x81b"), "a\u{FFFD}b");
    assert_eq!(
        CodePage::Cp1251.decode_lossy(b"\xcf\xf0\xe8\xe2\xe5\xf2"),
        "Привет"
    );
    assert_eq!(CodePage::Cp1252.decode_lossy(b"caf\xe9 \x80"), "café €");
}

#[test]
fn languages_pick_their_windows_code_page() {
    for (language, page) in [
        ("pl_PL.UTF-8", CodePage::Cp1250),
        ("cs", CodePage::Cp1250),
        ("sk", CodePage::Cp1250),
        ("hu", CodePage::Cp1250),
        ("hr", CodePage::Cp1250),
        ("sl", CodePage::Cp1250),
        ("ro", CodePage::Cp1250),
        ("sr@latin", CodePage::Cp1250),
        ("ru", CodePage::Cp1251),
        ("uk_UA", CodePage::Cp1251),
        ("be", CodePage::Cp1251),
        ("bg", CodePage::Cp1251),
        ("sr", CodePage::Cp1251),
        ("de", CodePage::Cp1252),
        ("en_US", CodePage::Cp1252),
        ("", CodePage::Cp1252),
    ] {
        assert_eq!(CodePage::ansi_for_language(language), page, "{language}");
    }
}

#[test]
fn polish_names_decode_with_852() {
    // "Wiadomość łódź.txt" as DOS stored it in CP852.
    let stored = b"Wiadomo\x98\x86 \x88\xa2d\xab.txt";
    assert_eq!(
        CodePage::Cp852.decode(stored).as_deref(),
        Some("Wiadomość łódź.txt")
    );
    assert_eq!(
        CodePage::Cp437.decode(b"\x88").as_deref(),
        Some("\u{EA}"),
        "ê in CP437"
    );
    assert_eq!(
        CodePage::Cp866
            .decode(b"\x8f\xe0\xa8\xa2\xa5\xe2")
            .as_deref(),
        Some("Привет")
    );
}

#[test]
fn undefined_bytes_make_a_name_undecodable() {
    assert_eq!(CodePage::Cp857.decode(b"a\xd5b"), None);
    assert_eq!(CodePage::Cp869.decode(b"\x80"), None);
    assert!(CodePage::Cp857.decode(b"a\xd4b").is_some());
}

#[test]
fn languages_pick_their_dos_code_page() {
    for (language, page) in [
        ("pl", CodePage::Cp852),
        ("pl_PL.UTF-8", CodePage::Cp852),
        ("cs_CZ", CodePage::Cp852),
        ("sk", CodePage::Cp852),
        ("hu", CodePage::Cp852),
        ("hr", CodePage::Cp852),
        ("sl", CodePage::Cp852),
        ("ro", CodePage::Cp852),
        ("bs", CodePage::Cp852),
        ("sr@latin", CodePage::Cp852),
        ("sr_RS@latin", CodePage::Cp852),
        ("sr-Latn-RS", CodePage::Cp852),
        ("sr", CodePage::Cp866),
        ("sr_RS", CodePage::Cp866),
        ("ru_RU.UTF-8", CodePage::Cp866),
        ("uk", CodePage::Cp866),
        ("be", CodePage::Cp866),
        ("bg", CodePage::Cp866),
        ("mk", CodePage::Cp866),
        ("el_GR", CodePage::Cp737),
        ("lt", CodePage::Cp775),
        ("lv_LV", CodePage::Cp775),
        ("et", CodePage::Cp775),
        ("tr", CodePage::Cp857),
        ("he_IL", CodePage::Cp862),
        ("de_DE", CodePage::Cp850),
        ("fr", CodePage::Cp850),
        ("es", CodePage::Cp850),
        ("pt_BR", CodePage::Cp850),
        ("sv", CodePage::Cp850),
        ("en", CodePage::Cp437),
        ("en_US.UTF-8", CodePage::Cp437),
        ("C", CodePage::Cp437),
        ("ja_JP", CodePage::Cp437),
        ("", CodePage::Cp437),
    ] {
        assert_eq!(CodePage::for_language(language), page, "{language}");
    }
}

proptest! {
    /// Decoding keeps the structure of a path: the same separators, the same
    /// components after normalising (so nothing climbs out or disappears).
    #[test]
    fn decoding_never_changes_the_structure_of_a_path(
        raw in proptest::collection::vec(
            prop_oneof![
                Just(b'/'),
                Just(b'.'),
                Just(b'\\'),
                Just(b':'),
                Just(0_u8),
                any::<u8>(),
                0x80..=0xFF_u8,
            ],
            0..40,
        ),
        page in proptest::sample::select(CodePage::ALL.to_vec()),
    ) {
        let Some(decoded) = page.decode(&raw) else {
            return Ok(());
        };
        let separators = |bytes: &[u8], byte: u8| bytes.split(|&b| b == byte).count();
        for special in [b'/', b'\\', b':', b'.', 0] {
            prop_assert_eq!(separators(&raw, special), separators(decoded.as_bytes(), special));
        }
        // `windows: false` cannot be shown with a `PathBuf` on a Windows host
        // (a lone backslash is a root there).
        let hosts: &[bool] = if cfg!(windows) { &[true] } else { &[false, true] };
        for &windows in hosts {
            let before = normalize(&raw, windows);
            let after = normalize(decoded.as_bytes(), windows);
            match (before, after) {
                (Ok(before), Ok(after)) => {
                    prop_assert_eq!(
                        before.path.components().count(),
                        after.path.components().count()
                    );
                    prop_assert!(after.path.is_relative());
                    prop_assert!(after.path.components().all(|component| matches!(
                        component,
                        std::path::Component::Normal(_)
                    )));
                    let outside = |path: &std::path::Path| {
                        path.components().next().is_some_and(|first| {
                            first.as_os_str() == "(outside the archive)"
                        })
                    };
                    prop_assert_eq!(outside(&before.path), outside(&after.path));
                }
                (Err(before), Err(after)) => prop_assert_eq!(before, after),
                (before, after) => prop_assert!(false, "{:?} vs {:?}", before, after),
            }
        }
    }
}
