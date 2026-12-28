//! Release artifacts for the Linux package formats.
//!
//! Every command writes into `target/dist/` with the names the GitHub release
//! uses, so `.github/workflows/release.yml` only calls them and uploads that
//! folder. The staging logic itself lives in `packaging/` (shell scripts that
//! also run in the builder container).

use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const APP_ID: &str = "io.github.mrgryzon.lcmd";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const FLATHUB_REPO: &str = "https://dl.flathub.org/repo/flathub.flatpakrepo";

fn dist_dir() -> Result<PathBuf> {
    let dir = PathBuf::from("target/dist");
    fs::create_dir_all(&dir).context("could not create target/dist")?;
    Ok(dir)
}

fn check(command: &mut Command, description: &str) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("failed to run {description}"))?;
    if !status.success() {
        bail!("{description} failed ({status})");
    }
    Ok(())
}

fn publish(from: &Path, to: &Path) -> Result<()> {
    fs::copy(from, to)
        .with_context(|| format!("could not copy {} to {}", from.display(), to.display()))?;
    println!("wrote {}", to.display());
    Ok(())
}

/// `cargo xtask dist-source`: the source archive (`git archive` of `HEAD`) and
/// the archive of the locked crates for an offline build, which is unpacked
/// over the source tree and adds `vendor/` and a `.cargo/config.toml`.
pub fn source() -> Result<()> {
    let name = format!("lcmd-{VERSION}");
    let dist = dist_dir()?;
    let archive = dist.join(format!("{name}.tar.gz"));
    check(
        Command::new("git")
            .args(["archive", "--format=tar.gz"])
            .arg(format!("--prefix={name}/"))
            .arg("-o")
            .arg(&archive)
            .arg("HEAD"),
        "git archive",
    )?;
    println!("wrote {}", archive.display());

    let stage = PathBuf::from("target/dist-source");
    let _ = fs::remove_dir_all(&stage);
    let root = stage.join(&name);
    fs::create_dir_all(root.join(".cargo"))?;
    check(
        Command::new("cargo")
            .args(["vendor", "--locked"])
            .arg(root.join("vendor"))
            .stdout(std::process::Stdio::null()),
        "cargo vendor",
    )?;
    fs::write(
        root.join(".cargo/config.toml"),
        concat!(
            "[alias]\n",
            "xtask = \"run --package xtask --\"\n",
            "\n",
            "[source.crates-io]\n",
            "replace-with = \"vendored-sources\"\n",
            "\n",
            "[source.vendored-sources]\n",
            "directory = \"vendor\"\n",
        ),
    )?;
    let vendor = dist.join(format!("{name}-vendor.tar.gz"));
    check(
        Command::new("tar")
            .arg("-C")
            .arg(&stage)
            .arg("-czf")
            .arg(&vendor)
            .arg(&name),
        "tar",
    )?;
    println!("wrote {}", vendor.display());
    Ok(())
}

/// `cargo xtask dist-tarball [--host]`: the binary tarball. By default it is
/// built in the Debian 13 builder container (the glibc/GTK baseline that
/// the `AppImage` uses); `--host` builds with the host's toolchain and libraries.
pub fn tarball(args: &[String]) -> Result<()> {
    let host = match args {
        [] => false,
        [flag] if flag == "--host" => true,
        _ => bail!("usage: cargo xtask dist-tarball [--host]"),
    };
    let name = format!("lcmd-{VERSION}-x86_64-linux");
    let dist = dist_dir()?;
    if host {
        check(
            Command::new("cargo").args([
                "build",
                "--release",
                "--locked",
                "--package",
                "lcmd-app",
                "--bin",
                "lcmd",
                "--package",
                "lcmd-helper",
                "--bin",
                "lcmd-helper",
            ]),
            "cargo build",
        )?;
        let target = std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| "target".to_owned());
        check(
            Command::new("packaging/linux/stage-tarball.sh")
                .arg(Path::new(&target).join("release/lcmd"))
                .arg(&dist)
                .arg(&name),
            "tarball staging",
        )?;
    } else {
        check(
            Command::new("packaging/appimage/build-appimage.sh")
                .arg("tarball")
                .env("LCMD_VERSION", VERSION),
            "container tarball build",
        )?;
        let file = format!("{name}.tar.gz");
        publish(
            &Path::new("target/appimage/out").join(&file),
            &dist.join(&file),
        )?;
    }
    Ok(())
}

/// The file name of the .deb. It writes a pre-release with `-`, not with the `~`
/// of the package version: GitHub renames a release file with a `~` in its name,
/// and `SHA256SUMS` would then name a file that is not there.
fn deb_file_name(upstream: &str) -> String {
    format!("lcmd_{upstream}-1_amd64.deb")
}

/// `cargo xtask dist-deb [--version X.Y.Z]`: the .deb, built in the Debian 13
/// builder container, which also computes the dependencies with
/// `dpkg-shlibdeps` and runs `lintian`. `--version` (or `LCMD_DEB_VERSION`)
/// overrides the package version, e.g. to test an upgrade; the binary is
/// unchanged. There is no `--host` build: it needs the Debian tools.
pub fn deb(args: &[String]) -> Result<()> {
    let mut version = std::env::var("LCMD_DEB_VERSION")
        .ok()
        .filter(|value| !value.is_empty());
    match args {
        [] => {}
        [flag, value] if flag == "--version" => version = Some(value.clone()),
        _ => bail!("usage: cargo xtask dist-deb [--version X.Y.Z]\nenvironment: LCMD_DEB_VERSION"),
    }
    let version = version.unwrap_or_else(|| VERSION.to_owned());
    if version.is_empty()
        || !version.starts_with(|c: char| c.is_ascii_digit())
        || !version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
    {
        bail!("version {version} is not a valid upstream version (digits, letters, . + -)");
    }
    let dist = dist_dir()?;
    let mut script = Command::new("packaging/appimage/build-appimage.sh");
    script.arg("deb").env("LCMD_VERSION", &version);
    if std::env::var_os("SOURCE_DATE_EPOCH").is_none() {
        // Date the changelog entry by the commit, so the build is repeatable.
        if let Ok(output) = Command::new("git")
            .args(["log", "-1", "--format=%ct"])
            .output()
        {
            let epoch = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if output.status.success() && !epoch.is_empty() {
                script.env("SOURCE_DATE_EPOCH", epoch);
            }
        }
    }
    check(&mut script, "container deb build")?;
    let file = deb_file_name(&version);
    publish(
        &Path::new("target/appimage/out").join(&file),
        &dist.join(&file),
    )
}

/// After `packaging/appimage/build-appimage.sh`: copy the `AppImage` (and, when
/// it was built, the sources archive) to `target/dist/` under release names.
pub fn publish_appimage(with_sources: bool) -> Result<()> {
    let dist = dist_dir()?;
    let out = Path::new("target/appimage/out");
    publish(
        &out.join("lcmd-x86_64.AppImage"),
        &dist.join(format!("lcmd-{VERSION}-x86_64.AppImage")),
    )?;
    if with_sources {
        publish(
            &out.join("lcmd-x86_64.AppImage-sources.tar"),
            &dist.join(format!("lcmd-{VERSION}-x86_64.AppImage-sources.tar")),
        )?;
    }
    Ok(())
}

/// `cargo xtask dist-flatpak --bundle`: build the manifest, export a bundle
/// and archive the sources the manifest downloads (the bundle contains VTE,
/// LGPL; the crates are in the vendored source archive).
pub fn flatpak_bundle() -> Result<()> {
    let manifest = format!("packaging/flatpak/{APP_ID}.yml");
    let dist = dist_dir()?;
    check(
        Command::new("flatpak").args([
            "remote-add",
            "--user",
            "--if-not-exists",
            "flathub",
            FLATHUB_REPO,
        ]),
        "flatpak remote-add",
    )?;
    check(
        Command::new("flatpak-builder")
            .args([
                "--user",
                "--install-deps-from=flathub",
                "--disable-rofiles-fuse",
                "--force-clean",
                "--repo=target/flatpak-repo",
            ])
            .arg("target/flatpak-build")
            .arg(&manifest),
        "flatpak-builder",
    )?;
    let bundle = dist.join(format!("lcmd-{VERSION}.flatpak"));
    check(
        Command::new("flatpak")
            .arg("build-bundle")
            .arg(format!("--runtime-repo={FLATHUB_REPO}"))
            .arg("target/flatpak-repo")
            .arg(&bundle)
            .arg(APP_ID),
        "flatpak build-bundle",
    )?;
    println!("wrote {}", bundle.display());

    let name = format!("lcmd-{VERSION}-flatpak-sources");
    let stage = PathBuf::from("target/flatpak-sources").join(&name);
    if let Some(parent) = stage.parent() {
        let _ = fs::remove_dir_all(parent);
    }
    fs::create_dir_all(&stage)?;
    let manifest_text = fs::read_to_string(&manifest)?;
    for url in source_urls(&manifest_text) {
        let file_name = url.rsplit('/').next().unwrap_or(url);
        let found = find_file(Path::new(".flatpak-builder/downloads"), file_name)?
            .with_context(|| format!("missing download: {url}"))?;
        fs::copy(&found, stage.join(file_name))?;
    }
    let archive = dist.join(format!("{name}.tar"));
    check(
        Command::new("tar")
            .arg("-C")
            .arg("target/flatpak-sources")
            .arg("-cf")
            .arg(&archive)
            .arg(&name),
        "tar",
    )?;
    println!("wrote {}", archive.display());
    Ok(())
}

/// The `url:` values of a manifest (the archives it builds from).
fn source_urls(manifest: &str) -> Vec<&str> {
    manifest
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("url:"))
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .collect()
}

fn find_file(dir: &Path, name: &str) -> Result<Option<PathBuf>> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(None);
    };
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name)? {
                return Ok(Some(found));
            }
        } else if path.file_name().is_some_and(|file| file == name) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::{deb_file_name, source_urls};

    #[test]
    fn debian_version_sorts_prereleases_first() {
        // `1.0.0~beta.1` is older than `1.0.0` for dpkg, `1.0.0-beta.1` is not.
        let script = include_str!("../../../packaging/linux/stage-deb.sh");
        assert!(script.contains("debversion=\"${upstream/-/\\~}-1\""));
    }

    #[test]
    fn debian_file_names_have_no_tilde() {
        assert_eq!(deb_file_name("1.0.0"), "lcmd_1.0.0-1_amd64.deb");
        assert_eq!(
            deb_file_name("1.0.0-beta.1"),
            "lcmd_1.0.0-beta.1-1_amd64.deb"
        );
        let script = include_str!("../../../packaging/linux/stage-deb.sh");
        assert!(script.contains("deb=\"$output/lcmd_${upstream}-1_amd64.deb\""));
    }

    #[test]
    fn finds_manifest_source_urls() {
        let manifest = "sources:\n  - type: archive\n    url: https://example.org/a-1.tar.xz\n    sha256: ff\n  - type: dir\n    path: ../..\n";
        assert_eq!(source_urls(manifest), ["https://example.org/a-1.tar.xz"]);
    }

    #[test]
    fn flatpak_keeps_the_translations_in_the_app() {
        // Without this, flatpak-builder moves share/locale into the .Locale
        // extension, which a bundle lacks: the app would only be in English.
        let manifest = include_str!("../../../packaging/flatpak/io.github.mrgryzon.lcmd.yml");
        assert!(
            manifest
                .lines()
                .any(|line| line.trim_end() == "separate-locales: false")
        );
    }
}
