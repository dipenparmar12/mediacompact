//! Embeds the manifest with the MSVC linker (no resource compiler needed).
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{dir}\\mediacompact-setup.manifest");
        println!("cargo:rerun-if-changed=mediacompact-setup.manifest");
    }
}
