//! The licences of the libraries the Windows packages ship.
//!
//! [`LIBRARIES`] says which staged DLLs, programs and data folders belong to which
//! library, and which texts must travel with it. A text comes from
//! `packaging/windows/licenses/<library>/` when the file is there (copied from the
//! library's own source, see `SOURCES.md` next to it), else from the GTK tree
//! (gvsbuild's `share\doc\<library>` or `share\licenses\<library>`). Staging
//! fails, naming the library and the file, when a text is missing, when something
//! staged belongs to no library of the table, or when the GTK tree holds another
//! version than the one the texts were taken from.

use anyhow::{Context, Result, bail};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// The gvsbuild release the versions below belong to (`gtk-stack.psd1`).
pub const GVSBUILD: &str = "2026.12.0";
/// The committed texts, relative to the root of the repository.
const COMMITTED: &str = "packaging/windows/licenses";

pub struct Library {
    pub name: &'static str,
    pub version: &'static str,
    /// The pkg-config file of the GTK tree that states the same version, if any.
    pkg_config: Option<&'static str>,
    pub license: &'static str,
    pub source: &'static str,
    /// The name gvsbuild gives the source archive in its download folder.
    pub archive: &'static str,
    /// The SHA-256 sum of the archive, from gvsbuild's recipe.
    pub sha256: &'static str,
    /// The DLLs and programs that are, or contain, this library.
    binaries: &'static [&'static str],
    /// Staged data folders that come from this library.
    data: &'static [&'static str],
    texts: &'static [&'static str],
}

pub const LIBRARIES: &[Library] = &[
    Library {
        name: "adwaita-icon-theme",
        version: "51.0",
        pkg_config: None,
        license: "LGPL-3.0-only OR CC-BY-SA-3.0",
        source: "https://download.gnome.org/sources/adwaita-icon-theme/51/adwaita-icon-theme-51.0.tar.xz",
        archive: "adwaita-icon-theme-51.0.tar.xz",
        sha256: "ba561cf3c96305a47179fa5605856ad695c9238ea07f7093aebd9ba80c4e323b",
        binaries: &[],
        data: &["share/icons/Adwaita"],
        texts: &["COPYING", "COPYING_LGPL", "COPYING_CCBYSA3"],
    },
    Library {
        name: "cairo",
        version: "1.18.6",
        pkg_config: Some("cairo"),
        license: "LGPL-2.1-only OR MPL-1.1",
        source: "https://cairographics.org/releases/cairo-1.18.6.tar.xz",
        archive: "cairo-1.18.6.tar.xz",
        sha256: "1c767308174337a74694da0f3ec069c271452163a1ef4540964c50c301f157d4",
        binaries: &[
            "cairo-2.dll",
            "cairo-gobject-2.dll",
            "cairo-script-interpreter-2.dll",
        ],
        data: &[],
        texts: &[
            "COPYING",
            "COPYING-LGPL-2.1",
            "COPYING-MPL-1.1",
            "COPYING-cairo-script",
        ],
    },
    Library {
        name: "dav1d",
        version: "1.5.5",
        pkg_config: Some("dav1d"),
        license: "BSD-2-Clause",
        source: "https://code.videolan.org/videolan/dav1d/-/archive/1.5.5/dav1d-1.5.5.tar.gz",
        archive: "dav1d-1.5.5.tar.gz",
        sha256: "76ad07ab121d68407b64a6f50f540c90ca0b066d178bdc9adbea14acf4ce25a9",
        binaries: &["dav1d.dll"],
        data: &[],
        texts: &["COPYING"],
    },
    Library {
        name: "directx-headers",
        version: "1.621.0",
        pkg_config: Some("DirectX-Headers"),
        license: "MIT",
        source: "https://github.com/microsoft/DirectX-Headers/archive/refs/tags/v1.621.0.tar.gz",
        archive: "directx-headers-v1.621.0.tar.gz",
        sha256: "fbf062d3ab260a94661bbeb1309701061bb1c0e6017f7708f91a1b9a0812980b",
        binaries: &["gtk-4-1.dll"],
        data: &[],
        texts: &["LICENSE"],
    },
    Library {
        name: "expat",
        version: "2.11.0",
        pkg_config: None,
        license: "MIT",
        source: "https://github.com/libexpat/libexpat/releases/download/R_2_11_0/expat-2.11.0.tar.xz",
        archive: "expat-2.11.0.tar.xz",
        sha256: "61e7614b602201c28a189dafee78f5bceaee192bbde46a930752ff09cf5542fa",
        binaries: &["libexpat.dll"],
        data: &[],
        texts: &["COPYING"],
    },
    Library {
        name: "fontconfig",
        version: "2.18.4",
        pkg_config: Some("fontconfig"),
        license: "MIT-style (see COPYING)",
        source: "https://gitlab.freedesktop.org/api/v4/projects/890/packages/generic/fontconfig/2.18.4/fontconfig-2.18.4.tar.xz",
        archive: "fontconfig-2.18.4.tar.xz",
        sha256: "95013637eff5f81d4871dd16cd098c273264c16d0f9f0b27cc43b81b2794bee3",
        binaries: &["fontconfig-1.dll"],
        data: &["etc/fonts", "share/fontconfig"],
        texts: &["COPYING"],
    },
    Library {
        name: "freetype",
        version: "2.15.0",
        // freetype2.pc states the libtool version.
        pkg_config: None,
        license: "FTL (the FreeType License)",
        source: "https://downloads.sourceforge.net/project/freetype/freetype2/2.15.0/freetype-2.15.0.tar.xz",
        archive: "freetype-2.15.0.tar.xz",
        sha256: "93cd47eb719c325107f2d3cf087d06299e944c3b48a40b55537302304dea1dd5",
        binaries: &["freetype-6.dll"],
        data: &[],
        texts: &["LICENSE.TXT", "FTL.TXT"],
    },
    Library {
        name: "fribidi",
        version: "1.0.18",
        pkg_config: Some("fribidi"),
        license: "LGPL-2.1-or-later",
        source: "https://github.com/fribidi/fribidi/releases/download/v1.0.18/fribidi-1.0.18.tar.xz",
        archive: "fribidi-1.0.18.tar.xz",
        sha256: "1de5e8073d035388b71d0b2d452b1da1f8caeea8a7702997b401fe1b6250727f",
        binaries: &["fribidi-0.dll"],
        data: &[],
        texts: &["COPYING"],
    },
    Library {
        name: "gdk-pixbuf",
        version: "2.44.8",
        pkg_config: Some("gdk-pixbuf-2.0"),
        license: "LGPL-2.1-or-later",
        source: "https://download.gnome.org/sources/gdk-pixbuf/2.44/gdk-pixbuf-2.44.8.tar.xz",
        archive: "gdk-pixbuf-2.44.8.tar.xz",
        sha256: "919f529512961a12e81cd4b4b466a48c3933469e7f9a310c6513cd4fb252ba3c",
        binaries: &["gdk_pixbuf-2.0-0.dll"],
        data: &[],
        texts: &["COPYING"],
    },
    Library {
        name: "gettext",
        version: "0.21",
        pkg_config: None,
        // Only libintl is shipped; the programs of gettext are GPL and are not.
        license: "LGPL-2.1-or-later (libintl)",
        source: "https://ftp.gnu.org/gnu/gettext/gettext-0.21.tar.xz",
        archive: "gettext-0.21.tar.xz",
        sha256: "d20fcbb537e02dcf1383197ba05bd0734ef7bf5db06bdb241eb69b7d16b73192",
        binaries: &["intl.dll"],
        data: &[],
        texts: &["COPYING.LIB"],
    },
    Library {
        name: "glib",
        version: "2.90.3",
        pkg_config: Some("glib-2.0"),
        license: "LGPL-2.1-or-later (parts under the other licences in the folder)",
        source: "https://download.gnome.org/sources/glib/2.90/glib-2.90.3.tar.xz",
        archive: "glib-2.90.3.tar.xz",
        sha256: "03210c169b2e5f122fd7e12070c7423f4fbf9139cecdeb9c6a11ef4d46773574",
        binaries: &[
            "glib-2.0-0.dll",
            "gio-2.0-0.dll",
            "gobject-2.0-0.dll",
            "gmodule-2.0-0.dll",
            "gdbus.exe",
            "gspawn-win64-helper.exe",
            "gspawn-win64-helper-console.exe",
        ],
        data: &["share/glib-2.0"],
        texts: &[
            "LGPL-2.1-or-later.txt",
            "LGPL-2.1-only.txt",
            "AFL-2.0.txt",
            "Apache-2.0.txt",
            "CC-BY-SA-3.0.txt",
            "CC0-1.0.txt",
            "GPL-2.0-or-later.txt",
            "LicenseRef-old-glib-tests.txt",
            "LLVM-exception.txt",
            "MIT.txt",
            "MPL-1.1.txt",
        ],
    },
    Library {
        name: "graphene",
        version: "1.10.8",
        pkg_config: Some("graphene-1.0"),
        license: "MIT",
        source: "https://github.com/ebassi/graphene/archive/refs/tags/1.10.8.tar.gz",
        archive: "graphene-1.10.8.tar.gz",
        sha256: "922dc109d2dc5dc56617a29bd716c79dd84db31721a8493a13a5f79109a4a4ed",
        binaries: &["graphene-1.0-0.dll"],
        data: &[],
        texts: &["LICENSE.txt"],
    },
    Library {
        name: "gtk4",
        version: "4.24.2",
        pkg_config: Some("gtk4"),
        license: "LGPL-2.1-or-later (with Apache-2.0 parts)",
        source: "https://download.gnome.org/sources/gtk/4.24/gtk-4.24.2.tar.xz",
        archive: "gtk-4.24.2.tar.xz",
        sha256: "05561abc25d1b1400136bf79ab68830cb4b053d1922ae97e551b3f19755bf3cb",
        binaries: &["gtk-4-1.dll"],
        // Its GSettings schemas are compiled into the file of GLib's folder.
        data: &[],
        texts: &["COPYING", "COPYING-timsort", "COPYING-roaring"],
    },
    Library {
        name: "harfbuzz",
        version: "15.2.0",
        pkg_config: Some("harfbuzz"),
        license: "MIT",
        source: "https://github.com/harfbuzz/harfbuzz/releases/download/15.2.0/harfbuzz-15.2.0.tar.xz",
        archive: "harfbuzz-15.2.0.tar.xz",
        sha256: "e2ec49090744383cdbe7df808c1cedaafba06a97be8dc4211fe546ba585f12cb",
        binaries: &["harfbuzz.dll", "harfbuzz-subset.dll"],
        data: &[],
        texts: &["COPYING", "COPYING-ms-use"],
    },
    Library {
        name: "hicolor-icon-theme",
        version: "0.18",
        pkg_config: None,
        license: "GPL-2.0-or-later",
        source: "https://icon-theme.freedesktop.org/releases/hicolor-icon-theme-0.18.tar.xz",
        archive: "hicolor-icon-theme-0.18.tar.xz",
        sha256: "db0e50a80aa3bf64bb45cbca5cf9f75efd9348cf2ac690b907435238c3cf81d7",
        binaries: &[],
        data: &["share/icons/hicolor"],
        texts: &["COPYING"],
    },
    Library {
        name: "libadwaita",
        version: "1.10.0",
        pkg_config: Some("libadwaita-1"),
        license: "LGPL-2.1-or-later",
        source: "https://download.gnome.org/sources/libadwaita/1.10/libadwaita-1.10.0.tar.xz",
        archive: "libadwaita-1.10.0.tar.xz",
        sha256: "b1bf56239269d101a6391ad4553c910eff9cc6170b803916405477ef60a66c84",
        binaries: &["adwaita-1-0.dll"],
        data: &[],
        texts: &["COPYING"],
    },
    Library {
        name: "libepoxy",
        version: "1.5.10",
        pkg_config: Some("epoxy"),
        license: "MIT",
        source: "https://github.com/anholt/libepoxy/archive/refs/tags/1.5.10.tar.gz",
        archive: "libepoxy-1.5.10.tar.gz",
        sha256: "a7ced37f4102b745ac86d6a70a9da399cc139ff168ba6b8002b4d8d43c900c15",
        binaries: &["epoxy-0.dll"],
        data: &[],
        texts: &["COPYING"],
    },
    Library {
        name: "libffi",
        version: "3.8.3",
        // libffi.pc of this build states another version.
        pkg_config: None,
        license: "MIT",
        source: "https://github.com/libffi/libffi/releases/download/v3.8.3/libffi-3.8.3.tar.gz",
        archive: "libffi-3.8.3.tar.gz",
        sha256: "ec4eced49619165c5a18a66b00a0a501250e74eb1b0e7b6547c8beabf95a98e2",
        binaries: &["ffi-8.dll"],
        data: &[],
        texts: &["LICENSE"],
    },
    Library {
        name: "libjpeg-turbo",
        version: "3.2.2",
        pkg_config: Some("libjpeg"),
        license: "IJG AND BSD-3-Clause",
        source: "https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/3.2.2/libjpeg-turbo-3.2.2.tar.gz",
        archive: "libjpeg-turbo-3.2.2.tar.gz",
        sha256: "6d47c2b56790451c118a7a5d6a905c7a0f0ca51ba7adeaf5321f576d95ed385a",
        binaries: &["jpeg62.dll"],
        data: &[],
        texts: &["LICENSE.md", "README.ijg"],
    },
    Library {
        name: "libpng",
        version: "1.6.59",
        pkg_config: Some("libpng16"),
        license: "libpng-2.0",
        source: "https://github.com/pnggroup/libpng/archive/v1.6.59.tar.gz",
        archive: "libpng-1.6.59.tar.gz",
        sha256: "2540302a1844ad2b2b501977abecfa850f265f97b78f065a712ab4074a89f5b5",
        binaries: &["libpng16.dll"],
        data: &[],
        texts: &["LICENSE"],
    },
    Library {
        name: "librsvg",
        version: "2.63.5",
        pkg_config: Some("librsvg-2.0"),
        license: "LGPL-2.1-or-later (the Rust crates inside: see crates.txt)",
        source: "https://download.gnome.org/sources/librsvg/2.63/librsvg-2.63.5.tar.xz",
        archive: "librsvg-2.63.5.tar.xz",
        sha256: "66c5f04477d5a7b12da2d14fc7d7f4773b43ad3db77746d97d5d4c53c9858b2d",
        binaries: &["rsvg-2-2.dll", "pixbufloader_svg.dll"],
        data: &[],
        texts: &["COPYING.LIB", "crates.txt"],
    },
    Library {
        name: "libxml2",
        version: "2.15.4",
        pkg_config: Some("libxml-2.0"),
        license: "MIT",
        source: "https://download.gnome.org/sources/libxml2/2.15/libxml2-2.15.4.tar.xz",
        archive: "libxml2-2.15.4.tar.xz",
        sha256: "98087fd181d9070724f3fbc65c7377db03038eb92bd882374daff44940138821",
        binaries: &["xml2-16.dll"],
        data: &[],
        texts: &["Copyright"],
    },
    Library {
        name: "ministream",
        version: "0.99.1",
        pkg_config: Some("ministream"),
        license: "LGPL-2.1-or-later",
        source: "https://gitlab.gnome.org/GNOME/ministream/-/archive/0.99.1/ministream-0.99.1.tar.gz",
        archive: "ministream-0.99.1.tar.gz",
        sha256: "4cd263f5b8c1e7c56a461b00fecfedc84e1eb5911ec7bf8749a76fdee5792192",
        binaries: &["ministream-1.dll"],
        data: &[],
        texts: &["COPYING"],
    },
    Library {
        name: "pango",
        version: "1.59.0",
        pkg_config: Some("pango"),
        license: "LGPL-2.0-or-later",
        source: "https://download.gnome.org/sources/pango/1.59/pango-1.59.0.tar.xz",
        archive: "pango-1.59.0.tar.xz",
        sha256: "83e24a8cb7fa42c7a679789bd9793179c9f1777524f25e301b77efd7d1f2bbc0",
        binaries: &[
            "pango-1.0-0.dll",
            "pangocairo-1.0-0.dll",
            "pangoft2-1.0-0.dll",
            "pangowin32-1.0-0.dll",
        ],
        data: &[],
        texts: &["COPYING"],
    },
    Library {
        name: "pcre2",
        version: "10.50",
        pkg_config: Some("libpcre2-8"),
        license: "BSD-3-Clause WITH PCRE2-exception",
        source: "https://github.com/PCRE2Project/pcre2/releases/download/pcre2-10.50/pcre2-10.50.tar.gz",
        archive: "pcre2-10.50.tar.gz",
        sha256: "6b82c13aec938cc8187e31d067277160ebd2262524c3ecd2dbf392511d623e4d",
        // Linked into GLib.
        binaries: &["glib-2.0-0.dll"],
        data: &[],
        texts: &["LICENCE.md", "LICENSE-sljit"],
    },
    Library {
        name: "pixman",
        version: "0.46.4",
        pkg_config: Some("pixman-1"),
        license: "MIT",
        source: "https://cairographics.org/releases/pixman-0.46.4.tar.gz",
        archive: "pixman-0.46.4.tar.gz",
        sha256: "d09c44ebc3bd5bee7021c79f922fe8fb2fb57f7320f55e97ff9914d2346a591c",
        binaries: &["pixman-1-0.dll"],
        data: &[],
        texts: &["COPYING"],
    },
    Library {
        name: "tiff",
        version: "4.7.2",
        pkg_config: Some("libtiff-4"),
        license: "libtiff",
        source: "https://download.osgeo.org/libtiff/tiff-4.7.2.tar.gz",
        archive: "tiff-4.7.2.tar.gz",
        sha256: "672bd7d10aee4606171afb864f3570b83340f6a33e2c186dc0512f7145ffdf6a",
        binaries: &["tiff.dll"],
        data: &[],
        texts: &["LICENSE.md"],
    },
    Library {
        name: "win-iconv",
        version: "0.0.11",
        pkg_config: None,
        license: "public domain",
        source: "https://github.com/win-iconv/win-iconv/archive/v0.0.11.tar.gz",
        archive: "win-iconv-0.0.11.tar.gz",
        sha256: "d42528544c8eb29d5711288efd8bd8838ac512f8942e37871203237597b5cb6d",
        binaries: &["iconv.dll"],
        data: &[],
        texts: &["COPYING"],
    },
    Library {
        name: "zlib",
        version: "1.4",
        pkg_config: Some("zlib"),
        license: "Zlib",
        source: "https://github.com/madler/zlib/releases/download/v1.4/zlib-1.4.tar.xz",
        archive: "zlib-1.4.tar.xz",
        sha256: "4f11c512053d7bab8d9e9b89bde3575add3e4c50a383b42ef6cb837035fc5a7c",
        binaries: &["zlib1.dll"],
        data: &[],
        texts: &["LICENSE"],
    },
];

/// Staged programs that are lcmd's own.
const OWN_BINARIES: &[&str] = &["lcmd.exe", "lcmdc.exe", "lcmd-shellmenu.exe"];
/// Staged data folders that are lcmd's own.
const OWN_DATA: &[&str] = &["share/locale"];

/// Writes `licenses\` of the staged tree for everything staged in it.
/// `repository` is the root of the checkout, `gtk` the GTK prefix, and `is_crt`
/// tells the Visual C++ run-time DLLs, which come under Microsoft's terms.
pub fn stage(
    repository: &Path,
    gtk: &Path,
    staged: &Path,
    is_crt: &dyn Fn(&str) -> bool,
) -> Result<()> {
    let mut used = vec![false; LIBRARIES.len()];
    let mut unknown = Vec::new();
    for name in staged_binaries(staged)? {
        let mut claimed = OWN_BINARIES.contains(&name.as_str()) || is_crt(&name);
        for (index, library) in LIBRARIES.iter().enumerate() {
            if library.binaries.contains(&name.as_str()) {
                used[index] = true;
                claimed = true;
            }
        }
        if !claimed {
            unknown.push(name);
        }
    }
    for folder in staged_data(staged)? {
        let mut claimed = OWN_DATA.contains(&folder.as_str());
        for (index, library) in LIBRARIES.iter().enumerate() {
            if library.data.contains(&folder.as_str()) {
                used[index] = true;
                claimed = true;
            }
        }
        if !claimed {
            unknown.push(folder);
        }
    }

    let target = staged.join("licenses");
    let mut problems: Vec<String> = unknown
        .into_iter()
        .map(|name| format!("{name} belongs to no library of the table"))
        .collect();
    let shipped: Vec<&Library> = LIBRARIES
        .iter()
        .zip(&used)
        .filter_map(|(library, used)| used.then_some(library))
        .collect();
    for library in &shipped {
        if let Some(found) = tree_version(gtk, library)?
            && found != library.version
        {
            problems.push(format!(
                "{}: the GTK tree has version {found}, the licence texts are for {}",
                library.name, library.version
            ));
        }
        for text in library.texts {
            let Some(source) = find_text(repository, gtk, library.name, text) else {
                problems.push(format!("{}: no licence text {text}", library.name));
                continue;
            };
            let folder = target.join(library.name);
            fs::create_dir_all(&folder)?;
            fs::copy(&source, folder.join(text))
                .with_context(|| format!("cannot copy {}", source.display()))?;
        }
    }
    if !problems.is_empty() {
        bail!(
            "the licences of the bundled libraries are incomplete (see crates/xtask/src/msi_licenses.rs and {COMMITTED}):\n  {}",
            problems.join("\n  ")
        );
    }
    fs::create_dir_all(&target)?;
    fs::write(target.join("README.txt"), readme(&shipped))?;
    println!(">> licences of {} libraries", shipped.len());
    Ok(())
}

/// The committed text, else the GTK tree's; an empty file is no text.
fn find_text(repository: &Path, gtk: &Path, library: &str, text: &str) -> Option<PathBuf> {
    [
        repository.join(COMMITTED),
        gtk.join("share/doc"),
        gtk.join("share/licenses"),
    ]
    .into_iter()
    .map(|folder| folder.join(library).join(text))
    .find(|path| fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0))
}

/// The version the GTK tree states for `library`.
fn tree_version(gtk: &Path, library: &Library) -> Result<Option<String>> {
    let Some(name) = library.pkg_config else {
        return Ok(None);
    };
    let path = gtk.join("lib/pkgconfig").join(format!("{name}.pc"));
    let text =
        fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    Ok(text
        .lines()
        .find_map(|line| line.strip_prefix("Version:"))
        .map(|version| version.trim().to_owned()))
}

/// The names of the DLLs and programs in `bin` and `lib`, lower case.
fn staged_binaries(staged: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let mut folders = vec![staged.join("bin"), staged.join("lib")];
    while let Some(folder) = folders.pop() {
        if !folder.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&folder)? {
            let path = entry?.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("dll") || ext.eq_ignore_ascii_case("exe")
            }) && let Some(name) = path.file_name()
            {
                names.push(name.to_string_lossy().to_ascii_lowercase());
            }
        }
    }
    names.sort();
    Ok(names)
}

/// The data folders of the staged tree: the entries of `share` and `etc`, and of
/// `share/icons` each theme.
fn staged_data(staged: &Path) -> Result<Vec<String>> {
    let mut folders = Vec::new();
    for parent in ["etc", "share", "share/icons"] {
        let path = staged.join(parent);
        if !path.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&path)? {
            let folder = format!("{parent}/{}", entry?.file_name().to_string_lossy());
            if folder != "share/icons" {
                folders.push(folder);
            }
        }
    }
    folders.sort();
    Ok(folders)
}

fn readme(libraries: &[&Library]) -> String {
    let mut text = format!(
        "Libraries bundled with lcmd\n\
         ===========================\n\n\
         The bin, lib, share and etc folders contain GTK 4, libadwaita and what they\n\
         use, built with gvsbuild {GVSBUILD}. The licence texts of each library are in\n\
         the folder of its name next to this file. lcmd loads these libraries at run\n\
         time: you may replace the DLLs with your own builds of them.\n\n\
         Source code\n\
         -----------\n\
         Each library was built from the source archive listed below, with the patches\n\
         and options of gvsbuild {GVSBUILD}:\n\
         https://github.com/wingtk/gvsbuild/tree/{GVSBUILD}\n\n\
         These source archives, those of the Rust crates inside librsvg, and gvsbuild\n\
         with its patches and build scripts are also attached to the same release as\n\
         this package, in one file: {sources}\n\n\
         lcmd's own licence is the GPL-3.0-or-later (LICENSE). The Rust crates linked\n\
         into lcmd.exe are listed in THIRD_PARTY_LICENSES.txt. The Visual C++ run-time\n\
         DLLs (vcruntime, msvcp) are redistributed under Microsoft's licence terms for\n\
         the Visual C++ Redistributable.\n\n\
         Portions of this software are copyright (c) The FreeType Project\n\
         (https://freetype.org). All rights reserved.\n\
         This software is based in part on the work of the Independent JPEG Group.\n\n\
         Libraries\n\
         ---------\n",
        sources = crate::windows_sources::file_name(),
    );
    for library in libraries {
        let _ = write!(
            text,
            "\n{} {}\n  licence: {}\n  source:  {}\n",
            library.name, library.version, library.license, library.source
        );
    }
    text.replace('\n', "\r\n")
}

#[cfg(test)]
#[path = "msi_licenses_tests.rs"]
mod tests;
