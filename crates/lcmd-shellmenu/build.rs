//! Embeds the manifest into `lcmd-shellmenu.exe`, with the MSVC linker alone:
//! no resource compiler is needed.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=windows/lcmd-shellmenu.manifest");
    let target = |name: &str| std::env::var(name).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") == "windows" && target("CARGO_CFG_TARGET_ENV") == "msvc" {
        let manifest = std::path::PathBuf::from(target("CARGO_MANIFEST_DIR"))
            .join("windows")
            .join("lcmd-shellmenu.manifest");
        println!("cargo:rustc-link-arg-bin=lcmd-shellmenu=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=lcmd-shellmenu=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
}
