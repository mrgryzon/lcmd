//! Unix permission bits and their octal (`0755`) and symbolic (`rwxr-xr-x`) forms.

/// Every permission bit `chmod` changes: `0o7777`.
pub const PERMISSION_BITS: u32 = 0o7777;
pub const SETUID: u32 = 0o4000;
pub const SETGID: u32 = 0o2000;
pub const STICKY: u32 = 0o1000;
pub const USER_READ: u32 = 0o400;
pub const USER_WRITE: u32 = 0o200;
pub const USER_EXEC: u32 = 0o100;
pub const GROUP_READ: u32 = 0o040;
pub const GROUP_WRITE: u32 = 0o020;
pub const GROUP_EXEC: u32 = 0o010;
pub const OTHER_READ: u32 = 0o004;
pub const OTHER_WRITE: u32 = 0o002;
pub const OTHER_EXEC: u32 = 0o001;
/// The execute bits of all three classes.
pub const ALL_EXEC: u32 = USER_EXEC | GROUP_EXEC | OTHER_EXEC;

/// Why a text is not a permission mode.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModeParseError {
    #[error(
        "{}",
        crate::i18n::gettext("Enter one to four octal digits (0–7), e.g. 755")
    )]
    Octal,
    #[error(
        "{}",
        crate::i18n::gettext("Enter nine permission characters, e.g. rwxr-x---")
    )]
    SymbolicLength,
    #[error("“{found}” is not allowed at position {position}; expected {expected}")]
    SymbolicChar {
        /// 1-based position within the nine permission characters.
        position: usize,
        found: char,
        expected: &'static str,
    },
}

/// `mode` as four octal digits: `0o4755` → `"4755"`, `0o644` → `"0644"`. Bits outside
/// [`PERMISSION_BITS`] (the file type) are ignored.
pub fn to_octal(mode: u32) -> String {
    format!("{:04o}", mode & PERMISSION_BITS)
}

/// Parses one to four octal digits (`"755"`, `"0644"`, `"4755"`); an optional `0o`
/// prefix and surrounding white space are accepted.
pub fn parse_octal(text: &str) -> Result<u32, ModeParseError> {
    let text = text.trim();
    let digits = text.strip_prefix("0o").unwrap_or(text);
    if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| (b'0'..=b'7').contains(&b))
    {
        return Err(ModeParseError::Octal);
    }
    u32::from_str_radix(digits, 8).map_err(|_| ModeParseError::Octal)
}

/// `mode` as `ls -l` shows the permission part: nine characters, `rwxr-x---`;
/// setuid/setgid as `s` (`S` without execute), sticky as `t` (`T`).
pub fn to_symbolic(mode: u32) -> String {
    let mut text = String::with_capacity(9);
    for (shift, special, special_char) in [(6, SETUID, 's'), (3, SETGID, 's'), (0, STICKY, 't')] {
        let bits = (mode >> shift) & 0o7;
        text.push(if bits & 0o4 != 0 { 'r' } else { '-' });
        text.push(if bits & 0o2 != 0 { 'w' } else { '-' });
        let exec = bits & 0o1 != 0;
        text.push(match (mode & special != 0, exec) {
            (true, true) => special_char,
            (true, false) => special_char.to_ascii_uppercase(),
            (false, true) => 'x',
            (false, false) => '-',
        });
    }
    text
}

/// Parses the form [`to_symbolic`] writes. Ten characters are accepted too: the first
/// is then the `ls -l` file type (`-`, `d`, `l`, …) and is ignored.
pub fn parse_symbolic(text: &str) -> Result<u32, ModeParseError> {
    let chars: Vec<char> = text.trim().chars().collect();
    let chars = match chars.len() {
        9 => &chars[..],
        10 => &chars[1..],
        _ => return Err(ModeParseError::SymbolicLength),
    };
    let mut mode = 0;
    for (class, (shift, special, special_char)) in
        [(6, SETUID, 's'), (3, SETGID, 's'), (0, STICKY, 't')]
            .into_iter()
            .enumerate()
    {
        let at = |index: usize| chars[class * 3 + index];
        let position = |index: usize| class * 3 + index + 1;
        match at(0) {
            'r' => mode |= 0o4 << shift,
            '-' => {}
            found => {
                return Err(ModeParseError::SymbolicChar {
                    position: position(0),
                    found,
                    expected: crate::n_!("“r” or “-”"),
                });
            }
        }
        match at(1) {
            'w' => mode |= 0o2 << shift,
            '-' => {}
            found => {
                return Err(ModeParseError::SymbolicChar {
                    position: position(1),
                    found,
                    expected: crate::n_!("“w” or “-”"),
                });
            }
        }
        let exec = at(2);
        if exec == 'x' {
            mode |= 0o1 << shift;
        } else if exec == special_char {
            mode |= special | (0o1 << shift);
        } else if exec == special_char.to_ascii_uppercase() {
            mode |= special;
        } else if exec != '-' {
            return Err(ModeParseError::SymbolicChar {
                position: position(2),
                found: exec,
                expected: if special == STICKY {
                    crate::n_!("“x”, “t”, “T” or “-”")
                } else {
                    crate::n_!("“x”, “s”, “S” or “-”")
                },
            });
        }
    }
    Ok(mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn octal_round_trips_and_rejects_garbage() {
        assert_eq!(to_octal(0o100_644), "0644");
        assert_eq!(to_octal(0o4755), "4755");
        assert_eq!(parse_octal("755"), Ok(0o755));
        assert_eq!(parse_octal(" 0644 "), Ok(0o644));
        assert_eq!(parse_octal("0o1777"), Ok(0o1777));
        assert_eq!(parse_octal("7"), Ok(0o7));
        for bad in ["", "8", "07555", "rwx", "-1", "0o"] {
            assert_eq!(parse_octal(bad), Err(ModeParseError::Octal), "{bad}");
        }
    }

    #[test]
    fn symbolic_shows_special_bits_like_ls() {
        assert_eq!(to_symbolic(0o755), "rwxr-xr-x");
        assert_eq!(to_symbolic(0o640), "rw-r-----");
        assert_eq!(to_symbolic(0o4755), "rwsr-xr-x");
        assert_eq!(to_symbolic(0o4644), "rwSr--r--");
        assert_eq!(to_symbolic(0o2750), "rwxr-s---");
        assert_eq!(to_symbolic(0o1777), "rwxrwxrwt");
        assert_eq!(to_symbolic(0o1776), "rwxrwxrwT");
        assert_eq!(to_symbolic(0o040_000), "---------");
    }

    #[test]
    fn symbolic_parsing_accepts_ls_forms_and_explains_errors() {
        assert_eq!(parse_symbolic("rwxr-x---"), Ok(0o750));
        assert_eq!(parse_symbolic("drwxrwxrwt"), Ok(0o1777));
        assert_eq!(parse_symbolic("-rwSr--r--"), Ok(0o4644));
        assert_eq!(parse_symbolic("rwx"), Err(ModeParseError::SymbolicLength));
        assert_eq!(
            parse_symbolic("rwxr-xr-s"),
            Err(ModeParseError::SymbolicChar {
                position: 9,
                found: 's',
                expected: "“x”, “t”, “T” or “-”",
            })
        );
        assert_eq!(
            parse_symbolic("wwxr-xr-x").unwrap_err().to_string(),
            "“w” is not allowed at position 1; expected “r” or “-”"
        );
    }

    proptest! {
        #[test]
        fn symbolic_and_octal_round_trip(mode in 0u32..=0o7777) {
            prop_assert_eq!(parse_symbolic(&to_symbolic(mode)), Ok(mode));
            prop_assert_eq!(parse_octal(&to_octal(mode)), Ok(mode));
            prop_assert_eq!(to_symbolic(mode).len(), 9);
        }

        #[test]
        fn file_type_bits_are_ignored(mode in 0u32..=0o7777, kind in 0u32..16) {
            let full = (kind << 12) | mode;
            prop_assert_eq!(to_symbolic(full), to_symbolic(mode));
            prop_assert_eq!(to_octal(full), to_octal(mode));
        }
    }
}
