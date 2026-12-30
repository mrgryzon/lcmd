//! `lcmd-totalcmd install`: makes a plugin of lcmd from a Total Commander plugin.
//!
//! Each gets a folder of its own with a copy of this program, so that lcmd treats them
//! as separate plugins: the user turns each on, and a crash stops only one.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lcmd_plugin::protocol::manifest::FILE_NAME;
use lcmd_plugin::protocol::{Manifest, PROTOCOL_VERSION};

use crate::describe::{self, Question};
use crate::exports::{Exports, Kind};
use crate::inf::{self, Inf};
use crate::native::wcx::Abilities;
use crate::text::hash;
#[cfg(unix)]
use crate::windows_names::is_possible;
#[cfg(unix)]
use crate::wine;
use crate::{SETTINGS, binary, content};

/// The folder of the Total Commander plugin in the plugin's folder.
const PLUGIN: &str = "plugin";
/// The most files and bytes of an unpacked plugin that are copied.
const MAX_FILES: usize = 2000;
const MAX_BYTES: u64 = 512 * 1024 * 1024;
/// The most suffixes lcmd takes.
const MAX_SUFFIXES: usize = 64;

/// What to install and how.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// The file, or the folder of an unpacked plugin.
    pub plugin: PathBuf,
    pub suffixes: Vec<String>,
    pub name: Option<String>,
    /// The folder with lcmd's plugins.
    pub to: Option<PathBuf>,
    pub replace: bool,
    /// Windows builds of this program, for plugins that run in Wine.
    pub windows_programs: Vec<PathBuf>,
    /// The Wine for them.
    pub wine: Option<PathBuf>,
    /// How long the plugin may take when it is asked something.
    pub time_limit: Option<Duration>,
}

/// What lcmd is told the plugin does.
enum Provides {
    /// Archives with these suffixes, and what it can write.
    Archives(Vec<String>, Abilities),
    /// A place, with these abilities besides listing and reading.
    Files(Vec<&'static str>),
    /// Fields of files.
    Fields(describe::Content),
}

/// A plugin that can be installed.
struct Source {
    path: PathBuf,
    /// The name of the file.
    file: String,
    /// The folder of the unpacked plugin.
    folder: PathBuf,
    /// The folders in it that lead to the file, each with a `/` at its end.
    inside: String,
    kind: Kind,
    /// Its functions, when they can be found out.
    exports: Option<Exports>,
    /// What came with it.
    inf: Option<Inf>,
    /// It is for Windows and runs in Wine.
    wine: Option<ForWine>,
}

/// What a plugin for Windows needs on Linux.
#[cfg_attr(not(unix), allow(dead_code))]
struct ForWine {
    /// The Windows build of this program.
    program: PathBuf,
    /// The Wine for it, if not the one in `PATH`.
    wine: Option<String>,
}

/// What was installed.
#[derive(Debug)]
pub struct Installed {
    pub folder: PathBuf,
    /// What the user should know about what it can do.
    pub notes: Vec<String>,
}

/// Installs the plugin. Only when it has to say something that is not in its file, it is
/// loaded for that, in a process of its own.
pub fn install(options: &Options, program: &Path) -> Result<Installed, String> {
    let source = Source::check(options, program)?;
    let stem = Path::new(&source.file).file_stem();
    let stem = stem.and_then(|stem| stem.to_str());
    let name = options.name.as_deref().or(stem).unwrap_or(&source.file);
    let id = id(name);
    let (mut provides, mut notes) = provides(options, &source)?;
    // What the plugin says comes later.
    check(&manifest(&id, name, &source, &provides))?;

    let plugins = match &options.to {
        Some(folder) => std::path::absolute(folder).map_err(|error| error.to_string())?,
        None => user_folder().ok_or("There is no plugin folder of the user; use --to.")?,
    };
    let target = plugins.join(&id);
    let exists = fs::symlink_metadata(&target).is_ok();
    if exists && !options.replace {
        return Err(format!(
            "{} exists. Use --replace to replace it, or --name to install the plugin under \
             another name.",
            target.display()
        ));
    }
    if exists && !is_installed_by_us(&target) {
        return Err(format!(
            "{} was not made by lcmd-totalcmd and is not replaced.",
            target.display()
        ));
    }
    if source.path.starts_with(&target) {
        return Err("The plugin to install is in the folder to replace.".into());
    }
    #[cfg(unix)]
    let wine = match &source.wine {
        Some(wine) => Some(try_wine(wine, &target)?),
        None => None,
    };

    // lcmd ignores folders with a dot, so it never sees half of a plugin.
    let new = plugins.join(format!(".{id}.new"));
    fs::create_dir_all(&plugins).map_err(failed(&plugins))?;
    remove_left(&new)?;
    fill(&new, &source, program)
        .and_then(|()| keep_settings(&target, &new))
        .and_then(|()| {
            let question = Question {
                kind: source.kind,
                folder: &new,
                file: &source.installed(),
                program: new.join(program_name()),
                #[cfg(unix)]
                wine,
                limit: options.time_limit,
            };
            ask(&question, &source, &mut provides, &mut notes)
        })
        .and_then(|()| {
            let manifest = manifest(&id, name, &source, &provides);
            check(&manifest)?;
            let path = new.join(FILE_NAME);
            fs::write(&path, manifest).map_err(failed(&path))
        })
        .and_then(|()| put_in_place(&new, &target, &plugins.join(format!(".{id}.old"))))
        .inspect_err(|_| {
            // The first error counts.
            let _ = fs::remove_dir_all(&new);
        })?;
    Ok(Installed {
        folder: target,
        notes,
    })
}

/// Whether lcmd takes the manifest: it applies the same rules.
fn check(manifest: &str) -> Result<(), String> {
    let checked = Manifest::parse(manifest.as_bytes());
    checked.map(drop).map_err(|error| match error.to_string() {
        text if text.starts_with("suffixes") => {
            "A suffix is a dot and 1 to 31 characters, without / and \\.".to_owned()
        }
        text => format!("The plugin cannot be described: {text}"),
    })
}

/// Completes `provides` with what only the plugin itself can say.
fn ask(
    question: &Question<'_>,
    source: &Source,
    provides: &mut Provides,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    match provides {
        Provides::Files(_) => {}
        Provides::Archives(_, can) => {
            let writes = |exports: &Exports| exports.has("PackFiles") || exports.has("DeleteFiles");
            if !source.exports.as_ref().is_none_or(writes) {
                return Ok(());
            }
            match question.abilities() {
                Ok(found) => {
                    *can = found;
                    notes.push(
                        "The plugin was run once, to ask it what it can write. Preferences > \
                         Plugins shows the answer."
                            .into(),
                    );
                }
                // Reading may work all the same; if not, the user sees why.
                Err(reason) => notes.push(format!(
                    "The plugin was run once, to ask it what it can write. That has failed, so \
                     its archives can only be read. {reason}"
                )),
            }
        }
        Provides::Fields(fields) => {
            let ran = "The plugin was run once, as only it knows its fields.";
            *fields = question
                .fields()
                .map_err(|reason| format!("{ran} That has failed: {reason}"))?;
            if fields.fields.is_empty() {
                return Err(format!("{ran} It has none that lcmd can show."));
            }
            notes.push(ran.into());
            if fields.left_out > 0 {
                notes.push(format!(
                    "{} of its fields are left out, as lcmd has no room for them.",
                    fields.left_out
                ));
            }
        }
    }
    Ok(())
}

/// What the plugin does, and what the user should know about it.
fn provides(options: &Options, source: &Source) -> Result<(Provides, Vec<String>), String> {
    if source.kind == Kind::Packer {
        let suffixes = suffixes(options, source.inf.as_ref())?;
        let notes = suffixes.iter().filter_map(|suffix| note(suffix)).collect();
        return Ok((Provides::Archives(suffixes, Abilities::default()), notes));
    }
    if source.kind == Kind::Content {
        if !options.suffixes.is_empty() {
            return Err(
                "This is a content plugin: it says itself which files it is for, so --suffix \
                 has no use."
                    .into(),
            );
        }
        // In the place of those it will tell.
        let field = ["field", "Field", "text"].map(|text| Some(text.to_owned()));
        let [id, label, kind] = field;
        let fields = describe::Content {
            fields: vec![[id, label, kind, None]],
            left_out: 0,
            extensions: None,
        };
        return Ok((Provides::Fields(fields), Vec::new()));
    }
    if !options.suffixes.is_empty() {
        return Err(
            "This is a file system plugin: it opens no files, so --suffix has no use.".into(),
        );
    }
    let Some(exports) = &source.exports else {
        let note = format!(
            "The functions of {} cannot be read, probably because the file is compressed. \
             Its files can only be read. If it was compressed with UPX, unpack it with \
             \"upx -d\" and install it again.",
            source.file
        );
        return Ok((Provides::Files(Vec::new()), vec![note]));
    };
    let can = exports.abilities();
    let mut notes = Vec::new();
    if !exports.has("FsGetFile") {
        notes.push("The plugin can list files but not read them.".into());
    }
    if can.contains(&"atomic_write") {
        notes.push("The plugin cannot rename, so files that exist are not replaced.".into());
    }
    Ok((Provides::Files(can), notes))
}

/// Endings of files only lcmd opens, whatever is in them. A test compares this and the
/// next list with lcmd.
const TAKEN: &[&str] = &[".iso", ".sqfs", ".squashfs"];

/// Endings of files lcmd opens itself when it recognises the content. It looks before it
/// asks plugins.
const SHARED: &[&str] = &[
    ".7z",
    ".bin",
    ".bz2",
    ".cue",
    ".dsk",
    ".eml",
    ".flp",
    ".gz",
    ".ima",
    ".img",
    ".luks",
    ".msg",
    ".oft",
    ".qcow",
    ".qcow2",
    ".rar",
    ".raw",
    ".tar",
    ".tar.bz2",
    ".tar.gz",
    ".tar.xz",
    ".tar.zst",
    ".tar.zstd",
    ".tbz",
    ".tbz2",
    ".tgz",
    ".txz",
    ".tzst",
    ".vdi",
    ".vfd",
    ".vhd",
    ".vhdx",
    ".vmdk",
    ".xz",
    ".zip",
    ".zst",
    ".zstd",
];

/// What the user should know about files with this ending.
fn note(suffix: &str) -> Option<String> {
    if TAKEN.contains(&suffix) {
        Some(format!(
            "lcmd always opens {suffix} files itself, so the plugin will not get them."
        ))
    } else if SHARED.contains(&suffix) {
        Some(format!(
            "lcmd opens most {suffix} files itself. The plugin gets only those that lcmd \
             does not recognise."
        ))
    } else {
        None
    }
}

/// The text for an error about `path`.
fn failed(path: &Path) -> impl Fn(std::io::Error) -> String + use<> {
    let path = path.display().to_string();
    move |error| format!("{path}: {error}")
}

impl Source {
    /// Finds the plugin, the file or the unpacked folder, and what is next to it.
    fn check(options: &Options, program: &Path) -> Result<Self, String> {
        let path = std::path::absolute(&options.plugin).map_err(|error| error.to_string())?;
        let mut inside = String::new();
        let (folder, inf, file) = if path.is_dir() {
            let inf = read_inf(&path);
            let file = inf.as_ref().and_then(|inf| inf.file.clone());
            let file = file
                .ok_or_else(|| format!("There is no {} that names the plugin.", inf::FILE_NAME))?;
            let (folders, file) = find_inside(&path, &file)?;
            inside = folders;
            (path, inf, file)
        } else {
            let file = path.file_name().and_then(|name| name.to_str());
            let file = file
                .ok_or("The name of the plugin is not Unicode.")?
                .to_owned();
            let folder = path.parent().ok_or("The plugin is in no folder.")?;
            let inf = read_inf(folder).map(|inf| about(inf, &file));
            (folder.to_path_buf(), inf, file)
        };
        if endings(&file).is_none() {
            return Err(format!(
                "{file} is neither a packer plugin (.wcx or .wcx64) nor a file system plugin \
                 (.wfx or .wfx64) nor a content plugin (.wdx or .wdx64)."
            ));
        }
        let own_folder = folder.join(&inside);
        let windows = for_wine(&own_folder, &file, options, program);
        let (path, file, wine) = match (fitting(&own_folder, file), windows) {
            (Ok((path, file)), _) => (path, file, None),
            (Err(_), Some(found)) => {
                let (file, wine) = found?;
                (own_folder.join(&file), file, Some(wine))
            }
            (Err(reason), None) => return Err(reason),
        };
        let exports = Exports::read(&path);
        let kind = kind(&file, exports.as_ref())?;
        if let Some(said) = inf.as_ref().and_then(|inf| inf.kind.as_ref())
            && said != kind_name(kind)
        {
            return Err(format!(
                "{} says that this is a {said} plugin, but {file} is a {} plugin.",
                inf::FILE_NAME,
                kind_name(kind)
            ));
        }
        Ok(Self {
            path,
            file,
            folder,
            inside,
            kind,
            exports,
            inf,
            wine,
        })
    }

    /// The file in the folder of the installed plugin.
    fn installed(&self) -> String {
        format!("{PLUGIN}/{}{}", self.inside, self.file)
    }
}

/// Where `named`, the file `pluginst.inf` names, is in the unpacked plugin `folder`: the folders
/// that lead to it, each with a `/` at its end, and its name. It must be in the folder itself,
/// so nothing leads out of it, neither `..` nor a link.
fn find_inside(folder: &Path, named: &str) -> Result<(String, String), String> {
    let wrong = || format!("{named} is not the name of a file in the folder of the plugin.");
    let mut parts: Vec<&str> = named.split(['/', '\\']).collect();
    let file = parts.pop().unwrap_or_default();
    let is_name = |part: &str| !matches!(part, "" | "." | "..") && !part.contains(':');
    if !is_name(file) {
        return Err(wrong());
    }
    let mut inside = String::new();
    for part in parts {
        // Written in any case, as for Windows; the exact name counts first.
        let entries = fs::read_dir(folder.join(&inside)).map_err(|_| wrong())?;
        let mut folders: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.eq_ignore_ascii_case(part))
            .collect();
        folders.sort_by_key(|name| name != part);
        let name = folders
            .first()
            .filter(|_| is_name(part))
            .ok_or_else(wrong)?;
        inside.push_str(name);
        inside.push('/');
    }
    Ok((inside, file.to_owned()))
}

/// What `inf` says about the plugin `file` next to it. Some packages have several plugins of
/// different kinds and name only one of them; for the others it says only that they are part of
/// a package.
fn about(inf: Inf, file: &str) -> Inf {
    let stem = |name: &str| Path::new(name).file_stem().map(OsStr::to_ascii_lowercase);
    let is_about = inf.file.as_deref().is_none_or(|named| {
        let named = named.rsplit(['/', '\\']).next().unwrap_or(named);
        stem(named) == stem(file) && endings(named) == endings(file)
    });
    if is_about { inf } else { Inf::default() }
}

/// The endings of the files of one kind of plugins, for 32 and for 64 bits.
const PACKERS: [&str; 2] = ["wcx", "wcx64"];
const FILE_SYSTEMS: [&str; 2] = ["wfx", "wfx64"];
const CONTENTS: [&str; 2] = ["wdx", "wdx64"];

/// The endings of the kind the name of `file` says.
fn endings(file: &str) -> Option<[&'static str; 2]> {
    let ending = Path::new(file).extension()?.to_str()?.to_ascii_lowercase();
    [PACKERS, FILE_SYSTEMS, CONTENTS]
        .into_iter()
        .find(|endings| endings.contains(&&*ending))
}

/// The kind as `pluginst.inf` has it.
fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Packer => PACKERS[0],
        Kind::FileSystem => FILE_SYSTEMS[0],
        Kind::Content => CONTENTS[0],
    }
}

/// The kind of the plugin by its functions. The name counts only when they are unknown, or
/// those of several kinds are there.
fn kind(file: &str, exports: Option<&Exports>) -> Result<Kind, String> {
    let named = match endings(file) {
        Some(FILE_SYSTEMS) => Kind::FileSystem,
        Some(CONTENTS) => Kind::Content,
        _ => Kind::Packer,
    };
    let Some(exports) = exports else {
        return Ok(named);
    };
    match &exports.kinds()[..] {
        [] => Err(format!(
            "{file} has neither the functions of a packer plugin nor those of a file system \
             plugin or a content plugin. Other kinds are not supported."
        )),
        kinds if kinds.contains(&named) => Ok(named),
        [first, ..] => Ok(*first),
    }
}

/// The plugin `file` in `folder`, or the one beside it for the other word size, as in
/// `x.wcx` and `x.wcx64`: the one this program can load.
fn fitting(folder: &Path, file: String) -> Result<(PathBuf, String), String> {
    let given = folder.join(&file);
    let Err(reason) = binary::check(&given) else {
        return Ok((given, file));
    };
    let beside = versions(folder, &file)
        .into_iter()
        .find(|name| *name != file && binary::check(&folder.join(name)).is_ok());
    let name = beside.ok_or(reason)?;
    Ok((folder.join(&name), name))
}

/// The names of `file` in `folder` with any ending of its kind of plugin.
fn versions(folder: &Path, file: &str) -> Vec<String> {
    let endings = endings(file).unwrap_or(PACKERS);
    let stem = Path::new(file).file_stem().map(OsStr::to_ascii_lowercase);
    // On systems that care about case, names are often written in several.
    let mut names: Vec<String> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            let path = Path::new(name);
            let ending = path.extension().map(OsStr::to_ascii_lowercase);
            path.file_stem().map(OsStr::to_ascii_lowercase) == stem
                && ending.is_some_and(|ending| endings.iter().any(|known| ending == *known))
        })
        .collect();
    names.sort();
    names
}

/// The version of the plugin `file` for Windows, and what runs it: the one for 64 bits
/// when there is a program for it. `None` when there is no plugin for Windows.
#[cfg(unix)]
fn for_wine(
    folder: &Path,
    file: &str,
    options: &Options,
    program: &Path,
) -> Option<Result<(String, ForWine), String>> {
    let versions = versions(folder, file);
    let of = |bits| {
        let fits = |name: &&String| binary::windows_bits(&folder.join(name)) == Some(bits);
        // The one that was named first.
        let named = versions.iter().filter(|name| *name == file).find(fits);
        named.or_else(|| versions.iter().find(fits))
    };
    let plugins: Vec<(u32, &String)> = [64, 32]
        .into_iter()
        .filter_map(|bits| Some((bits, of(bits)?)))
        .collect();
    let (first, _) = *plugins.first()?;
    let found = plugins
        .iter()
        .find_map(|(bits, name)| Some((name, windows_program(*bits, options, program)?)));
    let Some((name, windows)) = found else {
        return Some(Err(no_windows_program(first, options, program)));
    };
    if !is_possible(name) {
        return Some(Err(format!("{name} is no file name for Windows.")));
    }
    let wine = match options.wine.as_deref().map(absolute).transpose() {
        Ok(wine) => wine,
        Err(reason) => return Some(Err(reason)),
    };
    let wine = ForWine {
        program: windows,
        wine,
    };
    Some(Ok(((*name).clone(), wine)))
}

/// Windows needs no Wine.
#[cfg(not(unix))]
fn for_wine(_: &Path, _: &str, _: &Options, _: &Path) -> Option<Result<(String, ForWine), String>> {
    None
}

/// `path` for the manifest, from any current folder.
#[cfg(unix)]
fn absolute(path: &Path) -> Result<String, String> {
    let path = std::path::absolute(path).map_err(|error| error.to_string())?;
    let text = path.into_os_string().into_string();
    text.map_err(|_| "The path of Wine is not Unicode.".into())
}

/// The Windows build of this program for `bits`: one that was named, or next to it.
#[cfg(unix)]
fn windows_program(bits: u32, options: &Options, program: &Path) -> Option<PathBuf> {
    let beside = program.with_file_name(beside_name(bits));
    let mut all = options.windows_programs.iter().chain([&beside]);
    let found = all.find(|path| binary::windows_bits(path) == Some(bits));
    found.cloned()
}

#[cfg(unix)]
fn beside_name(bits: u32) -> &'static str {
    if bits == 32 {
        wine::PROGRAM_32
    } else {
        wine::PROGRAM
    }
}

#[cfg(unix)]
fn no_windows_program(bits: u32, options: &Options, program: &Path) -> String {
    let wrong = options
        .windows_programs
        .iter()
        .find(|path| binary::windows_bits(path).is_none());
    if let Some(path) = wrong {
        return format!("{} is not a program for Windows.", path.display());
    }
    let target = if bits == 32 { "i686" } else { "x86_64" };
    format!(
        "This is a {bits}-bit plugin for Windows. To run it, lcmd-totalcmd needs its own \
         {bits}-bit Windows program as well. Build it with \
         \"cargo build --release --target {target}-pc-windows-gnu\" (README.md says more), \
         then copy it to {} or name it with --windows-program.",
        program.with_file_name(beside_name(bits)).display()
    )
}

/// Makes sure that the plugin will start, and prepares Wine so that the first start is
/// quick. `target` is the folder it goes to.
#[cfg(unix)]
fn try_wine(wanted: &ForWine, target: &Path) -> Result<wine::prefix::Wine, String> {
    // The folder of an application of Flatpak: ~/.var/app/NAME.
    let mut parts = target.iter();
    let in_flatpak =
        parts.by_ref().any(|part| part == ".var") && parts.next() == Some("app".as_ref());
    if in_flatpak || wine::is_flatpak() {
        return Err(wine::NO_FLATPAK.into());
    }
    let wine = wine::prefix::Wine::find(wanted.wine.as_ref().map(Path::new))?;
    let bits = binary::windows_bits(&wanted.program).unwrap_or(64);
    wine.check(&wanted.program, bits)?;
    Ok(wine)
}

/// Makes the plugin of lcmd in the folder `new`, but for the manifest.
fn fill(new: &Path, source: &Source, program: &Path) -> Result<(), String> {
    fs::create_dir(new).map_err(failed(new))?;
    let copy = new.join(program_name());
    fs::copy(program, &copy).map_err(failed(&copy))?;
    #[cfg(unix)]
    if let Some(wine) = &source.wine {
        let copy = new.join(wine::PROGRAM);
        fs::copy(&wine.program, &copy).map_err(failed(&wine.program))?;
    }
    let inside = new.join(PLUGIN);
    fs::create_dir(&inside).map_err(failed(&inside))?;
    if source.inf.is_some() {
        // An unpacked plugin: everything in the folder is part of it.
        copy_folder(&source.folder, &inside)?;
    } else {
        fs::copy(&source.path, inside.join(&source.file)).map_err(failed(&source.path))?;
    }
    Ok(())
}

/// Renames `new` to `target`. What is there goes to `old` first, and is removed at the
/// end or comes back.
fn put_in_place(new: &Path, target: &Path, old: &Path) -> Result<(), String> {
    remove_left(old)?;
    let exists = fs::symlink_metadata(target).is_ok();
    if exists {
        fs::rename(target, old).map_err(failed(target))?;
    }
    if let Err(error) = fs::rename(new, target) {
        if exists {
            // The first error counts.
            let _ = fs::rename(old, target);
        }
        return Err(failed(target)(error));
    }
    if exists && let Err(error) = fs::remove_dir_all(old) {
        eprintln!("The old version is still in {}: {error}", old.display());
    }
    Ok(())
}

/// Removes what an interrupted installation has left at `path`.
fn remove_left(path: &Path) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok() {
        fs::remove_dir_all(path).map_err(failed(path))?;
    }
    Ok(())
}

/// Copies the settings the old version of the plugin has saved, if there is one.
fn keep_settings(target: &Path, new: &Path) -> Result<(), String> {
    let old = target.join(SETTINGS);
    if !fs::symlink_metadata(&old).is_ok_and(|old| old.is_dir()) {
        return Ok(());
    }
    let settings = new.join(SETTINGS);
    fs::create_dir(&settings).map_err(failed(&settings))?;
    copy_folder(&old, &settings)
}

fn program_name() -> String {
    format!("lcmd-totalcmd{}", std::env::consts::EXE_SUFFIX)
}

fn is_installed_by_us(folder: &Path) -> bool {
    folder.join(FILE_NAME).is_file() && folder.join(program_name()).is_file()
}

fn read_inf(folder: &Path) -> Option<Inf> {
    // The name is written in any case, also on systems that care.
    let entry = fs::read_dir(folder).ok()?.flatten().find(|entry| {
        entry.file_name().eq_ignore_ascii_case(inf::FILE_NAME)
            && entry.file_type().is_ok_and(|kind| kind.is_file())
    })?;
    let mut bytes = Vec::new();
    let file = fs::File::open(entry.path()).ok()?;
    file.take(64 * 1024).read_to_end(&mut bytes).ok()?;
    Some(inf::parse(&bytes))
}

/// The suffixes given, else those of `pluginst.inf`, as the manifest wants them.
fn suffixes(options: &Options, inf: Option<&Inf>) -> Result<Vec<String>, String> {
    let given = if options.suffixes.is_empty() {
        inf.map_or(&[][..], |inf| &inf.suffixes)
    } else {
        &options.suffixes
    };
    let mut suffixes: Vec<String> = given
        .iter()
        .map(|suffix| format!(".{}", suffix.trim_start_matches('.').to_lowercase()))
        .collect();
    suffixes.sort();
    suffixes.dedup();
    if suffixes.is_empty() {
        return Err(
            "Which files does the plugin open? Give their ending, as in --suffix .xyz".into(),
        );
    }
    Ok(suffixes)
}

/// A valid id for `name`. Names that differ only in characters an id cannot have get
/// different ones.
fn id(name: &str) -> String {
    let mut plain = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            plain.push(c);
        } else if !plain.is_empty() && !plain.ends_with('-') {
            plain.push('-');
        }
    }
    plain.truncate(40);
    let plain = plain.trim_end_matches('-');
    let mut id = format!("totalcmd.{plain}");
    if plain.is_empty() || plain != name.to_ascii_lowercase() {
        if !id.ends_with('.') {
            id.push('-');
        }
        // Writing to a string does not fail.
        let _ = write!(id, "{:08x}", hash(name));
    }
    id
}

fn manifest(id: &str, name: &str, source: &Source, provides: &Provides) -> String {
    let text = |text: &str| toml::Value::from(clean(text)).to_string();
    let file = &source.file;
    let described = source
        .inf
        .as_ref()
        .and_then(|inf| inf.description.as_deref());
    let description = described.map_or_else(
        || format!("The Total Commander plugin {file}"),
        |description| format!("{description} (Total Commander plugin {file})"),
    );
    let system = if cfg!(windows) { "windows" } else { "linux" };
    let command = if source.wine.is_some() {
        "serve-wine"
    } else {
        "serve"
    };
    let mut args = vec![command.to_owned(), source.installed()];
    if let Some(wine) = source.wine.as_ref().and_then(|wine| wine.wine.as_ref()) {
        args.extend(["--wine".to_owned(), wine.clone()]);
    }
    let provides = match provides {
        Provides::Archives(suffixes, can) => format!(
            "kind = \"archive\"\n\
             type = \"wcx\"\n\
             label = {name}\n\
             suffixes = {suffixes}\n\
             check = true\n\
             local_path = true\n\
             ordered = true\n\
             {writing}",
            name = text(name),
            suffixes = toml::Value::from(suffixes.clone()),
            writing = writing(*can),
        ),
        Provides::Fields(fields) => provider(name, fields),
        Provides::Files(can) => format!(
            "kind = \"filesystem\"\n\
             scheme = \"wfx\"\n\
             label = {name}\n\
             can = {can}\n\
             requests = \"one\"\n\
             local_path = true\n",
            name = text(name),
            can = toml::Value::from(can.clone()),
        ),
    };
    format!(
        "# Made by lcmd-totalcmd.\n\
         id = {id}\n\
         name = {name}\n\
         version = \"{version}\"\n\
         description = {description}\n\
         protocol = {PROTOCOL_VERSION}\n\
         \n\
         [program.{system}]\n\
         file = \"{program}\"\n\
         args = {args}\n\
         \n\
         [[provides]]\n\
         {provides}",
        id = text(id),
        name = text(name),
        version = env!("CARGO_PKG_VERSION"),
        description = text(&description),
        program = program_name(),
        args = toml::Value::from(args),
    )
}

/// The keys of the manifest for an archive type that can be written.
fn writing(can: Abilities) -> String {
    let words = [
        ("create", can.create),
        ("add", can.add),
        ("delete", can.delete),
    ];
    let words: Vec<&str> = words
        .into_iter()
        .filter_map(|(word, can)| can.then_some(word))
        .collect();
    if words.is_empty() {
        return String::new();
    }
    let encrypts = can.encrypt && (can.create || can.add);
    format!(
        "can = {}\nencrypts = {encrypts}\n",
        toml::Value::from(words)
    )
}

/// Whether the manifest can have this suffix, by the rule of lcmd.
fn is_suffix(suffix: &str) -> bool {
    let is_wrong = |c: char| c.is_control() || c.is_ascii_uppercase() || matches!(c, '/' | '\\');
    (2..=32).contains(&suffix.len()) && !suffix.contains(is_wrong)
}

/// The table of a metadata provider with these fields.
fn provider(name: &str, fields: &describe::Content) -> String {
    let text = |text: &str| toml::Value::from(clean(text)).to_string();
    let suffixes: Vec<String> = fields
        .extensions
        .iter()
        .flatten()
        .map(|extension| format!(".{extension}"))
        .collect();
    let is_possible = (1..=MAX_SUFFIXES).contains(&suffixes.len())
        && suffixes.iter().all(|suffix| is_suffix(suffix));
    let files = if is_possible {
        format!("suffixes = {}\n", toml::Value::from(suffixes))
    } else {
        // This program finds out by itself which ones the plugin is for.
        "all = true\nfolders = true\n".to_owned()
    };
    let mut table = format!(
        "kind = \"metadata\"\n\
         id = \"{id}\"\n\
         name = {name}\n\
         {files}\
         requests = \"one\"\n",
        id = content::TABLE,
        name = text(name),
    );
    for field in &fields.fields {
        table.push_str("\n[[provides.fields]]\n");
        for (key, value) in ["id", "label", "type", "unit"].into_iter().zip(field) {
            if let Some(value) = value {
                // Writing to a string does not fail.
                let _ = writeln!(table, "{key} = {}", text(value));
            }
        }
    }
    table
}

/// `text` without control characters, not longer than a description may be.
fn clean(text: &str) -> String {
    let text = text.chars().filter(|c| !c.is_control());
    text.take(500).collect()
}

/// lcmd's plugin folder of the user, unless it is portable or a Flatpak.
fn user_folder() -> Option<PathBuf> {
    Some(data_folder()?.join("lcmd").join("plugins"))
}

/// Where programs keep the data of the user.
pub fn data_folder() -> Option<PathBuf> {
    let folder = |name: &str| {
        let path = PathBuf::from(std::env::var_os(name)?);
        path.is_absolute().then_some(path)
    };
    if cfg!(windows) {
        folder("APPDATA")
    } else {
        folder("XDG_DATA_HOME").or_else(|| Some(folder("HOME")?.join(".local/share")))
    }
}

/// Copies the files and folders in `from` to the folder `to`. Links are left out.
fn copy_folder(from: &Path, to: &Path) -> Result<(), String> {
    let mut left = vec![(from.to_path_buf(), to.to_path_buf())];
    let (mut files, mut bytes) = (0, 0);
    while let Some((from, to)) = left.pop() {
        let failed = failed(&from);
        for entry in fs::read_dir(&from).map_err(&failed)? {
            let entry = entry.map_err(&failed)?;
            let kind = entry.file_type().map_err(&failed)?;
            let target = to.join(entry.file_name());
            files += 1;
            if kind.is_dir() {
                fs::create_dir(&target).map_err(&failed)?;
                left.push((entry.path(), target));
            } else if kind.is_file() {
                bytes += entry.metadata().map_err(&failed)?.len();
                if bytes <= MAX_BYTES {
                    fs::copy(entry.path(), &target).map_err(&failed)?;
                }
            }
            if files > MAX_FILES || bytes > MAX_BYTES {
                return Err(format!(
                    "There is too much next to {} for a plugin: unpack it into a folder of \
                     its own.",
                    inf::FILE_NAME
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use lcmd_plugin::protocol::manifest::is_valid_id;

    use super::*;

    #[test]
    fn ids_are_valid_and_differ() {
        assert_eq!(id("Seven_Zip2"), "totalcmd.seven_zip2");
        let names = [
            "a b",
            "a-b",
            "a+b",
            "Żółw",
            "Zolw",
            "...",
            "",
            "con",
            "日本",
            "日本語",
            "a.",
            "a-",
            "a",
            &"x".repeat(300),
            &"x".repeat(301),
        ];
        let mut ids: Vec<String> = names.iter().map(|name| id(name)).collect();
        for id in &ids {
            assert!(is_valid_id(id), "{id}");
        }
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), names.len(), "{ids:?}");
    }

    #[test]
    fn the_endings_lcmd_knows_are_those_of_lcmd() {
        use lcmd_formats::archive::{ArchiveVfs, is_archive_name, needs_content_probe};
        for format in ArchiveVfs::default().formats() {
            for suffix in format.suffixes().iter() {
                assert!(note(suffix).is_some(), "{suffix} is missing");
            }
        }
        let knows = |suffix: &str| {
            let name = format!("a{suffix}");
            is_archive_name(&name) || needs_content_probe(&name)
        };
        for suffix in TAKEN.iter().chain(SHARED) {
            assert!(knows(suffix), "{suffix}");
        }
        // Those of well-known plugins.
        for suffix in [
            ".iso", ".img", ".7z", ".bz2", ".lzma", ".msi", ".nrg", ".mdf",
        ] {
            assert_eq!(knows(suffix), note(suffix).is_some(), "{suffix}");
        }
    }

    fn source(file: &str) -> Source {
        Source {
            path: PathBuf::new(),
            file: file.into(),
            folder: PathBuf::new(),
            inside: String::new(),
            kind: Kind::Packer,
            exports: None,
            inf: Some(Inf {
                description: Some(format!("\"\n[x]\u{7}{}", "ż".repeat(600))),
                ..Inf::default()
            }),
            wine: None,
        }
    }

    #[test]
    fn manifests_survive_hostile_texts() {
        let provides = Provides::Archives(vec![".x\"y".into()], Abilities::default());
        let text = manifest(
            "totalcmd.x",
            "A \"name\" \\",
            &source("x'\".wcx"),
            &provides,
        );
        let manifest = Manifest::parse(text.as_bytes()).unwrap();
        assert_eq!(manifest.name, "A \"name\" \\");
        assert_eq!(
            manifest.program_on(cfg!(windows)).unwrap().args,
            ["serve", "plugin/x'\".wcx"]
        );
        let kind = &manifest.archive_types()[0];
        assert_eq!(kind.suffixes, [".x\"y"]);
        assert!(kind.check && kind.local_path && kind.ordered);
        assert!(!kind.writing.changes() && !kind.writing.encrypts);
    }

    #[test]
    fn manifests_survive_hostile_fields() {
        let field = |id: &str, label: &str, kind: &str, unit: Option<&str>| {
            [Some(id), Some(label), Some(kind), unit].map(|text| text.map(str::to_owned))
        };
        let mut fields = describe::Content {
            fields: vec![
                field("a", "A \"b\"\n''c", "number", Some("\"s\\")),
                field("b", "[[x]]", "text", None),
            ],
            left_out: 0,
            extensions: Some(vec!["mp3".into(), "ż\"".into()]),
        };
        let parse = |fields: &describe::Content| {
            let provides = Provides::Fields(fields.clone());
            let text = manifest("totalcmd.x", "X", &source("x.wdx"), &provides);
            Manifest::parse(text.as_bytes())
        };
        let table = parse(&fields).unwrap().metadata_types()[0].clone();
        assert_eq!(table.suffixes, [".mp3", ".ż\""]);
        assert!(!table.all && !table.folders);
        assert_eq!(table.fields[0].label, "A \"b\"''c");
        assert_eq!(table.fields[0].unit.as_deref(), Some("\"s\\"));
        assert_eq!(table.fields[1].label, "[[x]]");
        // Extensions lcmd cannot have: the adapter looks at every file.
        let many = (0..65).map(|n| n.to_string()).collect();
        for extensions in [None, Some(vec!["a/b".into()]), Some(Vec::new()), Some(many)] {
            fields.extensions = extensions;
            let table = parse(&fields).unwrap().metadata_types()[0].clone();
            assert!(table.all && table.folders && table.suffixes.is_empty());
        }
        fields.fields[0] = field("A b", "A", "number", None);
        assert!(parse(&fields).is_err());
        fields.fields[0] = field("a", "A", "colour", None);
        assert!(parse(&fields).is_err());
    }

    #[test]
    fn lcmd_takes_every_manifest_of_a_packer() {
        use lcmd_plugin::protocol::archive_write::Ability;
        for bits in 0..16 {
            let is = |bit: u32| bits & (1 << bit) != 0;
            let can = Abilities {
                create: is(0),
                add: is(1),
                delete: is(2),
                encrypt: is(3),
            };
            let provides = Provides::Archives(vec![".x".into()], can);
            let text = manifest("totalcmd.x", "X", &source("x.wcx"), &provides);
            let writing = Manifest::parse(text.as_bytes()).unwrap().archive_types()[0]
                .writing
                .clone();
            for (ability, expected) in [
                (Ability::Create, can.create),
                (Ability::Add, can.add),
                (Ability::Delete, can.delete),
                (Ability::Rename, false),
                (Ability::Links, false),
            ] {
                assert_eq!(writing.can(ability), expected);
            }
            assert_eq!(writing.encrypts, can.encrypt && (can.create || can.add));
        }
    }

    #[test]
    fn lcmd_takes_every_manifest_of_a_file_system() {
        const ALL: [&str; 6] = [
            "FsPutFile",
            "FsMkDir",
            "FsDeleteFile",
            "FsRemoveDir",
            "FsRenMovFile",
            "FsSetTime",
        ];
        for some in 0..1 << ALL.len() {
            let names = ALL.iter().enumerate();
            let names = names.filter(|(index, _)| some & (1 << index) != 0);
            let exports: Exports = names.map(|(_, name)| (*name).to_owned()).collect();
            let provides = Provides::Files(exports.abilities());
            let text = manifest("totalcmd.x", "A \"name\"", &source("x.wfx"), &provides);
            let manifest = Manifest::parse(text.as_bytes()).unwrap();
            let place = &manifest.file_systems()[0];
            assert_eq!((&*place.scheme, &*place.label), ("wfx", "A \"name\""));
            assert!(place.local_path && place.fields.is_empty());
            assert_eq!(place.can.len(), exports.abilities().len());
        }
    }

    #[test]
    fn the_functions_tell_the_kind_and_the_name_only_without_them() {
        let of = |names: &str| -> Exports { names.split(' ').map(str::to_owned).collect() };
        let packer = "OpenArchive ProcessFile CloseArchive";
        let files = "FsInit FsFindFirst FsFindNext FsFindClose";
        assert_eq!(kind("a.wcx", Some(&of(files))), Ok(Kind::FileSystem));
        assert_eq!(kind("a.wfx64", Some(&of(packer))), Ok(Kind::Packer));
        let both = of(&format!("{packer} {files}"));
        assert_eq!(kind("a.wcx", Some(&both)), Ok(Kind::Packer));
        assert_eq!(kind("a.WFX", Some(&both)), Ok(Kind::FileSystem));
        assert_eq!(kind("a.wcx64", None), Ok(Kind::Packer));
        assert_eq!(kind("a.wfx", None), Ok(Kind::FileSystem));
        assert!(kind("a.wfx", Some(&of("ContentGetValue"))).is_err());
        let content = "ContentGetSupportedField ContentGetValueW";
        assert_eq!(kind("a.wcx", Some(&of(content))), Ok(Kind::Content));
        assert_eq!(kind("a.wdx64", None), Ok(Kind::Content));
        // File system plugins have fields for their own files.
        let both = of(&format!("{content} {files}"));
        assert_eq!(kind("a.wfx", Some(&both)), Ok(Kind::FileSystem));
        assert_eq!(kind("a.wcx", Some(&both)), Ok(Kind::FileSystem));
        assert_eq!(kind("a.wdx", Some(&both)), Ok(Kind::Content));
    }
}
