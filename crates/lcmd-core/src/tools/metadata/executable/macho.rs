//! Mach-O (macOS, iOS …): thin files and universal ("fat") binaries. The
//! header gives the CPU type, file type and word size; the load commands the
//! minimum OS version (`LC_BUILD_VERSION`, `LC_VERSION_MIN_*`), the dynamic
//! linker, linked dylibs, the install name, run paths and the UUID. A
//! universal binary lists all its architectures and describes the first
//! slice in detail.
//!
//! Java class files share the fat magic `CAFEBABE`: there the next word is
//! the class file version (major ≥ 45), so a fat binary needs 1 to
//! [`MAX_ARCHS`] architectures (fewer than 45) and a known CPU type in the
//! first one.
//!
//! Bounds: at most [`MAX_ARCHS`] slices, [`MAX_ENTRIES`] load commands read
//! from at most [`MAX_COMMAND_BYTES`]; each command is checked against its
//! own size and the buffer, strings are read inside their command.

use crate::i18n::{Fill, gettext};
use crate::n_;

use super::{Endian, MAX_ENTRIES, NameList, Reader, c_string, hex, push_static};
use crate::metadata::{MetadataGroup, be_u32};

const MAX_ARCHS: u32 = 32;
const MAX_COMMAND_BYTES: u64 = 1024 * 1024;

const LC_LOAD_DYLIB: u32 = 0xC;
const LC_ID_DYLIB: u32 = 0xD;
const LC_LOAD_DYLINKER: u32 = 0xE;
const LC_UUID: u32 = 0x1B;
const LC_LAZY_LOAD_DYLIB: u32 = 0x20;
const LC_VERSION_MIN_MACOSX: u32 = 0x24;
const LC_VERSION_MIN_IPHONEOS: u32 = 0x25;
const LC_VERSION_MIN_TVOS: u32 = 0x2F;
const LC_VERSION_MIN_WATCHOS: u32 = 0x30;
const LC_BUILD_VERSION: u32 = 0x32;
const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
const LC_RPATH: u32 = 0x8000_001C;
const LC_REEXPORT_DYLIB: u32 = 0x8000_001F;
const LC_LOAD_UPWARD_DYLIB: u32 = 0x8000_0023;

/// A thin Mach-O header: (64-bit, byte order) from its magic.
fn thin_magic(bytes: &[u8]) -> Option<(bool, Endian)> {
    match be_u32(bytes, 0)? {
        0xFEED_FACE => Some((false, Endian { little: false })),
        0xCEFA_EDFE => Some((false, Endian { little: true })),
        0xFEED_FACF => Some((true, Endian { little: false })),
        0xCFFA_EDFE => Some((true, Endian { little: true })),
        _ => None,
    }
}

pub(super) fn detect(header: &[u8]) -> bool {
    thin_magic(header).is_some() || fat_header(header).is_some()
}

/// A universal binary's header: (64-bit `fat_arch_64` entries, count).
fn fat_header(header: &[u8]) -> Option<(bool, u32)> {
    let wide = match be_u32(header, 0)? {
        0xCAFE_BABE => false,
        0xCAFE_BABF => true,
        _ => return None,
    };
    let count = be_u32(header, 4)?;
    if count == 0 || count > MAX_ARCHS {
        return None;
    }
    // The first architecture must be a known CPU (not a Java constant pool).
    cpu_name(be_u32(header, 8)?, be_u32(header, 12)?)?;
    Some((wide, count))
}

pub(super) fn extract(reader: &mut Reader<'_, '_>, header: &[u8]) -> Option<Vec<MetadataGroup>> {
    if thin_magic(header).is_some() {
        let mut general = MetadataGroup::new(n_!("General"));
        push_static(&mut general, "executable.format", n_!("Format"), "Mach-O");
        return Some(slice(reader, 0, general));
    }
    let (wide, count) = fat_header(header)?;
    let entry = if wide { 32 } else { 20 };
    let table = reader.read(8, u64::from(count) * entry)?;
    let mut archs = NameList::default();
    let mut first = None;
    for arch in table.chunks_exact(usize::try_from(entry).ok()?) {
        let (Some(cpu), Some(subtype)) = (be_u32(arch, 0), be_u32(arch, 4)) else {
            break;
        };
        let offset = if wide {
            arch.get(8..16)
                .and_then(|raw| raw.try_into().ok())
                .map(u64::from_be_bytes)
        } else {
            be_u32(arch, 8).map(u64::from)
        };
        if first.is_none() {
            first = offset;
        }
        archs.add(|| {
            Some(cpu_name(cpu, subtype).map_or_else(
                // Translators: {code} is a numeric CPU type code.
                || gettext("Unknown ({code})").fill(&[("code", &cpu)]),
                str::to_owned,
            ))
        });
    }
    let mut general = MetadataGroup::new(n_!("General"));
    push_static(
        &mut general,
        "executable.format",
        n_!("Format"),
        "Mach-O universal binary",
    );
    archs.push_to(
        &mut general,
        "executable.architectures",
        n_!("Architectures"),
    );
    Some(match first {
        Some(offset) if offset > 0 => slice(reader, offset, general),
        _ => vec![general],
    })
}

/// Describes the thin Mach-O at `base`, adding to `general`.
fn slice(reader: &mut Reader<'_, '_>, base: u64, mut general: MetadataGroup) -> Vec<MetadataGroup> {
    let mut linking = MetadataGroup::new(n_!("Linking"));
    let Some(head) = reader.read(base, 32) else {
        return vec![general, linking];
    };
    let Some((wide, e)) = thin_magic(&head) else {
        return vec![general, linking];
    };
    let cpu = e.u32(&head, 4).unwrap_or(0);
    let subtype = e.u32(&head, 8).unwrap_or(0);
    if let Some(kind) = e.u32(&head, 12).and_then(file_type) {
        push_static(&mut general, "executable.type", n_!("Type"), kind);
    }
    match cpu_name(cpu, subtype) {
        Some(name) => push_static(
            &mut general,
            "executable.architecture",
            n_!("Architecture"),
            name,
        ),
        None => general.push_text(
            "executable.architecture",
            n_!("Architecture"),
            // Translators: {code} is a numeric CPU type code.
            &gettext("Unknown ({code})").fill(&[("code", &cpu)]),
        ),
    }
    let bits = if wide { n_!("64-bit") } else { n_!("32-bit") };
    push_static(&mut general, "executable.bits", n_!("Word size"), bits);
    push_static(
        &mut general,
        "executable.byte_order",
        n_!("Byte order"),
        e.name(),
    );

    let count = e.u32(&head, 16).unwrap_or(0);
    let size = e.u32(&head, 20).unwrap_or(0);
    let header_size = if wide { 32 } else { 28 };
    let commands = base
        .checked_add(header_size)
        .and_then(|at| reader.read(at, u64::from(size).min(MAX_COMMAND_BYTES)))
        .unwrap_or_default();
    let found = Commands::walk(&commands, e, count);
    if let Some(min_os) = &found.min_os {
        general.push_text("executable.min_os", n_!("Minimum system"), min_os);
    }
    if let Some(uuid) = &found.uuid {
        general.push_text("executable.uuid", n_!("UUID"), uuid);
    }
    if let Some(linker) = &found.dylinker {
        linking.push_text("executable.interpreter", n_!("Interpreter"), linker);
    }
    found
        .dylibs
        .push_to(&mut linking, "executable.libraries", n_!("Libraries"));
    if let Some(name) = &found.install_name {
        linking.push_text("executable.install_name", n_!("Install name"), name);
    }
    found
        .rpaths
        .push_to(&mut linking, "executable.rpath", n_!("Run paths"));
    vec![general, linking]
}

#[derive(Default)]
struct Commands {
    min_os: Option<String>,
    uuid: Option<String>,
    dylinker: Option<String>,
    install_name: Option<String>,
    dylibs: NameList,
    rpaths: NameList,
}

impl Commands {
    fn walk(data: &[u8], e: Endian, count: u32) -> Self {
        let mut found = Self::default();
        let mut at = 0_usize;
        let count = usize::try_from(count)
            .unwrap_or(MAX_ENTRIES)
            .min(MAX_ENTRIES);
        for _ in 0..count {
            let (Some(cmd), Some(size)) = (e.u32(data, at), e.u32(data, at.saturating_add(4)))
            else {
                break;
            };
            let Ok(size) = usize::try_from(size) else {
                break;
            };
            let Some(end) = at
                .checked_add(size)
                .filter(|&end| size >= 8 && end <= data.len())
            else {
                break;
            };
            found.command(e, cmd, &data[at..end]);
            at = end;
        }
        found
    }

    fn command(&mut self, e: Endian, cmd: u32, body: &[u8]) {
        // A string at the offset stored at `field`, inside the command.
        let string_at = |field: usize| {
            let offset = usize::try_from(e.u32(body, field)?).ok()?;
            Some(c_string(body.get(offset..)?)).filter(|text| !text.is_empty())
        };
        match cmd {
            LC_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB | LC_REEXPORT_DYLIB | LC_LAZY_LOAD_DYLIB
            | LC_LOAD_UPWARD_DYLIB => self.dylibs.add(|| string_at(8)),
            LC_ID_DYLIB => self.install_name = string_at(8),
            LC_LOAD_DYLINKER => self.dylinker = string_at(8),
            LC_RPATH => self.rpaths.add(|| string_at(8)),
            LC_UUID => {
                if let Some(uuid) = body.get(8..24) {
                    self.uuid = Some(uuid_text(uuid));
                }
            }
            LC_BUILD_VERSION => {
                if let (Some(platform), Some(version)) = (e.u32(body, 8), e.u32(body, 12)) {
                    self.min_os = Some(format!(
                        "{} {}",
                        platform_name(platform),
                        version_text(version)
                    ));
                }
            }
            LC_VERSION_MIN_MACOSX
            | LC_VERSION_MIN_IPHONEOS
            | LC_VERSION_MIN_TVOS
            | LC_VERSION_MIN_WATCHOS
                if self.min_os.is_none() =>
            {
                let platform = match cmd {
                    LC_VERSION_MIN_MACOSX => "macOS",
                    LC_VERSION_MIN_IPHONEOS => "iOS",
                    LC_VERSION_MIN_TVOS => "tvOS",
                    _ => "watchOS",
                };
                if let Some(version) = e.u32(body, 8) {
                    self.min_os = Some(format!("{platform} {}", version_text(version)));
                }
            }
            _ => {}
        }
    }
}

/// `xxxx.yy.zz` in nibbles: "11.0", "10.15.4".
fn version_text(version: u32) -> String {
    let (major, minor, patch) = (version >> 16, (version >> 8) & 0xFF, version & 0xFF);
    if patch == 0 {
        format!("{major}.{minor}")
    } else {
        format!("{major}.{minor}.{patch}")
    }
}

fn uuid_text(bytes: &[u8]) -> String {
    let text = hex(bytes).to_ascii_uppercase();
    let mut out = String::with_capacity(36);
    for (index, c) in text.chars().enumerate() {
        if matches!(index, 8 | 12 | 16 | 20) {
            out.push('-');
        }
        out.push(c);
    }
    out
}

fn cpu_name(cpu: u32, subtype: u32) -> Option<&'static str> {
    Some(match cpu {
        7 => "x86",
        0x0100_0007 if subtype & 0xFF == 8 => "x86-64 (Haswell)",
        0x0100_0007 => "x86-64",
        12 => "ARM",
        0x0100_000C if subtype & 0xFF == 2 => "ARM64 (arm64e)",
        0x0100_000C => "ARM64",
        0x0200_000C => "ARM64 (32-bit pointers)",
        18 => "PowerPC",
        0x0100_0012 => "PowerPC 64-bit",
        _ => return None,
    })
}

fn file_type(code: u32) -> Option<&'static str> {
    Some(match code {
        1 => n_!("Object file"),
        2 => n_!("Executable"),
        3 => n_!("Fixed VM shared library"),
        4 => n_!("Core dump"),
        5 => n_!("Preloaded executable"),
        6 => n_!("Dynamic library"),
        7 => n_!("Dynamic linker"),
        8 => n_!("Bundle"),
        9 => n_!("Dynamic library stub"),
        10 => n_!("Debug symbols (dSYM)"),
        11 => n_!("Kernel extension"),
        12 => n_!("File set"),
        _ => return None,
    })
}

fn platform_name(code: u32) -> String {
    match code {
        1 => "macOS",
        2 => "iOS",
        3 => "tvOS",
        4 => "watchOS",
        5 => "bridgeOS",
        6 => "Mac Catalyst",
        7 => "iOS Simulator",
        8 => "tvOS Simulator",
        9 => "watchOS Simulator",
        10 => "DriverKit",
        11 => "visionOS",
        12 => "visionOS Simulator",
        // Translators: {code} is a numeric platform code.
        other => return gettext("Platform {code}").fill(&[("code", &other)]),
    }
    .to_owned()
}
