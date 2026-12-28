//! Executables and object files: ELF (32/64-bit, both byte orders), PE/COFF
//! (Windows `.exe`, `.dll`, `.sys`, EFI applications; in `executable/pe.rs`)
//! and Mach-O (thin and universal; in `executable/macho.rs`). The file is
//! only read, never loaded or run.
//!
//! Groups: "General" (format, type, architecture, word size, byte order, OS
//! ABI or subsystem, build ID or UUID …), "Linking" (static or dynamic,
//! interpreter, libraries, library name, search paths) and, for PE files
//! with a version resource, "Version" (description, company, product,
//! versions, copyright, original file name).
//!
//! Bounds: the parsers are hand-written and read only the structures they
//! describe (headers, program/section headers, the dynamic section, notes,
//! the import and resource directories, load commands) with [`Reader::read`],
//! which seeks and reads through [`read_capped`] with a small cap per
//! structure, so a declared size never becomes a read or an allocation.
//! Every count is capped ([`MAX_ENTRIES`] table entries, [`MAX_LISTED`]
//! libraries named, the rest counted), offsets are checked against the file
//! size with `checked_*` arithmetic, and the PE resource walk has a fixed
//! depth. A truncated or malformed file reports what could be read.

mod macho;
mod pe;

use std::fmt::Write as _;
use std::io::{Seek, SeekFrom};

use crate::i18n::{Fill, gettext, ngettext};
use crate::n_;

use super::{
    Budget, Metadata, MetadataGroup, MetadataKind, MetadataValue, bytes_at, clean_text, read_capped,
};

/// The most entries read from one table (program or section headers,
/// dynamic entries, import descriptors, load commands, resource entries).
const MAX_ENTRIES: usize = 4096;
/// The most libraries (or paths) named in a list; the rest are counted.
const MAX_LISTED: usize = 16;
/// The longest string read from a file (paths, library names).
const MAX_STRING: u64 = 1024;
const MAX_STRING_LEN: usize = 1024;

pub(super) fn detect(header: &[u8]) -> bool {
    header.starts_with(b"\x7fELF") || pe::detect(header) || macho::detect(header)
}

pub(super) fn extract(source: &mut Budget<'_>, header: &[u8], extension: &str) -> Option<Metadata> {
    let len = source.seek(SeekFrom::End(0)).ok()?;
    let mut reader = Reader { source, len };
    let groups = if header.starts_with(b"\x7fELF") {
        elf(&mut reader)
    } else if pe::detect(header) {
        pe::extract(&mut reader, extension)?
    } else {
        macho::extract(&mut reader, header)?
    };
    let mut metadata = Metadata {
        kind: MetadataKind::Executable,
        groups: Vec::new(),
    };
    for group in groups {
        metadata.push_group(group);
    }
    Some(metadata)
}

/// Positioned reads from the source, bounded by the file size.
struct Reader<'s, 'b> {
    source: &'s mut Budget<'b>,
    len: u64,
}

impl Reader<'_, '_> {
    /// Up to `max` bytes at `offset` (fewer at the end of the file or of the
    /// read budget); `None` past the end of the file or on a read error.
    fn read(&mut self, offset: u64, max: u64) -> Option<Vec<u8>> {
        if offset >= self.len {
            return None;
        }
        let max = max.min(self.len - offset);
        self.source.seek(SeekFrom::Start(offset)).ok()?;
        read_capped(self.source, max).ok()
    }
}

/// The bytes up to the first NUL, as cleaned text.
fn c_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    clean_text(&String::from_utf8_lossy(&bytes[..end]))
}

/// The string at `index` in a string table.
fn table_string(table: &[u8], index: u64) -> Option<String> {
    let start = usize::try_from(index).ok()?;
    let rest = table.get(start..)?;
    let rest = rest.get(..rest.len().min(MAX_STRING_LEN)).unwrap_or(rest);
    Some(c_string(rest)).filter(|text| !text.is_empty())
}

/// A byte order for multi-byte reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Endian {
    little: bool,
}

impl Endian {
    fn u16(self, bytes: &[u8], offset: usize) -> Option<u16> {
        let raw = bytes_at(bytes, offset)?;
        Some(if self.little {
            u16::from_le_bytes(raw)
        } else {
            u16::from_be_bytes(raw)
        })
    }

    fn u32(self, bytes: &[u8], offset: usize) -> Option<u32> {
        let raw = bytes_at(bytes, offset)?;
        Some(if self.little {
            u32::from_le_bytes(raw)
        } else {
            u32::from_be_bytes(raw)
        })
    }

    fn u64(self, bytes: &[u8], offset: usize) -> Option<u64> {
        let raw = bytes_at(bytes, offset)?;
        Some(if self.little {
            u64::from_le_bytes(raw)
        } else {
            u64::from_be_bytes(raw)
        })
    }

    /// A 32-bit word, or a 64-bit one when `wide`.
    fn word(self, bytes: &[u8], offset: usize, wide: bool) -> Option<u64> {
        if wide {
            self.u64(bytes, offset)
        } else {
            self.u32(bytes, offset).map(u64::from)
        }
    }

    fn name(self) -> &'static str {
        if self.little {
            n_!("Little-endian")
        } else {
            n_!("Big-endian")
        }
    }
}

/// The first [`MAX_LISTED`] names and how many there are in all.
#[derive(Default)]
struct NameList {
    names: Vec<String>,
    total: usize,
}

impl NameList {
    fn wants_more(&self) -> bool {
        self.names.len() < MAX_LISTED
    }

    /// Counts one more name; `name` is called only while the list is not
    /// full.
    fn add(&mut self, name: impl FnOnce() -> Option<String>) {
        self.total = self.total.saturating_add(1);
        if self.wants_more()
            && let Some(name) = name().filter(|name| !name.is_empty())
        {
            self.names.push(name);
        }
    }

    /// "a, b, c", or "a, b and 3 more".
    fn text(&self) -> Option<String> {
        if self.names.is_empty() {
            return None;
        }
        let text = self.names.join(", ");
        let more = self.total.saturating_sub(self.names.len());
        if more > 0 {
            // Translators: {names} is a comma-separated list of file names; the list is
            // shortened and {n} is the number of names left out.
            return Some(
                ngettext("{names} and one more", "{names} and {n} more", more as u64)
                    .fill(&[("names", &text)]),
            );
        }
        Some(text)
    }

    fn push_to(&self, group: &mut MetadataGroup, key: &'static str, label: &'static str) {
        if let Some(text) = self.text() {
            group.push(key, label, MetadataValue::Text(text));
        }
    }
}

fn push_static(group: &mut MetadataGroup, key: &'static str, label: &'static str, text: &str) {
    group.push(key, label, MetadataValue::Text(gettext(text)));
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn align_up(value: u64, align: u64) -> Option<u64> {
    let mask = align.checked_sub(1)?;
    Some(value.checked_add(mask)? & !mask)
}

// ---- ELF --------------------------------------------------------------------

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_NOTE: u32 = 4;
const SHT_SYMTAB: u32 = 2;
const SHT_STRTAB: u32 = 3;
const SHT_DYNAMIC: u32 = 6;
const SHT_NOTE: u32 = 7;
const DT_NEEDED: u64 = 1;
const DT_STRTAB: u64 = 5;
const DT_STRSZ: u64 = 10;
const DT_SONAME: u64 = 14;
const DT_RPATH: u64 = 15;
const DT_RUNPATH: u64 = 29;
const DT_FLAGS_1: u64 = 0x6fff_fffb;
const DF_1_PIE: u64 = 0x0800_0000;
const NT_GNU_BUILD_ID: u32 = 3;
/// The largest dynamic section, string table or note area read.
const MAX_TABLE_BYTES: u64 = 256 * 1024;
/// The largest note segment or section read.
const MAX_NOTE_BYTES: u64 = 64 * 1024;
/// The most note segments or sections searched for the build ID.
const MAX_NOTE_AREAS: usize = 16;

#[derive(Clone, Copy)]
struct Segment {
    kind: u32,
    offset: u64,
    vaddr: u64,
    filesz: u64,
    align: u64,
}

#[derive(Clone, Copy)]
struct Section {
    kind: u32,
    addr: u64,
    offset: u64,
    size: u64,
    link: u32,
}

#[derive(Default)]
struct Dynamic {
    present: bool,
    needed: Vec<u64>,
    needed_total: usize,
    soname: Option<u64>,
    rpath: Option<u64>,
    runpath: Option<u64>,
    strtab: Option<u64>,
    strsz: Option<u64>,
    flags_1: u64,
}

struct Elf {
    endian: Endian,
    wide: bool,
}

fn elf(reader: &mut Reader<'_, '_>) -> Vec<MetadataGroup> {
    let mut general = MetadataGroup::new(n_!("General"));
    push_static(&mut general, "executable.format", n_!("Format"), "ELF");
    let Some(head) = reader.read(0, 64) else {
        return vec![general];
    };
    let (wide, little) = match (head.get(4), head.get(5)) {
        (Some(1), Some(1)) => (false, true),
        (Some(1), Some(2)) => (false, false),
        (Some(2), Some(1)) => (true, true),
        (Some(2), Some(2)) => (true, false),
        _ => return vec![general],
    };
    let elf = Elf {
        endian: Endian { little },
        wide,
    };
    let e = elf.endian;
    let e_type = e.u16(&head, 16);
    let machine = e.u16(&head, 18);
    let os_abi = head.get(7).copied();
    let (phoff, shoff) = if wide {
        (e.u64(&head, 32), e.u64(&head, 40))
    } else {
        (
            e.u32(&head, 28).map(u64::from),
            e.u32(&head, 32).map(u64::from),
        )
    };
    let base = if wide { 52 } else { 40 };
    let phentsize = e.u16(&head, base + 2);
    let phnum = e.u16(&head, base + 4);
    let shentsize = e.u16(&head, base + 6);
    let shnum = e.u16(&head, base + 8);

    let sections = match (shoff, shentsize, shnum) {
        (Some(off), Some(size), Some(num)) => elf.sections(reader, off, size, num),
        _ => Vec::new(),
    };
    let segments = match (phoff, phentsize, phnum) {
        (Some(off), Some(size), Some(num)) => elf.segments(reader, off, size, num),
        _ => Vec::new(),
    };
    let interpreter = segments
        .iter()
        .find(|segment| segment.kind == PT_INTERP)
        .and_then(|segment| reader.read(segment.offset, segment.filesz.min(MAX_STRING)))
        .map(|bytes| c_string(&bytes))
        .filter(|text| !text.is_empty());
    let dynamic = elf.dynamic(reader, &segments, &sections);
    let build_id = elf.build_id(reader, &segments, &sections);

    let pie = dynamic.flags_1 & DF_1_PIE != 0;
    let kind = match e_type {
        Some(1) => Some(n_!("Object file")),
        Some(2) => Some(n_!("Executable")),
        Some(3) if pie || (interpreter.is_some() && dynamic.soname.is_none()) => {
            Some("Position-independent executable")
        }
        Some(3) => Some(n_!("Shared library")),
        Some(4) => Some(n_!("Core dump")),
        _ => None,
    };
    if let Some(kind) = kind {
        push_static(&mut general, "executable.type", n_!("Type"), kind);
    }
    if let Some(name) = machine.and_then(elf_machine) {
        push_static(
            &mut general,
            "executable.architecture",
            n_!("Architecture"),
            name,
        );
    } else if let Some(code) = machine.filter(|&code| code != 0) {
        general.push_text(
            "executable.architecture",
            n_!("Architecture"),
            // Translators: {code} is a numeric machine code.
            &gettext("Unknown ({code})").fill(&[("code", &code)]),
        );
    }
    let bits = if wide { n_!("64-bit") } else { n_!("32-bit") };
    push_static(&mut general, "executable.bits", n_!("Word size"), bits);
    push_static(
        &mut general,
        "executable.byte_order",
        n_!("Byte order"),
        e.name(),
    );
    if let Some(abi) = os_abi.map(elf_os_abi) {
        general.push_text("executable.os_abi", n_!("OS ABI"), &abi);
    }
    if let Some(id) = build_id {
        general.push_text("executable.build_id", n_!("Build ID"), &id);
    }
    let linked = matches!(e_type, Some(2 | 3));
    if linked && shoff.is_some_and(|off| off != 0) && !sections.is_empty() {
        let stripped = !sections.iter().any(|section| section.kind == SHT_SYMTAB);
        let text = if stripped { n_!("Yes") } else { n_!("No") };
        push_static(&mut general, "executable.stripped", n_!("Stripped"), text);
    } else if linked && shoff == Some(0) {
        push_static(
            &mut general,
            "executable.stripped",
            n_!("Stripped"),
            n_!("Yes"),
        );
    }

    let mut linking = MetadataGroup::new(n_!("Linking"));
    if linked {
        let has_dynamic = dynamic.present || segments.iter().any(|s| s.kind == PT_DYNAMIC);
        let mode = match (has_dynamic, interpreter.is_some()) {
            (true, false) if pie => n_!("Static, position-independent"),
            (false, false) => n_!("Static"),
            _ => n_!("Dynamic"),
        };
        push_static(&mut linking, "executable.linking", n_!("Linking"), mode);
    }
    if let Some(interpreter) = &interpreter {
        linking.push_text("executable.interpreter", n_!("Interpreter"), interpreter);
    }
    let strings = Elf::dynamic_strings(reader, &dynamic, &segments, &sections);
    let mut needed = NameList::default();
    for &index in &dynamic.needed {
        needed.add(|| table_string(&strings, index));
    }
    needed.total = needed.total.max(dynamic.needed_total);
    needed.push_to(&mut linking, "executable.libraries", n_!("Libraries"));
    for (index, key, label) in [
        (
            dynamic.soname,
            "executable.soname",
            n_!("Library name (SONAME)"),
        ),
        (
            dynamic.rpath,
            "executable.rpath",
            n_!("Library path (RPATH)"),
        ),
        (
            dynamic.runpath,
            "executable.runpath",
            n_!("Library path (RUNPATH)"),
        ),
    ] {
        if let Some(text) = index.and_then(|index| table_string(&strings, index)) {
            linking.push_text(key, label, &text);
        }
    }
    vec![general, linking]
}

impl Elf {
    fn segments(
        &self,
        reader: &mut Reader<'_, '_>,
        offset: u64,
        entry_size: u16,
        count: u16,
    ) -> Vec<Segment> {
        let need = if self.wide { 56 } else { 32 };
        if offset == 0 || usize::from(entry_size) < need {
            return Vec::new();
        }
        let count = usize::from(count).min(MAX_ENTRIES);
        let total = u64::from(entry_size).saturating_mul(count as u64);
        let Some(table) = reader.read(offset, total) else {
            return Vec::new();
        };
        let e = self.endian;
        table
            .chunks_exact(usize::from(entry_size))
            .filter_map(|entry| {
                let kind = e.u32(entry, 0)?;
                Some(if self.wide {
                    Segment {
                        kind,
                        offset: e.u64(entry, 8)?,
                        vaddr: e.u64(entry, 16)?,
                        filesz: e.u64(entry, 32)?,
                        align: e.u64(entry, 48)?,
                    }
                } else {
                    Segment {
                        kind,
                        offset: e.u32(entry, 4)?.into(),
                        vaddr: e.u32(entry, 8)?.into(),
                        filesz: e.u32(entry, 16)?.into(),
                        align: e.u32(entry, 28)?.into(),
                    }
                })
            })
            .collect()
    }

    fn sections(
        &self,
        reader: &mut Reader<'_, '_>,
        offset: u64,
        entry_size: u16,
        count: u16,
    ) -> Vec<Section> {
        let need = if self.wide { 64 } else { 40 };
        if offset == 0 || usize::from(entry_size) < need {
            return Vec::new();
        }
        let size = u64::from(entry_size);
        let count = if count == 0 {
            // Extended numbering: the count is in section 0's size.
            reader
                .read(offset, size)
                .and_then(|first| self.section(&first))
                .map_or(0, |first| first.size)
        } else {
            u64::from(count)
        };
        let count = count.min(MAX_ENTRIES as u64);
        let Some(table) = reader.read(offset, size.saturating_mul(count)) else {
            return Vec::new();
        };
        table
            .chunks_exact(usize::from(entry_size))
            .filter_map(|entry| self.section(entry))
            .collect()
    }

    fn section(&self, entry: &[u8]) -> Option<Section> {
        let e = self.endian;
        Some(if self.wide {
            Section {
                kind: e.u32(entry, 4)?,
                addr: e.u64(entry, 16)?,
                offset: e.u64(entry, 24)?,
                size: e.u64(entry, 32)?,
                link: e.u32(entry, 40)?,
            }
        } else {
            Section {
                kind: e.u32(entry, 4)?,
                addr: e.u32(entry, 12)?.into(),
                offset: e.u32(entry, 16)?.into(),
                size: e.u32(entry, 20)?.into(),
                link: e.u32(entry, 24)?,
            }
        })
    }

    fn dynamic(
        &self,
        reader: &mut Reader<'_, '_>,
        segments: &[Segment],
        sections: &[Section],
    ) -> Dynamic {
        let mut dynamic = Dynamic::default();
        let area = segments
            .iter()
            .find(|segment| segment.kind == PT_DYNAMIC)
            .map(|segment| (segment.offset, segment.filesz))
            .or_else(|| {
                sections
                    .iter()
                    .find(|section| section.kind == SHT_DYNAMIC)
                    .map(|section| (section.offset, section.size))
            });
        let Some((offset, size)) = area else {
            return dynamic;
        };
        let Some(table) = reader.read(offset, size.min(MAX_TABLE_BYTES)) else {
            return dynamic;
        };
        dynamic.present = true;
        let e = self.endian;
        let entry = if self.wide { 16 } else { 8 };
        for item in table.chunks_exact(entry).take(MAX_ENTRIES) {
            let (Some(tag), Some(value)) = (
                e.word(item, 0, self.wide),
                e.word(item, entry / 2, self.wide),
            ) else {
                break;
            };
            match tag {
                0 => break,
                DT_NEEDED => {
                    dynamic.needed_total += 1;
                    if dynamic.needed.len() < MAX_LISTED {
                        dynamic.needed.push(value);
                    }
                }
                DT_STRTAB => dynamic.strtab = Some(value),
                DT_STRSZ => dynamic.strsz = Some(value),
                DT_SONAME => dynamic.soname = Some(value),
                DT_RPATH => dynamic.rpath = Some(value),
                DT_RUNPATH => dynamic.runpath = Some(value),
                DT_FLAGS_1 => dynamic.flags_1 = value,
                _ => {}
            }
        }
        dynamic
    }

    /// The dynamic string table: located by its address through the loaded
    /// segments, else through the dynamic section's linked section.
    fn dynamic_strings(
        reader: &mut Reader<'_, '_>,
        dynamic: &Dynamic,
        segments: &[Segment],
        sections: &[Section],
    ) -> Vec<u8> {
        let wanted = !dynamic.needed.is_empty()
            || dynamic.soname.is_some()
            || dynamic.rpath.is_some()
            || dynamic.runpath.is_some();
        if !wanted {
            return Vec::new();
        }
        let by_address = dynamic.strtab.and_then(|addr| {
            sections
                .iter()
                .find(|section| section.kind == SHT_STRTAB && section.addr == addr && addr != 0)
                .map(|section| section.offset)
                .or_else(|| {
                    segments.iter().find_map(|segment| {
                        let delta = addr.checked_sub(segment.vaddr)?;
                        (segment.kind == PT_LOAD && delta < segment.filesz)
                            .then(|| segment.offset.checked_add(delta))
                            .flatten()
                    })
                })
        });
        let by_link = || {
            let dynamic = sections.iter().find(|s| s.kind == SHT_DYNAMIC)?;
            let linked = sections.get(usize::try_from(dynamic.link).ok()?)?;
            Some(linked.offset)
        };
        let Some(offset) = by_address.or_else(by_link) else {
            return Vec::new();
        };
        let size = dynamic
            .strsz
            .unwrap_or(MAX_TABLE_BYTES)
            .min(MAX_TABLE_BYTES);
        reader.read(offset, size).unwrap_or_default()
    }

    /// The GNU build ID from the note segments, else the note sections.
    fn build_id(
        &self,
        reader: &mut Reader<'_, '_>,
        segments: &[Segment],
        sections: &[Section],
    ) -> Option<String> {
        let mut areas: Vec<(u64, u64, u64)> = segments
            .iter()
            .filter(|segment| segment.kind == PT_NOTE)
            .map(|segment| (segment.offset, segment.filesz, segment.align))
            .take(MAX_NOTE_AREAS)
            .collect();
        if areas.is_empty() {
            areas = sections
                .iter()
                .filter(|section| section.kind == SHT_NOTE)
                .map(|section| (section.offset, section.size, 4))
                .take(MAX_NOTE_AREAS)
                .collect();
        }
        for (offset, size, align) in areas {
            let Some(notes) = reader.read(offset, size.min(MAX_NOTE_BYTES)) else {
                continue;
            };
            if let Some(id) = self.find_build_id(&notes, if align == 8 { 8 } else { 4 }) {
                return Some(id);
            }
        }
        None
    }

    fn find_build_id(&self, notes: &[u8], align: u64) -> Option<String> {
        let e = self.endian;
        let len = notes.len() as u64;
        let mut pos: u64 = 0;
        for _ in 0..MAX_ENTRIES {
            let at = usize::try_from(pos).ok()?;
            let name_size = e.u32(notes, at)?;
            let desc_size = e.u32(notes, at.checked_add(4)?)?;
            let kind = e.u32(notes, at.checked_add(8)?)?;
            let name_start = pos.checked_add(12)?;
            let desc_start = align_up(name_start.checked_add(name_size.into())?, align)?;
            let desc_end = desc_start.checked_add(desc_size.into())?;
            if desc_end > len {
                return None;
            }
            let name_end = name_start + u64::from(name_size);
            let name =
                notes.get(usize::try_from(name_start).ok()?..usize::try_from(name_end).ok()?)?;
            if kind == NT_GNU_BUILD_ID && name == b"GNU\0" && desc_size > 0 {
                let desc = notes
                    .get(usize::try_from(desc_start).ok()?..usize::try_from(desc_end).ok()?)?;
                return Some(hex(&desc[..desc.len().min(64)]));
            }
            pos = align_up(desc_end, align)?;
        }
        None
    }
}

fn elf_machine(code: u16) -> Option<&'static str> {
    Some(match code {
        2 => "SPARC",
        3 => "x86",
        4 => "Motorola 68000",
        8 => "MIPS",
        20 => "PowerPC",
        21 => "PowerPC 64-bit",
        22 => "IBM S/390",
        40 => "ARM",
        42 => "SuperH",
        43 => "SPARC V9",
        50 => "IA-64",
        62 => "x86-64",
        183 => "AArch64",
        224 => "AMD GPU",
        243 => "RISC-V",
        247 => "eBPF",
        258 => "LoongArch",
        _ => return None,
    })
}

fn elf_os_abi(code: u8) -> String {
    let name = match code {
        0 => "System V",
        1 => "HP-UX",
        2 => "NetBSD",
        3 => "Linux (GNU)",
        6 => "Solaris",
        7 => "AIX",
        8 => "IRIX",
        9 => "FreeBSD",
        12 => "OpenBSD",
        97 => "ARM",
        255 => n_!("Standalone"),
        // Translators: {code} is a numeric OS ABI code.
        other => return gettext("Unknown ({code})").fill(&[("code", &other)]),
    };
    gettext(name)
}
