//! What kind of program library a file is, read from its first bytes: a plugin of
//! another system or processor cannot be loaded, and the message of the system for
//! that helps nobody.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// What is written in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// For Windows, with the number of the processor.
    Pe(u16),
    /// For Linux and others, the same.
    Elf(u16),
    Other,
}

/// The processor this program was built for, in both numberings, and its name.
const OWN: (u16, u16, &str) = if cfg!(target_arch = "x86_64") {
    (0x8664, 62, "64-bit (x86-64)")
} else if cfg!(target_arch = "x86") {
    (0x014c, 3, "32-bit (x86)")
} else if cfg!(target_arch = "aarch64") {
    (0xaa64, 183, "64-bit (ARM)")
} else {
    (0, 0, "unknown")
};

/// Fails with the reason when the plugin at `path` cannot be loaded by this program.
pub fn check(path: &Path) -> Result<(), String> {
    let kind = File::open(path)
        .and_then(|mut file| kind(&mut file))
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    judge(kind, cfg!(windows))
}

/// 64 or 32 when the file is made for Windows on a PC.
#[cfg(unix)]
pub fn windows_bits(path: &Path) -> Option<u32> {
    match File::open(path).and_then(|mut file| kind(&mut file)) {
        Ok(Kind::Pe(0x8664)) => Some(64),
        Ok(Kind::Pe(0x014c)) => Some(32),
        _ => None,
    }
}

fn judge(kind: Kind, windows: bool) -> Result<(), String> {
    let (machine, own) = match kind {
        Kind::Pe(machine) if windows => (machine, OWN.0),
        Kind::Elf(machine) if !windows => (machine, OWN.1),
        Kind::Pe(_) => {
            return Err(
                "This is a plugin for Windows, which this program cannot load on another \
                 system by itself."
                    .into(),
            );
        }
        Kind::Elf(_) => return Err("This is a plugin for Linux, not for Windows.".into()),
        Kind::Other => return Err("This is not a plugin: it is no program library.".into()),
    };
    if machine == own {
        return Ok(());
    }
    let name = match kind {
        Kind::Pe(0x8664) | Kind::Elf(62) => "64-bit (x86-64)",
        Kind::Pe(0x014c) | Kind::Elf(3) => "32-bit (x86)",
        Kind::Pe(0xaa64) | Kind::Elf(183) => "64-bit (ARM)",
        _ => "built for another processor",
    };
    Err(format!(
        "The plugin is {name}, but this lcmd-totalcmd is {}. Use the plugin's version for \
         it (a 64-bit plugin for Windows often ends in .wcx64), or an lcmd-totalcmd built \
         like the plugin (its README.md says how).",
        OWN.2
    ))
}

fn kind(file: &mut (impl Read + Seek)) -> io::Result<Kind> {
    let mut start = Vec::new();
    file.take(64).read_to_end(&mut start)?;
    let number = |bytes: &[u8], at: usize| {
        let bytes = bytes.get(at..at + 2)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    };
    if start.starts_with(b"\x7fELF") {
        // The byte order of the numbers; the processors above use the first.
        let little = start.get(5) == Some(&1);
        let machine = number(&start, 18).filter(|_| little);
        return Ok(Kind::Elf(machine.unwrap_or(0)));
    }
    if start.starts_with(b"MZ")
        && let (Some(low), Some(high)) = (number(&start, 60), number(&start, 62))
    {
        let offset = u64::from(high) << 16 | u64::from(low);
        let mut header = Vec::new();
        file.seek(SeekFrom::Start(offset))?;
        file.take(6).read_to_end(&mut header)?;
        if header.starts_with(b"PE\0\0")
            && let Some(machine) = number(&header, 4)
        {
            return Ok(Kind::Pe(machine));
        }
    }
    Ok(Kind::Other)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn pe(machine: u16, offset: u32) -> Vec<u8> {
        let mut file = vec![0; 64];
        file[..2].copy_from_slice(b"MZ");
        file[60..].copy_from_slice(&offset.to_le_bytes());
        file.resize(100, 0);
        file.extend(b"PE\0\0");
        file.extend(machine.to_le_bytes());
        file
    }

    #[test]
    fn the_processor_is_read_from_the_header() {
        let find = |bytes: Vec<u8>| kind(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(find(pe(0x8664, 100)), Kind::Pe(0x8664));
        assert_eq!(find(pe(0x014c, 100)), Kind::Pe(0x014c));
        assert_eq!(find(pe(0x014c, u32::MAX)), Kind::Other);
        let mut elf = b"\x7fELF\x02\x01".to_vec();
        elf.resize(18, 0);
        assert_eq!(find(elf.clone()), Kind::Elf(0));
        elf.extend([62, 0]);
        assert_eq!(find(elf), Kind::Elf(62));
        for other in [&b""[..], b"MZ", b"#!/bin/sh"] {
            assert_eq!(find(other.to_vec()), Kind::Other);
        }
        for cut in 0..106 {
            assert_eq!(find(pe(0x8664, 100)[..cut].to_vec()), Kind::Other);
        }
    }

    #[test]
    fn only_plugins_of_this_system_and_processor_pass() {
        assert!(judge(Kind::Pe(OWN.0), true).is_ok());
        assert!(judge(Kind::Elf(OWN.1), false).is_ok());
        assert!(
            judge(Kind::Pe(OWN.0), false)
                .unwrap_err()
                .contains("Windows")
        );
        assert!(judge(Kind::Elf(OWN.1), true).unwrap_err().contains("Linux"));
        assert!(judge(Kind::Other, true).is_err());
        #[cfg(target_arch = "x86_64")]
        assert!(
            judge(Kind::Pe(0x014c), true)
                .unwrap_err()
                .contains("32-bit (x86)")
        );
    }

    #[test]
    fn this_program_passes() {
        assert_eq!(check(&std::env::current_exe().unwrap()), Ok(()));
    }
}
