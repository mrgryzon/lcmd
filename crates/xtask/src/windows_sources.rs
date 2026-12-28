//! The source code of the libraries the Windows packages ship, as one archive to
//! publish beside them (`cargo xtask dist-windows-sources`).
//!
//! It holds the source archive of every library of
//! [`LIBRARIES`](crate::msi_licenses::LIBRARIES), unchanged and under the name
//! gvsbuild gives it, the Rust crates that librsvg's `Cargo.lock` pins, gvsbuild
//! itself (its recipes, patches and build scripts) and the scripts of lcmd that
//! run it. Every download is checked against a SHA-256 sum kept in the
//! repository; the crates' sums are those of the `Cargo.lock` inside librsvg's
//! checked archive. Nothing downloaded is ever run.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;

use crate::msi_licenses::{GVSBUILD, LIBRARIES};

/// The sum of gvsbuild's source distribution of the version [`GVSBUILD`], the
/// one `setup-build-env.ps1` installs, as published on the Python Package Index.
const GVSBUILD_SHA256: &str = "b95e6747a7db7052f7627792e74df1c832cb5213e49f12e83931dc9c37ccd165";
/// The files of the repository that run gvsbuild: the script and what it uses.
const SCRIPTS: &[&str] = &[
    "packaging/windows/setup-build-env.ps1",
    "packaging/windows/env.ps1",
    "packaging/windows/gtk-stack.psd1",
];
/// Where finished downloads are kept: a second run fetches nothing twice.
const DOWNLOADS: &str = "target/windows-sources";
const ATTEMPTS: u32 = 4;
/// 1980-01-02 00:00 UTC: the earliest date of the archive's files. gvsbuild
/// zips them, and ZIP holds no date before 1980 in any time zone.
const EARLIEST_MTIME: u64 = 315_619_200;

/// A file to download.
struct Source {
    url: String,
    /// Its path inside the archive, `/` separated.
    path: String,
    sha256: String,
}

/// The name of the archive.
pub fn file_name() -> String {
    format!("lcmd-{}-windows-sources.tar", env!("CARGO_PKG_VERSION"))
}

/// `cargo xtask dist-windows-sources`, run in the root of the repository.
pub fn run(args: &[String]) -> Result<()> {
    if !args.is_empty() {
        bail!("usage: cargo xtask dist-windows-sources");
    }
    let output = Path::new("target/dist").join(file_name());
    build(Path::new("."), Path::new(DOWNLOADS), &output, &download)
}

/// Writes `output`. It is absent afterwards unless everything went well.
fn build(
    repository: &Path,
    downloads: &Path,
    output: &Path,
    download: &dyn Fn(&str, &Path) -> Result<()>,
) -> Result<()> {
    match fs::remove_file(output) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(error)
                .with_context(|| format!("cannot remove the old {}", output.display()));
        }
        _ => {}
    }
    fs::create_dir_all(downloads)?;

    let mut sources = library_sources();
    for source in &sources {
        fetch(downloads, source, download)?;
    }
    let librsvg = LIBRARIES
        .iter()
        .find(|library| library.name == "librsvg")
        .context("the table has no librsvg")?;
    let lock = cargo_lock(&downloads.join(librsvg.archive), librsvg.version)?;
    let crates = crate_sources(&lock)?;
    println!(">> {} crates of librsvg's Cargo.lock", crates.len());
    for source in &crates {
        fetch(downloads, source, download)?;
    }
    sources.extend(crates);

    if let Some(folder) = output.parent() {
        fs::create_dir_all(folder)?;
    }
    let part = output.with_extension("tar.part");
    let written = write_archive(repository, downloads, &sources, &part).and_then(|()| {
        fs::rename(&part, output).with_context(|| format!("cannot write {}", output.display()))
    });
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written?;
    println!(
        "wrote {} ({} source archives, {} MB)",
        output.display(),
        sources.len(),
        fs::metadata(output)?.len().div_ceil(1_000_000)
    );
    Ok(())
}

/// gvsbuild and the libraries of the table.
fn library_sources() -> Vec<Source> {
    let gvsbuild = Source {
        url: format!(
            "https://files.pythonhosted.org/packages/source/g/gvsbuild/gvsbuild-{GVSBUILD}.tar.gz"
        ),
        path: format!("gvsbuild-{GVSBUILD}.tar.gz"),
        sha256: GVSBUILD_SHA256.to_owned(),
    };
    std::iter::once(gvsbuild)
        .chain(LIBRARIES.iter().map(|library| Source {
            url: library.source.to_owned(),
            path: format!("libraries/{}", library.archive),
            sha256: library.sha256.to_owned(),
        }))
        .collect()
}

/// `Cargo.lock` of librsvg's source archive.
fn cargo_lock(archive: &Path, version: &str) -> Result<String> {
    let wanted = format!("librsvg-{version}/Cargo.lock");
    let file = File::open(archive)?;
    let mut tar = tar::Archive::new(liblzma::read::XzDecoder::new(file));
    for entry in tar.entries()? {
        let entry = entry?;
        if entry.path()?.as_ref() == Path::new(&wanted) {
            let mut lock = String::new();
            entry.take(16 << 20).read_to_string(&mut lock)?;
            return Ok(lock);
        }
    }
    bail!("{} has no {wanted}", archive.display());
}

/// The crates of a `Cargo.lock`, those of its own workspace aside.
fn crate_sources(lock: &str) -> Result<Vec<Source>> {
    let lock: toml::Table = toml::from_str(lock).context("cannot parse librsvg's Cargo.lock")?;
    let packages = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .context("librsvg's Cargo.lock has no packages")?;
    let mut sources = Vec::new();
    for package in packages {
        let field = |key: &str| package.get(key).and_then(toml::Value::as_str);
        let Some(registry) = field("source") else {
            continue;
        };
        let (Some(name), Some(version)) = (field("name"), field("version")) else {
            bail!("a package of librsvg's Cargo.lock has no name or version");
        };
        if registry != "registry+https://github.com/rust-lang/crates.io-index" {
            bail!("the crate {name} {version} of librsvg does not come from crates.io: {registry}");
        }
        let plain = |text: &str| {
            !text.is_empty()
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-.+".contains(c))
        };
        if !plain(name) || !plain(version) {
            bail!("unexpected crate name or version: {name} {version}");
        }
        let sha256 = field("checksum")
            .filter(|sum| is_sha256(sum))
            .with_context(|| format!("the crate {name} {version} of librsvg has no checksum"))?;
        sources.push(Source {
            url: format!("https://static.crates.io/crates/{name}/{name}-{version}.crate"),
            path: format!("librsvg-crates/{name}-{version}.crate"),
            sha256: sha256.to_owned(),
        });
    }
    if sources.is_empty() {
        bail!("librsvg's Cargo.lock lists no crates");
    }
    Ok(sources)
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The file of `source` in `downloads`, fetched unless it is there already with
/// the right sum. A file under its final name has passed the check.
fn fetch(
    downloads: &Path,
    source: &Source,
    download: &dyn Fn(&str, &Path) -> Result<()>,
) -> Result<()> {
    let name = file_part(&source.path);
    let target = downloads.join(name);
    if target.is_file() && sha256(&target)? == source.sha256 {
        return Ok(());
    }
    let part = downloads.join(format!("{name}.part"));
    let mut attempt = 1;
    loop {
        println!(">> downloading {}", source.url);
        let result = download(&source.url, &part).and_then(|()| {
            let found = sha256(&part)?;
            if found != source.sha256 {
                bail!("wrong SHA-256 sum: {found}, expected {}", source.sha256);
            }
            fs::rename(&part, &target)?;
            Ok(())
        });
        let Err(error) = result else {
            return Ok(());
        };
        let _ = fs::remove_file(&part);
        if attempt == ATTEMPTS {
            return Err(error.context(format!("cannot download {}", source.url)));
        }
        eprintln!("attempt {attempt} of {ATTEMPTS} failed: {error:#}");
        // No waiting in the tests.
        if !cfg!(test) {
            sleep(Duration::from_secs(u64::from(attempt) * 5));
        }
        attempt += 1;
    }
}

fn file_part(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Downloads with curl, which Linux and Windows have.
fn download(url: &str, target: &Path) -> Result<()> {
    let status = Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        // Gives up on a server that sends next to nothing for a minute.
        .args(["--connect-timeout", "30"])
        .args(["--speed-limit", "1000", "--speed-time", "60"])
        .arg("--output")
        .arg(target)
        .arg("--")
        .arg(url)
        .status()
        .context("failed to run curl")?;
    if !status.success() {
        bail!("curl failed: {status}");
    }
    Ok(())
}

fn sha256(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    let mut text = String::new();
    for byte in hash.finalize() {
        let _ = write!(text, "{byte:02x}");
    }
    Ok(text)
}

fn write_archive(
    repository: &Path,
    downloads: &Path,
    sources: &[Source],
    output: &Path,
) -> Result<()> {
    let root = file_name().trim_end_matches(".tar").to_owned();
    let mtime = mtime(repository);
    let mut archive = tar::Builder::new(File::create(output)?);
    let mut add = |path: &str, size: u64, data: &mut dyn Read| -> Result<()> {
        let mut header = tar::Header::new_gnu();
        header.set_size(size);
        header.set_mode(0o644);
        header.set_mtime(mtime);
        archive
            .append_data(&mut header, format!("{root}/{path}"), data)
            .with_context(|| format!("cannot add {path} to the archive"))
    };

    let readme = readme();
    add("README.txt", readme.len() as u64, &mut readme.as_bytes())?;
    for script in SCRIPTS {
        let data =
            fs::read(repository.join(script)).with_context(|| format!("cannot read {script}"))?;
        let path = format!("build-scripts/{}", file_part(script));
        add(&path, data.len() as u64, &mut data.as_slice())?;
    }
    for source in sources {
        let mut file = File::open(downloads.join(file_part(&source.path)))?;
        let size = file.metadata()?.len();
        add(&source.path, size, &mut file)?;
    }
    archive.into_inner()?.sync_all()?;
    Ok(())
}

/// The date of every file of the archive, so that the same source gives the same
/// archive: `SOURCE_DATE_EPOCH`, else that of the commit, never before
/// [`EARLIEST_MTIME`].
fn mtime(repository: &Path) -> u64 {
    std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .or_else(|| {
            let output = Command::new("git")
                .arg("-C")
                .arg(repository)
                .args(["log", "-1", "--format=%ct"])
                .output()
                .ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
        })
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
        .max(EARLIEST_MTIME)
}

fn readme() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let mut text = format!(
        "Source code of the libraries in the Windows packages of lcmd {version}\n\
         =====================================================================\n\n\
         The Windows installer and the portable archive of lcmd {version} contain GTK 4,\n\
         libadwaita and the libraries they use, built with gvsbuild {GVSBUILD}. Their\n\
         licence texts are in the folder licenses of the packages. lcmd's own source\n\
         is published with the same release.\n\n\
         Contents\n\
         --------\n\
         gvsbuild-{GVSBUILD}.tar.gz\n\
         \x20 gvsbuild itself: its recipes, patches and build scripts.\n\
         build-scripts/\n\
         \x20 setup-build-env.ps1 of lcmd, which installs gvsbuild and runs it,\n\
         \x20 gtk-stack.psd1, its version and list of projects, and env.ps1, which\n\
         \x20 sets the environment of a build.\n\
         libraries/\n\
         \x20 The unchanged source archive of each library, under the name gvsbuild\n\
         \x20 gives it (listed below).\n\
         librsvg-crates/\n\
         \x20 The Rust crates that the Cargo.lock of librsvg pins. This includes crates\n\
         \x20 that only its tests or other platforms use.\n\n\
         How to rebuild\n\
         --------------\n\
         1. Copy the files of libraries/ to C:\\gtk-build\\src. gvsbuild uses an archive\n\
         \x20  it finds there instead of downloading it, after checking its SHA-256 sum.\n\
         2. In an elevated PowerShell on Windows, run build-scripts\\setup-build-env.ps1\n\
         \x20  (powershell -ExecutionPolicy Bypass -File build-scripts\\setup-build-env.ps1).\n\
         \x20  It installs the build tools and gvsbuild and builds the libraries into\n\
         \x20  C:\\gtk-build\\gtk\\x64\\release. The patches of gvsbuild are applied by it.\n\
         \x20  The build tools, and the crates for librsvg (cargo checks them against\n\
         \x20  the same Cargo.lock), are downloaded then.\n\n\
         To replace a library of lcmd, copy your DLL over the one of the same name in\n\
         lcmd's bin folder.\n\n\
         Libraries\n\
         ---------\n"
    );
    for library in LIBRARIES {
        let _ = write!(
            text,
            "\n{} {}\n  licence: {}\n  archive: libraries/{}\n  from:    {}\n",
            library.name, library.version, library.license, library.archive, library.source
        );
    }
    text.replace('\n', "\r\n")
}

#[cfg(test)]
#[path = "windows_sources_tests.rs"]
mod tests;
