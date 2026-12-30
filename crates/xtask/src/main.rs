use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

mod dist_linux;
mod dist_plugins;
mod i18n;
mod i18n_data;
// The disc image writer of the core tests, for the fixture tree.
#[path = "../../lcmd-formats/tests/support/iso_builder.rs"]
mod iso_builder;
mod licenses;
mod msi;
mod msi_licenses;
mod windows_sources;
#[cfg(test)]
mod windows_test_runner_tests;

fn run(command: &mut Command, description: &str) -> Result<ExitStatus> {
    command
        .status()
        .with_context(|| format!("failed to run {description}"))
}

fn main() -> Result<()> {
    let mut args = std::env::args();
    let _ = args.next();
    let command = args.next().unwrap_or_default();
    match command.as_str() {
        "check" => check(),
        "release-check" => release_check(args.next().as_deref()),
        "release-notes" => release_notes(),
        "ui" => ui(),
        "ui-check" => ui_check(),
        "i18n" => {
            let args = std::env::args().skip(2).collect::<Vec<_>>();
            i18n::run(&args)
        }
        "licenses" => {
            let args = std::env::args().skip(2).collect::<Vec<_>>();
            licenses::run(&args)
        }
        "dist-flatpak" => {
            let args = std::env::args().skip(2).collect::<Vec<_>>();
            dist_flatpak(&args)
        }
        "dist-source" => dist_linux::source(),
        "dist-tarball" => {
            let args = std::env::args().skip(2).collect::<Vec<_>>();
            dist_linux::tarball(&args)
        }
        "dist-deb" => {
            let args = std::env::args().skip(2).collect::<Vec<_>>();
            dist_linux::deb(&args)
        }
        "dist-appimage" => {
            let args = std::env::args().skip(2).collect::<Vec<_>>();
            dist_appimage(&args)
        }
        "dist-plugins" => {
            let args = std::env::args().skip(2).collect::<Vec<_>>();
            dist_plugins::run(&args)
        }
        "dist-msi" => {
            let args = std::env::args().skip(2).collect::<Vec<_>>();
            msi::run(&args)
        }
        "dist-windows-sources" => {
            let args = std::env::args().skip(2).collect::<Vec<_>>();
            windows_sources::run(&args)
        }
        "fixtures" => {
            let output = std::env::args()
                .nth(2)
                .unwrap_or_else(|| "/tmp/lcmd-fixtures".to_owned());
            fixtures(Path::new(&output))
        }
        "fixtures-flat" => {
            let output = std::env::args()
                .nth(2)
                .unwrap_or_else(|| "/tmp/lcmd-flat-fixture".to_owned());
            let count = match std::env::args().nth(3) {
                Some(count) => count.parse().context("entry count")?,
                None => 100_000,
            };
            flat_fixture(Path::new(&output), count)
        }
        _ => {
            bail!(
                "usage: cargo xtask <check|release-check [TAG]|release-notes|ui|ui-check|i18n <extract|check|compile|merge-data>|licenses [--check]|fixtures|fixtures-flat [DIR [COUNT]]|dist-flatpak [--update-sources|--bundle]|dist-appimage [--sources]|dist-tarball [--host]|dist-deb [--version X.Y.Z]|dist-source|dist-msi|dist-windows-sources|dist-plugins [--host]> [directory]"
            );
        }
    }
}

fn dist_appimage(args: &[String]) -> Result<()> {
    let with_sources = validate_dist_appimage_args(args)?;
    validate_appimage_inputs(Path::new("."))?;

    let project = std::env::current_dir().context("could not locate the workspace")?;
    let mut script = Command::new("packaging/appimage/build-appimage.sh");
    script.current_dir(&project);
    if with_sources {
        script.env("LCMD_APPIMAGE_SOURCES", "1");
    }
    let status = run(&mut script, "AppImage build script")?;
    if !status.success() {
        bail!("AppImage build failed");
    }
    dist_linux::publish_appimage(with_sources)
}

/// Returns whether the Debian source packages of the bundled libraries were
/// requested (`--sources` or `LCMD_APPIMAGE_SOURCES=1`).
fn validate_dist_appimage_args(args: &[String]) -> Result<bool> {
    let env = std::env::var("LCMD_APPIMAGE_SOURCES").is_ok_and(|value| value == "1");
    match args {
        [] => Ok(env),
        [flag] if flag == "--sources" => Ok(true),
        _ => bail!("usage: cargo xtask dist-appimage [--sources]"),
    }
}

fn validate_appimage_inputs(root: &Path) -> Result<()> {
    for path in [
        "packaging/appimage/Dockerfile",
        "packaging/appimage/AppRun",
        "packaging/appimage/build-appimage.sh",
        "packaging/appimage/build-in-container.sh",
        "data/io.github.mrgryzon.lcmd.desktop",
        "data/io.github.mrgryzon.lcmd.metainfo.xml",
        "data/icons/hicolor/scalable/apps/io.github.mrgryzon.lcmd.svg",
        "LICENSE",
        "THIRD_PARTY_LICENSES.txt",
    ] {
        if !root.join(path).exists() {
            bail!("missing AppImage input: {path}");
        }
    }
    Ok(())
}

fn dist_flatpak(args: &[String]) -> Result<()> {
    let update_sources = args.iter().any(|arg| arg == "--update-sources");
    if args.iter().any(|arg| arg == "--bundle") {
        if args.len() != 1 {
            bail!("usage: cargo xtask dist-flatpak --bundle");
        }
        return dist_linux::flatpak_bundle();
    }
    if args.iter().any(|arg| arg != "--update-sources") {
        bail!("usage: cargo xtask dist-flatpak [--update-sources|--bundle]");
    }

    if update_sources {
        if let Some(generator) = find_flatpak_cargo_generator()? {
            let status = run(
                Command::new("python3")
                    .arg(generator)
                    .arg("Cargo.lock")
                    .args(["--output", "packaging/flatpak/cargo-sources.json"]),
                "flatpak-cargo-generator",
            )?;
            if !status.success() {
                bail!("flatpak cargo sources generation failed");
            }
        } else {
            generate_cargo_sources()?;
        }
        println!("updated packaging/flatpak/cargo-sources.json");
        return Ok(());
    }

    let status = run(
        Command::new("flatpak-builder")
            .args(["--user", "--install", "--force-clean"])
            .arg("target/flatpak-build")
            .arg("packaging/flatpak/io.github.mrgryzon.lcmd.yml"),
        "flatpak-builder",
    )?;
    if !status.success() {
        bail!("Flatpak build failed");
    }
    Ok(())
}

fn find_flatpak_cargo_generator() -> Result<Option<PathBuf>> {
    if let Some(path) = std::env::var_os("FLATPAK_CARGO_GENERATOR") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(Some(path));
        }
        bail!(
            "FLATPAK_CARGO_GENERATOR does not point to a file: {}",
            path.display()
        );
    }

    let Some(path_entries) = std::env::var_os("PATH") else {
        return Ok(None);
    };
    for directory in std::env::split_paths(&path_entries) {
        let candidate = directory.join("flatpak-cargo-generator.py");
        if candidate.is_file() {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn generate_cargo_sources() -> Result<()> {
    let lock = fs::read_to_string("Cargo.lock")?;
    let lock: toml::Value = toml::from_str(&lock).context("could not parse Cargo.lock")?;
    let packages = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .context("Cargo.lock has no package list")?;
    let mut sources = Vec::new();
    for package in packages {
        let Some(source) = package.get("source").and_then(toml::Value::as_str) else {
            continue;
        };
        if source.starts_with("git+") {
            bail!(
                "Cargo.lock contains a git dependency; install flatpak-cargo-generator.py and set FLATPAK_CARGO_GENERATOR to generate its pinned source"
            );
        }
        if !source.starts_with("registry+") {
            bail!("unsupported Cargo.lock package source: {source}");
        }
        let name = package
            .get("name")
            .and_then(toml::Value::as_str)
            .context("locked package has no name")?;
        let version = package
            .get("version")
            .and_then(toml::Value::as_str)
            .context("locked package has no version")?;
        let checksum = package
            .get("checksum")
            .and_then(toml::Value::as_str)
            .with_context(|| format!("locked registry package {name} has no checksum"))?;
        let dest = format!("cargo/vendor/{name}-{version}");
        sources.push(format!(
            concat!(
                "  {{\n",
                "    \"type\": \"archive\",\n",
                "    \"archive-type\": \"tar-gzip\",\n",
                "    \"url\": \"https://static.crates.io/crates/{name}/{name}-{version}.crate\",\n",
                "    \"sha256\": \"{checksum}\",\n",
                "    \"dest\": \"{dest}\"\n",
                "  }}"
            ),
            name = name,
            version = version,
            checksum = checksum,
            dest = dest
        ));
        let checksum_file = format!("{{\"package\":{},\"files\":{{}}}}", json_string(checksum));
        sources.push(format!(
            concat!(
                "  {{\n",
                "    \"type\": \"inline\",\n",
                "    \"contents\": {},\n",
                "    \"dest\": {},\n",
                "    \"dest-filename\": \".cargo-checksum.json\"\n",
                "  }}"
            ),
            json_string(&checksum_file),
            json_string(&dest)
        ));
    }

    let cargo_config = "[source.crates-io]\nreplace-with = \"vendored-sources\"\n\n[source.vendored-sources]\ndirectory = \"cargo/vendor\"\n";
    sources.push(format!(
        concat!(
            "  {{\n",
            "    \"type\": \"inline\",\n",
            "    \"contents\": {},\n",
            "    \"dest\": \"cargo\",\n",
            "    \"dest-filename\": \"config\"\n",
            "  }}"
        ),
        json_string(cargo_config)
    ));

    fs::write(
        "packaging/flatpak/cargo-sources.json",
        format!("[\n{}\n]\n", sources.join(",\n")),
    )?;
    Ok(())
}

fn json_string(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            character if character.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(quoted, "\\u{:04x}", u32::from(character));
            }
            character => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

/// The Arch recipes: the release one and the development snapshot.
const PKGBUILDS: [&str; 2] = ["packaging/arch/PKGBUILD", "packaging/arch/PKGBUILD-git"];

/// Checks the version of an Arch recipe against the Cargo version. The release
/// recipe states it as `_version=` (the tag it builds) and derives `pkgver`
/// from it, without the `-` of a pre-release, which a pkgver cannot contain.
/// The -git recipe is rewritten by its `pkgver()` at every build, so only the
/// version in front of its placeholder `.r<count>.g<hash>` is compared.
fn check_pkgbuild_version(path: &str, recipe: &str, version: &str) -> Result<()> {
    let git = path.ends_with("-git");
    let key = if git { "pkgver=" } else { "_version=" };
    let Some(found) = recipe.lines().find_map(|line| line.strip_prefix(key)) else {
        bail!("{path} has no {key} line");
    };
    let matches = if git {
        found.starts_with(&format!("{}.r", version.replace('-', "")))
    } else {
        found == version
    };
    if !matches {
        bail!("{path} says {key}{found}, but the Cargo version is {version}");
    }
    Ok(())
}

/// Checks that the download links of the README name the files of `version`:
/// both the tag in the address and the version in the file name.
fn check_download_links(readme: &str, version: &str) -> Result<()> {
    let mut links = readme
        .split("/releases/download/")
        .skip(1)
        .filter_map(|rest| rest.split([')', ' ', '\n']).next())
        .peekable();
    if links.peek().is_none() {
        bail!("README.md has no download links");
    }
    for link in links {
        // `1.0.0` is also the start of `1.0.0-beta.1`.
        let matches = link
            .strip_prefix(&format!("v{version}/lcmd"))
            .and_then(|name| name.get(1..)?.strip_prefix(version))
            .is_some_and(|rest| rest.starts_with(['-', '.']) && !rest.starts_with("-beta"));
        if !matches {
            bail!("README.md links to the download {link}, but the Cargo version is {version}");
        }
    }
    Ok(())
}

/// Checks that the release metadata agree with the Cargo version. With a tag
/// (as pushed to start a release, e.g. `v0.2.0`), the tag must name the same
/// version.
fn release_check(tag: Option<&str>) -> Result<()> {
    let version = env!("CARGO_PKG_VERSION");
    if let Some(tag) = tag
        && tag.strip_prefix('v') != Some(version)
    {
        bail!("tag {tag} does not match Cargo package version {version} (expected v{version})");
    }

    let metainfo = fs::read_to_string("data/io.github.mrgryzon.lcmd.metainfo.xml")?;
    let appstream = appstream_version(version);
    if !metainfo.contains(&format!("<release version=\"{appstream}\"")) {
        bail!("AppStream metainfo has no <release version=\"{appstream}\"> entry");
    }

    let changelog = fs::read_to_string("CHANGELOG.md")?;
    if changelog_section(&changelog, version).is_none() {
        bail!("CHANGELOG.md has no \"## {version}\" section");
    }

    check_download_links(&fs::read_to_string("README.md")?, version)?;

    for path in PKGBUILDS {
        check_pkgbuild_version(path, &fs::read_to_string(path)?, version)?;
    }

    dist_plugins::check_plugins(Path::new("."))?;

    let desktop = fs::read_to_string("data/io.github.mrgryzon.lcmd.desktop")?;
    let categories = desktop
        .lines()
        .find_map(|line| line.strip_prefix("Categories="))
        .unwrap_or_default();
    if !categories
        .split(';')
        .any(|category| category == "FileManager")
    {
        bail!("desktop entry categories do not include FileManager");
    }

    for icon in [
        "data/icons/hicolor/scalable/apps/io.github.mrgryzon.lcmd.svg",
        "data/icons/hicolor/symbolic/apps/io.github.mrgryzon.lcmd-symbolic.svg",
    ] {
        if !Path::new(icon).is_file() {
            bail!("missing release icon: {icon}");
        }
    }
    Ok(())
}

/// The version as the `AppStream` metainfo writes it: a pre-release is `~suffix`,
/// which sorts before the release (`-suffix` would sort after it, and software
/// centres would take the final release for a downgrade).
fn appstream_version(version: &str) -> String {
    version.replacen('-', "~", 1)
}

/// The body of the `## <version>` section of a changelog (the heading may go
/// on with a date, e.g. `## 0.2.0 - 2027-01-15`).
fn changelog_section<'a>(changelog: &'a str, version: &str) -> Option<&'a str> {
    let mut offset = 0;
    let mut start = None;
    for line in changelog.split_inclusive('\n') {
        let heading = line.trim_end();
        if let Some(start) = start {
            if heading.starts_with("## ") {
                return Some(changelog[start..offset].trim());
            }
        } else if let Some(rest) = heading.strip_prefix("## ")
            && (rest == version || rest.starts_with(&format!("{version} ")))
        {
            start = Some(offset + line.len());
        }
        offset += line.len();
    }
    start.map(|start| changelog[start..].trim())
}

/// Prints the changelog section of the Cargo version, for release notes.
fn release_notes() -> Result<()> {
    let version = env!("CARGO_PKG_VERSION");
    let changelog = fs::read_to_string("CHANGELOG.md")?;
    let notes = changelog_section(&changelog, version)
        .with_context(|| format!("CHANGELOG.md has no \"## {version}\" section"))?;
    println!("{notes}");
    Ok(())
}

fn ui() -> Result<()> {
    fs::create_dir_all("crates/lcmd-app/ui/generated")?;
    let status = run(
        Command::new("blueprint-compiler")
            .args(["batch-compile", "crates/lcmd-app/ui/generated"])
            .arg("crates/lcmd-app/ui")
            .args([
                "crates/lcmd-app/ui/window.blp",
                "crates/lcmd-app/ui/panel.blp",
                "crates/lcmd-app/ui/menus.blp",
                "crates/lcmd-app/ui/search.blp",
                "crates/lcmd-app/ui/multi_rename.blp",
                "crates/lcmd-app/ui/sync.blp",
            ]),
        "blueprint batch compile",
    )?;
    if !status.success() {
        bail!("blueprint compilation failed");
    }
    Ok(())
}

fn fixtures(output: &Path) -> Result<()> {
    fs::create_dir_all(output)?;
    fs::write(output.join("report.txt"), "lcmd fixture\n")?;
    fs::write(output.join("file10.txt"), "file ten\n")?;
    fs::write(output.join("file2.txt"), "file two\n")?;
    fs::write(output.join(".hidden"), "hidden\n")?;
    fs::create_dir(output.join("sub"))?;
    fs::write(output.join("sub").join("readme.md"), "Nested fixture\n")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink("missing-target", output.join("broken-link")).ok();
    // A small disc image (Rock Ridge and Joliet), made by the tests' image writer.
    let image = iso_builder::IsoBuilder::new("lcmd fixture")
        .file("readme.txt", b"lcmd disc image fixture\n")
        .file("docs/Guide with a long name.md", b"# Guide\n")
        .file_with("tools/run.sh", b"#!/bin/sh\necho lcmd\n", 0o755, 1000, 1000)
        .symlink("latest-guide", "docs/Guide with a long name.md")
        .build();
    fs::write(output.join("disc.iso"), image.bytes)?;
    println!("fixtures written to {}", output.display());
    Ok(())
}

/// One flat folder of `count` entries for the scrolling measurements
/// (docs/PERFORMANCE.md): mostly files of a few kinds with varied sizes and
/// modification times, every 100th entry a folder. Existing entries are kept,
/// so the command can be repeated.
fn flat_fixture(output: &Path, count: usize) -> Result<()> {
    use std::time::{Duration, SystemTime};
    const EXTENSIONS: [&str; 6] = ["txt", "rs", "md", "log", "png", "tar.gz"];
    fs::create_dir_all(output)?;
    let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    for index in 0..count {
        if index % 100 == 99 {
            let path = output.join(format!("folder-{index:06}"));
            if !path.exists() {
                fs::create_dir(path)?;
            }
            continue;
        }
        let path = output.join(format!(
            "entry-{index:06}.{}",
            EXTENSIONS[index % EXTENSIONS.len()]
        ));
        if path.exists() {
            continue;
        }
        let file = fs::File::create(path)?;
        // Sparse: only the length is stored.
        file.set_len(((index * 7919) % 1_000_003) as u64)?;
        file.set_modified(base + Duration::from_secs(((index * 104_729) % 90_000_000) as u64))?;
    }
    println!("{count} entries written to {}", output.display());
    Ok(())
}

fn check() -> Result<()> {
    ui_check()?;
    licenses::run(&["--check".to_owned()])?;
    for (command, description) in [
        ("cargo fmt --all --check", "format check"),
        (
            "cargo clippy --workspace --all-targets -- -D warnings",
            "clippy",
        ),
        ("cargo test --workspace", "workspace tests"),
    ] {
        let mut parts = command.split_whitespace();
        let status = run(
            Command::new(parts.next().unwrap_or_default()).args(parts),
            description,
        )?;
        if !status.success() {
            bail!("{description} failed");
        }
    }
    println!("cargo xtask check passed");
    Ok(())
}

/// Fails when the committed `ui/generated` files differ from what
/// blueprint-compiler makes of the `.blp` sources.
fn ui_check() -> Result<()> {
    let temp_ui = Path::new("target").join(format!("lcmd-blueprint-{}", std::process::id()));
    fs::create_dir_all(&temp_ui)?;
    let status = run(
        Command::new("blueprint-compiler")
            .args(["batch-compile"])
            .arg(&temp_ui)
            .arg("crates/lcmd-app/ui")
            .args([
                "crates/lcmd-app/ui/window.blp",
                "crates/lcmd-app/ui/panel.blp",
                "crates/lcmd-app/ui/menus.blp",
                "crates/lcmd-app/ui/search.blp",
                "crates/lcmd-app/ui/multi_rename.blp",
                "crates/lcmd-app/ui/sync.blp",
            ]),
        "temporary blueprint compilation",
    )?;
    if !status.success() {
        bail!("temporary blueprint compilation failed");
    }

    for name in [
        "window.ui",
        "panel.ui",
        "menus.ui",
        "search.ui",
        "multi_rename.ui",
        "sync.ui",
    ] {
        let generated = fs::read(temp_ui.join(name))?;
        let committed = fs::read(Path::new("crates/lcmd-app/ui/generated").join(name))?;
        if generated != committed {
            fs::remove_dir_all(&temp_ui).ok();
            bail!("generated UI differs from the committed UI: {name}");
        }
    }
    fs::remove_dir_all(&temp_ui).ok();
    println!("generated UI files are up to date");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appstream_writes_a_prerelease_with_a_tilde() {
        assert_eq!(appstream_version("1.0.0"), "1.0.0");
        assert_eq!(appstream_version("1.0.0-beta.1"), "1.0.0~beta.1");
    }

    #[test]
    fn changelog_section_finds_the_version_heading() {
        let changelog = "# Changelog\n\n## Unreleased\n\n- next\n\n## 0.2.0 - 2027-01-15\n\n- two\n- more\n\n## 0.1.0\n\n- one\n";
        assert_eq!(changelog_section(changelog, "0.2.0"), Some("- two\n- more"));
        assert_eq!(changelog_section(changelog, "0.1.0"), Some("- one"));
        assert_eq!(changelog_section(changelog, "0.1"), None);
        assert_eq!(changelog_section(changelog, "0.3.0"), None);
    }

    #[test]
    fn download_links_must_name_the_version() {
        let check = |link: &str, version| {
            let readme = format!("[x](https://github.com/mrgryzon/lcmd/releases/download/{link})");
            check_download_links(&readme, version).is_ok()
        };
        assert!(check("v1.0.0/lcmd-1.0.0-x86_64.msi", "1.0.0"));
        assert!(check("v1.0.0/lcmd_1.0.0-1_amd64.deb", "1.0.0"));
        assert!(check(
            "v1.0.0-beta.2/lcmd-1.0.0-beta.2.flatpak",
            "1.0.0-beta.2"
        ));
        // The tag or the file name of another version.
        assert!(!check("v1.0.0-beta.1/lcmd-1.0.0-beta.1.flatpak", "1.0.0"));
        assert!(!check("v1.0.0/lcmd-1.0.0-beta.1-x86_64.msi", "1.0.0"));
        assert!(!check("v1.0.0/lcmd-1.0.0-x86_64.msi", "1.0.1"));
        assert!(check_download_links("no links", "1.0.0").is_err());
    }

    #[test]
    fn pkgbuild_versions_must_match_cargo() {
        let [release, git] = PKGBUILDS;
        let check = |path: &str, line: &str, version| {
            check_pkgbuild_version(path, &format!("pkgname=lcmd\n{line}\n"), version)
        };
        assert!(check(release, "_version=0.5.0", "0.5.0").is_ok());
        assert!(check(release, "_version=0.2.0", "0.5.0").is_err());
        assert!(check(release, "_version=0.6.0-rc1", "0.6.0-rc1").is_ok());
        assert!(check(release, "_version=0.6.0", "0.6.0-rc1").is_err());
        assert!(check(release, "pkgver=0.5.0", "0.5.0").is_err());
        assert!(check(git, "pkgver=0.5.0.r0.g0000000", "0.5.0").is_ok());
        assert!(check(git, "pkgver=0.6.0rc1.r0.g0000000", "0.6.0-rc1").is_ok());
        assert!(check(git, "pkgver=0.2.0.r0.g0000000", "0.5.0").is_err());
        assert!(check(git, "pkgver=0.5.01.r0.g0000000", "0.5.0").is_err());

        // The committed recipes agree with this build.
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for path in PKGBUILDS {
            let recipe = fs::read_to_string(workspace.join(path)).expect(path);
            check_pkgbuild_version(path, &recipe, env!("CARGO_PKG_VERSION")).expect(path);
        }
    }

    #[test]
    fn appimage_command_rejects_unrecognized_options() {
        assert!(validate_dist_appimage_args(&[]).is_ok());
        assert!(validate_dist_appimage_args(&["--clean".to_owned()]).is_err());
    }

    #[test]
    fn appimage_input_validation_requires_packaging_inputs() {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert!(validate_appimage_inputs(&workspace).is_ok());
        assert!(validate_appimage_inputs(Path::new("missing-appimage-inputs")).is_err());
    }
}
