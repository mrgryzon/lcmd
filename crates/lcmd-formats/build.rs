//! Compile-time alias `avif_decoder`: AVIF pictures are decoded through
//! libdav1d, which every target lcmd is shipped for has. windows-gnu is only
//! type-checked and has no C libraries (see Cargo.toml, which leaves the
//! dependency out for the same targets).

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(avif_decoder)");
    let is = |name: &str, value: &str| std::env::var(name).is_ok_and(|found| found == value);
    if !(is("CARGO_CFG_TARGET_OS", "windows") && is("CARGO_CFG_TARGET_ENV", "gnu")) {
        println!("cargo::rustc-cfg=avif_decoder");
    }
}
