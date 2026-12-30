//! `cargo xtask dist-msi`: builds the Windows installer
//! `target/dist/lcmd-<version>-x86_64.msi`.
//!
//! The command is the single entry point for developers and CI. It builds a
//! release `lcmd.exe` and its helper `lcmd-shellmenu.exe`, stages a self-contained tree from the GTK prefix (the
//! DLLs `lcmd.exe` needs, found by reading the import tables of the PE files;
//! compiled GSettings schemas; gdk-pixbuf loaders; icon themes; licence
//! notices) and packs it with WiX (`packaging/windows/lcmd.wxs`). It also
//! writes `lcmd-<version>-x86_64-windows-symbols.zip` (the PDBs, not installed)
//! and `lcmd-<version>-x86_64-windows-portable.zip` (the same tree plus the
//! `lcmd-data` folder that switches portable mode on).
//! Run it in a shell prepared by `packaging/windows/env.ps1`.

// Product names (WiX, GLib, GSettings ...) in the prose are not code.
#![allow(clippy::doc_markdown)]

use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Shows the system's context menu for `lcmd.exe`, which starts it from its own
/// folder.
const MENU_HELPER: &str = "lcmd-shellmenu.exe";

/// The WiX major version the installer sources are written for. WiX 7 asks
/// for acceptance of the Open Source Maintenance Fee EULA, so the build
/// stays on 6, which does not.
const WIX_MAJOR: u32 = 6;
const USAGE: &str = "usage: cargo xtask dist-msi [--gtk-dir DIR] [--version X.Y.Z] [--wix PATH] [--skip-build]\n\
    environment: LCMD_GTK_DIR (default C:\\gtk), LCMD_MSI_VERSION, LCMD_WIX";
const APP_ID: &str = "io.github.mrgryzon.lcmd";
/// Run-time libraries that come from the Visual C++ redistributable.
const CRT_PREFIXES: &[&str] = &["vcruntime", "msvcp", "concrt", "vcomp", "vccorlib"];
/// Programs GLib starts to spawn processes; they are not imported by anything.
/// `gdbus.exe` runs the session bus: without it a second `lcmd.exe` cannot hand
/// its folders to the running one.
const EXTRA_BINARIES: &[&str] = &[
    "gspawn-win64-helper.exe",
    "gspawn-win64-helper-console.exe",
    "gdbus.exe",
];

#[derive(Debug, PartialEq, Eq)]
struct Options {
    gtk_dir: PathBuf,
    version: Option<String>,
    wix: PathBuf,
    skip_build: bool,
}

impl Options {
    fn parse(args: &[String], env: &dyn Fn(&str) -> Option<String>) -> Result<Options> {
        let mut options = Options {
            gtk_dir: PathBuf::from(env("LCMD_GTK_DIR").unwrap_or_else(|| "C:\\gtk".to_owned())),
            version: env("LCMD_MSI_VERSION"),
            wix: PathBuf::from(env("LCMD_WIX").unwrap_or_else(|| "wix".to_owned())),
            skip_build: false,
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = |name: &str| {
                args.next()
                    .cloned()
                    .with_context(|| format!("{name} needs a value\n{USAGE}"))
            };
            match arg.as_str() {
                "--gtk-dir" => options.gtk_dir = PathBuf::from(value("--gtk-dir")?),
                "--version" => options.version = Some(value("--version")?),
                "--wix" => options.wix = PathBuf::from(value("--wix")?),
                "--skip-build" => options.skip_build = true,
                _ => bail!("unknown option {arg}\n{USAGE}"),
            }
        }
        Ok(options)
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let options = Options::parse(args, &|name| std::env::var(name).ok())?;
    if !cfg!(windows) {
        bail!("dist-msi builds the Windows installer and works on Windows only");
    }
    // The files are named after the whole version; Windows Installer itself
    // only knows the numbers.
    let label = options
        .version
        .as_deref()
        .unwrap_or(env!("CARGO_PKG_VERSION"));
    let version = msi_version(label)?;
    let gtk = options.gtk_dir.canonicalize().with_context(|| {
        format!(
            "GTK prefix {} not found (set LCMD_GTK_DIR or --gtk-dir)",
            options.gtk_dir.display()
        )
    })?;
    let wix = check_wix(&options.wix)?;

    let target =
        PathBuf::from(std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()));
    let exe = target.join("release").join("lcmd.exe");
    if !options.skip_build {
        println!(
            ">> cargo build --release --locked -p lcmd-app -p lcmd-shellmenu (with line tables in the PDBs)"
        );
        // Line tables go into the PDBs (published as a separate symbols
        // archive, never installed); the installed `lcmd.exe` does not grow,
        // because MSVC keeps debug information out of the executable.
        let status = Command::new("cargo")
            .args(["build", "--release", "--locked"])
            .args(["-p", "lcmd-app", "-p", "lcmd-shellmenu"])
            .env("CARGO_PROFILE_RELEASE_DEBUG", "line-tables-only")
            .status()
            .context("failed to run cargo")?;
        if !status.success() {
            bail!("building lcmd.exe and {MENU_HELPER} failed");
        }
    }
    for program in [&exe, &exe.with_file_name(MENU_HELPER)] {
        if !program.is_file() {
            bail!("{} not found", program.display());
        }
    }

    let dist = target.join("dist");
    let stage = dist.join("msi-stage");
    if stage.exists() {
        fs::remove_dir_all(&stage).context("cannot clean the staging directory")?;
    }
    fs::create_dir_all(stage.join("bin"))?;
    println!(">> staging {}", stage.display());
    let stage = stage.canonicalize()?;
    stage_tree(&gtk, &exe, &stage)?;
    // `share\locale\<lang>\LC_MESSAGES\lcmd.mo`, found relative to `bin\lcmd.exe`.
    // Pure Rust (no msgfmt needed).
    crate::i18n::compile_languages(&stage.join("share").join("locale"))?;
    stage_licenses(&gtk, &stage)?;

    let output = dist.join(file_name(label, ".msi"));
    build_msi(&wix, &stage, &version, &output)?;
    let size = fs::metadata(&output)?.len();
    println!(">> {} ({} MiB)", output.display(), size / 1_048_576);
    let symbols = dist.join(file_name(label, "-windows-symbols.zip"));
    pack_symbols(&exe, &gtk, &stage, &dist, &symbols)?;
    println!(">> {}", symbols.display());
    let portable = dist.join(file_name(label, "-windows-portable.zip"));
    pack_portable(&stage, &dist, &portable)?;
    println!(">> {}", portable.display());
    println!("{}", output.display());
    Ok(())
}

/// Writes the symbols archive next to the MSI: the PDBs of lcmd's programs and,
/// when the GTK prefix has them, the PDBs of the DLLs that were staged (named
/// like the DLL: `gtk-4-1.pdb`). gvsbuild's prefix has none for GTK itself
/// (only for gettext's `intl` and `zlib1`), so in practice the archive holds
/// lcmd's own. It is not installed; the maintainer keeps it to read crash dumps
/// of that release (`packaging/windows/README.md`).
fn pack_symbols(exe: &Path, gtk: &Path, stage: &Path, dist: &Path, output: &Path) -> Result<()> {
    let pdbs = [
        exe.with_extension("pdb"),
        exe.with_file_name(pdb_name(MENU_HELPER)),
    ];
    for pdb in &pdbs {
        if !pdb.is_file() {
            bail!(
                "{} not found: the release build produced no PDB",
                pdb.display()
            );
        }
    }
    let folder = dist.join("symbols-stage");
    if folder.exists() {
        fs::remove_dir_all(&folder).context("cannot clean the symbols staging directory")?;
    }
    fs::create_dir_all(&folder)?;
    for pdb in &pdbs {
        fs::copy(pdb, folder.join(pdb.file_name().unwrap_or_default()))
            .with_context(|| format!("cannot copy {}", pdb.display()))?;
    }
    let mut library_pdbs = 0;
    for entry in fs::read_dir(stage.join("bin"))?.filter_map(Result::ok) {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
            && let Some(stem) = path.file_stem()
        {
            let candidate = gtk.join("bin").join(stem).with_extension("pdb");
            if candidate.is_file()
                && fs::copy(
                    &candidate,
                    folder.join(candidate.file_name().unwrap_or_default()),
                )
                .is_ok()
            {
                library_pdbs += 1;
            }
        }
    }
    println!(
        ">> symbols: {} PDBs of lcmd and {library_pdbs} PDB(s) of the GTK libraries",
        pdbs.len()
    );
    let _ = fs::remove_file(output);
    // `tar` (bsdtar) ships with Windows 10 and later and writes zip files.
    let status = Command::new("tar")
        .arg("-a")
        .arg("-c")
        .arg("-f")
        .arg(output)
        .arg("-C")
        .arg(&folder)
        .arg(".")
        .status()
        .context("failed to run tar for the symbols archive")?;
    if !status.success() {
        bail!("packing the symbols archive failed");
    }
    fs::remove_dir_all(&folder)?;
    Ok(())
}

/// The PDB of a program: the compiler names it after the crate, with `_` for `-`.
fn pdb_name(program: &str) -> String {
    format!("{}.pdb", program.trim_end_matches(".exe").replace('-', "_"))
}

/// Text of `lcmd-data\README.txt` in the portable zip.
const PORTABLE_README: &str = "This folder switches lcmd's portable mode on and holds its data.\r\n\
\r\n\
While it exists next to bin\\lcmd.exe, lcmd keeps its settings, session, thumbnails,\r\n\
temporary files and logs here and writes nothing to %APPDATA% or %LOCALAPPDATA%.\r\n\
Copy the whole lcmd folder (with this one) to move the installation, for example\r\n\
to a USB stick. Delete this folder to switch portable mode off.\r\n\
Do not unpack the program into Program Files: the marker is ignored there.\r\n";

/// The folder name inside the portable zip (without a version, so that a new
/// release unpacked over an old one keeps `lcmd-data`).
const PORTABLE_ROOT: &str = "lcmd";

/// Writes the portable zip: the tree of the installer (staged in `stage`) and
/// the `lcmd-data` folder that switches portable mode on, below one folder.
fn pack_portable(stage: &Path, dist: &Path, output: &Path) -> Result<()> {
    let folder = dist.join("portable-stage");
    if folder.exists() {
        fs::remove_dir_all(&folder).context("cannot clean the portable staging directory")?;
    }
    let root = folder.join(PORTABLE_ROOT);
    copy_dir(stage, &root, &|_| false)?;
    let data = root.join("lcmd-data");
    fs::create_dir_all(&data)?;
    fs::write(data.join("README.txt"), PORTABLE_README)?;
    let _ = fs::remove_file(output);
    let status = Command::new("tar")
        .arg("-a")
        .arg("-c")
        .arg("-f")
        .arg(output)
        .arg("-C")
        .arg(&folder)
        .arg(PORTABLE_ROOT)
        .status()
        .context("failed to run tar for the portable archive")?;
    if !status.success() {
        bail!("packing the portable archive failed");
    }
    fs::remove_dir_all(&folder)?;
    Ok(())
}

/// The name of a file of the Windows packages. It keeps a pre-release suffix,
/// so that a beta is not named like the release it comes before.
fn file_name(version: &str, end: &str) -> String {
    format!("lcmd-{version}-x86_64{end}")
}

/// The MSI `ProductVersion` (`major.minor.build`, numeric) for a Cargo or
/// user-given version; a pre-release or build suffix is dropped.
fn msi_version(version: &str) -> Result<String> {
    if !version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || ".+-".contains(c))
    {
        bail!("version {version} may hold only digits, letters, . + and -");
    }
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let parts = core
        .split('.')
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| anyhow::anyhow!("version {version} is not numeric (X.Y.Z)"))?;
    let [major, minor, build] = parts[..] else {
        bail!("version {version} must have three numbers (X.Y.Z)");
    };
    if major > 255 || minor > 255 || build > 65535 {
        bail!("version {version} is out of range for an MSI (255.255.65535)");
    }
    Ok(format!("{major}.{minor}.{build}"))
}

/// Finds a usable WiX of the pinned major version.
fn check_wix(wix: &Path) -> Result<PathBuf> {
    let output = Command::new(wix)
        .arg("--version")
        .output()
        .with_context(|| {
            format!(
                "WiX ({}) not found; install it with `dotnet tool install --global wix --version {WIX_MAJOR}.*` or set LCMD_WIX",
                wix.display()
            )
        })?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.trim().split('+').next().unwrap_or_default().to_owned();
    if !output.status.success() || version.split('.').next() != Some(&WIX_MAJOR.to_string()) {
        bail!(
            "WiX {WIX_MAJOR}.x is required, found `{}{}` (install: dotnet tool install --global wix --version {WIX_MAJOR}.*)",
            version,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(wix.to_path_buf())
}

fn build_msi(wix: &Path, stage: &Path, version: &str, output: &Path) -> Result<()> {
    let icon = fs::canonicalize("crates/lcmd-app/resources/lcmd.ico")?;
    let source = fs::canonicalize("packaging/windows/lcmd.wxs")?;
    let _ = fs::remove_file(output);
    println!(">> wix build");
    let status = Command::new(wix)
        .args(["build", "-arch", "x64"])
        .arg("-d")
        .arg(format!("StageDir={}", plain_path(stage)))
        .arg("-d")
        .arg(format!("ProductVersion={version}"))
        .arg("-d")
        .arg(format!("IconFile={}", plain_path(&icon)))
        .arg("-d")
        .arg(format!("AppId={APP_ID}"))
        .arg("-o")
        .arg(output)
        .arg(plain_path(&source))
        .status()
        .context("failed to run wix build")?;
    if !status.success() {
        bail!("wix build failed");
    }
    Ok(())
}

/// A path without the `\\?\` prefix of `canonicalize`, which WiX rejects.
fn plain_path(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

/// Builds the whole install tree. The layout mirrors the GTK prefix (`bin`,
/// `lib`, `share`, `etc`), which is what lets GLib and GTK find schemas,
/// icons and pixbuf loaders relative to their DLLs.
fn stage_tree(gtk: &Path, exe: &Path, stage: &Path) -> Result<()> {
    let bin = stage.join("bin");
    fs::copy(exe, bin.join("lcmd.exe")).context("cannot copy lcmd.exe")?;
    fs::copy(exe.with_file_name(MENU_HELPER), bin.join(MENU_HELPER))
        .with_context(|| format!("cannot copy {MENU_HELPER}"))?;
    compile_launcher(&bin.join("lcmdc.exe"))?;

    // gdk-pixbuf loaders and their cache.
    let loader_dir = Path::new("lib/gdk-pixbuf-2.0/2.10.0/loaders");
    let mut roots = vec![bin.join("lcmd.exe"), bin.join(MENU_HELPER)];
    let source_loaders = gtk.join(loader_dir);
    if source_loaders.is_dir() {
        let target = stage.join(loader_dir);
        fs::create_dir_all(&target)?;
        for entry in fs::read_dir(&source_loaders)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
            {
                let copy = target.join(path.file_name().unwrap_or_default());
                fs::copy(&path, &copy)?;
                roots.push(copy);
            }
        }
    }

    // Programs GLib spawns.
    for name in EXTRA_BINARIES {
        let source = gtk.join("bin").join(name);
        if source.is_file() {
            let copy = bin.join(name);
            fs::copy(&source, &copy)?;
            roots.push(copy);
        }
    }

    let dlls = resolve_dlls(&roots, &gtk.join("bin"), crt_dir().as_deref())?;
    println!(">> {} DLLs", dlls.len());
    for (name, source) in &dlls {
        fs::copy(source, bin.join(name)).with_context(|| format!("cannot copy {name}"))?;
    }

    pixbuf_cache(gtk, stage, loader_dir)?;
    compile_schemas(gtk, stage)?;
    stage_icons(gtk, stage)?;

    // Fonts configuration (fontconfig) and its optional snippets.
    copy_dir(&gtk.join("etc/fonts"), &stage.join("etc/fonts"), &|_| false)?;
    copy_dir(
        &gtk.join("share/fontconfig"),
        &stage.join("share/fontconfig"),
        &|_| false,
    )?;
    Ok(())
}

fn compile_launcher(output: &Path) -> Result<()> {
    let status = Command::new("rustc")
        .args([
            "--edition",
            "2021",
            "-C",
            "opt-level=s",
            "-C",
            "strip=symbols",
        ])
        .arg("--crate-name")
        .arg("lcmdc")
        .arg("-o")
        .arg(output)
        .arg("packaging/windows/lcmdc.rs")
        .status()
        .context("failed to run rustc for lcmdc.exe")?;
    if !status.success() {
        bail!("building lcmdc.exe failed");
    }
    let _ = fs::remove_file(output.with_extension("pdb"));
    Ok(())
}

/// The folder with the Visual C++ run-time DLLs (`vcruntime140.dll` ...) the
/// GTK DLLs and `lcmd.exe` import; they are not part of Windows. Set by the
/// Visual Studio developer shell.
fn crt_dir() -> Option<PathBuf> {
    let redist = PathBuf::from(std::env::var_os("VCToolsRedistDir")?).join("x64");
    fs::read_dir(redist)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("Microsoft.VC") && name.to_ascii_lowercase().ends_with(".crt")
                })
        })
}

/// The DLLs (file name -> source) that `roots` import, transitively, taken
/// from `bin` (the GTK prefix) or `crt`. Windows' own DLLs are left out.
fn resolve_dlls(
    roots: &[PathBuf],
    bin: &Path,
    crt: Option<&Path>,
) -> Result<BTreeMap<String, PathBuf>> {
    let available = list_dlls(bin)?;
    let crt_available = match crt {
        Some(dir) => list_dlls(dir)?,
        None => BTreeMap::new(),
    };
    let system = std::env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("System32"));
    let mut found: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut queue: VecDeque<PathBuf> = roots.iter().cloned().collect();
    while let Some(file) = queue.pop_front() {
        let data = fs::read(&file).with_context(|| format!("cannot read {}", file.display()))?;
        let imports = pe_imports(&data)
            .with_context(|| format!("cannot read the imports of {}", file.display()))?;
        for import in imports {
            let key = import.to_ascii_lowercase();
            if !seen.insert(key.clone()) {
                continue;
            }
            if let Some(source) = available.get(&key) {
                found.insert(key, source.clone());
                queue.push_back(source.clone());
            } else if CRT_PREFIXES.iter().any(|prefix| key.starts_with(prefix)) {
                match crt_available.get(&key) {
                    Some(source) => {
                        found.insert(key, source.clone());
                    }
                    None => bail!(
                        "{import} (needed by {}) is not in the GTK prefix or the Visual C++ redistributable folder; run this in the Visual Studio developer shell (packaging/windows/env.ps1)",
                        file.display()
                    ),
                }
            } else if is_system_dll(&key, system.as_deref()) {
                // Provided by Windows.
            } else {
                bail!(
                    "{import} (needed by {}) was found neither in {} nor in the system folder",
                    file.display(),
                    bin.display()
                );
            }
        }
    }
    Ok(found)
}

fn is_system_dll(lower_name: &str, system: Option<&Path>) -> bool {
    lower_name.starts_with("api-ms-win-")
        || lower_name.starts_with("ext-ms-")
        || system.is_some_and(|dir| dir.join(lower_name).is_file())
}

/// Lower-case file name -> path of the DLLs in `dir`.
fn list_dlls(dir: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut map = BTreeMap::new();
    for entry in fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
            && let Some(name) = path.file_name().and_then(|name| name.to_str())
        {
            map.insert(name.to_ascii_lowercase(), path.clone());
        }
    }
    Ok(map)
}

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        data.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

/// The names of the DLLs a PE file imports (regular and delay-load imports).
fn pe_imports(data: &[u8]) -> Result<Vec<String>> {
    let parse = || -> Option<Vec<String>> {
        let pe = read_u32(data, 0x3c)? as usize;
        if data.get(pe..pe + 4)? != b"PE\0\0" {
            return None;
        }
        let sections = usize::from(read_u16(data, pe + 6)?);
        let optional_size = usize::from(read_u16(data, pe + 20)?);
        let optional = pe + 24;
        let directories = match read_u16(data, optional)? {
            0x10b => optional + 96,
            0x20b => optional + 112,
            _ => return None,
        };
        let table = optional + optional_size;
        let to_offset = |rva: u32| -> Option<usize> {
            (0..sections).find_map(|index| {
                let section = table + index * 40;
                let size = read_u32(data, section + 8)?.max(read_u32(data, section + 16)?);
                let start = read_u32(data, section + 12)?;
                if rva >= start && rva - start < size {
                    Some((rva - start) as usize + read_u32(data, section + 20)? as usize)
                } else {
                    None
                }
            })
        };
        let name_at = |rva: u32| -> Option<String> {
            let offset = to_offset(rva)?;
            let end = data.get(offset..)?.iter().position(|&byte| byte == 0)?;
            Some(String::from_utf8_lossy(&data[offset..offset + end]).into_owned())
        };
        let mut names = Vec::new();
        // (data directory index, descriptor size, offset of the name RVA)
        for (index, size, name_field) in [(1usize, 20usize, 12usize), (13, 32, 4)] {
            let directory = directories + index * 8;
            let rva = read_u32(data, directory)?;
            if rva == 0 || read_u32(data, directory + 4)? == 0 {
                continue;
            }
            let mut descriptor = to_offset(rva)?;
            loop {
                let name = read_u32(data, descriptor + name_field)?;
                if name == 0 {
                    break;
                }
                names.push(name_at(name)?);
                descriptor += size;
            }
        }
        Some(names)
    };
    parse().context("not a valid PE file")
}

/// Writes `loaders.cache` for the staged loaders, with paths relative to the
/// install prefix as gdk-pixbuf expects on Windows.
fn pixbuf_cache(gtk: &Path, stage: &Path, loader_dir: &Path) -> Result<()> {
    let loaders = stage.join(loader_dir);
    if !loaders.is_dir() {
        return Ok(());
    }
    let mut command = Command::new(gtk.join("bin/gdk-pixbuf-query-loaders.exe"));
    command.env("PATH", path_with(&gtk.join("bin")));
    for entry in fs::read_dir(&loaders)? {
        command.arg(entry?.path());
    }
    let output = command
        .output()
        .context("failed to run gdk-pixbuf-query-loaders")?;
    if !output.status.success() {
        bail!(
            "gdk-pixbuf-query-loaders failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let cache = relative_loader_cache(&String::from_utf8_lossy(&output.stdout));
    let target = stage.join("lib/gdk-pixbuf-2.0/2.10.0/loaders.cache");
    fs::write(target, cache)?;
    Ok(())
}

/// Rewrites the module paths of a `gdk-pixbuf-query-loaders` listing from
/// absolute to prefix-relative ones (`lib\\gdk-pixbuf-2.0\\...`, how the
/// shipped cache of a Windows prefix looks) and drops the comment naming the
/// build machine's loader directory.
fn relative_loader_cache(listing: &str) -> String {
    const MARKER: &str = "lib/gdk-pixbuf-2.0/";
    let mut out = String::new();
    for line in listing.lines() {
        if line.starts_with("# LoaderDir") {
            continue;
        }
        let relative = line
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .map(|path| path.replace("\\\\", "/").replace('\\', "/"))
            .and_then(|path| {
                let start = path.to_ascii_lowercase().find(MARKER)?;
                Some(format!("lib{}", &path[start + 3..]).replace('/', "\\\\"))
            });
        if let Some(path) = relative {
            let _ = writeln!(out, "\"{path}\"");
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn path_with(first: &Path) -> std::ffi::OsString {
    let mut paths = vec![first.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).unwrap_or_default()
}

/// Compiles the GSettings schemas GTK ships (`gschemas.compiled`).
fn compile_schemas(gtk: &Path, stage: &Path) -> Result<()> {
    let source = gtk.join("share/glib-2.0/schemas");
    let target = stage.join("share/glib-2.0/schemas");
    fs::create_dir_all(&target)?;
    for entry in fs::read_dir(&source)? {
        let path = entry?.path();
        if path.to_string_lossy().ends_with(".gschema.xml") {
            fs::copy(&path, target.join(path.file_name().unwrap_or_default()))?;
        }
    }
    let status = Command::new(gtk.join("bin/glib-compile-schemas.exe"))
        .env("PATH", path_with(&gtk.join("bin")))
        .arg(&target)
        .status()
        .context("failed to run glib-compile-schemas")?;
    if !status.success() {
        bail!("glib-compile-schemas failed");
    }
    // The sources are not needed at run time.
    for entry in fs::read_dir(&target)? {
        let path = entry?.path();
        if path.to_string_lossy().ends_with(".gschema.xml") {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

/// Adwaita (without its cursors), hicolor and lcmd's own icons, with fresh
/// icon caches.
fn stage_icons(gtk: &Path, stage: &Path) -> Result<()> {
    let icons = stage.join("share/icons");
    copy_dir(
        &gtk.join("share/icons/Adwaita"),
        &icons.join("Adwaita"),
        &|path| {
            path.file_name()
                .is_some_and(|name| name == "cursors" || name == "icon-theme.cache")
        },
    )?;
    copy_dir(
        &gtk.join("share/icons/hicolor"),
        &icons.join("hicolor"),
        &|path| {
            path.file_name()
                .is_some_and(|name| name == "icon-theme.cache")
        },
    )?;
    copy_dir(
        Path::new("data/icons/hicolor"),
        &icons.join("hicolor"),
        &|_| false,
    )?;
    for theme in ["Adwaita", "hicolor"] {
        let status = Command::new(gtk.join("bin/gtk4-update-icon-cache.exe"))
            .env("PATH", path_with(&gtk.join("bin")))
            .args(["--force", "--ignore-theme-index"])
            .arg(icons.join(theme))
            .status()
            .context("failed to run gtk4-update-icon-cache")?;
        if !status.success() {
            bail!("gtk4-update-icon-cache failed for {theme}");
        }
    }
    Ok(())
}

/// lcmd's licence, the Rust crates' notices and the licences of the bundled
/// GTK stack. Run last: it looks at what is staged.
fn stage_licenses(gtk: &Path, stage: &Path) -> Result<()> {
    fs::copy("LICENSE", stage.join("LICENSE"))?;
    fs::copy(
        "THIRD_PARTY_LICENSES.txt",
        stage.join("THIRD_PARTY_LICENSES.txt"),
    )?;
    crate::msi_licenses::stage(Path::new("."), gtk, stage, &|name| {
        CRT_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
    })
}

/// Copies `source` to `target` recursively, leaving out entries for which
/// `skip` is true. A missing source is ignored.
fn copy_dir(source: &Path, target: &Path, skip: &dyn Fn(&Path) -> bool) -> Result<()> {
    if !source.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        if skip(&path) {
            continue;
        }
        let destination = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&path, &destination, skip)?;
        } else {
            fs::copy(&path, &destination)
                .with_context(|| format!("cannot copy {}", path.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rebuild of the same version (each build has a new `ProductCode`) must
    /// replace the installed lcmd, not install a second copy next to it.
    #[test]
    fn the_installer_replaces_an_installed_lcmd_of_the_same_version() {
        let wxs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/windows/lcmd.wxs");
        let source = fs::read_to_string(wxs).unwrap();
        let upgrade = source
            .split("<MajorUpgrade")
            .nth(1)
            .and_then(|rest| rest.split("/>").next())
            .expect("lcmd.wxs has a MajorUpgrade element");
        assert!(
            upgrade.contains(r#"AllowSameVersionUpgrades="yes""#),
            "MajorUpgrade must allow same-version upgrades: {upgrade}"
        );
    }

    /// lcmd looks for the helper by this name in its own folder.
    #[test]
    fn the_menu_helper_is_packed_under_the_name_lcmd_looks_for() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |path: &str| fs::read_to_string(root.join(path)).unwrap();
        assert!(
            read("crates/lcmd-shellmenu/src/client.rs").contains(&format!("\"{MENU_HELPER}\""))
        );
        let name = MENU_HELPER.trim_end_matches(".exe");
        assert!(read("crates/lcmd-shellmenu/Cargo.toml").contains(&format!("name = \"{name}\"")));
        assert_eq!(pdb_name(MENU_HELPER), "lcmd_shellmenu.pdb");
    }

    #[test]
    fn msi_versions_are_three_numbers() {
        assert_eq!(msi_version("0.1.0").unwrap(), "0.1.0");
        assert_eq!(msi_version("1.2.3-rc.1+abc").unwrap(), "1.2.3");
        assert!(msi_version("1.2").is_err());
        assert!(msi_version("1.x.3").is_err());
        assert!(msi_version("256.0.0").is_err());
        assert!(msi_version("1.0.65536").is_err());
    }

    #[test]
    fn prereleases_and_the_release_share_a_product_version_not_their_files() {
        // The installer replaces a package of the same version
        // (`AllowSameVersionUpgrades`), so each of these upgrades the one before.
        for version in ["1.0.0-beta.1", "1.0.0-beta.2", "1.0.0"] {
            assert_eq!(msi_version(version).unwrap(), "1.0.0");
        }
        assert_eq!(
            file_name("1.0.0-beta.1", ".msi"),
            "lcmd-1.0.0-beta.1-x86_64.msi"
        );
        assert!(msi_version("1.0.0-beta/1").is_err());
        let wxs = include_str!("../../../packaging/windows/lcmd.wxs");
        assert!(wxs.contains("AllowSameVersionUpgrades=\"yes\""));
    }

    #[test]
    fn options_come_from_the_environment_and_flags() {
        let env = |name: &str| (name == "LCMD_GTK_DIR").then(|| "D:\\gtk".to_owned());
        let options = Options::parse(&[], &env).unwrap();
        assert_eq!(options.gtk_dir, PathBuf::from("D:\\gtk"));
        assert_eq!(options.wix, PathBuf::from("wix"));
        let args = ["--version", "9.8.7", "--skip-build", "--wix", "w.exe"].map(str::to_owned);
        let options = Options::parse(&args, &env).unwrap();
        assert_eq!(options.version.as_deref(), Some("9.8.7"));
        assert!(options.skip_build);
        assert_eq!(options.wix, PathBuf::from("w.exe"));
        assert!(Options::parse(&["--bogus".to_owned()], &env).is_err());
        assert!(Options::parse(&["--gtk-dir".to_owned()], &env).is_err());
    }

    /// A minimal PE32+ image with one section holding an import table that
    /// names `a.dll` and `B.DLL`.
    fn sample_pe() -> Vec<u8> {
        let mut data = vec![0u8; 0x400];
        data[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        data[0x80..0x84].copy_from_slice(b"PE\0\0");
        data[0x86..0x88].copy_from_slice(&1u16.to_le_bytes()); // sections
        data[0x94..0x96].copy_from_slice(&240u16.to_le_bytes()); // optional header size
        let optional = 0x98;
        data[optional..optional + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        // Import directory at RVA 0x1000, size 60.
        let directory = optional + 112 + 8;
        data[directory..directory + 4].copy_from_slice(&0x1000u32.to_le_bytes());
        data[directory + 4..directory + 8].copy_from_slice(&60u32.to_le_bytes());
        // Section header: RVA 0x1000, raw data at 0x200, size 0x200.
        let section = optional + 240;
        data[section + 8..section + 12].copy_from_slice(&0x200u32.to_le_bytes());
        data[section + 12..section + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        data[section + 16..section + 20].copy_from_slice(&0x200u32.to_le_bytes());
        data[section + 20..section + 24].copy_from_slice(&0x200u32.to_le_bytes());
        // Two descriptors (20 bytes each) and a zero terminator; names after.
        data[0x200 + 12..0x200 + 16].copy_from_slice(&0x1100u32.to_le_bytes());
        data[0x200 + 32..0x200 + 36].copy_from_slice(&0x1108u32.to_le_bytes());
        data[0x300..0x305].copy_from_slice(b"a.dll");
        data[0x308..0x30d].copy_from_slice(b"B.DLL");
        data
    }

    #[test]
    fn reads_the_import_table() {
        assert_eq!(pe_imports(&sample_pe()).unwrap(), ["a.dll", "B.DLL"]);
        assert!(pe_imports(b"MZ nonsense").is_err());
        assert!(pe_imports(&sample_pe()[..0x1f0]).is_err());
    }

    #[test]
    fn loader_cache_paths_become_relative() {
        let listing = concat!(
            "# LoaderDir = C:\\x\n",
            "\"C:\\\\stage\\\\lib\\\\gdk-pixbuf-2.0\\\\a.dll\"\n",
            "\"//?/C:/s/Lib/gdk-pixbuf-2.0/2.10.0/b.dll\"\n",
            "\"svg\" 6 \"gdk-pixbuf\"\n"
        );
        let cache = relative_loader_cache(listing);
        assert_eq!(
            cache,
            concat!(
                "\"lib\\\\gdk-pixbuf-2.0\\\\a.dll\"\n",
                "\"lib\\\\gdk-pixbuf-2.0\\\\2.10.0\\\\b.dll\"\n",
                "\"svg\" 6 \"gdk-pixbuf\"\n"
            )
        );
    }
}
