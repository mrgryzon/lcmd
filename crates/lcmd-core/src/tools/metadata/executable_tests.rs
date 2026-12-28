//! Tests of the executable parsers (ELF, PE/COFF, Mach-O) and the `#!`
//! interpreter of scripts. Fixtures are built byte by byte here.

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use proptest::prelude::*;

use super::*;

fn run(bytes: &[u8], name: &str) -> Option<Metadata> {
    extract(Cursor::new(bytes), name, &MetadataLimits::default()).expect("in-memory read")
}

fn text_of(metadata: &Metadata, key: &str) -> String {
    metadata
        .field(key)
        .unwrap_or_else(|| panic!("missing {key} in {metadata:#?}"))
        .value
        .display(|bytes| format!("{bytes} B"))
}

fn has(metadata: &Metadata, key: &str) -> bool {
    metadata.field(key).is_some()
}

/// Writes integers in one byte order into a buffer that grows as needed.
struct Out {
    buf: Vec<u8>,
    little: bool,
}

impl Out {
    fn new(little: bool) -> Self {
        Self {
            buf: Vec::new(),
            little,
        }
    }

    fn put(&mut self, at: usize, bytes: &[u8]) {
        if self.buf.len() < at + bytes.len() {
            self.buf.resize(at + bytes.len(), 0);
        }
        self.buf[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn u16(&mut self, at: usize, value: u16) {
        let bytes = if self.little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        };
        self.put(at, &bytes);
    }

    fn u32(&mut self, at: usize, value: u32) {
        let bytes = if self.little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        };
        self.put(at, &bytes);
    }

    fn u64(&mut self, at: usize, value: u64) {
        let bytes = if self.little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        };
        self.put(at, &bytes);
    }

    fn word(&mut self, at: usize, value: u64, wide: bool) {
        if wide {
            self.u64(at, value);
        } else {
            self.u32(at, u32::try_from(value).unwrap());
        }
    }
}

fn align(value: usize, to: usize) -> usize {
    value.div_ceil(to) * to
}

// ---- ELF builder ------------------------------------------------------------

#[derive(Clone)]
struct ElfSpec {
    wide: bool,
    little: bool,
    e_type: u16,
    machine: u16,
    os_abi: u8,
    interp: Option<&'static str>,
    needed: Vec<String>,
    soname: Option<&'static str>,
    runpath: Option<&'static str>,
    pie: bool,
    build_id: bool,
    sections: bool,
    symtab: bool,
}

impl ElfSpec {
    fn executable(wide: bool, little: bool) -> Self {
        Self {
            wide,
            little,
            e_type: 3,
            machine: 62,
            os_abi: 0,
            interp: Some("/lib64/ld-linux-x86-64.so.2"),
            needed: vec!["libc.so.6".to_owned(), "libm.so.6".to_owned()],
            soname: None,
            runpath: Some("$ORIGIN/../lib"),
            pie: true,
            build_id: true,
            sections: true,
            symtab: false,
        }
    }
}

const ELF_BASE: u64 = 0x40_0000;

#[allow(clippy::too_many_lines)]
fn elf(spec: &ElfSpec) -> Vec<u8> {
    let wide = spec.wide;
    let (ehsize, phent, shent, dent) = if wide {
        (64, 56, 64, 16)
    } else {
        (52, 32, 40, 8)
    };
    let mut dynstr = vec![0_u8];
    let mut add_string = |text: &str| {
        let index = dynstr.len() as u64;
        dynstr.extend_from_slice(text.as_bytes());
        dynstr.push(0);
        index
    };
    let mut dynamic: Vec<(u64, u64)> = spec
        .needed
        .iter()
        .map(|name| (1, add_string(name)))
        .collect();
    if let Some(soname) = spec.soname {
        dynamic.push((14, add_string(soname)));
    }
    if let Some(runpath) = spec.runpath {
        dynamic.push((29, add_string(runpath)));
    }
    if spec.pie {
        dynamic.push((0x6fff_fffb, 0x0800_0000));
    }
    let has_dynamic = !dynamic.is_empty();
    let phnum = 1
        + usize::from(spec.interp.is_some())
        + usize::from(has_dynamic)
        + usize::from(spec.build_id);
    let mut pos = ehsize + phnum * phent;
    let interp_off = pos;
    pos = align(pos + spec.interp.map_or(0, |text| text.len() + 1), 8);
    let dynstr_off = pos;
    pos = align(pos + dynstr.len(), 8);
    if has_dynamic {
        dynamic.push((5, ELF_BASE + dynstr_off as u64));
        dynamic.push((10, dynstr.len() as u64));
    }
    let dyn_off = pos;
    pos += (dynamic.len() + 1) * dent;
    let note_off = pos;
    let mut note = Out::new(spec.little);
    note.u32(0, 4);
    note.u32(4, 20);
    note.u32(8, 3);
    note.put(12, b"GNU\0");
    note.put(16, &(1..=20).collect::<Vec<u8>>());
    pos += note.buf.len();
    let sh_off = align(pos, 8);
    let nsh = 4 + usize::from(spec.symtab);
    let total = if spec.sections {
        sh_off + nsh * shent
    } else {
        sh_off
    };

    let mut out = Out::new(spec.little);
    out.put(0, b"\x7fELF");
    out.put(
        4,
        &[
            if wide { 2 } else { 1 },
            if spec.little { 1 } else { 2 },
            1,
            spec.os_abi,
        ],
    );
    out.u16(16, spec.e_type);
    out.u16(18, spec.machine);
    out.u32(20, 1);
    let (ph_at, sh_at, base) = if wide { (32, 40, 52) } else { (28, 32, 40) };
    out.word(ph_at, ehsize as u64, wide);
    out.word(sh_at, if spec.sections { sh_off as u64 } else { 0 }, wide);
    out.u16(base, u16::try_from(ehsize).unwrap());
    out.u16(base + 2, u16::try_from(phent).unwrap());
    out.u16(base + 4, u16::try_from(phnum).unwrap());
    out.u16(base + 6, u16::try_from(shent).unwrap());
    out.u16(
        base + 8,
        if spec.sections {
            u16::try_from(nsh).unwrap()
        } else {
            0
        },
    );

    let mut segments = vec![(1_u32, 0_usize, total, 0x1000_u64)];
    if let Some(interp) = spec.interp {
        segments.push((3, interp_off, interp.len() + 1, 1));
        out.put(interp_off, interp.as_bytes());
    }
    if has_dynamic {
        segments.push((2, dyn_off, (dynamic.len() + 1) * dent, 8));
    }
    if spec.build_id {
        segments.push((4, note_off, note.buf.len(), 4));
    }
    for (index, (kind, offset, size, alignment)) in segments.into_iter().enumerate() {
        let at = ehsize + index * phent;
        out.u32(at, kind);
        let vaddr = ELF_BASE + offset as u64;
        if wide {
            out.u64(at + 8, offset as u64);
            out.u64(at + 16, vaddr);
            out.u64(at + 32, size as u64);
            out.u64(at + 40, size as u64);
            out.u64(at + 48, alignment);
        } else {
            out.u32(at + 4, u32::try_from(offset).unwrap());
            out.u32(at + 8, u32::try_from(vaddr).unwrap());
            out.u32(at + 16, u32::try_from(size).unwrap());
            out.u32(at + 20, u32::try_from(size).unwrap());
            out.u32(at + 28, u32::try_from(alignment).unwrap());
        }
    }
    out.put(dynstr_off, &dynstr);
    for (index, (tag, value)) in dynamic.iter().enumerate() {
        out.word(dyn_off + index * dent, *tag, wide);
        out.word(dyn_off + index * dent + dent / 2, *value, wide);
    }
    if spec.build_id {
        out.put(note_off, &note.buf);
    }
    if spec.sections {
        let mut sections = vec![
            (0_u32, 0_usize, 0_usize, 0_u32),
            (3, dynstr_off, dynstr.len(), 0),
            (
                if has_dynamic { 6 } else { 0 },
                dyn_off,
                (dynamic.len() + 1) * dent,
                1,
            ),
            (7, note_off, note.buf.len(), 0),
        ];
        if spec.symtab {
            sections.push((2, 0, 0, 0));
        }
        for (index, (kind, offset, size, link)) in sections.into_iter().enumerate() {
            let at = sh_off + index * shent;
            out.u32(at + 4, kind);
            let addr = if kind == 0 {
                0
            } else {
                ELF_BASE + offset as u64
            };
            if wide {
                out.u64(at + 16, addr);
                out.u64(at + 24, offset as u64);
                out.u64(at + 32, size as u64);
                out.u32(at + 40, link);
            } else {
                out.u32(at + 12, u32::try_from(addr).unwrap());
                out.u32(at + 16, u32::try_from(offset).unwrap());
                out.u32(at + 20, u32::try_from(size).unwrap());
                out.u32(at + 24, link);
            }
        }
    }
    out.buf.resize(total, 0);
    out.buf
}

#[test]
fn elf_reports_every_bitness_and_byte_order() {
    for wide in [false, true] {
        for little in [false, true] {
            let metadata = run(&elf(&ElfSpec::executable(wide, little)), "tool").unwrap();
            let case = format!("wide {wide}, little {little}");
            assert_eq!(metadata.kind, MetadataKind::Executable, "{case}");
            assert_eq!(text_of(&metadata, "executable.format"), "ELF");
            assert_eq!(
                text_of(&metadata, "executable.type"),
                "Position-independent executable",
                "{case}"
            );
            assert_eq!(text_of(&metadata, "executable.architecture"), "x86-64");
            assert_eq!(
                text_of(&metadata, "executable.bits"),
                if wide { "64-bit" } else { "32-bit" }
            );
            assert_eq!(
                text_of(&metadata, "executable.byte_order"),
                if little {
                    "Little-endian"
                } else {
                    "Big-endian"
                }
            );
            assert_eq!(text_of(&metadata, "executable.os_abi"), "System V");
            assert_eq!(
                text_of(&metadata, "executable.build_id"),
                "0102030405060708090a0b0c0d0e0f1011121314",
                "{case}"
            );
            assert_eq!(text_of(&metadata, "executable.stripped"), "Yes");
            assert_eq!(text_of(&metadata, "executable.linking"), "Dynamic");
            assert_eq!(
                text_of(&metadata, "executable.interpreter"),
                "/lib64/ld-linux-x86-64.so.2"
            );
            assert_eq!(
                text_of(&metadata, "executable.libraries"),
                "libc.so.6, libm.so.6",
                "{case}"
            );
            assert_eq!(text_of(&metadata, "executable.runpath"), "$ORIGIN/../lib");
            let titles: Vec<_> = metadata
                .groups
                .iter()
                .map(|group| group.title.as_ref())
                .collect();
            assert_eq!(titles, ["General", "Linking"]);
        }
    }
}

#[test]
fn elf_types_and_linking() {
    let library = ElfSpec {
        interp: None,
        pie: false,
        soname: Some("libfoo.so.1"),
        symtab: true,
        machine: 183,
        os_abi: 3,
        ..ElfSpec::executable(true, true)
    };
    let metadata = run(&elf(&library), "libfoo.so.1").unwrap();
    assert_eq!(text_of(&metadata, "executable.type"), "Shared library");
    assert_eq!(text_of(&metadata, "executable.architecture"), "AArch64");
    assert_eq!(text_of(&metadata, "executable.os_abi"), "Linux (GNU)");
    assert_eq!(text_of(&metadata, "executable.soname"), "libfoo.so.1");
    assert_eq!(text_of(&metadata, "executable.stripped"), "No");
    assert_eq!(text_of(&metadata, "executable.linking"), "Dynamic");

    let fixed = ElfSpec {
        e_type: 2,
        interp: None,
        needed: Vec::new(),
        runpath: None,
        pie: false,
        machine: 243,
        ..ElfSpec::executable(true, true)
    };
    let metadata = run(&elf(&fixed), "busybox").unwrap();
    assert_eq!(text_of(&metadata, "executable.type"), "Executable");
    assert_eq!(text_of(&metadata, "executable.architecture"), "RISC-V");
    assert_eq!(text_of(&metadata, "executable.linking"), "Static");
    assert!(!has(&metadata, "executable.interpreter"));

    let static_pie = ElfSpec {
        interp: None,
        needed: Vec::new(),
        runpath: None,
        ..ElfSpec::executable(true, true)
    };
    let metadata = run(&elf(&static_pie), "a").unwrap();
    assert_eq!(
        text_of(&metadata, "executable.type"),
        "Position-independent executable"
    );
    assert_eq!(
        text_of(&metadata, "executable.linking"),
        "Static, position-independent"
    );

    for (e_type, kind) in [(1, "Object file"), (4, "Core dump")] {
        let spec = ElfSpec {
            e_type,
            ..ElfSpec::executable(false, true)
        };
        let metadata = run(&elf(&spec), "a.o").unwrap();
        assert_eq!(text_of(&metadata, "executable.type"), kind);
        assert!(!has(&metadata, "executable.linking"));
        assert!(!has(&metadata, "executable.stripped"));
    }
}

#[test]
fn elf_without_section_headers_uses_the_segments() {
    let spec = ElfSpec {
        sections: false,
        machine: 3,
        ..ElfSpec::executable(false, true)
    };
    let metadata = run(&elf(&spec), "a").unwrap();
    assert_eq!(text_of(&metadata, "executable.architecture"), "x86");
    assert_eq!(
        text_of(&metadata, "executable.libraries"),
        "libc.so.6, libm.so.6"
    );
    assert_eq!(text_of(&metadata, "executable.stripped"), "Yes");
    assert!(has(&metadata, "executable.build_id"));
}

#[test]
fn long_library_lists_are_shortened() {
    let spec = ElfSpec {
        needed: (0..40).map(|index| format!("lib{index}.so")).collect(),
        ..ElfSpec::executable(true, true)
    };
    let libraries = text_of(&run(&elf(&spec), "a").unwrap(), "executable.libraries");
    assert!(libraries.starts_with("lib0.so, lib1.so, "), "{libraries}");
    assert!(libraries.ends_with("lib15.so and 24 more"), "{libraries}");
}

#[test]
fn the_test_binary_itself_is_described() {
    let path = std::env::current_exe().unwrap();
    let metadata = extract_path(&path, &MetadataLimits::default())
        .unwrap()
        .expect("metadata of the test binary");
    assert_eq!(metadata.kind, MetadataKind::Executable);
    let expected = if cfg!(target_os = "windows") {
        "PE32+"
    } else if cfg!(target_os = "macos") {
        "Mach-O"
    } else {
        "ELF"
    };
    assert_eq!(text_of(&metadata, "executable.format"), expected);
    let architecture = text_of(&metadata, "executable.architecture");
    if cfg!(target_arch = "x86_64") {
        assert!(architecture.starts_with("x86-64"), "{architecture}");
    } else if cfg!(target_arch = "aarch64") {
        assert!(
            ["AArch64", "ARM64"]
                .iter()
                .any(|name| architecture.starts_with(name)),
            "{architecture}"
        );
    }
    if cfg!(all(target_os = "linux", target_env = "gnu")) {
        assert_eq!(text_of(&metadata, "executable.linking"), "Dynamic");
        assert!(text_of(&metadata, "executable.interpreter").contains("ld-linux"));
        assert!(text_of(&metadata, "executable.libraries").contains("libc.so"));
        assert_eq!(text_of(&metadata, "executable.bits"), "64-bit");
    }
}

// ---- PE builder -------------------------------------------------------------

struct PeSpec {
    wide: bool,
    machine: u16,
    dll: bool,
    subsystem: u16,
    timestamp: u32,
    imports: Vec<&'static str>,
    version: bool,
    clr: bool,
}

impl PeSpec {
    fn gui(wide: bool) -> Self {
        Self {
            wide,
            machine: if wide { 0x8664 } else { 0x014c },
            dll: false,
            subsystem: 2,
            timestamp: 1_700_000_000,
            imports: vec!["KERNEL32.dll", "USER32.dll"],
            version: true,
            clr: false,
        }
    }
}

const PE_VA: usize = 0x1000;
const PE_RAW: usize = 0x400;

fn utf16z(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// A `VS_VERSIONINFO`-style block.
fn vs_block(key: &str, value: &[u8], text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0_u8; 6];
    out.extend(utf16z(key));
    out.resize(align(out.len(), 4), 0);
    out.extend_from_slice(value);
    for child in children {
        out.resize(align(out.len(), 4), 0);
        out.extend_from_slice(child);
    }
    let value_length = if text { value.len() / 2 } else { value.len() };
    let length = u16::try_from(out.len()).unwrap();
    out[0..2].copy_from_slice(&length.to_le_bytes());
    out[2..4].copy_from_slice(&u16::try_from(value_length).unwrap().to_le_bytes());
    out[4..6].copy_from_slice(&u16::from(text).to_le_bytes());
    out
}

fn version_info() -> Vec<u8> {
    let strings: Vec<Vec<u8>> = [
        ("CompanyName", "Example Corp."),
        ("FileDescription", "Example tool"),
        ("FileVersion", "1.2.3.4"),
        ("LegalCopyright", "© 2026 Example"),
        ("OriginalFilename", "tool.exe"),
        ("ProductName", "Example suite"),
    ]
    .iter()
    .map(|(key, value)| vs_block(key, &utf16z(value), true, &[]))
    .collect();
    let table = vs_block("040904B0", &[], true, &strings);
    let string_info = vs_block("StringFileInfo", &[], true, &[table]);
    let var = vs_block("Translation", &[0x09, 0x04, 0xB0, 0x04], false, &[]);
    let var_info = vs_block("VarFileInfo", &[], true, &[var]);
    let mut fixed = Out::new(true);
    fixed.u32(0, 0xFEEF_04BD);
    fixed.u32(4, 0x0001_0000);
    fixed.u32(8, 0x0001_0002);
    fixed.u32(12, 0x0003_0004);
    fixed.u32(16, 0x0005_0006);
    fixed.u32(20, 0x0007_0008);
    fixed.put(48, &[0; 4]);
    vs_block(
        "VS_VERSION_INFO",
        &fixed.buf,
        false,
        &[string_info, var_info],
    )
}

/// Resource directories type 16 → name 1 → language 0x409 → the data entry.
fn resources(section: &mut Out, at: usize, data: &[u8]) {
    let dir = |section: &mut Out, offset: usize, id: u32, target: u32| {
        section.u16(at + offset + 14, 1);
        section.u32(at + offset + 16, id);
        section.u32(at + offset + 20, target);
    };
    dir(section, 0, 16, 0x8000_0018);
    dir(section, 0x18, 1, 0x8000_0030);
    dir(section, 0x30, 0x409, 0x48);
    let data_at = at + 0x58;
    section.u32(at + 0x48, u32::try_from(PE_VA + data_at).unwrap());
    section.u32(at + 0x4C, u32::try_from(data.len()).unwrap());
    section.put(data_at, data);
}

fn pe(spec: &PeSpec) -> Vec<u8> {
    // The section's contents.
    let mut section = Out::new(true);
    let rva = |offset: usize| u32::try_from(PE_VA + offset).unwrap();
    let mut pos = (spec.imports.len() + 1) * 20;
    for (index, name) in spec.imports.iter().enumerate() {
        section.u32(index * 20 + 12, rva(pos));
        section.put(pos, name.as_bytes());
        pos += name.len() + 1;
    }
    let imports = (rva(0), u32::try_from(pos).unwrap());
    pos = align(pos, 8);
    let mut clr = None;
    if spec.clr {
        section.u32(pos, 72);
        section.u32(pos + 8, rva(pos + 72));
        section.u32(pos + 12, 32);
        section.put(pos + 72, b"BSJB");
        section.u32(pos + 72 + 12, 12);
        section.put(pos + 72 + 16, b"v4.0.30319\0\0");
        clr = Some((rva(pos), 72));
        pos = align(pos + 72 + 28, 8);
    }
    let mut resource = None;
    if spec.version {
        let data = version_info();
        resources(&mut section, pos, &data);
        resource = Some((rva(pos), u32::try_from(0x58 + data.len()).unwrap()));
        pos += 0x58 + data.len();
    }
    section.buf.resize(align(pos.max(1), 0x200), 0);

    let mut out = Out::new(true);
    out.put(0, b"MZ");
    out.u32(0x3C, 0x80);
    out.put(0x80, b"PE\0\0");
    let opt_size: u16 = if spec.wide { 240 } else { 224 };
    out.u16(0x84, spec.machine);
    out.u16(0x86, 1);
    out.u32(0x88, spec.timestamp);
    out.u16(0x94, opt_size);
    out.u16(0x96, 0x0002 | if spec.dll { 0x2000 } else { 0 });
    let opt = 0x98;
    out.u16(opt, if spec.wide { 0x20b } else { 0x10b });
    out.put(opt + 2, &[14, 38]);
    out.u32(opt + 60, u32::try_from(PE_RAW).unwrap());
    out.u16(opt + 68, spec.subsystem);
    let (count_at, dirs_at) = if spec.wide { (108, 112) } else { (92, 96) };
    out.u32(opt + count_at, 16);
    for (index, dir) in [(1, Some(imports)), (2, resource), (14, clr)] {
        if let Some((rva, size)) = dir {
            out.u32(opt + dirs_at + 8 * index, rva);
            out.u32(opt + dirs_at + 8 * index + 4, size);
        }
    }
    let table = opt + usize::from(opt_size);
    out.put(table, b".rdata\0\0");
    out.u32(table + 8, u32::try_from(pos).unwrap());
    out.u32(table + 12, rva(0));
    out.u32(table + 16, u32::try_from(section.buf.len()).unwrap());
    out.u32(table + 20, u32::try_from(PE_RAW).unwrap());
    out.buf.resize(PE_RAW, 0);
    out.buf.extend_from_slice(&section.buf);
    out.buf
}

#[test]
fn pe_reports_headers_imports_and_version() {
    for wide in [false, true] {
        let metadata = run(&pe(&PeSpec::gui(wide)), "tool.exe").unwrap();
        assert_eq!(metadata.kind, MetadataKind::Executable);
        assert_eq!(
            text_of(&metadata, "executable.format"),
            if wide { "PE32+" } else { "PE32" }
        );
        assert_eq!(text_of(&metadata, "executable.type"), "Executable");
        assert_eq!(
            text_of(&metadata, "executable.architecture"),
            if wide { "x86-64" } else { "x86" }
        );
        assert_eq!(text_of(&metadata, "executable.subsystem"), "Windows GUI");
        assert_eq!(
            text_of(&metadata, "executable.timestamp"),
            "2023-11-14 22:13:20 +00:00"
        );
        assert_eq!(text_of(&metadata, "executable.linker_version"), "14.38");
        assert_eq!(
            text_of(&metadata, "executable.libraries"),
            "KERNEL32.dll, USER32.dll"
        );
        assert_eq!(text_of(&metadata, "version.description"), "Example tool");
        assert_eq!(text_of(&metadata, "version.company"), "Example Corp.");
        assert_eq!(text_of(&metadata, "version.product"), "Example suite");
        assert_eq!(text_of(&metadata, "version.file_version"), "1.2.3.4");
        // Not among the strings: from the fixed part.
        assert_eq!(text_of(&metadata, "version.product_version"), "5.6.7.8");
        assert_eq!(text_of(&metadata, "version.copyright"), "© 2026 Example");
        assert_eq!(text_of(&metadata, "version.original_name"), "tool.exe");
        let titles: Vec<_> = metadata
            .groups
            .iter()
            .map(|group| group.title.as_ref())
            .collect();
        assert_eq!(titles, ["General", "Linking", "Version"]);
        assert!(!has(&metadata, "executable.runtime"));
    }
}

#[test]
fn pe_dlls_drivers_efi_and_dotnet() {
    let dll = PeSpec {
        dll: true,
        subsystem: 3,
        machine: 0xAA64,
        clr: true,
        version: false,
        ..PeSpec::gui(true)
    };
    let metadata = run(&pe(&dll), "lib.dll").unwrap();
    assert_eq!(
        text_of(&metadata, "executable.type"),
        "Dynamic-link library (DLL)"
    );
    assert_eq!(text_of(&metadata, "executable.architecture"), "ARM64");
    assert_eq!(
        text_of(&metadata, "executable.subsystem"),
        "Windows console"
    );
    assert_eq!(
        text_of(&metadata, "executable.runtime"),
        ".NET (v4.0.30319)"
    );
    assert!(metadata.group("Version").is_none());

    let driver = PeSpec {
        subsystem: 1,
        ..PeSpec::gui(true)
    };
    let metadata = run(&pe(&driver), "disk.sys").unwrap();
    assert_eq!(text_of(&metadata, "executable.type"), "Driver");
    assert_eq!(text_of(&metadata, "executable.subsystem"), "Native");

    let efi = PeSpec {
        subsystem: 10,
        imports: Vec::new(),
        timestamp: 0x9C3E_2F1A,
        ..PeSpec::gui(true)
    };
    let metadata = run(&pe(&efi), "BOOTX64.EFI").unwrap();
    assert_eq!(
        text_of(&metadata, "executable.subsystem"),
        "EFI application"
    );
    assert!(!has(&metadata, "executable.libraries"));
    // A hash from a reproducible build, far in the future: not a date.
    assert!(
        text_of(&metadata, "executable.timestamp").starts_with("Not a date (0x9c3e2f1a"),
        "{metadata:#?}"
    );
}

#[test]
fn dos_executables_and_text_starting_with_mz() {
    // An MZ header whose PE offset leads nowhere: no metadata, no panic.
    let mut dos = vec![0_u8; 0x40];
    dos[..2].copy_from_slice(b"MZ");
    dos[0x3C..0x40].copy_from_slice(&0x1000_u32.to_le_bytes());
    assert_eq!(run(&dos, "a.exe"), None);
    let text = run(
        b"MZ is how this text starts, and it goes on for a while.\n",
        "a.txt",
    )
    .unwrap();
    assert_eq!(text.kind, MetadataKind::Text);
}

// ---- Mach-O builder ---------------------------------------------------------

fn load_command(little: bool, wide: bool, cmd: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Out::new(little);
    out.u32(0, cmd);
    out.u32(4, 0);
    out.put(8, payload);
    out.buf
        .resize(align(out.buf.len(), if wide { 8 } else { 4 }), 0);
    let size = u32::try_from(out.buf.len()).unwrap();
    out.u32(4, size);
    out.buf
}

/// A load command whose first field is the offset of a string placed after
/// `fields` 32-bit fields.
fn string_command(little: bool, wide: bool, cmd: u32, fields: usize, text: &str) -> Vec<u8> {
    let mut payload = Out::new(little);
    let offset = 8 + 4 * fields;
    payload.u32(0, u32::try_from(offset).unwrap());
    payload.put(4 * fields, text.as_bytes());
    payload.buf.push(0);
    load_command(little, wide, cmd, &payload.buf)
}

fn macho(little: bool, wide: bool, cpu: u32, subtype: u32, file_type: u32) -> Vec<u8> {
    let mut commands = vec![
        string_command(little, wide, 0xE, 1, "/usr/lib/dyld"),
        string_command(little, wide, 0xC, 4, "/usr/lib/libSystem.B.dylib"),
        string_command(little, wide, 0x8000_0018, 4, "@rpath/Weak.framework/Weak"),
        string_command(
            little,
            wide,
            0x8000_001C,
            1,
            "@executable_path/../Frameworks",
        ),
        load_command(little, wide, 0x1B, &(0..16).collect::<Vec<u8>>()),
    ];
    let mut version = Out::new(little);
    if wide {
        version.u32(0, 1);
        version.u32(4, 0x000B_0000);
        version.u32(8, 0x000E_0000);
        version.u32(12, 0);
        commands.push(load_command(little, wide, 0x32, &version.buf));
    } else {
        version.u32(0, 0x000A_0F04);
        version.u32(4, 0x000A_0F04);
        commands.push(load_command(little, wide, 0x24, &version.buf));
    }
    if file_type == 6 {
        commands.push(string_command(little, wide, 0xD, 4, "@rpath/libfoo.dylib"));
    }
    let header_size = if wide { 32 } else { 28 };
    let mut out = Out::new(little);
    out.u32(0, if wide { 0xFEED_FACF } else { 0xFEED_FACE });
    out.u32(4, cpu);
    out.u32(8, subtype);
    out.u32(12, file_type);
    out.u32(16, u32::try_from(commands.len()).unwrap());
    let size: usize = commands.iter().map(Vec::len).sum();
    out.u32(20, u32::try_from(size).unwrap());
    out.buf.resize(header_size, 0);
    for command in commands {
        out.buf.extend(command);
    }
    out.buf
}

#[test]
fn macho_thin_files() {
    let metadata = run(&macho(true, true, 0x0100_000C, 0, 2), "tool").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Executable);
    assert_eq!(text_of(&metadata, "executable.format"), "Mach-O");
    assert_eq!(text_of(&metadata, "executable.type"), "Executable");
    assert_eq!(text_of(&metadata, "executable.architecture"), "ARM64");
    assert_eq!(text_of(&metadata, "executable.bits"), "64-bit");
    assert_eq!(text_of(&metadata, "executable.byte_order"), "Little-endian");
    assert_eq!(text_of(&metadata, "executable.min_os"), "macOS 11.0");
    assert_eq!(
        text_of(&metadata, "executable.uuid"),
        "00010203-0405-0607-0809-0A0B0C0D0E0F"
    );
    assert_eq!(
        text_of(&metadata, "executable.interpreter"),
        "/usr/lib/dyld"
    );
    assert_eq!(
        text_of(&metadata, "executable.libraries"),
        "/usr/lib/libSystem.B.dylib, @rpath/Weak.framework/Weak"
    );
    assert_eq!(
        text_of(&metadata, "executable.rpath"),
        "@executable_path/../Frameworks"
    );

    let metadata = run(&macho(false, false, 18, 0, 6), "libfoo.dylib").unwrap();
    assert_eq!(text_of(&metadata, "executable.type"), "Dynamic library");
    assert_eq!(text_of(&metadata, "executable.architecture"), "PowerPC");
    assert_eq!(text_of(&metadata, "executable.bits"), "32-bit");
    assert_eq!(text_of(&metadata, "executable.byte_order"), "Big-endian");
    assert_eq!(text_of(&metadata, "executable.min_os"), "macOS 10.15.4");
    assert_eq!(
        text_of(&metadata, "executable.install_name"),
        "@rpath/libfoo.dylib"
    );
}

fn fat(slices: &[(u32, u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Out::new(false);
    out.u32(0, 0xCAFE_BABE);
    out.u32(4, u32::try_from(slices.len()).unwrap());
    for (index, (cpu, subtype, bytes)) in slices.iter().enumerate() {
        let offset = 0x1000 * (index + 1);
        let at = 8 + 20 * index;
        out.u32(at, *cpu);
        out.u32(at + 4, *subtype);
        out.u32(at + 8, u32::try_from(offset).unwrap());
        out.u32(at + 12, u32::try_from(bytes.len()).unwrap());
        out.u32(at + 16, 12);
        out.put(offset, bytes);
    }
    out.buf
}

fn universal() -> Vec<u8> {
    fat(&[
        (0x0100_0007, 3, macho(true, true, 0x0100_0007, 3, 2)),
        (0x0100_000C, 2, macho(true, true, 0x0100_000C, 2, 2)),
    ])
}

#[test]
fn macho_universal_binaries_list_their_architectures() {
    let metadata = run(&universal(), "tool").unwrap();
    assert_eq!(
        text_of(&metadata, "executable.format"),
        "Mach-O universal binary"
    );
    assert_eq!(
        text_of(&metadata, "executable.architectures"),
        "x86-64, ARM64 (arm64e)"
    );
    // The first slice in detail.
    assert_eq!(text_of(&metadata, "executable.architecture"), "x86-64");
    assert_eq!(text_of(&metadata, "executable.min_os"), "macOS 11.0");
}

fn java_class(major: u16, minor: u16) -> Vec<u8> {
    let mut class = vec![0xCA, 0xFE, 0xBA, 0xBE];
    class.extend_from_slice(&minor.to_be_bytes());
    class.extend_from_slice(&major.to_be_bytes());
    // A constant pool and a few entries.
    class.extend_from_slice(&[0x00, 0x1D, 0x0A, 0x00, 0x06, 0x00, 0x0F, 0x09, 0x00, 0x10]);
    class.extend_from_slice(&[0x00, 0x11, 0x08, 0x00, 0x12, 0x07, 0x00, 0x13, 0x01, 0x00]);
    class
}

#[test]
fn java_class_files_are_not_mach_o() {
    for major in 45..=80 {
        for minor in [0, 3, 0xFFFF] {
            let found = run(&java_class(major, minor), "Main.class");
            assert!(
                found.is_none_or(|metadata| metadata.kind != MetadataKind::Executable),
                "Java {major}.{minor}"
            );
        }
    }
}

// ---- scripts ------------------------------------------------------------------

#[test]
fn scripts_report_their_interpreter() {
    let metadata = run(b"#!/usr/bin/env python3\nprint('hi')\n", "tool").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Text);
    assert_eq!(
        text_of(&metadata, "text.interpreter"),
        "/usr/bin/env python3"
    );
    let metadata = run(b"#! /bin/sh -e\r\necho\r\n", "a.sh").unwrap();
    assert_eq!(text_of(&metadata, "text.interpreter"), "/bin/sh -e");
    let long = format!("#!/{}\n", "x".repeat(5000));
    let metadata = run(long.as_bytes(), "a").unwrap();
    assert_eq!(text_of(&metadata, "text.interpreter").chars().count(), 256);
    assert!(!has(
        &run(b"echo hi\n", "a.sh").unwrap(),
        "text.interpreter"
    ));
    assert!(!has(&run(b"#!\n", "a.sh").unwrap(), "text.interpreter"));
}

// ---- robustness -------------------------------------------------------------

fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("elf64le", elf(&ElfSpec::executable(true, true))),
        ("elf64be", elf(&ElfSpec::executable(true, false))),
        ("elf32le", elf(&ElfSpec::executable(false, true))),
        ("elf32be", elf(&ElfSpec::executable(false, false))),
        (
            "elf-nosections",
            elf(&ElfSpec {
                sections: false,
                ..ElfSpec::executable(true, true)
            }),
        ),
        ("pe32.exe", pe(&PeSpec::gui(false))),
        ("pe64.exe", pe(&PeSpec::gui(true))),
        (
            "net.dll",
            pe(&PeSpec {
                clr: true,
                dll: true,
                ..PeSpec::gui(true)
            }),
        ),
        ("macho64", macho(true, true, 0x0100_000C, 0, 2)),
        ("macho32be", macho(false, false, 18, 0, 6)),
        ("universal", universal()),
    ]
}

fn check_no_panic(bytes: &[u8], name: &str) -> Option<Metadata> {
    let started = Instant::now();
    let found = extract(Cursor::new(bytes), name, &MetadataLimits::default()).expect("in-memory");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{name} took {:?}",
        started.elapsed()
    );
    found
}

#[test]
fn every_truncation_is_handled_and_keeps_the_format() {
    for (name, bytes) in fixtures() {
        for len in 0..bytes.len() {
            let found = check_no_panic(&bytes[..len], name);
            // Once the headers are there, the format is always reported.
            let headers = if name.starts_with("pe") || name.starts_with("net") {
                0x98
            } else {
                64
            };
            if len >= headers {
                let metadata = found.unwrap_or_else(|| panic!("{name} cut at {len}"));
                assert_eq!(metadata.kind, MetadataKind::Executable, "{name} at {len}");
                assert!(has(&metadata, "executable.format"), "{name} at {len}");
            }
        }
    }
}

/// A virtual file of `len` bytes: `header`, then `fill`. Counts bytes read.
struct Sparse {
    header: Vec<u8>,
    fill: u8,
    len: u64,
    pos: u64,
    read: Arc<AtomicU64>,
}

impl Read for Sparse {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.len.saturating_sub(self.pos);
        let n = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        for (i, byte) in buf[..n].iter_mut().enumerate() {
            let at = self.pos + i as u64;
            *byte = usize::try_from(at)
                .ok()
                .and_then(|at| self.header.get(at))
                .copied()
                .unwrap_or(self.fill);
        }
        self.pos += n as u64;
        self.read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl Seek for Sparse {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        self.pos = target.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

fn set(bytes: &mut [u8], at: usize, value: &[u8]) {
    bytes[at..at + value.len()].copy_from_slice(value);
}

fn find(bytes: &[u8], needle: &[u8]) -> usize {
    bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .unwrap()
}

/// Hostile ELF variants: offsets past the end, huge counts and sizes,
/// overlapping sections.
fn hostile_elf() -> Vec<(&'static str, Vec<u8>)> {
    let base = elf(&ElfSpec::executable(true, true));
    let shoff = usize::try_from(u64::from_le_bytes(base[40..48].try_into().unwrap())).unwrap();
    let mut cases = Vec::new();
    let mut bytes = base.clone();
    set(&mut bytes, 32, &u64::MAX.to_le_bytes()); // e_phoff
    set(&mut bytes, 40, &(u64::MAX - 10).to_le_bytes()); // e_shoff
    set(&mut bytes, 56, &u16::MAX.to_le_bytes()); // e_phnum
    set(&mut bytes, 60, &u16::MAX.to_le_bytes()); // e_shnum
    cases.push(("elf-offsets", bytes));
    // Extended section numbering with a huge count in section 0.
    let mut bytes = base.clone();
    set(&mut bytes, 60, &0_u16.to_le_bytes());
    set(&mut bytes, shoff + 32, &u64::MAX.to_le_bytes());
    cases.push(("elf-extended", bytes));
    // Every program header's offset, address and size at the maximum.
    let mut bytes = base.clone();
    for index in 1..5 {
        let at = 64 + index * 56;
        set(&mut bytes, at + 8, &u64::MAX.to_le_bytes());
        set(&mut bytes, at + 16, &u64::MAX.to_le_bytes());
        set(&mut bytes, at + 32, &u64::MAX.to_le_bytes());
    }
    cases.push(("elf-segments", bytes));
    // Huge sizes and a note claiming four billion bytes of name and data.
    let mut bytes = base.clone();
    for index in 1..5 {
        set(
            &mut bytes,
            64 + index * 56 + 32,
            &(u64::MAX / 2).to_le_bytes(),
        );
    }
    let note = find(&bytes, b"GNU\0") - 12;
    set(&mut bytes, note, &u32::MAX.to_le_bytes());
    set(&mut bytes, note + 4, &u32::MAX.to_le_bytes());
    cases.push(("elf-sizes", bytes));
    // Overlapping sections: every section is "dynamic", at offset 0, huge,
    // linked to a section that does not exist.
    let mut bytes = base;
    for index in 0..4 {
        let at = shoff + index * 64;
        set(&mut bytes, at + 4, &6_u32.to_le_bytes());
        set(&mut bytes, at + 24, &0_u64.to_le_bytes());
        set(&mut bytes, at + 32, &u64::MAX.to_le_bytes());
        set(&mut bytes, at + 40, &u32::MAX.to_le_bytes());
    }
    cases.push(("elf-overlap", bytes));
    cases
}

/// Hostile PE variants: huge counts, a bad `e_lfanew`, resource loops,
/// version blocks with lying lengths, overlapping sections.
fn hostile_pe() -> Vec<(&'static str, Vec<u8>)> {
    let base = pe(&PeSpec::gui(true));
    let opt = 0x98;
    let dirs = opt + 112;
    let mut cases = Vec::new();
    let mut bytes = base.clone();
    set(&mut bytes, 0x86, &u16::MAX.to_le_bytes()); // sections
    set(&mut bytes, 0x94, &u16::MAX.to_le_bytes()); // optional header size
    cases.push(("pe-counts", bytes));
    let mut bytes = base.clone();
    set(&mut bytes, 0x3C, &u32::MAX.to_le_bytes());
    cases.push(("pe-lfanew", bytes));
    // A resource directory whose entry points at itself.
    let mut bytes = base.clone();
    let resource_rva = u32::from_le_bytes(bytes[dirs + 16..dirs + 20].try_into().unwrap());
    let root = PE_RAW + usize::try_from(resource_rva).unwrap() - PE_VA;
    set(&mut bytes, root + 20, &0x8000_0000_u32.to_le_bytes());
    cases.push(("pe-resource-loop", bytes.clone()));
    set(&mut bytes, root + 12, &u16::MAX.to_le_bytes());
    set(&mut bytes, root + 14, &u16::MAX.to_le_bytes());
    cases.push(("pe-resource-counts", bytes));
    // Version blocks with a length past their parent and a zero length.
    let mut bytes = base.clone();
    let info = find(&bytes, &utf16z("VS_VERSION_INFO")) - 6;
    set(&mut bytes, info, &u16::MAX.to_le_bytes());
    let string_info = find(&bytes, &utf16z("StringFileInfo")) - 6;
    set(&mut bytes, string_info, &0_u16.to_le_bytes());
    cases.push(("pe-version-lengths", bytes));
    // The data entry's size at the maximum.
    let mut bytes = base.clone();
    set(&mut bytes, root + 0x4C, &u32::MAX.to_le_bytes());
    cases.push(("pe-version-size", bytes));
    // The import directory in the headers with a huge size, and two
    // sections covering the same addresses.
    let mut bytes = base;
    set(&mut bytes, dirs + 8, &0x10_u32.to_le_bytes());
    set(&mut bytes, dirs + 12, &u32::MAX.to_le_bytes());
    set(&mut bytes, 0x86, &2_u16.to_le_bytes());
    let table = opt + 240;
    let first: Vec<u8> = bytes[table..table + 40].to_vec();
    set(&mut bytes, table + 40, &first);
    cases.push(("pe-overlap", bytes));
    cases
}

fn hostile_macho() -> Vec<(&'static str, Vec<u8>)> {
    let base = macho(true, true, 0x0100_000C, 0, 2);
    let mut cases = Vec::new();
    let mut bytes = base.clone();
    set(&mut bytes, 16, &u32::MAX.to_le_bytes());
    set(&mut bytes, 20, &u32::MAX.to_le_bytes());
    cases.push(("macho-counts", bytes));
    let mut bytes = base.clone();
    set(&mut bytes, 32 + 4, &0_u32.to_le_bytes()); // cmdsize 0
    cases.push(("macho-zero-size", bytes));
    let mut bytes = base;
    set(&mut bytes, 32 + 8, &u32::MAX.to_le_bytes()); // string offset
    cases.push(("macho-string", bytes));
    // Slices past the end of the file.
    let mut bytes = fat(&[(0x0100_000C, 0, Vec::new())]);
    set(&mut bytes, 4, &32_u32.to_be_bytes());
    set(&mut bytes, 16, &u32::MAX.to_be_bytes());
    cases.push(("fat-offsets", bytes));
    let mut bytes = universal();
    set(&mut bytes, 16, &u32::MAX.to_be_bytes());
    cases.push(("fat-first-offset", bytes));
    cases
}

#[test]
fn hostile_values_are_bounded() {
    let cases = hostile_elf()
        .into_iter()
        .chain(hostile_pe())
        .chain(hostile_macho());
    for (name, bytes) in cases {
        let metadata = check_no_panic(&bytes, name);
        if name != "pe-lfanew" {
            let metadata = metadata.unwrap_or_else(|| panic!("{name}: no metadata"));
            assert!(has(&metadata, "executable.format"), "{name}");
        }
        // The same header in front of a huge virtual file.
        for fill in [0, 0xFF] {
            let read = Arc::new(AtomicU64::new(0));
            let source = Sparse {
                header: bytes.clone(),
                fill,
                len: 1 << 40,
                pos: 0,
                read: Arc::clone(&read),
            };
            let started = Instant::now();
            let _ = extract(source, name, &MetadataLimits::default()).unwrap();
            assert!(
                read.load(Ordering::Relaxed) <= 3 * 1024 * 1024,
                "{name} read {} bytes",
                read.load(Ordering::Relaxed)
            );
            assert!(started.elapsed() < Duration::from_secs(5), "{name}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn random_bytes_after_valid_headers_never_panic(
        index in 0_usize..16,
        keep in 0_usize..512,
        tail in prop::collection::vec(any::<u8>(), 0..2048),
    ) {
        let fixtures = fixtures();
        let (name, bytes) = &fixtures[index % fixtures.len()];
        let mut data = bytes[..keep.clamp(4, bytes.len())].to_vec();
        data.extend(tail);
        check_no_panic(&data, name);
    }

    #[test]
    fn corrupted_executables_never_panic(
        index in 0_usize..16,
        cut in any::<prop::sample::Index>(),
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..16),
    ) {
        let fixtures = fixtures();
        let (name, bytes) = &fixtures[index % fixtures.len()];
        let mut bytes = bytes.clone();
        for (at, value) in edits {
            // Keep the magic so the executable parsers are reached.
            let at = 4 + at.index(bytes.len() - 4);
            bytes[at] = value;
        }
        let len = cut.index(bytes.len() + 1);
        check_no_panic(&bytes[..len], name);
    }
}
