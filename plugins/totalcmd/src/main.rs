//! Opens and packs archives in lcmd with packer plugins (WCX) of Total Commander and Double
//! Commander, opens places with their file system plugins (WFX), and shows fields of files
//! with their content plugins (WDX). Such a plugin is a library that is loaded into a program
//! and called; this program loads one and speaks lcmd's plugin protocol
//! (`docs/PLUGIN_PROTOCOL.md`) for it, so that its faults stay out of lcmd.
//!
//! From lcmd to the plugin:
//!
//! - [`packer`], [`filesystem`] and [`content`] answer the requests of lcmd, each for one
//!   kind; [`packing`] is the part of the first that writes archives,
//! - [`worker`] is the one thread all calls are made on,
//! - [`native`] loads and calls the plugin; the only place with `unsafe`,
//! - [`members`], [`entries`] and [`fields`] turn what it returns into what lcmd expects,
//! - [`detect`] tells which files a content plugin is for,
//! - [`talk`] passes the questions of a file system plugin on to the user.
//!
//! On Linux, [`wine`] runs the Windows build of this program for plugins for Windows.
//!
//! [`install`] makes a plugin of lcmd from a Total Commander plugin; [`exports`]
//! tells which kind it is, and [`describe`] asks the plugin itself what its file does not say.

mod binary;
mod content;
mod describe;
mod detect;
mod entries;
mod exports;
mod fields;
mod filesystem;
mod inf;
mod install;
mod members;
mod native;
mod packer;
mod packing;
mod process;
mod talk;
mod temporary;
mod text;
mod windows_names;
#[cfg(unix)]
mod wine;
mod worker;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use lcmd_plugin::Info;
use lcmd_plugin::protocol::Manifest;
use lcmd_plugin::protocol::filesystem::KIND as FILES;
use lcmd_plugin::protocol::manifest::FILE_NAME;
use lcmd_plugin::protocol::metadata::KIND as FIELDS;

use content::{Content, Fields};
use exports::Kind;
use filesystem::{Files, Places};
use install::Options;
use packer::{Archives, Packer};
use talk::Talk;
use temporary::Folder;
use worker::{Signals, Worker};

const HELP: &str = "\
Opens and packs archives in lcmd with packer plugins of Total Commander, opens places
with its file system plugins, and shows fields of files with its content plugins.

lcmd-totalcmd install PLUGIN.wcx [OPTIONS]
lcmd-totalcmd install PLUGIN.wfx [OPTIONS]
lcmd-totalcmd install PLUGIN.wdx [OPTIONS]
    Makes a plugin of lcmd from it. Turn it on in Preferences > Plugins.
    PLUGIN.wcx can also be the folder of an unpacked plugin. With pluginst.inf
    in it, the whole folder is copied. Of x.wcx and x.wcx64 the one that fits
    this program is used. On Linux a plugin for Windows runs through Wine.
    A content plugin, and a packer plugin that can write archives, is run once,
    to ask what it can do: install only plugins you trust.

    --suffix .xyz   files a packer plugin opens; repeat it for more. Needed
                    unless pluginst.inf has them.
    --name NAME     what it is called in lcmd
    --to FOLDER     the folder with lcmd's plugins, if not the usual one
    --time-limit SECONDS
                    how long the plugin may take to answer (default 30, or 60
                    through Wine)
    --replace       replace an installed plugin of that name, keep its settings
    --windows-program FILE
                    on Linux, for plugins for Windows: this program built for
                    Windows, if it is not next to this one as lcmd-totalcmd.exe
                    (64 bits) or lcmd-totalcmd32.exe (32 bits)
    --wine FILE     the Wine to use, if not the one in PATH

lcmd-totalcmd serve PLUGIN [--patience SECONDS] [--temporary FOLDER]
lcmd-totalcmd serve-wine PLUGIN [--patience SECONDS] [--wine FILE]
    What lcmd starts. SECONDS without a sign of life from the plugin are
    allowed before lcmd gives up (default 120). FOLDER is for the files it
    extracts or fetches.
";

/// The folder in the plugin's folder for what the Total Commander plugin saves.
const SETTINGS: &str = "settings";
/// What `--version` prints.
const VERSION: &str = concat!("lcmd-totalcmd ", env!("CARGO_PKG_VERSION"));
/// The names Total Commander itself uses for these files.
const PACKER_INI: &str = "pkplugin.ini";
const FILES_INI: &str = "fsplugin.ini";
const CONTENT_INI: &str = "contplug.ini";
const PATIENCE: Duration = Duration::from_mins(2);
/// lcmd kills the process two seconds after it has closed the input.
const STOP: Duration = Duration::from_secs(1);

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Install(Options),
    Serve(Served),
    /// Asks a plugin of this kind, for `install`.
    Describe(Kind, PathBuf),
    #[cfg(unix)]
    ServeWine(Served),
    /// With the server of Wine and the prefix.
    #[cfg(unix)]
    KeepWine(PathBuf, PathBuf),
}

/// What lcmd starts this program for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Served {
    plugin: PathBuf,
    patience: Duration,
    /// The parent of the folder for temporary files, if not the usual one.
    temporary: Option<PathBuf>,
    /// In Wine, the drive that shows `/`.
    root_drive: Option<char>,
    wine: Option<PathBuf>,
}

fn main() -> ExitCode {
    let result = match parse(std::env::args_os().skip(1).map(PathBuf::from)) {
        Ok(Command::Help) => {
            print!("{HELP}");
            Ok(())
        }
        Ok(Command::Version) => {
            println!("{VERSION}");
            Ok(())
        }
        Ok(Command::Install(options)) => std::env::current_exe()
            .map_err(|error| error.to_string())
            .and_then(|program| install::install(&options, &program))
            .map(|installed| {
                println!("Installed in {}", installed.folder.display());
                for note in installed.notes {
                    println!("Note: {note}");
                }
                println!("Turn it on in lcmd: Preferences > Plugins.");
            }),
        Ok(Command::Serve(served)) => serve(served),
        Ok(Command::Describe(kind, plugin)) => describe::tell(kind, &plugin),
        #[cfg(unix)]
        Ok(Command::ServeWine(served)) => serve_wine(served),
        #[cfg(unix)]
        Ok(Command::KeepWine(server, prefix)) => {
            wine::prefix::keep(&server, &prefix);
            Ok(())
        }
        Err(text) => Err(text),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(text) => {
            eprintln!("{text}");
            ExitCode::FAILURE
        }
    }
}

/// Arguments are paths, which need not be Unicode.
fn parse(mut args: impl Iterator<Item = PathBuf>) -> Result<Command, String> {
    let command = args.next();
    let command = command
        .as_deref()
        .and_then(Path::to_str)
        .unwrap_or("--help");
    let (is_install, is_wine) = match command {
        "install" => (true, cfg!(unix)),
        "serve" => (false, false),
        "describe" => {
            let kind = args.next();
            let kind = kind.as_deref().and_then(Path::to_str);
            return match (kind.and_then(describe::kind), args.next()) {
                (Some(kind), Some(plugin)) => Ok(Command::Describe(kind, plugin)),
                _ => Err("Only for lcmd-totalcmd itself.".into()),
            };
        }
        #[cfg(unix)]
        "serve-wine" => (false, true),
        #[cfg(unix)]
        "keep-wine" => {
            return match (args.next(), args.next()) {
                (Some(server), Some(prefix)) => Ok(Command::KeepWine(server, prefix)),
                _ => Err("Only for lcmd-totalcmd itself.".into()),
            };
        }
        "--version" => return Ok(Command::Version),
        "help" | "--help" | "-h" => return Ok(Command::Help),
        other => return Err(format!("Unknown command {other}\n\n{HELP}")),
    };
    let mut options = Options::default();
    let mut plugin = None;
    let mut patience = PATIENCE;
    let mut temporary = None;
    let mut root_drive = None;
    while let Some(arg) = args.next() {
        let name = arg.to_str().unwrap_or_default().to_owned();
        let mut path = || args.next().ok_or_else(|| format!("{name} needs a value."));
        let text = |path: PathBuf| {
            let text = path.into_os_string().into_string();
            text.map_err(|_| format!("The value of {name} is not Unicode."))
        };
        match name.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--replace" if is_install => options.replace = true,
            "--suffix" if is_install => options.suffixes.push(text(path()?)?),
            "--name" if is_install => options.name = Some(text(path()?)?),
            "--to" if is_install => options.to = Some(path()?),
            "--windows-program" if is_install && is_wine => {
                options.windows_programs.push(path()?);
            }
            "--wine" if is_wine => options.wine = Some(path()?),
            "--temporary" if !is_install && !is_wine => temporary = Some(path()?),
            "--root-drive" if !is_install && !is_wine => {
                root_drive = text(path()?)?.chars().next();
            }
            "--patience" if !is_install => patience = seconds(&text(path()?)?)?,
            "--time-limit" if is_install => options.time_limit = Some(seconds(&text(path()?)?)?),
            other if other.starts_with('-') => return Err(format!("Unknown option {other}")),
            _ if plugin.is_none() => plugin = Some(arg),
            _ => return Err("Only one plugin at a time.".into()),
        }
    }
    let plugin = plugin.ok_or("Which plugin? Give the path of its file.")?;
    if is_install {
        options.plugin = plugin;
        return Ok(Command::Install(options));
    }
    let served = Served {
        plugin,
        patience,
        temporary,
        root_drive,
        wine: options.wine,
    };
    #[cfg(unix)]
    if is_wine {
        return Ok(Command::ServeWine(served));
    }
    Ok(Command::Serve(served))
}

fn seconds(text: &str) -> Result<Duration, String> {
    let seconds = text.parse().map_err(|_| "Not a number of seconds.")?;
    Ok(Duration::from_secs(seconds))
}

/// Answers lcmd until it closes the input. The current folder is that of the plugin.
fn serve(served: Served) -> Result<(), String> {
    let failed = |what: &'static str| move |error: std::io::Error| format!("{what}: {error}");
    let streams = native::system::take_streams().map_err(failed("standard streams"))?;
    native::system::crash_without_dialog();

    let folder = std::env::current_dir().map_err(failed("current folder"))?;
    let info = info(&folder)?;
    let plugin = folder.join(served.plugin);
    let settings = folder.join(SETTINGS);
    // A folder for all users cannot be written to; the plugin cannot save then.
    let _ = std::fs::create_dir_all(&settings);
    let provides = |kind: &str| info.provides.iter().any(|provided| provided == kind);
    let ini = match () {
        () if provides(FILES) => FILES_INI,
        () if provides(FIELDS) => CONTENT_INI,
        () => PACKER_INI,
    };
    let is = |name| ini == name;
    let (is_packer, is_content) = (is(PACKER_INI), is(CONTENT_INI));
    let ini = settings.join(ini);
    let ini = ini.to_str().unwrap_or_default().to_owned();
    let patience = served.patience;
    if is_content {
        let worker = Worker::start(patience, move |signals| {
            Content::load(&plugin, &ini, signals)
        });
        let fields = Fields {
            info,
            worker: Arc::new(worker.map_err(failed("thread"))?),
        };
        let result = lcmd_plugin::serve_on(fields.clone(), streams.input, streams.output);
        fields.worker.stop(STOP);
        return result.map_err(failed("lcmd"));
    }
    let temporary = served.temporary.unwrap_or_else(std::env::temp_dir);
    let temporary = Folder::new(&temporary).map_err(failed("temporary folder"))?;
    if is_packer {
        let worker = Worker::start(patience, move |signals| {
            Packer::load(&plugin, &ini, signals)
        });
        let archives = Archives {
            info,
            worker: Arc::new(worker.map_err(failed("thread"))?),
            folder: Arc::new(temporary),
            root_drive: served.root_drive,
        };
        let result = lcmd_plugin::serve_on(archives.clone(), streams.input, streams.output);
        archives.worker.stop(STOP);
        archives.folder.remove();
        return result.map_err(failed("lcmd"));
    }
    let signals = Arc::<Signals>::default();
    let talk = Arc::new(Talk::new(Arc::clone(&signals)));
    let own = Arc::clone(&talk);
    let worker = Worker::start_with(signals, patience, move |signals| {
        Files::load(&plugin, &ini, signals, &own)
    });
    let places = Places::new(info, worker.map_err(failed("thread"))?, temporary, talk);
    let result = lcmd_plugin::serve_on(places.clone(), streams.input, streams.output);
    places.worker.stop(STOP);
    places.folder.remove();
    result.map_err(failed("lcmd"))
}

/// The same with the Windows build of this program, in Wine.
#[cfg(unix)]
fn serve_wine(served: Served) -> Result<(), String> {
    let failed = |what: &'static str| move |error: std::io::Error| format!("{what}: {error}");
    let streams = native::system::take_streams().map_err(failed("standard streams"))?;
    let folder = std::env::current_dir().map_err(failed("current folder"))?;
    let temporary = Folder::new(&std::env::temp_dir()).map_err(failed("temporary folder"))?;
    let plugin = served.plugin.into_os_string().into_string();
    let setup = wine::bridge::Setup {
        info: info(&folder)?,
        folder,
        plugin: plugin.map_err(|_| "The name of the plugin is not Unicode.")?,
        patience: served.patience,
        wine: served.wine,
    };
    wine::bridge::serve(setup, temporary, streams.input, streams.output)
}

/// What the manifest says, which lcmd compares.
fn info(folder: &Path) -> Result<Info, String> {
    let failed = |error: &dyn std::fmt::Display| format!("{FILE_NAME}: {error}");
    let bytes = std::fs::read(folder.join(FILE_NAME)).map_err(|error| failed(&error))?;
    let manifest = Manifest::parse(&bytes).map_err(|error| failed(&error))?;
    Ok(Info::new(
        &manifest.id,
        &manifest.version,
        &manifest.kinds(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(PathBuf::from))
    }

    #[test]
    fn the_command_line_is_understood() {
        assert_eq!(command(&[]), Ok(Command::Help));
        assert_eq!(command(&["install", "--help"]), Ok(Command::Help));
        let options = Options {
            plugin: "a.wcx".into(),
            suffixes: vec![".a".into(), "b".into()],
            name: Some("A".into()),
            to: Some("p".into()),
            replace: true,
            time_limit: Some(Duration::from_secs(9)),
            ..Options::default()
        };
        let line = "install --suffix .a a.wcx --suffix b --name A --to p --replace --time-limit 9";
        let args: Vec<&str> = line.split(' ').collect();
        assert_eq!(command(&args), Ok(Command::Install(options)));
        let served = Served {
            plugin: "plugin/a.wcx".into(),
            patience: Duration::from_secs(5),
            temporary: None,
            root_drive: None,
            wine: None,
        };
        assert_eq!(
            command(&["serve", "plugin/a.wcx", "--patience", "5"]),
            Ok(Command::Serve(served.clone()))
        );
        let own = Served {
            temporary: Some("t".into()),
            root_drive: Some('Z'),
            ..served.clone()
        };
        let line = "serve plugin/a.wcx --patience 5 --temporary t --root-drive Z";
        let args: Vec<&str> = line.split(' ').collect();
        assert_eq!(command(&args), Ok(Command::Serve(own)));
        assert_eq!(
            command(&["describe", "content", "a"]),
            Ok(Command::Describe(Kind::Content, "a".into()))
        );
        #[cfg(unix)]
        {
            let line = "serve-wine plugin/a.wcx --wine /w --patience 5";
            let served = Served {
                wine: Some("/w".into()),
                ..served
            };
            let args: Vec<&str> = line.split(' ').collect();
            assert_eq!(command(&args), Ok(Command::ServeWine(served)));
            let line = "install a --wine /w --windows-program x --windows-program y";
            let args: Vec<&str> = line.split(' ').collect();
            let options = Options {
                plugin: "a".into(),
                wine: Some("/w".into()),
                windows_programs: vec!["x".into(), "y".into()],
                ..Options::default()
            };
            assert_eq!(command(&args), Ok(Command::Install(options)));
        }
        for wrong in [
            &["install"][..],
            &["install", "a", "b"],
            &["install", "a", "--suffix"],
            &["install", "a", "--patience", "1"],
            &["serve", "a", "--patience", "x"],
            &["serve", "a", "--wine", "x"],
            &["keep-wine"],
            &["describe", "content"],
            &["describe", "files", "a"],
            &["serve", "a", "--time-limit", "1"],
            &["remove"],
        ] {
            assert!(command(wrong).is_err(), "{wrong:?}");
        }
    }
}
