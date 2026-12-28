use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "build/mo.rs"]
mod mo;

fn main() {
    terminal_cfgs();
    git_hash();
    glib_build_tools::compile_resources(
        &["resources", "."],
        "resources/lcmd.gresource.xml",
        "lcmd.gresource",
    );
    // Only the tests include it.
    glib_build_tools::compile_resources(
        &["src"],
        "resources/test-skin.gresource.xml",
        "lcmd-test-skin.gresource",
    );
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/mo.rs");
    compile_catalogs();
    println!("cargo:rerun-if-changed=resources/lcmd.ico");
    println!("cargo:rerun-if-changed=windows/lcmd.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        windows_resources();
    }
}

/// `LCMD_GIT_HASH` for the diagnostic log's header: the commit of the build
/// (`git rev-parse`; or the variable of the same name, for builds from a
/// source archive). Absent when neither is available.
fn git_hash() {
    println!("cargo:rerun-if-env-changed=LCMD_GIT_HASH");
    let hash = std::env::var("LCMD_GIT_HASH").ok().or_else(|| {
        let output = Command::new("git")
            .args(["rev-parse", "--short=10", "HEAD"])
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    });
    if let Some(hash) = hash.filter(|hash| !hash.is_empty()) {
        println!("cargo:rustc-env=LCMD_GIT_HASH={hash}");
    }
}

/// Compile-time aliases for the embedded terminal panel (see `terminal/terminal.rs`):
/// `vte_terminal` (VTE, Linux, feature `terminal`), `builtin_terminal` (the
/// `alacritty_terminal` emulator, feature `builtin-terminal`) and
/// `embedded_terminal` (either: the panel exists).
fn terminal_cfgs() {
    println!("cargo::rustc-check-cfg=cfg(embedded_terminal)");
    println!("cargo::rustc-check-cfg=cfg(vte_terminal)");
    println!("cargo::rustc-check-cfg=cfg(builtin_terminal)");
    let linux = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux");
    let vte = linux && std::env::var_os("CARGO_FEATURE_TERMINAL").is_some();
    let builtin = std::env::var_os("CARGO_FEATURE_BUILTIN_TERMINAL").is_some();
    if vte {
        println!("cargo::rustc-cfg=vte_terminal");
    }
    if builtin {
        println!("cargo::rustc-cfg=builtin_terminal");
    }
    if vte || builtin {
        println!("cargo::rustc-cfg=embedded_terminal");
    }
}

/// Embeds the application icon and the version information into `lcmd.exe`
/// (compiled with `rc.exe`, linked with the MSVC linker). Without a resource
/// compiler the build still works, only without the icon.
fn windows_resources() {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let icon = manifest_dir.join("resources").join("lcmd.ico");
    let manifest = manifest_dir.join("windows").join("lcmd.manifest");
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let mut numbers = version
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u16>().unwrap_or(0))
        .collect::<Vec<_>>();
    numbers.resize(4, 0);
    let comma = format!(
        "{},{},{},{}",
        numbers[0], numbers[1], numbers[2], numbers[3]
    );
    let dotted = format!("{}.{}.{}.0", numbers[0], numbers[1], numbers[2]);
    let rc = format!(
        r#"#include <winver.h>
1 ICON "{icon}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {comma}
PRODUCTVERSION {comma}
FILEOS VOS_NT_WINDOWS32
FILETYPE VFT_APP
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "lcmd contributors"
      VALUE "FileDescription", "lcmd file manager"
      VALUE "FileVersion", "{dotted}"
      VALUE "InternalName", "lcmd"
      VALUE "LegalCopyright", "GPL-3.0-or-later"
      VALUE "OriginalFilename", "lcmd.exe"
      VALUE "ProductName", "lcmd"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#,
        icon = icon.display().to_string().replace('\\', "/"),
        manifest = manifest.display().to_string().replace('\\', "/"),
    );
    let rc_file = out_dir.join("lcmd.rc");
    let res_file = out_dir.join("lcmd.res");
    if std::fs::write(&rc_file, rc).is_err() {
        println!("cargo:warning=could not write {}", rc_file.display());
        return;
    }
    let Some(rc_exe) = find_rc() else {
        println!("cargo:warning=rc.exe not found; lcmd.exe gets no icon or version information");
        return;
    };
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();
    if matches!(status, Ok(status) if status.success()) {
        println!("cargo:rustc-link-arg-bin=lcmd={}", res_file.display());
    } else {
        println!("cargo:warning=rc.exe failed; lcmd.exe gets no icon or version information");
    }
}

/// `rc.exe` from `PATH` (a Visual Studio developer shell), else the newest
/// Windows SDK under `Program Files (x86)`.
fn find_rc() -> Option<PathBuf> {
    let on_path = Command::new("rc.exe")
        .arg("/?")
        .output()
        .is_ok_and(|output| output.status.success());
    if on_path {
        return Some(PathBuf::from("rc.exe"));
    }
    let program_files = std::env::var_os("ProgramFiles(x86)")?;
    let bin = Path::new(&program_files).join("Windows Kits/10/bin");
    let mut versions = std::fs::read_dir(bin)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("x64/rc.exe"))
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    versions.sort();
    versions.pop()
}

/// Compiles `po/<lang>.po` for every language of `po/LINGUAS` into
/// `$OUT_DIR/locale/<lang>/LC_MESSAGES/lcmd.mo`, where a development build looks
/// for its catalogs (`i18n::locale_dir`). Pure Rust, so no gettext tools are
/// needed. A syntax error fails the build.
fn compile_catalogs() {
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    let po_dir = manifest_dir.join("../../po");
    let linguas = po_dir.join("LINGUAS");
    println!("cargo:rerun-if-changed={}", linguas.display());
    let locale = out_dir.join("locale");
    // The program looks there when no catalogs are installed next to it, so
    // that a build from the repository is translated. A build for a package
    // says so, and the program then holds no folder of the build computer.
    println!("cargo:rerun-if-env-changed=LCMD_PACKAGE_BUILD");
    if std::env::var_os("LCMD_PACKAGE_BUILD").is_none() {
        println!("cargo:rustc-env=LCMD_BUILD_LOCALE={}", locale.display());
    }
    // Languages removed from LINGUAS must not linger.
    let _ = std::fs::remove_dir_all(&locale);
    let Ok(list) = std::fs::read_to_string(&linguas) else {
        // Not building from the repository (a packaged crate): no catalogs.
        return;
    };
    let mut codes = list
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default())
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>();
    codes.sort_unstable();
    codes.dedup();
    for code in codes {
        let po = po_dir.join(format!("{code}.po"));
        println!("cargo:rerun-if-changed={}", po.display());
        let text = std::fs::read_to_string(&po)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", po.display()));
        let data = mo::compile(&text).unwrap_or_else(|error| panic!("{}: {error}", po.display()));
        let directory = locale.join(code).join("LC_MESSAGES");
        std::fs::create_dir_all(&directory)
            .unwrap_or_else(|error| panic!("cannot create {}: {error}", directory.display()));
        let target = directory.join("lcmd.mo");
        std::fs::write(&target, data)
            .unwrap_or_else(|error| panic!("cannot write {}: {error}", target.display()));
    }
}
