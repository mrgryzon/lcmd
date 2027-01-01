//! `cargo xtask licenses [--check]`: writes `THIRD_PARTY_NOTICES.txt`, the
//! notices for everything the `lcmd` binary contains or links to.
//!
//! The list is derived from `cargo metadata`: every crate reachable from
//! `lcmd-app` through normal dependencies on Linux, with every licence,
//! copyright and notice file it ships (including nested ones, such as the C
//! sources bundled by `zstd-sys`), and the system libraries that the `-sys`
//! crates link to (from their `system-deps` metadata). Identical texts are
//! stored once. The file is embedded in the binary for the About dialog
//! (parsed by `lcmd_core::third_party`) and installed by every package.
//!
//! When a new dependency appears, run `cargo xtask licenses`; CI fails while
//! the committed file is stale. A crate that ships no licence file needs a
//! text in `crates/xtask/licenses/crates/<name>.txt`; a new system library
//! needs an entry in [`SYSTEM_LIBRARIES`].

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Not named "licenses": GitHub would take it for a second licence of lcmd and show none.
const OUTPUT: &str = "THIRD_PARTY_NOTICES.txt";
const ROOT_PACKAGE: &str = "lcmd-app";
/// The platforms lcmd is built for; the crate list is their union.
const TARGETS: &[&str] = &[
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
];
/// Starts every record header line; texts must not contain it.
const SEPARATOR: &str = "================================================================ ";
const OVERRIDES: &str = "crates/xtask/licenses/crates";
/// The notices of the Rust crates inside librsvg's DLLs, which the Windows packages ship.
const LIBRSVG_OUTPUT: &str = "packaging/windows/licenses/librsvg/crates.txt";

/// A C library linked through a `-sys` crate.
struct SystemLibrary {
    /// The pkg-config names in the `-sys` crates' `system-deps` metadata.
    pkg_config: &'static [&'static str],
    name: &'static str,
    license: &'static str,
    repository: &'static str,
    /// Licence text under `crates/xtask/licenses/`.
    text: &'static str,
}

const SYSTEM_LIBRARIES: &[SystemLibrary] = &[
    SystemLibrary {
        pkg_config: &["cairo", "cairo-gobject"],
        name: "cairo",
        license: "LGPL-2.1-only OR MPL-1.1",
        repository: "https://gitlab.freedesktop.org/cairo/cairo",
        text: "LGPL-2.1.txt",
    },
    SystemLibrary {
        pkg_config: &["dav1d"],
        name: "dav1d",
        license: "BSD-2-Clause",
        repository: "https://code.videolan.org/videolan/dav1d",
        text: "dav1d-BSD-2-Clause.txt",
    },
    SystemLibrary {
        pkg_config: &["gdk-pixbuf-2.0"],
        name: "GdkPixbuf",
        license: "LGPL-2.1-or-later",
        repository: "https://gitlab.gnome.org/GNOME/gdk-pixbuf",
        text: "LGPL-2.1.txt",
    },
    SystemLibrary {
        pkg_config: &["glib-2.0", "gobject-2.0", "gio-2.0"],
        name: "GLib",
        license: "LGPL-2.1-or-later",
        repository: "https://gitlab.gnome.org/GNOME/glib",
        text: "LGPL-2.1.txt",
    },
    SystemLibrary {
        pkg_config: &["graphene-gobject-1.0"],
        name: "Graphene",
        license: "MIT",
        repository: "https://github.com/ebassi/graphene",
        text: "graphene-MIT.txt",
    },
    SystemLibrary {
        pkg_config: &["gtk4", "gtk4-win32"],
        name: "GTK",
        license: "LGPL-2.1-or-later",
        repository: "https://gitlab.gnome.org/GNOME/gtk",
        text: "LGPL-2.1.txt",
    },
    SystemLibrary {
        pkg_config: &["libadwaita-1"],
        name: "libadwaita",
        license: "LGPL-2.1-or-later",
        repository: "https://gitlab.gnome.org/GNOME/libadwaita",
        text: "LGPL-2.1.txt",
    },
    SystemLibrary {
        pkg_config: &["pango"],
        name: "Pango",
        license: "LGPL-2.1-or-later",
        repository: "https://gitlab.gnome.org/GNOME/pango",
        text: "LGPL-2.1.txt",
    },
    SystemLibrary {
        pkg_config: &["vte-2.91-gtk4"],
        name: "VTE",
        license: "LGPL-3.0-or-later",
        repository: "https://gitlab.gnome.org/GNOME/vte",
        text: "LGPL-3.0.txt",
    },
];

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_members: Vec<String>,
    resolve: Resolve,
}

#[derive(Deserialize, Clone)]
struct Package {
    id: String,
    name: String,
    version: String,
    /// `None` for a path dependency.
    source: Option<String>,
    license: Option<String>,
    license_file: Option<String>,
    repository: Option<String>,
    homepage: Option<String>,
    #[serde(default)]
    authors: Vec<String>,
    manifest_path: PathBuf,
    #[serde(default)]
    targets: Vec<Target>,
    #[serde(default)]
    metadata: Option<serde_json::Value>,
}

#[derive(Deserialize, Clone)]
struct Target {
    kind: Vec<String>,
}

#[derive(Deserialize)]
struct Resolve {
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    id: String,
    deps: Vec<NodeDep>,
}

#[derive(Deserialize)]
struct NodeDep {
    pkg: String,
    dep_kinds: Vec<DepKind>,
}

#[derive(Deserialize)]
struct DepKind {
    kind: Option<String>,
}

/// One crate or library and the texts that apply to it.
struct Component {
    kind: &'static str,
    name: String,
    version: Option<String>,
    license: String,
    repository: String,
    authors: Vec<String>,
    /// (file name, text)
    files: Vec<(String, String)>,
}

pub fn run(args: &[String]) -> Result<()> {
    if let [flag, source] = args
        && flag == "--librsvg"
    {
        let text = librsvg_notices(Path::new(source))?;
        fs::write(LIBRSVG_OUTPUT, text)
            .with_context(|| format!("could not write {LIBRSVG_OUTPUT}"))?;
        println!("wrote {LIBRSVG_OUTPUT}");
        return Ok(());
    }
    let check = match args {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => bail!("usage: cargo xtask licenses [--check | --librsvg SOURCE_DIR]"),
    };
    let generated = generate()?;
    if check {
        let committed = fs::read_to_string(OUTPUT).unwrap_or_default();
        if committed != generated {
            bail!("{OUTPUT} is out of date: run `cargo xtask licenses` and commit the result");
        }
        println!("{OUTPUT} is up to date");
    } else {
        fs::write(OUTPUT, &generated).with_context(|| format!("could not write {OUTPUT}"))?;
        println!("wrote {OUTPUT}");
    }
    Ok(())
}

fn generate() -> Result<String> {
    let (packages, pkg_config) = linked(None, ROOT_PACKAGE, TARGETS, None)?;
    let mut components = Vec::new();
    let mut matched = BTreeSet::new();
    for library in SYSTEM_LIBRARIES {
        if library
            .pkg_config
            .iter()
            .any(|name| pkg_config.contains(*name))
        {
            matched.extend(library.pkg_config.iter().map(|name| (*name).to_owned()));
            let path = Path::new("crates/xtask/licenses").join(library.text);
            let text = fs::read_to_string(&path)
                .with_context(|| format!("could not read {}", path.display()))?;
            components.push(Component {
                kind: "library",
                name: library.name.to_owned(),
                version: None,
                license: library.license.to_owned(),
                repository: library.repository.to_owned(),
                authors: Vec::new(),
                files: vec![(library.text.to_owned(), text)],
            });
        }
    }
    // Symbolic icons bundled as a fallback for icon themes that lack them.
    let text = fs::read_to_string("crates/xtask/licenses/LGPL-3.0.txt")
        .context("could not read crates/xtask/licenses/LGPL-3.0.txt")?;
    components.push(Component {
        kind: "library",
        name: "Adwaita icon theme (bundled symbolic icons)".to_owned(),
        version: None,
        license: "LGPL-3.0-or-later OR CC-BY-SA-3.0".to_owned(),
        repository: "https://gitlab.gnome.org/GNOME/adwaita-icon-theme".to_owned(),
        authors: Vec::new(),
        files: vec![("LGPL-3.0.txt".to_owned(), text)],
    });
    // The icons of the Windows 11 look.
    let text = fs::read_to_string("crates/xtask/licenses/fluentui-system-icons.txt")
        .context("could not read crates/xtask/licenses/fluentui-system-icons.txt")?;
    components.push(Component {
        kind: "library",
        name: "Fluent UI System Icons (bundled symbolic icons)".to_owned(),
        version: None,
        license: "MIT".to_owned(),
        repository: "https://github.com/microsoft/fluentui-system-icons".to_owned(),
        authors: Vec::new(),
        files: vec![("fluentui-system-icons.txt".to_owned(), text)],
    });
    if let Some(missing) = pkg_config.iter().find(|name| !matched.contains(*name)) {
        bail!(
            "the system library `{missing}` is linked but not described: add it to SYSTEM_LIBRARIES in crates/xtask/src/licenses.rs"
        );
    }
    components.sort_by_key(|component| component.name.to_lowercase());

    for package in packages {
        components.push(crate_component(&package)?);
    }
    render(HEADER, &components)
}

/// The notices for a program of its own cargo project: the crates compiled into the
/// binary `root` of `manifest`, as built for `targets`. For the plugins, which are not
/// part of the `lcmd` binary; `header` says what the text is about.
pub fn plugin_notices(
    manifest: &Path,
    root: &str,
    targets: &[&str],
    header: &str,
) -> Result<String> {
    let (packages, pkg_config) = linked(Some(manifest), root, targets, None)?;
    if let Some(library) = pkg_config.first() {
        bail!("{root} links to the system library `{library}`, which its notices do not describe");
    }
    let components = packages
        .iter()
        .map(crate_component)
        .collect::<Result<Vec<_>>>()?;
    render(header, &components)
}

/// The notices for the crates linked into librsvg's C library and pixbuf loader on
/// Windows, from the unpacked librsvg source of the shipped version, with the
/// features gvsbuild builds it with.
fn librsvg_notices(source: &Path) -> Result<String> {
    let manifest = source.join("Cargo.toml");
    let mut packages: BTreeMap<(String, String), Package> = BTreeMap::new();
    for root in ["librsvg-c", "pixbufloader-svg"] {
        let (found, _) = linked(
            Some(&manifest),
            root,
            &["x86_64-pc-windows-msvc"],
            Some("librsvg-c/avif,librsvg-c/pixbuf"),
        )?;
        for package in found {
            packages.insert((package.name.clone(), package.version.clone()), package);
        }
    }
    let text = fs::read_to_string(&manifest)
        .with_context(|| format!("could not read {}", manifest.display()))?;
    let version = toml::from_str::<toml::Table>(&text)?
        .get("workspace")
        .and_then(|table| table.get("package"))
        .and_then(|table| table.get("version"))
        .and_then(|version| version.as_str())
        .with_context(|| format!("{} states no version", manifest.display()))?
        .to_owned();
    let components = packages
        .values()
        // The crates of librsvg itself are under its own licence (COPYING.LIB), and
        // macros run while compiling: they are not in the DLLs.
        .filter(|package| package.source.is_some())
        .filter(|package| {
            !package
                .targets
                .iter()
                .any(|target| target.kind.iter().any(|kind| kind == "proc-macro"))
        })
        .map(crate_component)
        .collect::<Result<Vec<_>>>()?;
    render(&LIBRSVG_HEADER.replace("{version}", &version), &components)
}

/// The crates that `root` links to on `targets`, sorted by name and version, and the
/// system libraries they link to.
fn linked(
    manifest: Option<&Path>,
    root: &str,
    targets: &[&str],
    features: Option<&str>,
) -> Result<(Vec<Package>, BTreeSet<String>)> {
    let mut packages: BTreeMap<(String, String), Package> = BTreeMap::new();
    let mut pkg_config = BTreeSet::new();
    for target in targets {
        let metadata = metadata(manifest, target, features)?;
        for package in dependencies(&metadata, root)? {
            pkg_config.extend(system_deps(&package));
            packages.insert((package.name.clone(), package.version.clone()), package);
        }
    }
    Ok((packages.into_values().collect(), pkg_config))
}

fn metadata(manifest: Option<&Path>, target: &str, features: Option<&str>) -> Result<Metadata> {
    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
    if let Some(manifest) = manifest {
        command.args(["metadata", "--manifest-path"]).arg(manifest);
    } else {
        command.arg("metadata");
    }
    if let Some(features) = features {
        command.args(["--features", features]);
    }
    let output = command
        .args([
            "--format-version",
            "1",
            "--locked",
            "--filter-platform",
            target,
        ])
        .output()
        .context("failed to run cargo metadata")?;
    if !output.status.success() {
        bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    serde_json::from_slice(&output.stdout).context("could not parse cargo metadata")
}

/// The packages `root_name` depends on through normal (not build or dev)
/// dependencies, without lcmd's own crates.
fn dependencies(metadata: &Metadata, root_name: &str) -> Result<Vec<Package>> {
    let packages: HashMap<&str, &Package> = metadata
        .packages
        .iter()
        .map(|p| (p.id.as_str(), p))
        .collect();
    let nodes: HashMap<&str, &Node> = metadata
        .resolve
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n))
        .collect();
    let workspace: BTreeSet<&str> = metadata
        .workspace_members
        .iter()
        .map(String::as_str)
        .collect();
    let root = metadata
        .workspace_members
        .iter()
        .find(|id| {
            packages
                .get(id.as_str())
                .is_some_and(|p| p.name == root_name)
        })
        .with_context(|| format!("{root_name} is not a workspace member"))?;
    let mut seen = BTreeSet::new();
    let mut stack = vec![root.as_str()];
    while let Some(id) = stack.pop() {
        let node = nodes.get(id).context("incomplete dependency graph")?;
        for dep in &node.deps {
            if dep.dep_kinds.iter().any(|kind| kind.kind.is_none()) && seen.insert(dep.pkg.as_str())
            {
                stack.push(dep.pkg.as_str());
            }
        }
    }
    Ok(seen
        .into_iter()
        .filter(|id| !workspace.contains(id))
        .filter_map(|id| packages.get(id).map(|p| (*p).clone()))
        // Path dependencies of lcmd itself, for a project outside the workspace.
        .filter(|p| !(p.source.is_none() && p.name.starts_with("lcmd-")))
        .collect())
}

/// The pkg-config names a `-sys` crate declares in `[package.metadata.system-deps]`.
fn system_deps(package: &Package) -> Vec<String> {
    let Some(table) = package
        .metadata
        .as_ref()
        .and_then(|m| m.get("system-deps"))
        .and_then(|d| d.as_object())
    else {
        return Vec::new();
    };
    table
        .iter()
        .map(
            |(key, value)| match value.get("name").and_then(|n| n.as_str()) {
                Some(name) => name.to_owned(),
                None => key.clone(),
            },
        )
        .collect()
}

fn crate_component(package: &Package) -> Result<Component> {
    let dir = package
        .manifest_path
        .parent()
        .context("manifest without a directory")?
        .to_path_buf();
    let mut files = Vec::new();
    collect_license_files(&dir, &dir, false, &mut files)?;
    if let Some(license_file) = &package.license_file {
        let path = dir.join(license_file);
        let name = license_file.replace('\\', "/");
        if path.is_file() && !files.iter().any(|(existing, _)| *existing == name) {
            files.push((name, read_text(&path)?));
        }
    }
    let override_path = Path::new(OVERRIDES).join(format!("{}.txt", package.name));
    if override_path.is_file() {
        files.push((
            format!("({OVERRIDES}/{}.txt)", package.name),
            read_text(&override_path)?,
        ));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files.retain(|(_, text)| !text.is_empty());
    if files.is_empty() {
        bail!(
            "crate {} {} ships no licence file: put its licence text in {OVERRIDES}/{}.txt",
            package.name,
            package.version,
            package.name
        );
    }
    let repository = package
        .repository
        .clone()
        .or_else(|| package.homepage.clone())
        .unwrap_or_else(|| {
            format!(
                "https://crates.io/crates/{}/{}",
                package.name, package.version
            )
        });
    // Old crates still name GitHub by its address without encryption.
    let repository = match repository.strip_prefix("http://github.com/") {
        Some(path) => format!("https://github.com/{path}"),
        None => repository,
    };
    Ok(Component {
        kind: "crate",
        name: package.name.clone(),
        version: Some(package.version.clone()),
        license: package
            .license
            .clone()
            .unwrap_or_else(|| "see the licence files".to_owned()),
        repository,
        authors: package.authors.iter().map(|a| strip_email(a)).collect(),
        files,
    })
}

fn strip_email(author: &str) -> String {
    match author.find('<') {
        Some(start) if author.trim_end().ends_with('>') => author[..start].trim().to_owned(),
        _ => author.trim().to_owned(),
    }
}

/// Whether a file name looks like a licence, copyright or notice file.
fn is_license_file(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "license",
        "licence",
        "copying",
        "copyright",
        "notice",
        "unlicense",
    ];
    const CODE: &[&str] = &[
        "sh", "py", "rs", "c", "h", "cc", "cpp", "hpp", "js", "toml", "json", "yml", "yaml",
        "html", "cmake", "in", "pl",
    ];
    let lower = name.to_ascii_lowercase();
    let prefixed = PREFIXES.iter().any(|prefix| {
        lower
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '-', '_']))
    });
    let extension = lower.rsplit_once('.').map(|(_, ext)| ext);
    prefixed && !extension.is_some_and(|ext| CODE.contains(&ext))
}

fn collect_license_files(
    root: &Path,
    dir: &Path,
    in_licenses_dir: bool,
    files: &mut Vec<(String, String)>,
) -> Result<()> {
    let mut entries = fs::read_dir(dir)
        .with_context(|| format!("could not read {}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let kind = entry.file_type()?;
        if name.starts_with('.') || name == "target" {
            continue;
        }
        if kind.is_dir() {
            let licenses = matches!(name.to_ascii_lowercase().as_str(), "licenses" | "licences");
            collect_license_files(root, &path, in_licenses_dir || licenses, files)?;
        } else if kind.is_file() && (in_licenses_dir || is_license_file(&name)) {
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            files.push((relative, read_text(&path)?));
        }
    }
    Ok(())
}

/// Reads a text with normalised line ends, no trailing spaces, no control
/// characters other than tabs, and no leading or trailing blank lines.
fn read_text(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
    Ok(normalize(&String::from_utf8_lossy(&bytes)))
}

fn normalize(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            line.chars()
                .filter(|c| *c == '\t' || !c.is_control())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    let start = lines
        .iter()
        .position(|l| !l.is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|l| !l.is_empty())
        .map_or(start, |i| i + 1);
    lines[start..end].join("\n")
}

fn render(header: &str, components: &[Component]) -> Result<String> {
    let mut texts: Vec<&str> = Vec::new();
    let mut ids: HashMap<&str, usize> = HashMap::new();
    let mut out = String::from(header);
    for component in components {
        let _ = write!(
            out,
            "\n{SEPARATOR}{}\nname: {}\n",
            component.kind, component.name
        );
        if let Some(version) = &component.version {
            let _ = writeln!(out, "version: {version}");
        }
        let _ = writeln!(out, "license: {}", component.license);
        let _ = writeln!(out, "repository: {}", component.repository);
        if !component.authors.is_empty() {
            let _ = writeln!(out, "authors: {}", component.authors.join(", "));
        }
        for (file, text) in &component.files {
            let id = *ids.entry(text.as_str()).or_insert_with(|| {
                texts.push(text.as_str());
                texts.len()
            });
            let _ = writeln!(out, "text: {id} {file}");
        }
    }
    for (index, text) in texts.iter().enumerate() {
        // The parser (lcmd_core::third_party) splits records on the whole
        // separator, trailing space included; ruler lines of '=' are fine.
        if text.lines().any(|line| line.starts_with(SEPARATOR)) {
            bail!("a licence text contains the record separator; change SEPARATOR");
        }
        let _ = write!(out, "\n{SEPARATOR}text {}\n{text}\n", index + 1);
    }
    Ok(out)
}

const HEADER: &str = "\
Third-party software in lcmd
============================

lcmd is free software under the GNU General Public License, version 3 or
later (see LICENSE). Its source code is at https://github.com/mrgryzon/lcmd.

This file lists the software that the lcmd program contains or links to,
with the licence, copyright and notice texts each one ships. \"library\"
records are system libraries lcmd links to at run time; \"crate\" records
are Rust crates compiled into lcmd. Each component lists the files whose
texts follow at the end (\"text N\"); identical texts are included once.
The source code of every component is available at its repository.

Generated by `cargo xtask licenses` from Cargo.lock; do not edit.
";

const LIBRSVG_HEADER: &str = "\
Rust crates inside librsvg
==========================

rsvg-2-2.dll and the SVG loader of gdk-pixbuf (librsvg {version}) are built from
the Rust crates listed here, with the licence, copyright and notice texts each
one ships. The source code of every crate is at its repository and at
https://crates.io/. Each component lists the files whose texts follow at the
end (\"text N\"); identical texts are included once.

Generated by `cargo xtask licenses --librsvg SOURCE_DIR`; do not edit.
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_outside_the_workspace_leaves_out_lcmds_own_crates() {
        let package = |name: &str, source: Option<&str>| {
            serde_json::json!({
                "id": name, "name": name, "version": "1.0.0", "source": source,
                "manifest_path": "Cargo.toml",
            })
        };
        let node = |id: &str, deps: &[(&str, Option<&str>)]| {
            let deps: Vec<_> = deps
                .iter()
                .map(|(pkg, kind)| serde_json::json!({"pkg": pkg, "dep_kinds": [{"kind": kind}]}))
                .collect();
            serde_json::json!({"id": id, "deps": deps})
        };
        let registry = Some("registry+x");
        let metadata: Metadata = serde_json::from_value(serde_json::json!({
            "packages": [
                package("lcmd-tool", None),
                package("lcmd-plugin", None),
                package("linked", registry),
                package("tested", registry),
            ],
            "workspace_members": ["lcmd-tool"],
            "resolve": {"nodes": [
                node("lcmd-tool", &[("lcmd-plugin", None), ("tested", Some("dev"))]),
                node("lcmd-plugin", &[("linked", None)]),
                node("linked", &[]),
                node("tested", &[]),
            ]},
        }))
        .unwrap();
        let names: Vec<_> = dependencies(&metadata, "lcmd-tool")
            .unwrap()
            .into_iter()
            .map(|package| package.name)
            .collect();
        assert_eq!(names, ["linked"]);
    }

    #[test]
    fn license_file_names() {
        for name in [
            "LICENSE",
            "LICENSE-MIT",
            "license.md",
            "COPYING.GPLv2",
            "LICENCE_APACHE",
            "NOTICE",
            "UNLICENSE",
            "COPYRIGHT",
        ] {
            assert!(is_license_file(name), "{name}");
        }
        for name in [
            "license-check.sh",
            "licensing.rs",
            "README",
            "LICENSES",
            "copyright.c",
        ] {
            assert!(!is_license_file(name), "{name}");
        }
    }

    #[test]
    fn texts_are_normalised() {
        assert_eq!(normalize("\r\n\n  a  \r\n\x0cb\t\n\n"), "  a\nb");
    }

    #[test]
    fn authors_lose_their_email_addresses() {
        assert_eq!(strip_email("Jane Doe <jane@example.org>"), "Jane Doe");
        assert_eq!(
            strip_email("The Project Developers"),
            "The Project Developers"
        );
    }

    #[test]
    fn identical_texts_are_stored_once() {
        let component = |name: &str, text: &str| Component {
            kind: "crate",
            name: name.to_owned(),
            version: Some("1.0.0".to_owned()),
            license: "MIT".to_owned(),
            repository: format!("https://example.org/{name}"),
            authors: Vec::new(),
            files: vec![("LICENSE".to_owned(), text.to_owned())],
        };
        let out = render(
            HEADER,
            &[
                component("a", "same"),
                component("b", "same"),
                component("c", "other"),
            ],
        )
        .unwrap();
        assert_eq!(out.matches("text: 1 LICENSE").count(), 2);
        assert!(out.contains("text: 2 LICENSE"));
        assert!(out.ends_with(&format!("{SEPARATOR}text 2\nother\n")));
    }

    #[test]
    fn ruler_lines_are_allowed_but_a_record_header_is_not() {
        let component = |text: &str| Component {
            kind: "crate",
            name: "ruled".to_owned(),
            version: None,
            license: "MIT".to_owned(),
            repository: "https://example.org/ruled".to_owned(),
            authors: Vec::new(),
            files: vec![("LICENSE".to_owned(), text.to_owned())],
        };
        // futures-lite, parking and atomic-waker ship rulers like this one.
        let ruler = "=".repeat(80);
        let out = render(HEADER, &[component(&format!("Title\n{ruler}\nbody"))]).unwrap();
        assert!(out.contains(&ruler));
        assert!(render(HEADER, &[component(&format!("{SEPARATOR}text 9"))]).is_err());
    }
}
